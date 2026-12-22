// SPDX-License-Identifier: MIT
// Named local conversations only. Never index a channel, probe or child task.
// The task database is locked and backed up with this profile. The kernel
// remains the only store of complete messages, attachments and tool output.
import { createHash, randomUUID } from 'node:crypto'
import { answer } from './core.mjs'
import { checkSession } from './workspace.mjs'

const digest = x => createHash('sha256').update(JSON.stringify(x)).digest('hex')
const clean = (x,n) => Array.from(x.replace(/[\p{C}\s]+/gu,' ').trim()).slice(0,n).join('')
const titleOf = (id,prompt) => id==='main'?'主会话':id==='pet'?'桌宠会话':
  /^(pet|chat)-[a-f0-9]{32}$/i.test(id)?clean(prompt||'',24)||'新会话':id
const uuid = /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i
export class ConversationIndex {
  constructor(tasks) {
    this.db=tasks.db
    this.scope=tasks.profile
    this.boot=randomUUID()
    this.notices=new Map()
    this.db.exec(
      'CREATE TABLE IF NOT EXISTS chat_flags(scope TEXT, name TEXT, pinned INTEGER, archived INTEGER, PRIMARY KEY(scope,name));'+
      'CREATE TABLE IF NOT EXISTS chat_receipt(scope TEXT, id TEXT, name TEXT, draft TEXT, PRIMARY KEY(scope,id));'+
      'CREATE TABLE IF NOT EXISTS chat_index(scope TEXT, name TEXT, title TEXT, snippet TEXT, changed INTEGER, rev INTEGER DEFAULT 0, seen INTEGER DEFAULT 0, PRIMARY KEY(scope,name));'+
      'CREATE TABLE IF NOT EXISTS chat_delivery(scope TEXT, id TEXT, fingerprint TEXT, state TEXT, target TEXT, run TEXT, PRIMARY KEY(scope,id))')
  }
  row(name) {
    return this.db.prepare('SELECT name,title,snippet,changed,rev,seen FROM chat_index WHERE scope=? AND name=?').get(this.scope,name)
  }
  view(name) {
    const r=this.row(name)
    return {title:r?.title||titleOf(name),unseen:(r?.rev||0)-(r?.seen||0),rev:r?.rev||0,boot:this.boot}
  }
  list(sessions) {
    const map=new Map(sessions.map(s=>[s.name,s]))
    if(!map.has('main'))map.set('main',{name:'main'})
    const rows=this.db.prepare('SELECT * FROM chat_index WHERE scope=? ORDER BY changed DESC LIMIT 200').all(this.scope)
    const flags=new Map(this.db.prepare('SELECT * FROM chat_flags WHERE scope=?').all(this.scope).map(r=>[r.name,r]))
    const meta=new Map(rows.map(r=>[r.name,r]))
    for(const r of rows)if(!map.has(r.name))map.set(r.name,{name:r.name})
    return [...map.values()].map(s=>{
      const r=meta.get(s.name)??this.row(s.name)
      const flag=flags.get(s.name)
      return {...s,pinned:s.name==='main'||!!flag?.pinned,archived:s.name!=='main'&&!!flag?.archived,title:r?.title||titleOf(s.name),snippet:r?.snippet||'',unread:!!r&&r.rev>r.seen,
        updated:r?.changed?new Date(r.changed).toISOString():s.updated}
    }).sort((a,b)=>Number(b.pinned)-Number(a.pinned)||Number(b.name==='main')-Number(a.name==='main')||
      (Date.parse(b.updated)||0)-(Date.parse(a.updated)||0))
  }
  // Seed older conversations lazily without touching dates, transcript or IDs.
  seed(name,messages) {
    if(!messages.length||this.row(name))return
    const head=messages.find(m=>m.role==='user'),tail=messages.at(-1)
    this.db.prepare('INSERT OR IGNORE INTO chat_index(scope,name,title,snippet,changed) VALUES(?,?,?,?,?)')
      .run(this.scope,name,titleOf(name,head?.text),clean(tail.text,54),Date.parse(tail.at)||0)
  }
  update(name,action,options={}) {
    checkSession(name)
    if(action==='flags'&&name!=='main'&&typeof options.pinned==='boolean'&&typeof options.archived==='boolean'){
      this.db.prepare('INSERT OR REPLACE INTO chat_flags VALUES(?,?,?,?)').run(this.scope,name,+options.pinned,+options.archived)
    }else if(action==='seen'&&Number.isSafeInteger(options.rev)&&options.rev>=0){
      this.db.prepare('UPDATE chat_index SET seen=? WHERE scope=? AND name=? AND rev=?').run(options.rev,this.scope,name,options.rev)
    }else if(action==='rename'&&typeof options.title==='string'&&options.title.length<=100&&clean(options.title,48)){
      this.db.prepare('INSERT INTO chat_index(scope,name,title,changed) VALUES(?,?,?,?) ON CONFLICT(scope,name) DO UPDATE SET title=excluded.title')
        .run(this.scope,name,clean(options.title,48),Date.now())
    }else throw Error('请检查会话标题或版本。')
    return this.view(name)
  }
  record(name,prompt,result) {
    this.notices.delete(name)
    if(result.control==='model'||result.control==='owner'){
      if(this.notices.size>=32)this.notices.delete(this.notices.keys().next().value)
      this.notices.set(name,{kind:result.control,text:result.reply.slice(0,12000)})
    }
    const snippet=result.control?'已处理会话指令':clean(result.reply||'',54)
    this.db.prepare('INSERT INTO chat_index(scope,name,title,snippet,changed,rev) VALUES(?,?,?,?,?,1) '+
      'ON CONFLICT(scope,name) DO UPDATE SET snippet=excluded.snippet,changed=excluded.changed,rev=chat_index.rev+1')
      .run(this.scope,name,titleOf(name,result.control?'':prompt),snippet,Date.now())
  }
  receipt(name,id){
    checkSession(name)
    if(typeof id!=='string'||!uuid.test(id))throw Error('无效的请求编号。')
    const record=this.db.prepare('SELECT d.state,d.run FROM chat_delivery d JOIN chat_receipt r USING(scope,id) WHERE scope=? AND id=? AND r.name=?').get(this.scope,id.toLowerCase(),name)
    return record||{state:this.db.prepare('SELECT 1 FROM chat_delivery WHERE scope=? AND id=?').get(this.scope,id.toLowerCase())?'unknown':'missing'}
  }
  sent(name,draftId){
    if(typeof draftId!=='string'||!uuid.test(draftId))return false
    return !!this.db.prepare("SELECT 1 FROM chat_receipt r JOIN chat_delivery d USING(scope,id) WHERE r.scope=? AND r.name=? AND r.draft=? AND d.state='done'").get(this.scope,name,draftId)
  }
  claim(core,id,name,prompt,execute,attachment,draftId,quote) {
    if(!id||typeof id!=='string'||!uuid.test(id))throw Error('无效的消息编号。')
    id=id.toLowerCase()
    const fingerprint=digest([name,prompt,!!execute,attachment,...(quote?[quote]:[])])
    const old=this.db.prepare('SELECT * FROM chat_delivery WHERE scope=? AND id=?').get(this.scope,id)
    if(old){
      if(old.fingerprint!==fingerprint)throw Error('消息编号已用于其他内容。')
      if(old.state!=='done'||!old.run)throw Error('该请求已接收，请核对会话记录。')
      return { replay:answer(core,old.target,old.run).then(reply=>({session:name,runId:old.run,reply,replayed:true})) }
    }
    this.db.prepare("INSERT INTO chat_delivery(scope,id,fingerprint,state) VALUES(?,?,?,'accepted')").run(this.scope,id,fingerprint)
    this.db.prepare('INSERT INTO chat_receipt VALUES(?,?,?,?)').run(this.scope,id,name,typeof draftId==='string'&&uuid.test(draftId)?draftId:null)
    return { finish:(result,target)=>{
      this.db.prepare("UPDATE chat_delivery SET state='done',target=?,run=? WHERE scope=? AND id=?")
        .run(target,result.runId||null,this.scope,id)
    }}
  }
}
