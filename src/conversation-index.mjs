// SPDX-License-Identifier: MIT
// Named conversations only. Never index a channel, probe or child task.
// The task database is locked and backed up with this profile. The kernel
// owns model turns. Local commands have their own private transcript here.
import { createHash, randomUUID } from 'node:crypto'
import {commandTurn} from './command-turn.mjs'
import { answer } from './core.mjs'
import { checkSession } from './workspace.mjs'
import { chatRequestKey } from './live-chat.mjs'
import {question} from './chat-question.mjs'

const digest = x => createHash('sha256').update(JSON.stringify(x)).digest('hex')
const clean = (x,n) => Array.from(x.replace(/[\p{C}\s]+/gu,' ').trim()).slice(0,n).join('')
const maskChallenge=s=>s.replace(/(确认(?:客服)?授权|取消(?:本次)?授权方案|\/support (?:confirm|cancel))(\s*)\d{6}(?!\d)/gi,'$1$2******')
const maskSupervisor=row=>row.kind!=='supervisor'?row:{...row,prompt:maskChallenge(row.prompt),reply:maskChallenge(row.reply)}
const titleOf = (id,prompt) => id==='main'?'主会话':id==='pet'?'桌宠会话':
  /^(pet|chat)-[a-f0-9]{32}$/i.test(id)?clean(prompt||'',24)||'新会话':id
