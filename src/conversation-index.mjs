// SPDX-License-Identifier: MIT
// Named local conversations only. Never index a channel, probe or child task.
// The task database is locked and backed up with this profile. The kernel
// owns model turns. Local commands have their own private transcript here.
import { createHash, randomUUID } from 'node:crypto'
import {commandTurn} from './command-turn.mjs'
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
    this.pending=new Map()
    this.db.exec(
      'CREATE TABLE IF NOT EXISTS chat_commands(scope TEXT NOT NULL,name TEXT NOT NULL,id TEXT NOT NULL,target TEXT NOT NULL,at INTEGER NOT NULL,kind TEXT NOT NULL,prompt TEXT NOT NULL,reply TEXT NOT NULL,PRIMARY KEY(scope,id));'+
      'CREATE INDEX IF NOT EXISTS chat_commands_target ON chat_commands(scope,name,target,at);'+
      'CREATE TABLE IF NOT EXISTS chat_flags(scope TEXT, name TEXT, pinned INTEGER, archived INTEGER, PRIMARY KEY(scope,name));'+
      'CREATE TABLE IF NOT EXISTS chat_receipt(scope TEXT, id TEXT, name TEXT, draft TEXT, PRIMARY KEY(scope,id));'+
      'CREATE INDEX IF NOT EXISTS receipt_draft ON chat_receipt(scope,name,draft);'+
      'CREATE TABLE IF NOT EXISTS chat_alias(scope TEXT,id TEXT,original TEXT,PRIMARY KEY(scope,id));'+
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
  commands(name,target) {
    return this.db.prepare('SELECT id,at,kind,prompt,reply FROM chat_commands WHERE scope=? AND name=? AND target=? ORDER BY at DESC,rowid DESC')
      .iterate(this.scope,name,target)
  }
  // Commit the complete local pair, inbox revision and delivery together.
  // A crash before commit leaves an uncertain receipt, never a retry grant.
  record(name,prompt,result,target='agent-'+name,delivery) {
    const at=Date.now()
    const command=result.control?commandTurn(prompt,result):null
    const id=delivery?.id||randomUUID()
    this.db.exec('SAVEPOINT chat_record')
    try{
      if(command)this.db.prepare('INSERT INTO chat_commands(scope,name,id,target,at,kind,prompt,reply) VALUES(?,?,?,?,?,?,?,?)')
        .run(this.scope,name,id,target,at,command.kind,command.prompt,command.reply)
      const snippet=command?'本机指令 · '+clean(prompt,48):clean(result.reply||'',54)
      this.db.prepare('INSERT INTO chat_index(scope,name,title,snippet,changed,rev) VALUES(?,?,?,?,?,1) '+
        'ON CONFLICT(scope,name) DO UPDATE SET snippet=excluded.snippet,changed=excluded.changed,rev=chat_index.rev+1')
        .run(this.scope,name,titleOf(name,prompt),snippet,at)
      if(delivery){
        const changed=this.db.prepare("UPDATE chat_delivery SET state='done',target=?,run=? WHERE scope=? AND id=? AND state='accepted'")
          .run(target,result.runId||null,this.scope,id).changes
        if(changed!==1)throw Error('会话回执状态已变化。')
      }
      this.db.exec('RELEASE chat_record')
    }catch(error){
      this.db.exec('ROLLBACK TO chat_record; RELEASE chat_record')
      throw error
    }
    delivery?.finish(result)
  }
  delivery(id) {
    return this.db.prepare("SELECT * FROM chat_delivery WHERE scope=? AND id=COALESCE((SELECT original FROM chat_alias WHERE scope=? AND id=?),?)")
      .get(this.scope,this.scope,id,id)
  }
  async settle(row,core) {
    // The worker may have stopped after the kernel committed but before the
    // caller got its receipt. A missing outcome never authorizes re-execution.
    if(row.state==='accepted'&&core&&row.run&&row.run.startsWith('run-')&&!this.pending.has(row.id)){
      const result=await core.call('run.status',{runId:row.run}).catch(()=>null)
      const next=result?.status==='completed'?'done':result?.status==='failed'?'failed':null
      if(next){
        this.db.prepare("UPDATE chat_delivery SET state=? WHERE scope=? AND id=? AND state='accepted'").run(next,this.scope,row.id)
        row.state=next
      }
    }
    return row
  }
  async receipt(name,id,core){
    checkSession(name)
    if(typeof id!=='string'||!uuid.test(id))throw Error('无效的请求编号。')
    const record=this.delivery(id.toLowerCase())
    if(!record)return {state:'missing'}
    if(!this.db.prepare("SELECT 1 FROM chat_receipt WHERE scope=? AND id=? AND name=?").get(this.scope,record.id,name))return {state:'unknown'}
    const {state,run}=await this.settle(record,core)
    return {state,run}
  }
  sent(name,draftId){
    if(typeof draftId!=='string'||!uuid.test(draftId))return false
    return !!this.db.prepare("SELECT 1 FROM chat_receipt r JOIN chat_delivery d USING(scope,id) WHERE r.scope=? AND r.name=? AND r.draft=? AND d.state='done'").get(this.scope,name,draftId.toLowerCase())
  }
  async replay(core,row,name){
    const inflight=this.pending.get(row.id)
    if(inflight)return {...await inflight,replayed:true}
    await this.settle(row,core)
    if(row.state==='failed')throw Error('该次发送已失败，请核对后重新发送。')
    if(row.state==='done'&&!row.run){
      const saved=this.db.prepare('SELECT kind,reply FROM chat_commands WHERE scope=? AND name=? AND id=?').get(this.scope,name,row.id)
      if(saved)return {session:name,reply:saved.reply,control:saved.kind,replayed:true}
    }
    // Legacy receipts have no prompt/answer pair. Do not re-run their action.
    if(row.state==='done'&&!row.run&&row.target==='control:folder')return {session:name,reply:'目录请求已处理，请在实例配置查看列表。',control:'folder',replayed:true}
    if(row.state==='done'&&!row.run&&row.target==='control:plugin')return {session:name,reply:'此插件请求已处理，请核对当前配置卡片或查询插件状态。',control:'plugin',replayed:true}
    if(row.state!=='done'||!row.run)throw Error('该请求已接收，请核对会话记录。')
    return {session:name,runId:row.run,reply:await answer(core,row.target,row.run),replayed:true}
  }
  claim(core,id,name,prompt,execute,attachment,draftId,quote,attachmentModel,occupied=false) {
    if(typeof id!=='string'||!uuid.test(id))throw Error('无效的消息编号。')
    if(draftId!=null&&(typeof draftId!=='string'||!uuid.test(draftId)))throw Error('无效的草稿编号。')
    id=id.toLowerCase()
    const draft=draftId?.toLowerCase()??null
    const parts=[name,prompt,!!execute,attachment,...(quote?[quote]:[])]
    const fingerprint=digest(attachmentModel==null?parts:[...parts,{attachmentModel}])
    const existing=this.delivery(id)
    let old=existing
    // One unchanged draft can travel from the pet to multiple web tabs.
    // Distinct drafts with equal text are independent user actions.
    if(!old&&draft){
      old=this.db.prepare("SELECT d.* FROM chat_delivery d JOIN chat_receipt r USING(scope,id) WHERE d.scope=? AND r.name=? AND r.draft=? AND d.state!='failed' ORDER BY r.rowid DESC LIMIT 1")
        .get(this.scope,name,draft)
    }
    if(old){
      if(old.fingerprint!==fingerprint)throw Error('消息编号已用于其他内容。')
      if(!existing)this.db.prepare('INSERT INTO chat_alias VALUES(?,?,?)').run(this.scope,id,old.id)
      return {replay:this.replay(core,old,name)}
    }
    if(occupied)return null
    this.db.exec('SAVEPOINT chat_claim')
    try{
      this.db.prepare("INSERT INTO chat_delivery(scope,id,fingerprint,state) VALUES(?,?,?,'accepted')").run(this.scope,id,fingerprint)
      this.db.prepare('INSERT INTO chat_receipt VALUES(?,?,?,?)').run(this.scope,id,name,draft)
      this.db.exec('RELEASE chat_claim')
    }catch(error){
      this.db.exec('ROLLBACK TO chat_claim; RELEASE chat_claim')
      throw error
    }
    const {promise,resolve,reject}=Promise.withResolvers()
    promise.catch(()=>{})
    this.pending.set(id,promise)
    return {
      id,
      started:(run,target)=>{
        this.db.prepare('UPDATE chat_delivery SET run=?,target=? WHERE scope=? AND id=?').run(run,target,this.scope,id)
      },
      finish:result=>{
        this.pending.delete(id)
        resolve(result)
      },
      fail:error=>{
        this.pending.delete(id)
        reject(error)
        if(!error.chatFailed)return
        this.db.prepare("UPDATE chat_delivery SET state='failed' WHERE scope=? AND id=? AND state='accepted'").run(this.scope,id)
        this.record(name,prompt,{reply:'发送失败 · 未收到完整回复'})
      }
    }
  }
}
