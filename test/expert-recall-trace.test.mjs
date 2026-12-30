// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {createHash,randomUUID} from 'node:crypto'
import {mkdirSync,mkdtempSync,rmSync,writeFileSync} from 'node:fs'
import {join} from 'node:path'
import {tmpdir} from 'node:os'
import {ProjectExperts} from '../src/project-experts.mjs'
import {ConversationMemory} from '../src/conversation-memory.mjs'
import {MemoryReview} from '../src/memory-review.mjs'

function setup(t){
  const db=new DatabaseSync(':memory:')
  db.exec('CREATE TABLE chat_flags(name TEXT,scope TEXT,archived INTEGER)')
  const path=mkdtempSync(join(tmpdir(),'oct-expert-trace-'))
  t.after(()=>{db.close();rmSync(path,{recursive:true,force:true})})
  const directory={project:randomUUID(),registration:randomUUID(),fingerprint:'new',path}
  const folders={checkDesktop:()=>path}
  const tasks={profile:randomUUID(),db,folders,library:{safeSync(){}},memory:{timer:()=>({zone:'Asia/Shanghai'})},continuity:{}}
  const agentUid=randomUUID(),experts=new ProjectExperts(tasks,{profiles:[]})
  const memory=tasks.conversationMemory=new ConversationMemory(tasks,agentUid)
  memory.review=new MemoryReview(memory,{})
  const id='new-reviewer'
  const folder=join(path,'.opencot','agents',id)
  mkdirSync(folder,{recursive:true})
  const doc='---\nname: Reviewer\n---\n\nTest role'
  writeFileSync(join(folder,'AGENT.md'),doc)
  const revision=createHash('sha256').update(doc).digest('hex')
  const expertUid=randomUUID()
  experts.sync(directory,[{id,name:'Reviewer',agentUid:expertUid,modelId:'',read:true,revision}],agentUid)
  const [expert]=experts.list(directory)
  const core={assistant:{agentUid},config:{model:'fixture'}}
  const rpc=(operation,options={})=>experts.desktopMemory(core,directory,{operation,agentUid,expertUid,revision,alias:id,...options})
  const {scope}=rpc('check')
  const history=()=>experts.recallHistory(directory,expert)
  return {db,directory,expert,experts,core,memory,scope,history,rpc}
}

test('desktop receipt pins the dispatched selection, not later memories, and cannot expose forgotten notes',t=>{
  const {db,experts,directory,expert,memory,scope,history,rpc}=setup(t)
  assert.ok(expert.runtime.memory&&expert.auto)
  const note=text=>experts.runtime.control(directory,expert,'记住：'+text)
  note('重点核对启动电压')
  note('检查 private/secret.md')
  note('检查 private/report.md')
  memory.save(scope,'first','run-1','决定采用 CP57。','',true)
  const prompt='继续',session='desktop-a'
  const read=()=>rpc('read',{scope,prompt,session})
  const {context,traceId}=read()
  assert.match(context,/CP57/)
  assert.match(context,/启动电压/)
  assert.deepEqual(history(),[])
  note('核对电流')
  const commit={scope,prompt,session,traceId,run:'run-2',reply:'已完成检查'}
  rpc('record',commit)
  rpc('record',commit)
  assert.equal(history().length,1)
  const [{via,entries}]=history()
  assert.equal(via,'desktop')
  assert.equal(entries.length,3)
  assert.match(JSON.stringify(entries),/CP57/)
  assert.doesNotMatch(JSON.stringify(entries),/核对电流|已完成检查|private|report.md/)
  assert.doesNotMatch(JSON.stringify(db.prepare('SELECT * FROM expert_recall_calls').all()),/CP57|启动电压|继续|完成检查|private/)
  const id=entries.find(x=>x.summary.includes('启动电压')).ref
  experts.runtime.control(directory,expert,'忘记 '+id)
  db.exec("INSERT INTO chat_flags VALUES('first','"+memory.tasks.profile+"',1)")
  assert.doesNotMatch(JSON.stringify(history()),/CP57|启动电压/)
  assert.deepEqual(experts.recallHistory({...directory,registration:randomUUID()},expert),[])
  assert.deepEqual(experts.recallHistory(directory,{...expert,agentUid:randomUUID()}),[])
  assert.deepEqual(experts.recallHistory(directory,{...expert,runtime:{memory:false}}),[])
  rpc('record',{...commit,run:'dupe'})
  rpc('record',{...commit,run:'miss',session:'another',traceId:read().traceId})
  rpc('record',{...commit,run:'legacy',traceId:undefined})
  assert.equal(history().length,1)
  for(let n=0;n<14;n++)rpc('record',{...commit,run:'run-x'+n,traceId:read().traceId})
  assert.equal(history().length,12)
  assert.equal(db.prepare('SELECT count(*) n FROM expert_recall_calls').get().n,12)
})

