// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {Core} from '../src/core.mjs'
import {LiveChat} from '../src/live-chat.mjs'
import {Workbench} from '../src/workbench.mjs'
import {conversations} from '../src/workspace.mjs'
import {remoteCall} from '../src/remote-peer.mjs'
import {remoteChat} from '../src/web/remote-chat.js'
import {currentRecovery,identifyTranscript,projectRecovery,matchesResume} from '../src/chat-recovery.mjs'

const device='a'.repeat(16)
const snapshot=()=>({available:true,status:'idle',cursor:8,epoch:randomUUID(),
  activeRuns:[],tasks:[],tools:[],workRevision:3,pendingCount:0,background:{running:0,queued:0}})

test('calibration and compaction are numeric, scoped and participate in resume revisions',()=>{
  const raw={...snapshot(),budget:{policy:'auto',sampleAccepted:true,persisted:false,samples:7,minSamples:8,
    calibrationStatus:'warming',rejectionReason:'private',model:'private',calibrationReady:'yes'},
    compaction:{status:'saved',tokensBefore:50,tokensAfter:40,savedTokens:10,savedPercent:20,at:7,summary:'private'}}
  const view=projectRecovery(raw,{compaction:{status:'failed',at:6}})
  assert.deepEqual(view.budget,{policy:'auto',sampleAccepted:true,persisted:false,samples:7,minSamples:8,calibrationStatus:'warming'})
  assert.deepEqual(view.compaction,{status:'saved',tokensBefore:50,tokensAfter:40,savedTokens:10,savedPercent:20,at:7})
  assert.equal(projectRecovery(raw,{compaction:{status:'private',at:9}}).revision,view.revision)
  const newer=projectRecovery(raw,{compaction:{status:'deferred',at:8,retryAt:15,savedTokens:-3,savedPercent:120,error:'private'}})
  assert.deepEqual(newer.compaction,{status:'deferred',at:8,retryAt:15})
  assert.notEqual(view.revision,newer.revision)
})

test('recovery negotiation supports old kernels and an independent rollback switch',async()=>{
  const previous=process.env.OPENCOT_SESSION_RECOVERY
  try{
    for(const [cap,setting,on] of [[1,'on',true],[1,'off',false],[undefined,'on',false]]){
      process.env.OPENCOT_SESSION_RECOVERY=setting
      const core={config:{},register:async()=>{},call:async(method,params)=>{
        if(method==='transport.ping')return {protocolVersion:2,agentAuthority:1,sessionRecovery:cap}
        if(method==='workspace.open')return {workspace:{id:'agent'}}
        assert.equal(method,'session.get')
        assert.equal(params.includeRecovery,on||undefined)
        return {session:{id:'agent-main',workspaceId:'agent'},messages:[],recovery:snapshot()}
      }}
      await Core.prototype.bootstrap.call(core)
      assert.equal(core.sessionRecovery,on)
      assert.equal(!!(await conversations(core,'history','main',new Set(),'agent-main',undefined,true)).recovery,on)
      if(!on)assert.equal(await currentRecovery(core,'main','agent-main',()=>({})),undefined)
    }
  }finally{
    if(previous===undefined)delete process.env.OPENCOT_SESSION_RECOVERY
    else process.env.OPENCOT_SESSION_RECOVERY=previous
  }
})

test('snapshot and receipts project the same bounded state in the real workspace, never raw kernel records',async()=>{
  const raw={...snapshot(),tasks:[{taskId:'private-id',childSessionId:'private-path'}],
    tools:[{phase:'started',args:'private-key'}],budget:{estimatedInput:12,actualInput:11,cacheRead:2,
      cacheWrite:1,limit:128,outputReserve:16,provider:'private-provider',inputType:'text',mode:'observe'}}
  const name='wb-'+'a'.repeat(32),target='agent-'+name
  const core={sessionRecovery:true,workbench:{scope:()=>({workspace:'original',uid:'private-agent'})},
    call:async(method,params)=>{
      assert.equal(params.workspaceId,'original')
      assert.equal(params.sessionId,target)
      if(method==='session.recovery')return raw
      assert.equal(method,'session.get')
      assert.equal(params.includeRecovery,true)
      return {session:{id:target,workspaceId:'original',agentUid:'private-agent'},messages:[],recovery:raw}
    }}
  const page=await conversations(core,'history',name,new Set(),target,undefined,true)
  assert.deepEqual(page.recovery,await currentRecovery(core,name,target,()=>({})))
  assert.equal(page.recovery.phase,'expert')
  assert.equal(page.recovery.subtasks,1)
  assert.equal(page.recovery.budget.actualInput,11)
  assert.doesNotMatch(JSON.stringify(page),/private/)
  assert.equal(projectRecovery({...raw,pendingCount:1}).phase,'approval')
  assert.equal(projectRecovery({...raw,tasks:[]}).phase,'tool')
  assert.equal(projectRecovery({...snapshot(),status:undefined}).phase,'recovering')
  assert.equal(projectRecovery(raw,{live:{stopping:true}}).phase,'cancelling')
  const {revision,cursor,epoch}=page.recovery,resume={revision,cursor,epoch}
  assert.ok(matchesResume(resume,page.recovery))
  const changedPage=structuredClone(page)
  changedPage.messages.push({role:'assistant',text:'a command reply'})
  identifyTranscript(changedPage)
  const samePage=structuredClone(page)
  identifyTranscript(samePage)
  assert.notEqual(changedPage.recovery.revision,samePage.recovery.revision)
  for(const changed of [{cursor:0},{epoch:randomUUID()},{revision:'0'.repeat(64)},{requestId:randomUUID()}])
    assert.equal(matchesResume({...resume,...changed},page.recovery),false)
  const history={action:'history',session:name,resume}
  assert.deepEqual(await remoteCall('',device,history,(_,__,p)=>p.options.resume),resume)
  await assert.rejects(remoteCall('',device,{...history,resume:{...resume,tool:'excess'}}))
  await assert.rejects(remoteCall('',device,{...history,requestId:randomUUID()}))
})

