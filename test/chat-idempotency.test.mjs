// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import { DatabaseSync } from 'node:sqlite'
import { sandbox } from './fixture.mjs'
import { request } from '../src/ipc.mjs'
import { companion } from '../src/pet-bridge.mjs'
import { ConversationIndex } from '../src/conversation-index.mjs'
import { readSegment } from '../src/workspace.mjs'

test('one draft across pet and browser shares an active run and survives restart',{timeout:90000},async t=>{
  const x=await sandbox(t)
  await x.run(x.init)
  await x.run(['start'])
  const session='idem',prompt='hold-this-turn',draftId=randomUUID(),requestId=randomUUID()
  const payload={session,prompt,requestId,draftId}
  const alias=randomUUID()
  const send=data=>request(x.home,'chat',data)
  const receipt=id=>request(x.home,'conversation',{session,action:'receipt',options:{requestId:id}})
  const pet=companion(x.home)
  const first=pet({op:'send',...payload})
  try{
    await Promise.race([x.blocked.promise,first.then(()=>assert.fail('not held'))])
    assert.equal((await receipt(requestId)).state,'accepted')
    const repeat=send({...payload,requestId:requestId.toUpperCase()})
    const other=send({...payload,requestId:alias})
    await assert.rejects(send({...payload,prompt:'mutated'}),/其他内容/)
    await assert.rejects(send({...payload,execute:true}),/其他内容/)
    await assert.rejects(send({...payload,session:'elsewhere'}),/其他内容/)
    await assert.rejects(send({...payload,requestId:randomUUID(),draftId:undefined,prompt:'unrelated'}))
    x.release.resolve()
    const [a,b,c]=await Promise.all([first,repeat,other])
    assert.equal(a.reply,b.reply)
    assert.equal(b.replayed,true)
    assert.equal(c.replayed,true)
    assert.equal(b.runId,c.runId)
    assert.equal((await receipt(alias)).state,'done')
    assert.equal(x.calls.length,1)
  }finally{x.release.resolve()}
  await x.run(['stop'])
  await x.run(['start'])
  assert.equal((await send({...payload,requestId:alias})).replayed,true)
  assert.equal((await send({...payload,requestId:randomUUID()})).replayed,true)
  assert.equal(x.calls.length,1)
  await send({...payload,requestId:randomUUID(),draftId:randomUUID()})
  assert.equal(x.calls.length,2)
  assert.equal((await pet({op:'history',session})).messages.length,4)
})

test('failed greetings remain recorded, one retry bubble and one copy in prompt',{timeout:90000},async t=>{
  let failures=2
  const x=await sandbox(t,()=>failures-->0?{fixtureRejected:true}:{role:'assistant',content:'hello!'})
  await x.run(x.init)
  await x.run(['start'])
  const session='pet',prompt='你好'
  const pet=companion(x.home)
  const history=async()=>(await pet({op:'history',session})).messages
  for(let n=0;n<2;n++){
    const requestId=randomUUID()
    const send=()=>pet({op:'send',session,prompt,requestId})
    await assert.rejects(send())
    assert.equal((await pet({op:'receipt',session,requestId})).state,'failed')
    await assert.rejects(send(),/已失败/)
    assert.equal(x.calls.length,n+1)
    const rows=await history()
    assert.equal(rows.length,1)
    assert.match(rows[0].text,/发送失败/)
  }
  await x.run(['stop'])
  await x.run(['start'])
  await pet({op:'send',session,prompt,requestId:randomUUID()})
  assert.deepEqual((await history()).map(m=>m.text),['你好','hello!'])
  assert.equal(x.calls.length,3)
  for(const call of x.calls)assert.equal(call.messages.filter(m=>m.role==='user').length,1)
  await pet({op:'send',session,prompt,requestId:randomUUID()})
  assert.equal((await history()).length,4)
})

test('receipt recovery checks the original kernel run, never resubmits uncertain work',async t=>{
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const tasks={db,profile:'one'}
  const a=new ConversationIndex(tasks)
  const core={call:async(name,{runId})=>{
    if(name==='run.status')return {status:runId.slice(4)}
    assert.equal(name,'event.replay')
    return {events:[{runId,type:'assistant.completed',payload:{text:'saved'}}]}
  }}
  for(const [run,state] of [['run-completed','done'],['run-failed','failed'],['run-running','accepted'],['work-completed','accepted']]){
    const id=randomUUID()
    a.claim(core,id,'pet','hello',run.startsWith('work')).started(run,'agent-pet')
    const b=new ConversationIndex(tasks)
    assert.equal((await b.receipt('pet',id,core)).state,state)
    assert.equal((await b.receipt('other',id,core)).state,'unknown')
    if(state==='done')assert.equal((await b.claim(core,id,'pet','hello').replay).reply,'saved')
    assert.equal((await new ConversationIndex({db,profile:'two'}).receipt('pet',id,core)).state,'missing')
  }
})

test('equal attachment labels, work and unrelated user input cannot absorb a failure',async()=>{
  for(const [text,turnId,next] of [['a','turn:run-2','b'],['v\n[视频附件 clip.mp4]','turn:run-2'],['a','turn:work-2']]){
    const core={call:async()=>({session:{id:'agent-pet',workspaceId:'agent'},messages:[
      {role:'user',text,turnId:'turn:run-1',unanswered:'failed'},
      {role:'user',text:next||text,turnId}
    ]})}
    const {visible}=await readSegment(core,'pet')
    assert.equal(visible.length,2)
    assert.equal(visible[0].unanswered,'failed')
  }
})
