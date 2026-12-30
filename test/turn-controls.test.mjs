// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as wait} from 'node:timers/promises'
import test from 'node:test'
import {TurnControls} from '../src/turn-controls.mjs'
import {ConversationIndex} from '../src/conversation-index.mjs'
import {LiveChat,chatRequestKey} from '../src/live-chat.mjs'
import {projectRecovery} from '../src/chat-recovery.mjs'
import {request} from '../src/ipc.mjs'
import {remoteCall} from '../src/remote-peer.mjs'
import {sandbox} from './fixture.mjs'

const device='a'.repeat(16),session='main'
const token=()=>randomUUID()
const key=id=>chatRequestKey(id,device)
const action=(mode,runToken,prompt)=>({action:'control',session,requestId:token(),mode,runToken,prompt})
const receipt=requestId=>({action:'receipt',session,requestId})
const ready=async get=>{
  for(let n=0;n<120;n++){
    const value=await get()
    if(value)return value
    await wait(100)
  }
  assert.fail('timed out waiting for an observed state')
}

test('owner receives bounded active work categories only',()=>{
  const raw={available:true,status:'active',activeRuns:[{id:'private id'}],tasks:[],tools:[],
    epoch:token(),cursor:5,work:{status:'running',objective:'secret',next:'write',waitingFor:'secret',
      pending:['review','secret'],completed:['read'],blocked:['secret'],unverified:Array(70).fill('task')}}
  const view=projectRecovery(raw,{control:{runToken:token(),queueToken:'secret',private:'secret'}})
  assert.deepEqual(view.work.pending,['review'])
  assert.equal(view.work.unverified.length,56)
  assert.equal(view.work.waitingFor,null)
  assert.equal(view.control.queued,false)
  assert.doesNotMatch(JSON.stringify(view),/private|secret/)
  assert.equal(projectRecovery({...raw,work:{status:'secret'}}).work,undefined)
})

function fake(t){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const index=new ConversationIndex({profile:'owner',db})
  const c=new TurnControls(index),requestId=token(),live=new LiveChat().begin(session,requestId,device)
  const source=index.claim({},requestId,session,'previous',false,undefined,undefined,undefined,undefined,false,device)
  const cancelOrder=[]
  const turn=c.begin(session,live,source,()=>{},{call:async(method,{runId})=>{
    if(method==='run.cancel')cancelOrder.push(runId)
  }})
  turn.track('current','parent')
  const calls=[]
  let valid=true
  const control=body=>c.command(session,device,body,()=>assert.ok(valid),async()=>calls.push(body.prompt))
  return {control,c,turn,source,index,calls,cancelOrder,revoke:()=>{valid=false}}
}

test('stop-and-send waits for confirmed parent and expert termination, duplicate requests never restart',async t=>{
  const {control,c,turn,calls,cancelOrder}=fake(t)
  turn.track('nested','child')
  const command=action('stop-send',turn.token,'next')
  assert.equal(control(command).queued,true)
  assert.equal(control(command).queued,true)
  assert.deepEqual(cancelOrder,['current','nested'])
  assert.throws(()=>control({...command,prompt:'changed'}))
  assert.equal(control(action('queue',turn.token,'other')).state,'rejected')
  const status=Promise.withResolvers()
  const settled=c.finish(turn,{call:async(_,p)=>p.runId==='current'?
    {status:'cancelled',sessionId:'parent',id:'current'}:status.promise},false)
  await wait(10)
  assert.deepEqual(calls,[])
  status.resolve({status:'cancelled',sessionId:'child',id:'nested'})
  const next=await settled
  next()
  assert.deepEqual(calls,['next'])
  assert.equal(control(command),undefined)
  assert.deepEqual(c.lookup(session,turn.delivery.id),{state:'failed',stopped:true})
})

test('withdrawal, stale run and conflicting requests do not touch the next message',async t=>{
  const {control,c,turn,calls}=fake(t)
  const body=action('queue',turn.token,'first')
  assert.equal(control(body).state,'accepted')
  const drop=action('drop',c.view(turn).queueToken)
  assert.equal(control(action('drop',turn.token)).state,'rejected')
  assert.equal(control(drop).state,'done')
  assert.equal(control(body).stopped,true)
  assert.equal(control(action('queue',turn.token,'second')).state,'accepted')
  assert.equal(control(drop).state,'done')
  assert.equal(control(action('drop',drop.runToken)).state,'rejected')
  const next=await c.finish(turn,{},true)
  next()
  assert.deepEqual(calls,['second'])
  assert.equal(control(action('stop',turn.token)).state,'rejected')
})

