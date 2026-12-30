// SPDX-License-Identifier: MIT
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as delay} from 'node:timers/promises'
import test from 'node:test'
import assert from 'node:assert/strict'
import {sandbox} from './fixture.mjs'
import {Dispatch} from '../src/dispatch.mjs'
import {currentActor,withActor} from '../src/runtime-authority.mjs'
import {request} from '../src/ipc.mjs'
import {operation,permitted} from '../src/web-access.mjs'

function fixture(t){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const tasks={db,profile:'p',binding:'owner1',transaction:f=>f(),supervision:{command:()=>({items:[]})}}
  return {tasks,d:new Dispatch(tasks,1)}
}
const confirm={confirm:true}
test('a waiting phone message never inherits the owner that freed its lane',async t=>{
  const {d}=fixture(t),hold=Promise.withResolvers()
  const owner={kind:'owner'},paired={kind:'paired'}
  const run=(key,fn)=>d.run({source:'remote',lane:'same-session',key},fn)
  const first=withActor(owner,()=>run(1,()=>hold.promise))
  await delay(1)
  const second=withActor(paired,()=>run(2,()=>currentActor()))
  const third=run(3,()=>currentActor())
  await delay(1)
  hold.resolve()
  await first
  assert.equal(await second,paired)
  assert.equal(await third,undefined)
})
test('admission keeps per-session FIFO, promotes priority in another lane and reserves an urgent slot',async t=>{
  const {d}=fixture(t), order=[],hold=Promise.withResolvers()
  const push=(lane,key,priority)=>d.run({lane,key,priority,source:'plugin'},async ticket=>{
    order.push(key)
    if(key===1)await hold.promise
    ticket.mark('completed')
  })
  const first=push('a',1,2)
  await delay(1)
  const rest=[push('a',2,2),push('a',3,0),push('b',4,1),push('c',5,0)]
  await delay(1)
  assert.deepEqual(order,[1,5])
  hold.resolve()
  await Promise.all([first,...rest])
  assert.deepEqual(order,[1,5,4,2,3])
})
test('handoff is explicit, short-lived, private, bound to the original owner and profile',async t=>{
  const {tasks,d}=fixture(t)
  const dest=d.destinations()[0]
  const grant={...dest,text:'handoff for spring',...confirm}
  await assert.rejects(d.command('share',null,{...grant,confirm:false}))
  await assert.rejects(d.command('share',null,{...grant,text:'token=abcd'}))
  const x=await d.command('share',null,grant)
  assert.match(d.handoff('telegram:owner1'),/spring/)
  assert.equal(d.handoff('telegram:another'),undefined)
  assert.equal(new Dispatch({...tasks,profile:'q'}).handoff('telegram:owner1'),undefined)
  tasks.binding='owner2'
  await assert.rejects(d.command('share',null,grant))
  assert.equal((await d.command('list')).shares.length,0)
  await d.command('revoke',x.id,confirm)
  assert.equal(d.handoff('telegram:owner1'),undefined)
  tasks.binding='owner1'
  d.share(grant)
  tasks.db.exec('UPDATE dispatch_shares SET expires=0')
  assert.equal(d.handoff('telegram:owner1'),undefined)
  assert.equal(operation('dispatch',{action:'share'}),'dispatch.share')
  for(const role of ['viewer','operator','owner'])assert.equal(permitted(role,'dispatch.share'),false)
})
test('restart leaves unclaimed posts queued, never replays submitted calls and pending cancellation survives restart',async t=>{
  const {d,tasks}=fixture(t)
  const a=d.enqueue({prompt:'1'}),b=d.enqueue({prompt:'2'}),c=d.enqueue({prompt:'3'})
  d.mark(a.id,'running')
  await d.command('cancel',c.id,confirm)
  const again=new Dispatch(tasks)
  assert.deepEqual([a,b,c].map(x=>again.row(x.id).state),['interrupted','queued','cancelled'])
  const sent=[]
  again.tick(new Set(),async ({prompt},id)=>{sent.push(prompt);again.mark(id,'completed')})
  await delay(5)
  assert.deepEqual(sent,['2'])
  await assert.rejects(again.command('retry',a.id,{}))
  await again.command('retry',a.id,confirm)
  await assert.rejects(again.command('retry',a.id,confirm))
})
test('model preflight backs off only before submission; no billable call replay',async t=>{
  const {d}=fixture(t)
  const {id}=d.enqueue({prompt:'read me'})
  const call=()=>d.turn({source:'post',id},async()=>{throw Object.assign(Error('unavailable'),{beforeSubmission:true})})
  for(let n=1;n<=3;n++){
    await call()
    assert.equal(d.row(id).state,'queued')
    assert.equal((await d.command('result',id)).attempt,n)
    d.tick(new Set(),()=>assert.fail('retry delay bypassed'))
  }
  await assert.rejects(call())
  assert.equal(d.row(id).state,'interrupted')
  const next=d.enqueue({prompt:'second'})
  await assert.rejects(d.turn({source:'post',id:next.id},async ticket=>{
    ticket.started('r','s')
    throw Error('lost connection')
  }))
  assert.equal(d.row(next.id).state,'interrupted')
  assert.equal((await d.command('result',next.id)).attempt,0)
})
test('after a crash only an exact completed run may reconcile its existing answer',async t=>{
  const {tasks,d}=fixture(t)
  const {id}=d.enqueue({prompt:'keep me'})
  d.mark(id,'running')
  tasks.db.prepare("UPDATE dispatch_log SET run='r',target='s' WHERE id=?").run(id)
  const after=new Dispatch(tasks)
  let wrong=true
  const methods=[]
  const core={async call(method){
    methods.push(method)
    if(method==='run.status')return {status:'completed',id:'r',sessionId:wrong?'unrelated':'s'}
    if(method==='event.replay')return {events:[{runId:'r',type:'assistant.completed',payload:{answerRound:true,text:'original'}}]}
    assert.fail('unexpected kernel call')
  }}
  tasks.current=()=>core
  await after.reconcile(core)
  assert.equal(after.row(id).state,'interrupted')
  wrong=false
  after.reconcileAfter=0
  await after.reconcile(core)
  assert.equal(after.row(id).state,'completed')
  assert.equal((await after.command('result',id)).answer,'original')
  assert.deepEqual(methods,['run.status','run.status','event.replay'])
})
test('dispatch CLI uses real Rust turns, isolates local handoffs, cancels held work and drains other sessions',{timeout:45000},async t=>{
  const x=await sandbox(t)
  await x.run([...x.init,'--auth','none'])
  await x.run(['start'])
  const api=(action,id,options)=>request(x.home,'dispatch',{action,id,options})
  const read=async (id,state)=>{
    for(let i=0;i<90;i++){
      const r=await api('result',id)
      if(r.state===state)return r
      await delay(140)
    }
    assert.fail('expected '+state+' got '+JSON.stringify(await api('result',id)))
  }
  await assert.rejects(request(x.home,'dispatch',{remote:true,action:'list'}))
  const post=(session,prompt)=>api('post',null,{...confirm,session,prompt})
  const a=await x.run(['dispatch','post','--confirm'],{input:JSON.stringify({session:'a',prompt:'hold-this-turn'})})
  try{
    await x.blocked.promise
    const b=await post('a','behind')
    const fast=await post('b','fast-two')
    assert.equal((await read(fast.id,'completed')).answer,'beta')
    assert.equal((await api('result',b.id)).state,'queued')
    await api('cancel',b.id,confirm)
    await api('cancel',a.id,confirm)
    await read(a.id,'cancelled')
    await read(b.id,'cancelled')
    assert.equal(x.calls.length,2)
  }finally{x.release.resolve()}
  assert.ok((await x.run(['dispatch','list'])).rows.length>=3)
  await x.run(['stop'])
  await x.run(['start'])
  assert.equal((await api('result',a.id)).state,'cancelled')
})