const uuid = /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i
export class ConversationIndex {
  constructor(tasks) {
    this.tasks=tasks
    this.db=tasks.db
    this.scope=tasks.profile
    this.boot=randomUUID()
    this.pending=new Map()
    this.db.exec(
      'CREATE TABLE IF NOT EXISTS chat_commands(scope TEXT NOT NULL,name TEXT NOT NULL,id TEXT NOT NULL,target TEXT NOT NULL,at INTEGER NOT NULL,kind TEXT NOT NULL,prompt TEXT NOT NULL,reply TEXT NOT NULL,PRIMARY KEY(scope,id));'+
      'CREATE INDEX IF NOT EXISTS chat_commands_target ON chat_commands(scope,name,target,at);'+
      'CREATE TABLE IF NOT EXISTS chat_flags(scope TEXT, name TEXT, pinned INTEGER, archived INTEGER, PRIMARY KEY(scope,name));'+
      // Inbox visibility is independent of legacy memory exclusions (chat_flags).
      // Neither chat activity nor a restart can invalidate a directory revision.
      'CREATE TABLE IF NOT EXISTS chat_metadata(scope TEXT,name TEXT,title TEXT,pinned INTEGER,archived INTEGER,revision INTEGER,PRIMARY KEY(scope,name));'+
      'CREATE TABLE IF NOT EXISTS chat_metadata_ops(scope TEXT,id TEXT,fingerprint TEXT,result TEXT,PRIMARY KEY(scope,id));'+
      // Keep tombstones even after a purge. An offline device must not
      // recreate the old name via a late "send", "create" or inbox seed.
      'CREATE TABLE IF NOT EXISTS chat_lifecycle(scope TEXT,name TEXT,branch_of TEXT,at_message TEXT,deleted_at INTEGER,purged INTEGER DEFAULT 0,identity TEXT,PRIMARY KEY(scope,name));'+
      'CREATE TABLE IF NOT EXISTS chat_intents(scope TEXT,id TEXT,source TEXT,target TEXT,operation TEXT,PRIMARY KEY(scope,id),UNIQUE(scope,source),UNIQUE(scope,target));'+
      'CREATE TABLE IF NOT EXISTS chat_receipt(scope TEXT, id TEXT, name TEXT, draft TEXT, PRIMARY KEY(scope,id));'+
      'CREATE INDEX IF NOT EXISTS receipt_draft ON chat_receipt(scope,name,draft);'+
      'CREATE TABLE IF NOT EXISTS chat_alias(scope TEXT,id TEXT,original TEXT,PRIMARY KEY(scope,id));'+
      'CREATE TABLE IF NOT EXISTS chat_index(scope TEXT, name TEXT, title TEXT, snippet TEXT, changed INTEGER, rev INTEGER DEFAULT 0, seen INTEGER DEFAULT 0, PRIMARY KEY(scope,name));'+
      'CREATE TABLE IF NOT EXISTS chat_questions(scope TEXT,name TEXT,token TEXT,owner TEXT,revision TEXT,updated INTEGER,PRIMARY KEY(scope,name));'+
      'CREATE TABLE IF NOT EXISTS chat_delivery(scope TEXT, id TEXT, fingerprint TEXT, state TEXT, target TEXT, run TEXT, PRIMARY KEY(scope,id))')
    this.settings=this.db.prepare('SELECT m.title,m.revision,COALESCE(m.pinned,f.pinned) pinned,COALESCE(m.archived,f.archived) archived '+
      'FROM (SELECT ? scope,? name) s LEFT JOIN chat_metadata m USING(scope,name) LEFT JOIN chat_flags f USING(scope,name)')
    this.lifecycle=this.db.prepare('SELECT branch_of,deleted_at,purged FROM chat_lifecycle WHERE scope=? AND name=?')
    this.reserved=this.db.prepare('SELECT 1 FROM chat_intents WHERE scope=? AND target=?')
    if(tasks.continuity){
      this.threadScope=tasks.continuity.scope
      this.childSegment=this.db.prepare("SELECT 1 FROM threads WHERE scope=?1 AND root<>?2 AND instr(?2,root||'-rot-')=1 AND (target=?2 OR instr(target,?2||'-rot-')=1) LIMIT 1")
    }
  }
  visible(name) {
    // A rotation successor belongs to its original named session. A device
    // may follow the server's cursor but cannot address an internal segment.
    if(name.includes('-rot-')&&this.childSegment?.get({'?1':this.threadScope,'?2':'agent-'+name}))return false
    return !this.lifecycle.get(this.scope,name)?.deleted_at&&!this.reserved.get(this.scope,name)
  }
  checkVisible(name) {
    if(!this.visible(name))throw Error('会话已删除或不可用，请刷新会话列表。')
  }
  row(name) {
    return this.db.prepare('SELECT name,title,snippet,changed,rev,seen FROM chat_index WHERE scope=? AND name=?').get(this.scope,name)
  }
  metadata(name,title) {
    const m=this.settings.get(this.scope,name)
    const archived=name!=='main'&&!!m.archived
    const state=this.lifecycle.get(this.scope,name)
    return {title:m.title||title||titleOf(name),pinned:name==='main'||(!archived&&!!m.pinned),archived,metadataRev:m.revision??0,
      ...(state?.branch_of?{branchOf:state.branch_of}:{}),...(state?.deleted_at?{deleted:true,deletedAt:state.deleted_at}:{})}
  }
  view(name,title) {
    const r=this.row(name)
    return {...this.metadata(name,title||r?.title),unseen:(r?.rev||0)-(r?.seen||0),rev:r?.rev||0,boot:this.boot}
  }
  list(sessions) {
    const map=new Map(sessions.map(s=>[s.name,s]))
    if(!map.has('main'))map.set('main',{name:'main'})
    const rows=this.db.prepare('SELECT * FROM chat_index WHERE scope=? ORDER BY changed DESC LIMIT 200').all(this.scope)
    const meta=new Map(rows.map(r=>[r.name,r]))
    // Project membership is granted only by the published workbench directory.
    for(const r of rows)if(!map.has(r.name)&&!/^wb-[a-f0-9]{32}$/i.test(r.name))map.set(r.name,{name:r.name})
    return [...map.values()].filter(s=>this.visible(s.name)).map(s=>{
      const r=meta.get(s.name)??this.row(s.name)
      return {...s,...this.metadata(s.name,s.title||r?.title),snippet:r?.snippet||'',unread:!!r&&r.rev>r.seen,
        updated:r?.changed?new Date(r.changed).toISOString():s.updated}
    }).sort((a,b)=>Number(b.pinned)-Number(a.pinned)||Number(b.name==='main')-Number(a.name==='main')||
      (Date.parse(b.updated)||0)-(Date.parse(a.updated)||0))
  }
  // Seed older conversations lazily without touching dates, transcript or IDs.
  seed(name,messages) {
    this.checkVisible(name)
    if(!messages.length||this.row(name))return
    const head=messages.find(m=>m.role==='user'),tail=messages.at(-1)
    this.db.prepare('INSERT OR IGNORE INTO chat_index(scope,name,title,snippet,changed) VALUES(?,?,?,?,?)')
      .run(this.scope,name,titleOf(name,head?.text),clean(tail.text,54),Date.parse(tail.at)||0)
  }
  update(name,action,options={},baseTitle,busy=false) {
    checkSession(name)
    this.checkVisible(name)
    if(action==='seen'&&Number.isSafeInteger(options.rev)&&options.rev>=0){
      this.db.prepare('UPDATE chat_index SET seen=? WHERE scope=? AND name=? AND rev=?').run(options.rev,this.scope,name,options.rev)
      return this.view(name,baseTitle)
    }
    const {requestId,metadataRev,title,pinned,archived}=options
    const legacy=action!=='manage-session'&&requestId===undefined&&metadataRev===undefined
    const validTitle=typeof title==='string'&&title.length<=100&&clean(title,48)
    const validFlags=typeof pinned==='boolean'&&typeof archived==='boolean'
    const single=[title,pinned,archived].filter(v=>v!==undefined).length===1
    const valid=action==='rename'?single&&validTitle:action==='flags'?title===undefined&&validFlags:
      action==='manage-session'&&single&&(validTitle||typeof pinned==='boolean'||typeof archived==='boolean')
    if(!valid||(!legacy&&(typeof requestId!=='string'||!uuid.test(requestId)||!Number.isSafeInteger(metadataRev)||metadataRev<0)))
      throw Error('请检查会话操作、标题或版本。')
    if(name==='main'&&!validTitle)throw Error('主会话固定置顶，不能归档。')
    const id=requestId?.toLowerCase()
    if(id&&this.db.prepare('SELECT 1 FROM chat_intents WHERE scope=? AND id=?').get(this.scope,id))throw Error('操作编号已用于其他请求。')
    const fingerprint=digest([name,action,metadataRev,title,pinned,archived])
    const old=id&&this.db.prepare('SELECT fingerprint,result FROM chat_metadata_ops WHERE scope=? AND id=?').get(this.scope,id)
    if(old){
      if(old.fingerprint!==fingerprint)throw Error('操作编号已用于其他请求。')
      return JSON.parse(old.result)
    }
    const scope=this.scope
    const before=this.metadata(name,baseTitle||this.row(name)?.title)
    if(!legacy&&metadataRev!==before.metadataRev)throw Error('会话已在其他窗口更新，请刷新后重试。')
    const hide=archived??before.archived
    if(hide&&!before.archived&&(busy||this.db.prepare("SELECT 1 FROM chat_delivery d JOIN chat_receipt r USING(scope,id) WHERE r.scope=? AND r.name=? AND d.state='accepted' LIMIT 1").get(scope,name)))
      throw Error('会话正在运行、等待审批或提交尚未确认，请稍后再归档。')
    if(hide&&pinned&&archived===undefined)throw Error('请先恢复已归档的会话。')
    const pin=!hide&&(pinned??before.pinned)
    this.db.exec('SAVEPOINT chat_manage')
    try{
      // Legacy flags also remove the transcript from memory recall. New
      // directory-only archives must not change memory or retroactive reviews.
      if(legacy&&action==='flags'){
        this.db.prepare('INSERT OR REPLACE INTO chat_flags VALUES(?,?,?,?)').run(scope,name,+pin,+hide)
      }else if(before.archived&&!hide){
        this.db.prepare('UPDATE chat_flags SET archived=0,pinned=0 WHERE scope=? AND name=? AND archived=1').run(scope,name)
      }
      if(validTitle&&!baseTitle){
        this.db.prepare('INSERT INTO chat_index(scope,name,title,changed) VALUES(?,?,?,?) ON CONFLICT(scope,name) DO UPDATE SET title=excluded.title')
          .run(scope,name,validTitle,Date.now())
      }
      this.db.prepare('INSERT INTO chat_metadata(scope,name,title,pinned,archived,revision) VALUES(?,?,?,?,?,?) ON CONFLICT(scope,name) DO UPDATE SET '+
        'title=COALESCE(excluded.title,chat_metadata.title),pinned=excluded.pinned,archived=excluded.archived,revision=excluded.revision')
        .run(scope,name,validTitle||null,+pin,+hide,before.metadataRev+1)
      const result=this.metadata(name,before.title)
      if(id)this.db.prepare('INSERT INTO chat_metadata_ops VALUES(?,?,?,?)').run(scope,id,fingerprint,JSON.stringify(result))
      this.db.exec('RELEASE chat_manage')
      return result
    }catch(error){
      this.db.exec('ROLLBACK TO chat_manage; RELEASE chat_manage')
      throw error
    }
  }
  checkWritable(name) {
    this.checkVisible(name)
    if(this.metadata(name).archived)throw Error('会话已归档，请先恢复再发送。')
  }
  *commands(name,target) {
    const rows=this.db.prepare('SELECT id,at,kind,prompt,reply FROM chat_commands WHERE scope=? AND name=? AND target=? ORDER BY at DESC,rowid DESC')
      .iterate(this.scope,name,target)
    for(const row of rows)yield row.id.startsWith('remote:')?maskSupervisor(row):row
  }
  *desktopCommands(name,target,desktopDevice){
    const rows=this.db.prepare("SELECT id,at,kind,prompt,reply FROM chat_commands WHERE scope=? AND name=? AND target=? AND kind IN ('phone-computer','supervisor') AND id GLOB 'remote:*' ORDER BY at DESC,rowid DESC")
      .iterate(this.scope,name,target)
    for(const row of rows)yield row.id.startsWith('remote:'+desktopDevice+':')?row:maskSupervisor(row)
  }
  // Phone control messages have no model run. Project only this device's
  // own command pairs (or all pairs for the trusted local workbench). Never
  // merge local commands, model credentials, screen frames or native tickets.
  withPhoneCommands(page,name,target,device,requestId,throughRun,desktopDevice){
    const time=m=>typeof m.at==='number'?m.at:Date.parse(m.at)||0
    let cutoff=throughRun&&page.messages.length?time(page.messages.at(-1)):undefined,order
    if(requestId){
      const row=this.db.prepare("SELECT at,rowid FROM chat_commands WHERE scope=? AND name=? AND target=? AND kind IN ('phone-computer','supervisor') AND id=?")
        .get(this.scope,name,target,chatRequestKey(requestId,device))
      if(!row)throw Error('找不到电脑操作回执。')
      cutoff=row.at
      order=row.rowid
    }
    const prefix=device?'remote:'+device+':*':'remote:*'
    const rows=this.db.prepare("SELECT id,kind,at,prompt,reply FROM chat_commands WHERE scope=? AND name=? AND target=? AND kind IN ('phone-computer','supervisor') AND id GLOB ? AND rowid<=? AND at<=? ORDER BY at DESC,rowid DESC LIMIT 51")
      .all(this.scope,name,target,prefix,order??Number.MAX_SAFE_INTEGER,cutoff??Number.MAX_SAFE_INTEGER)
    if(!rows.length)return page
    const messages=page.messages.filter(m=>cutoff==null||time(m)<=cutoff)
    for(const row of rows.reverse()){
      const {at,prompt,reply}=device||row.id.startsWith('remote:'+desktopDevice+':')?row:maskSupervisor(row)
      if(!cutoff&&page.truncated&&messages.length&&at<time(messages[0]))continue
      messages.push({role:'user',text:prompt,at},{role:'assistant',text:reply,at})
    }
    messages.sort((a,b)=>time(a)-time(b))
    let limit=2*1024*1024
    page.messages=[]
    for(const m of messages.reverse()){
      limit-=Buffer.byteLength(JSON.stringify(m))
      if(limit<0||page.messages.length===100)break
      page.messages.unshift(m)
    }
    page.truncated||=messages.length>page.messages.length
    return page
  }
  includePhoneSessions(sessions,device){
    const known=new Map(sessions.map(s=>[s.name,s]))
    const rows=this.db.prepare("SELECT name,max(at) AS at FROM chat_commands WHERE scope=? AND kind='phone-computer' AND id GLOB ? GROUP BY name ORDER BY at DESC LIMIT 100")
      .all(this.scope,'remote:'+device+':*')
    for(const {name,at} of rows){
      if(name.startsWith('wb-'))continue // published separately after checking project scope
      const updated=new Date(at).toISOString(),row=known.get(name)
      if(!row)sessions.push({name,updated})
      else if(!(Date.parse(row.updated)>at))row.updated=updated
    }
  }
  // Index only a locator. Questions remain untrusted ordinary conversation
  // text and can never supply a decision, grant or approval token.
  questionOwner(name,target){
    const wb=this.tasks.workbench
    if(!wb?.instance)return
    const binding=wb.scope(name)
    return digest([wb.instance,wb.getOwnerAccount?.(),name,target,binding?.uid,binding?.directory,this.lifecycle.get(this.scope,name)?.identity])
  }
  questions(){
    const result=[]
    for(const row of this.db.prepare('SELECT * FROM chat_questions WHERE scope=? ORDER BY updated DESC').all(this.scope)){
      try{
        const {name:session,owner,token,revision,updated}=row
        if(this.visible(session)&&owner===this.questionOwner(session,this.tasks.continuity.thread('agent-'+session).target))
          result.push({session,token,revision,updated,state:'waiting'})
      }catch{/* Closed, rotated or revoked. */}
    }
    return result
  }
  // Commit the complete local pair, inbox revision and delivery together.
  // A crash before commit leaves an uncertain receipt, never a retry grant.
  record(name,prompt,result,target='agent-'+name,delivery) {
    this.checkVisible(name)
    const at=Date.now()
    const command=result.control?commandTurn(prompt,result):null
    const id=delivery?.id||randomUUID()
    this.db.exec('SAVEPOINT chat_record')
    try{
      if(command)this.db.prepare('INSERT INTO chat_commands(scope,name,id,target,at,kind,prompt,reply) VALUES(?,?,?,?,?,?,?,?)')
        .run(this.scope,name,id,target,at,command.kind,command.prompt,command.reply)
      const snippet=command?'本机指令 · '+clean(command.kind==='supervisor'?maskChallenge(prompt):prompt,48):clean(result.reply||'',54)
      this.db.prepare('INSERT INTO chat_index(scope,name,title,snippet,changed,rev) VALUES(?,?,?,?,?,1) '+
        'ON CONFLICT(scope,name) DO UPDATE SET snippet=excluded.snippet,changed=excluded.changed,rev=chat_index.rev+1')
        .run(this.scope,name,titleOf(name,prompt),snippet,at)
      if(delivery)this.markDone(delivery,result,target)
      this.db.prepare('DELETE FROM chat_questions WHERE scope=? AND name=?').run(this.scope,name)
      if(!command&&!result.execution&&/^(?:run|work)-/.test(result.runId)&&question(result.reply)){
        const owner=this.questionOwner(name,target)
        if(owner)this.db.prepare('INSERT INTO chat_questions VALUES(?,?,?,?,?,?)')
          .run(this.scope,name,randomUUID(),owner,digest([owner,result.runId,result.reply]),at)
      }
      this.db.exec('RELEASE chat_record')
    }catch(error){
      this.db.exec('ROLLBACK TO chat_record; RELEASE chat_record')
      throw error
    }
    delivery?.finish(result)
  }
  markDone(delivery,result,target){
    const {changes}=this.db.prepare("UPDATE chat_delivery SET state='done',target=?,run=? WHERE scope=? AND id=? AND state='accepted'")
      .run(target,result.runId||null,this.scope,delivery.id)
    if(changes!==1)throw Error('会话回执状态已变化。')
    // External proposals can append their own turn without calling record.
    this.db.prepare('DELETE FROM chat_questions WHERE scope=? AND name=(SELECT name FROM chat_receipt WHERE scope=? AND id=?)')
      .run(this.scope,this.scope,delivery.id)
  }
  delivery(id) {
    return this.db.prepare("SELECT * FROM chat_delivery WHERE scope=? AND id=COALESCE((SELECT original FROM chat_alias WHERE scope=? AND id=?),?)")
      .get(this.scope,this.scope,id,id)
  }
  async settle(row,core) {
    // The worker may have stopped after the kernel committed but before the
    // caller got its receipt. A missing outcome never authorizes re-execution.
    if(row.state==='accepted'&&core&&row.run&&/^(run|work)-/.test(row.run)&&!this.pending.has(row.id)){
      const result=await core.call('run.status',{runId:row.run}).catch(()=>null)
      const next=result?.status==='completed'?'done':
        result?.status==='failed'||(row.id.startsWith('remote:')&&['cancelled','interrupted'].includes(result?.status))?'failed':null
      if(next){
        this.db.prepare("UPDATE chat_delivery SET state=? WHERE scope=? AND id=? AND state='accepted'").run(next,this.scope,row.id)
        row.state=next
      }
    }
    return row
  }
  async receipt(name,id,core,device){
    checkSession(name)
    const record=this.delivery(chatRequestKey(id,device))
    if(!record)return {state:'missing'}
    if(!this.db.prepare("SELECT 1 FROM chat_receipt WHERE scope=? AND id=? AND name=?").get(this.scope,record.id,name))return {state:'unknown'}
    const {state,run}=await this.settle(record,core)
    if(device!==undefined&&state==='accepted'&&!this.pending.has(record.id))return {state:'unknown',run}
    return device===undefined?{state,run}:{state,run,target:record.target}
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
  claim(core,id,name,prompt,execute,attachment,draftId,quote,attachmentModel,occupied=false,device) {
    this.checkVisible(name)
    id=chatRequestKey(id,device)
    if(draftId!=null&&(typeof draftId!=='string'||!uuid.test(draftId)))throw Error('无效的草稿编号。')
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
      if(device!==undefined)return {duplicate:true}
      if(!existing)this.db.prepare('INSERT INTO chat_alias VALUES(?,?,?)').run(this.scope,id,old.id)
      return {replay:this.replay(core,old,name)}
    }
    this.checkWritable(name)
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
    let submitting=false
    return {
      id,
      submitting:()=>{submitting=true},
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
        if(!error.chatFailed&&(device===undefined||submitting))return
        this.db.prepare("UPDATE chat_delivery SET state='failed' WHERE scope=? AND id=? AND state='accepted'").run(this.scope,id)
        if(device===undefined)this.record(name,prompt,{reply:'发送失败 · 未收到完整回复'})
      }
    }
  }
}