test('restart, lost grant, uncertain cancellation, wrong run or target cannot release queued work',async t=>{
  for(const reason of ['restart','revoked','timeout','wrong-run','wrong-target']){
    const {control,c,turn,index,calls,revoke}=fake(t)
    const cmd=action('stop-send',turn.token,'another')
    control(cmd)
    if(reason==='restart'){
      const fresh=new TurnControls(index)
      assert.equal(fresh.lookup(session,key(cmd.requestId)).state,'failed')
      assert.equal(fresh.command(session,device,cmd,()=>{},async()=>calls.push('oops')).state,'failed')
    }else{
      if(reason==='revoked')revoke()
      const next=await c.finish(turn,{call:async()=>({status:reason==='timeout'?'running':'cancelled',
        id:reason==='wrong-run'?'old':'current',sessionId:reason==='wrong-target'?'other':'parent'})},false,40)
      next?.()
      assert.equal(c.lookup(session,key(cmd.requestId)).state,reason==='revoked'?'failed':'unknown')
    }
    assert.deepEqual(calls,[])
  }
})

test('desktop sender and phone follow-up use one durable queue across reconnects',{timeout:90000},async t=>{
  const x=await sandbox(t)
  await x.run(x.init)
  await x.run(['start'])
  const call=(action,options)=>request(x.home,'workbench',{action,options})
  const phone=body=>remoteCall(x.home,device,body)
  const {instance}=await call('catalog',{})
  const scope={session,instance,folder:'base',workspaceId:'agent'}
  const initial={...scope,prompt:'hold-this-turn',requestId:token()}
  await call('send',initial)
  try{
    await x.blocked.promise
    const page=await phone({action:'history',session})
    const runToken=page.recovery.control.runToken
    const owner=await call('history',scope)
    assert.equal(owner.recovery.control.runToken,runToken)
    const body=action('queue',runToken,'second message')
    await assert.rejects(phone({...body,device:'b'.repeat(16)}))
    await assert.rejects(phone({...body,runToken:'invalid'}))
    assert.equal((await phone({...body,runToken:token()})).state,'rejected')
    for(let i=0;i<10;i++)assert.equal((await phone(body)).queued,true)
    await assert.rejects(phone({...body,prompt:'changed'}))
    await assert.rejects(phone({action:'send',session,requestId:body.requestId,prompt:body.prompt}))
    assert.equal((await phone(receipt(body.requestId))).queued,true)
    const pending=await call('history',scope)
    assert.equal(pending.recovery.control.queued,true)
    assert.equal(x.calls.length,1)
    x.release.resolve()
    await ready(async()=>(await phone(receipt(body.requestId))).state==='done')
    assert.equal((await phone(body)).state,'done')
    assert.equal((await phone(action('stop',runToken))).state,'rejected')
    assert.equal(x.calls.length,2)
    const after=await call('history',scope)
    assert.equal(after.messages.filter(m=>m.text==='second message').length,1)
    assert.equal(after.recovery.control,undefined)
  }finally{x.release.resolve()}
})

test('desktop stops phone by opaque token and receives its own replacement receipt',{timeout:90000},async t=>{
  const x=await sandbox(t)
  await x.run(x.init)
  await x.run(['start'])
  const call=(action,options)=>request(x.home,'workbench',{action,options})
  const phone=body=>remoteCall(x.home,device,body)
  const {instance}=await call('catalog',{})
  const scope={session,instance,folder:'base',workspaceId:'agent'}
  const initial={session,action:'send',prompt:'hold-this-turn',requestId:token()}
  await phone(initial)
  try{
    await x.blocked.promise
    const page=await call('history',scope)
    const {runToken}=page.recovery.control
    const options={...scope,...action('stop-send',runToken,'replacement'),draftScope:page.draftScope}
    await assert.rejects(call('control',{...options,draftScope:'wrong'}))
    await assert.rejects(request(x.home,'conversation',{action:'control',session,options}))
    const receipt0=await call('control',options)
    assert.equal(receipt0.queued,true)
    const result=await ready(async()=>{
      const item=await phone(receipt(initial.requestId))
      if(item.state!=='accepted')return item
    })
    assert.deepEqual(result,{state:'failed',stopped:true})
    await ready(async()=>(await call('receipt',options)).state==='done')
    assert.equal((await call('control',options)).state,'done')
    assert.equal(x.calls.length,2)
    assert.equal((await call('history',scope)).messages.filter(m=>m.text==='replacement').length,1)
  }finally{x.release.resolve()}
})
