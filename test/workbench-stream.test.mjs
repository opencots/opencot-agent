// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {setTimeout as wait} from 'node:timers/promises'
import {LiveChat} from '../src/live-chat.mjs'
import {desktopPage,replyId,replyMeter} from '../src/workbench-reply.mjs'
import {request} from '../src/ipc.mjs'
import {sandbox} from './fixture.mjs'

test('desktop frames append once, recover a missed cursor and replace a tool round',async()=>{
  const streams=new LiveChat(),live=streams.begin('one',randomUUID(),'1234567812345678')
  const events=[]
  const add=(payload,type='assistant.delta')=>events.push({sessionId:'s',runId:'r',type,sessionSeq:events.length+1,payload})
  const core={call:async()=>({events})}
  live.started(core,'r','s')
  add({text:'你好',thinking:'PRIVATE'})
  const first=await streams.desktop('one')
  assert.equal(first.reset,true)
  assert.equal(first.text,'你好')
  const cursor={epoch:first.epoch,seq:first.seq,offset:first.text.length}
  add({text:'，维特'})
  const second=await streams.desktop('one',cursor)
  assert.equal(second.reset,false)
  assert.equal(second.text,'，维特')
  const reset=await streams.desktop('one',cursor)
  assert.equal(reset.reset,true)
  assert.equal(reset.text,'你好，维特')
  add({toolCalls:[{args:'PRIVATE'}]},'assistant.completed')
  add({text:'结果'})
  const final=await streams.desktop('one',{...cursor,seq:second.seq,offset:reset.text.length})
  assert.equal(final.reset,true)
  assert.equal(final.text,'结果')
  assert.doesNotMatch(JSON.stringify([first,second,reset,final]),/PRIVATE|toolCalls|runId/)
  live.close()
  assert.deepEqual(await streams.desktop('one'),{ended:true})
})

test('usage projection accepts only verified sibling debit, deduplicates it and hides actor identifiers',()=>{
  const meter=replyMeter('s','run-1','m','opencot-account-PRIVATE',100)
  const emit=(seq,fields={})=>meter.event({sessionId:'s',runId:'run-1',type:'assistant.completed',sessionSeq:seq,...fields})
  const debit={version:1,currency:'USD',model:'m',eventHash:'a'.repeat(64),charge:'0.00002300'}
  const usage={inputTokens:30,outputTokens:7,cacheReadTokens:8,accountDebit:debit,totalCost:55}
  emit(1,{type:'assistant.delta',occurredAt:130,payload:{text:'PRIVATE'}})
  emit(2,{payload:{usage,accountDebit:debit}})
  emit(3,{payload:{usage,accountDebit:debit}})
  emit(4,{payload:{usage}})
  emit(5,{sessionId:'PRIVATE',payload:{usage}})
  emit(6,{type:'tool.requested',payload:{toolName:'read_file',invocationId:'PRIVATE',input:'PRIVATE'}})
  emit(7,{type:'tool.completed',payload:{invocationId:'PRIVATE',output:'PRIVATE',isError:true}})
  const result=meter.result(230)
  assert.deepEqual(result.activity,[{kind:'read',state:'failed'}])
  assert.equal(result.calls.length,2)
  assert.equal(result.firstTokenMs,30)
  assert.equal(result.inputTokens,60)
  assert.deepEqual(result.debit,{version:1,currency:'USD',charge:'0.00002300',expected:2,items:1,complete:false})
  assert.doesNotMatch(JSON.stringify(result),/PRIVATE|totalCost|eventHash|accountDebit/)
})

test('backward paging merges command pairs chronologically and rejects an anchor from another scope',()=>{
  const messages=Array.from({length:237},(_,i)=>({id:String(i),createdAt:i*10,text:'row '+i}))
  const commands=[{at:1705,prompt:'A',reply:'B',id:'PRIVATE'},{at:715,prompt:'C',reply:'D',id:'PRIVATE2'}]
  const page=(before,scope='desktop')=>desktopPage(messages,commands,scope,'target',before,
    m=>({text:m.text,id:replyId(scope,'target',m.id)}))
  const last=page()
  assert.equal(last.messages.length,100)
  assert.throws(()=>page(last.messages[0].id,'other'))
  const mid=page(last.messages[0].id)
  const early=page(mid.messages[0].id)
  assert.equal(early.truncated,false)
  const all=[...early.messages,...mid.messages,...last.messages]
  assert.equal(new Set(all.map(m=>m.id)).size,241)
  assert.deepEqual(all.slice(71,75).map(m=>m.text),['row 71','C','D','row 72'])
  assert.doesNotMatch(JSON.stringify(all),/PRIVATE/)
})

test('workbench streams native events before completion and restores the original turn after restart',{timeout:60000},async t=>{
  const release=Promise.withResolvers()
  const f=await sandbox(t,async function*(){
    yield {role:'assistant',content:'刚开始'}
    await release.promise
    yield {content:'，已完成'}
  },{prompt_tokens:21,completion_tokens:6,total_tokens:27})
  t.after(()=>release.resolve())
  await f.run(f.init)
  await f.run(['start'])
  const call=(action,options)=>request(f.home,'workbench',{action,options})
  const {instance}=await call('catalog')
  const target={instance,folder:'base',workspaceId:'agent',session:'main',transcriptVersion:1}
  const initial=await call('history',target)
  assert.equal(initial.transcriptVersion,1)
  target.draftScope=initial.draftScope
  await assert.rejects(call('history',{...target,draftScope:'0'.repeat(64),stream:{}}))
  const sent=await call('send',{...target,requestId:randomUUID(),prompt:'你好'})
  assert.ok(sent.accepted)
  let frame
  try{
    for(let i=0;i<12&&!frame?.text;i++){
      const stream=frame?.epoch?{epoch:frame.epoch,seq:frame.seq,offset:0}:{}
      ;({frame}=await call('history',{...target,stream}))
      if(frame.ended)await wait(50)
    }
    assert.equal(frame.text,'刚开始')
    assert.ok((await call('history',target)).busy)
  }finally{release.resolve()}
  let history
  for(let i=0;i<100;i++){
    history=await call('history',target)
    if(!history.busy)break
    await wait(100)
  }
  const last=history.messages.at(-1)
  assert.equal(last.text,'刚开始，已完成')
  assert.ok(last.id)
  assert.ok(last.info?.model)
  assert.equal(last.info.inputTokens,21)
  assert.equal(last.info.outputTokens,6)
  assert.equal(last.info.debit,undefined)
  assert.equal((await call('history',{...target,transcriptVersion:undefined})).messages.at(-1).info,undefined)
  await f.run(['stop'])
  await f.run(['start'])
  assert.deepEqual((await call('history',target)).messages.at(-1),last)
  assert.equal(f.calls.length,1)
  assert.equal((await call('history',{...target,before:last.id})).messages.at(-1).role,'user')
  await assert.rejects(call('history',{...target,before:'1'.repeat(32)}))
  await call('send',{...target,requestId:randomUUID(),prompt:'修订问题',revisionOf:last.id})
  for(let i=0;i<100;i++){
    history=await call('history',target)
    if(!history.busy)break
    await wait(100)
  }
  assert.equal(history.messages.at(-1).revisionOf,last.id)
  assert.notEqual(history.messages.at(-1).id,last.id)
  assert.equal(f.calls.length,2)
})