test('automatic and mentioned experts trace committed injections only, with no owner recall for guests',async t=>{
  const {db,experts,directory,expert,core,memory,scope,history}=setup(t)
  const project=memory.scope(core,{folder:'base',workspace:'agent',uid:memory.uid,directory})
  memory.save(project,'project','p','已完成项目步骤 P41。','',true)
  experts.runtime.control(directory,expert,'记住：按 R12 顺序检查')
  memory.save(scope,'expert','e','决定采用 HY93。','',true)
  const [source]=memory.reviewEvidence(scope)
  db.prepare('INSERT INTO review_batches VALUES(?,?,?,?,?,?,?,?,?)')
    .run('verified',memory.review.owner,scope,'2026-04-02',Date.now(),'done',0,
      JSON.stringify([{...source,type:'lesson',summary:'复查 HY93 的供电要求'}]),0)
  async function call(via,commit=true){
    const parent='agent-main',id='expert-'+randomUUID(),child=parent+':subagent:'+id,run='work-'+randomUUID()
    let injected
    const work={start:()=>({sessionId:child,id:run,allowed:new Set(),events:[],context:'',controller:new AbortController()}),finish(){}}
    core.call=async (action,o)=>{
      if(action==='task.create'||action==='task.start')return {task:{id,parentSessionId:parent,childSessionId:child,status:action==='task.start'?'running':'planned'}}
      if(action==='session.get')return {session:{id:child,workspaceId:'agent',kind:'subagent',ownerTaskId:id,parentSessionId:parent}}
      if(action==='session.settings.update')return {}
      if(action==='tool.catalog')return {groups:[]}
      if(action==='work.start'){injected=o.input.metadata.injectedContext;return {id:run}}
      if(action==='run.status')return {status:'completed'}
      if(action==='event.replay')return {events:[{type:'assistant.completed',runId:run,payload:{text:'实测温升异常，需要核对上限。'}}]}
      if(action==='task.complete'){if(!commit)throw Error('commit refused');assert.equal(o.status,'done');return {}}
      throw Error(action)
    }
    const result=await experts.runChild(core,work,{id,turnId:'turn:'+id,directory,entry:expert,parent,session:'main',
      body:'Scoped text',task:'继续复盘',signal:new AbortController().signal,
      guest:via==='guest'?{verify(){},onStarted(){}}:undefined,outer:via==='automatic'?{goal:'请审查'}:undefined})
    assert.ok(result.ok)
    return injected
  }
  assert.doesNotMatch(await call('guest'),/HY93|P41|R12/)
  assert.deepEqual(history(),[])
  await assert.rejects(call('mention',false),/commit refused/)
  assert.deepEqual(history(),[])
  assert.equal(db.prepare('SELECT count(*) n FROM conversation_memory WHERE scope=?').get(scope).n,1)
  const sent=await call('automatic')
  const [first]=history()
  assert.equal(first.via,'automatic')
  assert.deepEqual(first.entries.map(e=>e.kind),['preference','journal','review','project'])
  for(const e of first.entries)assert.ok(e.summary&&sent.includes(e.summary))
  assert.doesNotMatch(JSON.stringify(first),/温升异常|继续复盘/)
  assert.match(await call('mention'),/温升异常/)
  assert.deepEqual(history().map(row=>row.via),['mention','automatic'])
  assert.match(JSON.stringify(history()[0]),/温升异常/)
})