test('draft keys change on account, workspace grant, instance, device or session changes, never on a label edit',()=>{
  const core={assistant:{agentUid:randomUUID()}}
  let owner='owner-A',project='project-A',title='old'
  const wb={instance:randomUUID(),scope:()=>({uid:'uid',workspace:'agent',folder:'base',title,directory:{project}}),
    ownership:{current:()=>({project})},getOwnerAccount:()=>owner}
  const key=(d=device,name='main')=>Workbench.prototype.draftScope.call(wb,core,d,name)
  const base=key()
  title='new'
  assert.equal(key(),base)
  assert.notEqual(key('b'.repeat(16)),base)
  assert.notEqual(key(device,'other'),base)
  owner='owner-B'
  assert.notEqual(key(),base)
  owner='owner-A'
  project='project-B'
  assert.notEqual(key(),base)
  project='project-A'
  wb.instance=randomUUID()
  assert.notEqual(key(),base)
})

test('late events and duplicate replay pages never enter a later run',async()=>{
  const streams=new LiveChat(),id=randomUUID(),held=Promise.withResolvers()
  const live=streams.begin('main',id,device)
  const delta=(runId,sessionSeq,text)=>({runId,sessionId:'agent-main',sessionSeq,type:'assistant.delta',payload:{text}})
  const core={call:async(method,params)=>{
    assert.equal(method,'event.replay')
    if(params.runId==='old')return held.promise
    assert.ok([0,1].includes(params.afterSeq))
    return {events:[delta('old',4,'private'),delta('new',1,'one'),delta('new',1,'duplicate')],next_cursor:12}
  }}
  live.started(core,'old','agent-main')
  const old=live.snapshot()
  live.started(core,'new','agent-main')
  held.resolve({events:[delta('old',22,'private')]})
  await old
  assert.equal((await streams.shared('main')).text,'one')
  assert.equal((await streams.shared('main')).text,'one')
  live.close()
  assert.equal(await streams.shared('main'),null)
})

test('100 reconnects never submit accepted work again and preserve the original receipt after a lost ack',async()=>{
  const store=new Map()
  const storage={setItem:(k,v)=>store.set(k,v),getItem:k=>store.get(k),removeItem:k=>store.delete(k)}
  let id,attempts=0,finished=false
  const api=async(_,body)=>{
    assert.equal(body.requestId,id)
    if(body.action==='send'){attempts++;throw Error('transport lost')}
    assert.equal(body.action,'receipt')
    return finished?{state:'done'}:{state:'accepted',recovery:{version:1,phase:'expert'}}
  }
  const first=remoteChat(api,storage)
  first.load(device)
  id=first.begin('main','one question').requestId
  assert.equal(first.begin('main','accidental double click').requestId,id)
  await first.refresh('main')
  for(let i=0;i<100;i++){
    const phone=remoteChat(api,storage)
    assert.equal(phone.load(device),'main')
    const turn=await phone.refresh('main')
    assert.equal(turn.recovery.phase,'expert')
    assert.equal(turn.requestId,id)
  }
  finished=true
  const phone=remoteChat(api,storage)
  phone.load(device)
  const done=await phone.refresh('main')
  assert.equal(done.status,'done')
  phone.remove('main',done)
  assert.equal(attempts,1)
  assert.equal(store.size,0)
})
