// SPDX-License-Identifier: MIT
// Only the local workbench and the owner's authenticated peer can invoke
// these operations. Names identify conversations, never paths or grants.
import {createHash,randomUUID} from 'node:crypto'
import {checkSession,namedSessions,readSegment} from './workspace.mjs'

const uuid=/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i
const digest=value=>createHash('sha256').update(JSON.stringify(value)).digest('hex')
const stale='会话已变化，请刷新后重试。'
const busyMessage='会话正在运行、等待审批或提交尚未确认，请稍后再试。'
const check=(ok,message=stale)=>{if(!ok)throw Error(message)}
const mutating=new Set(['branch','trash','restore','purge'])
export const sessionAction=action=>mutating.has(action)
const sessionId=name=>'agent-'+name
const clean=title=>Array.from(title.replace(/[\p{C}\s]+/gu,' ').trim()).slice(0,48).join('')
const transaction=(db,fn)=>{
  db.exec('SAVEPOINT session_change')
  try{const value=fn();db.exec('RELEASE session_change');return value}
  catch(error){db.exec('ROLLBACK TO session_change; RELEASE session_change');throw error}
}

export class SessionActions{
  constructor(workbench){
    this.wb=workbench
    this.db=workbench.db
    this.inbox=workbench.inbox
    this.profile=workbench.profile
    this.tasks=workbench.tasks
  }
  // A previous runtime does not understand deletion markers, unfinished
  // splits or the COT alias table. Do not let a normal rollback expose them.
  needsSupport(){
    return !!this.db.prepare('SELECT 1 FROM chat_lifecycle WHERE deleted_at IS NOT NULL OR branch_of IS NOT NULL UNION ALL SELECT 1 FROM chat_intents LIMIT 1').get()
  }
  rotated(name){
    return this.tasks.continuity.thread(sessionId(name)).target!==sessionId(name)
  }
  deleted(folder,workspace){
    const rows=this.db.prepare('SELECT name,identity FROM chat_lifecycle WHERE scope=? AND deleted_at IS NOT NULL AND purged=0 ORDER BY deleted_at DESC').all(this.profile)
    const allowed=new Set(this.tasks.folders.roots().map(r=>r.id))
    return rows.flatMap(({name,identity})=>{
      const row=this.wb.ownership.describe(name,JSON.parse(identity))
      const {folder:id,workspaceId,title,projectId,projectName,agentUid,cotLabel}=row
      if(!allowed.has(id)||folder&&(id!==folder||workspace!==workspaceId))return []
      const metadata=this.inbox.metadata(name,title||(folder?this.inbox.row(name)?.title:undefined))
      if(this.rotated(name))metadata.purgeBlocked='rotated'
      // Never include project IDs, paths, inbox snippets or local command
      // titles in a paired peer's trash list.
      if(!folder)return [{name,...metadata}]
      return [{name,projectId,projectName,agentUid,cotLabel,updated:metadata.deletedAt,...metadata,running:false}]
    })
  }
  assertIdle(name,busy){
    check(!busy.has(name)&&!this.tasks.ownerWork?.live.has(name)&&
      !this.db.prepare("SELECT 1 FROM chat_receipt r JOIN chat_delivery d USING(scope,id) WHERE r.scope=? AND r.name=? AND d.state='accepted' LIMIT 1").get(this.profile,name)&&
      !(this.tasks.ownerWork&&this.db.prepare("SELECT 1 FROM owner_review WHERE scope=? AND session=? AND state IN ('pending','deferred') AND expires>? LIMIT 1").get(this.profile,name,Date.now())),busyMessage)
  }
  // Resolve authority from the live directory. Do not accept an arbitrary
  // kernel session or any invisible child task supplied by a renderer.
  async identify(core,name){
    const binding=this.wb.scope(name)
    if(!binding){
      const native=(await namedSessions(core)).find(row=>row.id===sessionId(name))
      check(native)
      return {folder:'base',workspaceId:'agent',agentUid:native.agentUid??(native.agentId?undefined:core.assistant?.agentUid)}
    }
    const link=this.db.prepare('SELECT project,label FROM workbench_thread_projects WHERE thread=?').get(name)
    const app=this.wb.experts.cot.read(binding.directory)
    return this.wb.ownership.describe(name,{folder:binding.folder,workspaceId:binding.workspace,agentUid:binding.uid??undefined,title:binding.title,
      projectId:link?.project,projectName:link?.label,cotLabel:app?.lead.name})
  }
  assertBinding(o,identity){
    check(identity&&o.folder===identity.folder&&o.workspaceId===identity.workspaceId&&
      (o.projectId??null)===(identity.projectId??null)&&(o.agentUid??null)===(identity.agentUid??null))
  }
  async act(core,action,o,busy,device){
    const {session:name,requestId,metadataRev,messageId,title,confirm}=o
    check(core.sessionActions===true&&sessionAction(action))
    checkSession(name)
    check(typeof requestId==='string'&&uuid.test(requestId)&&Number.isSafeInteger(metadataRev)&&metadataRev>=0)
    const id=requestId.toLowerCase()
    if(action==='branch'){
      check(typeof messageId==='string'&&messageId.length>0&&messageId.length<=512&&
        (title===undefined||typeof title==='string'&&title.length<=100&&!!clean(title)))
    }else check(!['main','pet','system'].includes(name)&&(action!=='purge'||confirm===true))
    const scope=this.profile
    const fingerprint=digest([action,name,metadataRev,messageId,title,confirm,device??[o.folder,o.workspaceId,o.projectId,o.agentUid]])
    const replay=()=>{
      const row=this.db.prepare('SELECT fingerprint,result FROM chat_metadata_ops WHERE scope=? AND id=?').get(scope,id)
      if(row){check(row.fingerprint===fingerprint,'操作编号已用于其他请求。');return JSON.parse(row.result)}
    }
    const old=replay()
    if(old)return old
    const retry=this.db.prepare('SELECT operation FROM chat_intents WHERE scope=? AND id=?').get(scope,id)
    if(retry){
      const op=JSON.parse(retry.operation)
      check(op.fingerprint===fingerprint)
      this.assertIdle(name,busy)
      busy.add(name)
      try{return await this.finish(core,op)}finally{busy.delete(name)}
    }
    const deleted=action==='restore'||action==='purge'
    if(action==='purge')check(!this.rotated(name),'Rotated sessions can be restored but cannot be permanently deleted. 已轮换的会话仅可恢复，暂不支持永久删除。')
    const state=this.db.prepare('SELECT * FROM chat_lifecycle WHERE scope=? AND name=?').get(scope,name)
    check(!state?.purged&&!!state?.deleted_at===deleted)
    if(!deleted)this.inbox.checkVisible(name)
    const identity=deleted?this.wb.ownership.describe(name,JSON.parse(state.identity)):await this.identify(core,name)
    if(!device)this.assertBinding(o,identity)
    const duplicate=replay()
    if(duplicate)return duplicate
    const before=this.inbox.metadata(name,identity.title)
    check(metadataRev===before.metadataRev)
    check(!this.db.prepare('SELECT 1 FROM chat_intents WHERE scope=? AND (id=? OR source=?)').get(scope,id,name),busyMessage)
    this.assertIdle(name,busy)
    busy.add(name)
    try{
      const op={id,fingerprint,name,action,identity,metadataRev}
      if(action==='branch'){
        const t=this.tasks.continuity.thread(sessionId(name))
        check(!before.archived&&t.target===sessionId(name))
        const {visible}=await readSegment(core,name)
        check(visible.some(m=>m.id===messageId&&m.role==='assistant'&&m.branchable===true),'请从完整回复创建分支。')
        const binding=this.wb.scope(name)
        if(binding)this.wb.ownership.validateThread(binding)
        if(identity.projectId){
          check(binding?.directory)
          op.directory=digest(binding.directory)
          const app=this.wb.experts.cot.find(name)
          if(app)op.cot={scope:app.scope,digest:app.digest}
        }
        check(this.inbox.metadata(name).metadataRev===metadataRev)
        op.messageId=messageId
        op.title=title===undefined?clean('↗ '+before.title):clean(title)
        op.target=(binding?'wb-':'chat-')+randomUUID().replaceAll('-','')
      }
      // Allocate a stable, hidden name before the independent kernel commit.
      // Retrying after a crash sends the same request ID and target name.
      this.db.prepare('INSERT INTO chat_intents VALUES(?,?,?,?,?)').run(scope,id,name,op.target??name,JSON.stringify(op))
      try{return await this.finish(core,op)}
      catch(error){
        // A rejected kernel transaction left no state to publish. A crash,
        // timeout or failure after the kernel commit is *not* a rejection.
        if(/^session\.(split|trash|restore|purge) failed \(-32602\)/.test(error.message))
          this.db.prepare('DELETE FROM chat_intents WHERE scope=? AND id=?').run(scope,id)
        throw error
      }
    }finally{busy.delete(name)}
  }
  commit({id,fingerprint,name,target}){
    const result={name:target??name}
    this.db.prepare('INSERT INTO chat_metadata_ops VALUES(?,?,?,?)').run(this.profile,id,fingerprint,JSON.stringify(result))
    this.db.prepare('DELETE FROM chat_intents WHERE scope=? AND id=?').run(this.profile,id)
    this.wb.revision=randomUUID()
    return result
  }
  async finish(core,op){
    const {id,name,identity,target,messageId,title,action}=op
    const source=sessionId(name)
    const scope=this.profile
    const params={workspaceId:identity.workspaceId,sessionId:source}
    if(action==='trash'||action==='restore'){
      const hide=action==='trash'
      await core.call('session.'+action,params,60000)
      return transaction(this.db,()=>{
        if(hide){
          this.db.prepare('INSERT INTO chat_lifecycle(scope,name,deleted_at,identity) VALUES(?,?,?,?) ON CONFLICT(scope,name) DO UPDATE SET deleted_at=excluded.deleted_at,identity=excluded.identity')
            .run(scope,name,Date.now(),JSON.stringify(identity))
        }else{
          this.db.prepare('UPDATE chat_lifecycle SET deleted_at=NULL,identity=NULL WHERE scope=? AND name=?').run(scope,name)
          this.db.prepare('UPDATE chat_flags SET archived=0,pinned=0 WHERE scope=? AND name=? AND archived=1').run(scope,name)
        }
        this.db.prepare('INSERT INTO chat_metadata(scope,name,pinned,archived,revision) VALUES(?,?,0,?,?) ON CONFLICT(scope,name) DO UPDATE SET pinned=0,archived=excluded.archived,revision=excluded.revision')
          .run(scope,name,+hide,op.metadataRev+1)
        return this.commit(op)
      })
    }
    if(action==='purge'){
      await core.call('session.purge',{...params,confirm:true},60000)
      this.wb.models.db.prepare('DELETE FROM chat_models WHERE session=?').run(source)
      return transaction(this.db,()=>{
        // Keep immutable operation fingerprints, delivery IDs and work
        // audits. They stop a delayed receipt or duplicate from resending.
        for(const table of ['chat_commands','chat_flags','chat_index','chat_metadata'])
          this.db.prepare('DELETE FROM '+table+' WHERE scope=? AND name=?').run(scope,name)
        this.db.prepare('DELETE FROM threads WHERE scope=? AND root=?').run(this.tasks.continuity.scope,source)
        this.db.prepare('DELETE FROM cot_sessions WHERE profile=? AND session=?').run(scope,name)
        this.db.prepare('UPDATE workbench_threads SET title=? WHERE profile=? AND name=?').run('',scope,name)
        this.db.prepare('UPDATE chat_lifecycle SET identity=NULL,branch_of=NULL,at_message=NULL,purged=1 WHERE scope=? AND name=?').run(scope,name)
        this.db.prepare('DELETE FROM workspace_session WHERE base=? AND profile=? AND session=?').run(this.tasks.folders.base,scope,name)
        if(this.db.prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='reflection_turns'").get())
          this.db.prepare('DELETE FROM reflection_turns WHERE profile=? AND session=?').run(scope,name)
        return this.commit(op)
      })
    }
    check(action==='branch'&&target)
    const newSessionId=sessionId(target)
    const binding=this.wb.scope(name)
    if(op.directory)check(digest(binding?.directory)===op.directory)
    const result=await core.call('session.split',{...params,atMessageId:messageId,newSessionId,title,requestId:id},60000)
    check(result.sessionId===newSessionId)
    // Copy just the model choice, never a model-change delivery or receipt.
    this.wb.models.db.prepare('INSERT OR IGNORE INTO chat_models(session,scope,name,provider) SELECT ?,scope,name,provider FROM chat_models WHERE session=?').run(newSessionId,source)
    return transaction(this.db,()=>{
      if(binding){
        this.db.prepare('INSERT INTO workbench_threads VALUES(?,?,?,?,?,?,?)').run(target,scope,binding.folder,binding.workspace,binding.uid,title,Date.now())
        if(op.directory){
          this.db.prepare('INSERT INTO workbench_thread_projects SELECT ?,project,label FROM workbench_thread_projects WHERE thread=?').run(target,name)
          this.db.prepare('INSERT INTO workbench_thread_roots SELECT ?,path,fingerprint,registration FROM workbench_thread_roots WHERE thread=?').run(target,name)
          this.db.prepare('INSERT INTO workbench_thread_access SELECT ?,project,path,registration,fingerprint,access FROM workbench_thread_access WHERE thread=?').run(target,name)
          this.wb.experts.cot.bindChild(target,name,op.cot)
        }
      }else{
        this.db.prepare('INSERT INTO workspace_session SELECT base,profile,?,id FROM workspace_session WHERE base=? AND profile=? AND session=?').run(target,this.tasks.folders.base,scope,name)
      }
      this.db.prepare('INSERT INTO chat_metadata VALUES(?,?,?,0,0,0)').run(scope,target,title)
      this.db.prepare('INSERT INTO chat_lifecycle(scope,name,branch_of,at_message) VALUES(?,?,?,?)').run(scope,target,name,messageId)
      return this.commit(op)
    })
  }
  async recover(core){
    const rows=this.db.prepare('SELECT operation FROM chat_intents WHERE scope=?').all(this.profile)
    for(const {operation} of rows){
      try{await this.finish(core,JSON.parse(operation))}
      catch{/* Keep unpublished targets hidden and purges closed for retry. */}
    }
  }
}
