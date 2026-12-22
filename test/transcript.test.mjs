// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {history,citation,findText} from '../src/transcript.mjs'
import {readUpload} from '../src/live-chat.mjs'

test('paging uses immutable row identities across duplicate bodies, rotations and removal',async()=>{
  const root='agent-main',target=root+'-rot-234'
  const old=Array.from({length:120},(_,i)=>({id:'m'+i,text:'重复内容',createdAt:1,role:'user'}))
  const core={call:async(_,{sessionId:id})=>({session:{workspaceId:'agent',id,parentSessionId:id===root?null:root},
    messages:id===root?old:[{id:'new',role:'assistant',text:'new',createdAt:2}]})}
  const latest=await history(core,'main',target)
  assert.equal(latest.messages.length,100)
  assert.equal(latest.truncated,true)
  const earlier=await history(core,'main',target,{before:latest.messages[0].id})
  assert.equal(earlier.messages.length,21)
  assert.equal(new Set([...earlier.messages,...latest.messages].map(m=>m.id)).size,121)
  const original=earlier.messages[8].id
  old.shift()
  assert.match(await citation(core,'main',target,original),/重复内容/)
  old.splice(7,1)
  await assert.rejects(citation(core,'main',target,original))
  await assert.rejects(history(core,'b',target))
  assert.equal((await findText(core,['main'],()=>target,'重复')).hits.length,50)
  const f={name:'note.txt',type:'text/plain',data:'YQ=='}
  assert.equal(readUpload([f,f]).suffix.split('note.txt').length,3)
  assert.throws(()=>readUpload([[f]]))
})

test('two jobs in one session retain distinct receipts after reboot and stale links cannot approve',{timeout:65000},async t=>{
  const {run,home,init}=await sandbox(t,(data,prompt)=>{
    const tool=data.messages.at(-1).role==='tool'
    const name=prompt.includes('第二份')?'b':'a'
    if(tool||!data.tools?.length)return {role:'assistant',content:'工作完成'}
    return {role:'assistant',tool_calls:[{index:0,id:'create-'+name,type:'function',function:{
      name:'work_create',arguments:JSON.stringify({path:name+'.md',content:name})}}]}
  })
  await run(init);await run(['start'])
  const session='weekly'
  const send=prompt=>request(home,'chat',{session,execute:true,requestId:randomUUID(),prompt})
  const inspect=(action,id,s=session)=>request(home,'work',{session:s,action,id})
  const view=async()=>{
    for(let i=0;i<80;i++){
      const job=await inspect('status')
      if(job.pending)return job
      await wait(100)
    }
    assert.fail('no pending work')
  }
  const first=send('第一份');first.catch(()=>{})
  const a=await view()
  await inspect('approve',a.pending.id);await first
  const second=send('第二份');second.catch(()=>{})
  const b=await view()
  assert.notEqual(a.id,b.id)
  assert.equal((await inspect('status',a.id)).pending,undefined)
  await assert.rejects(inspect('approve',a.pending.id))
  await assert.rejects(inspect('status',a.id,'other'))
  await inspect('approve',b.pending.id);await second
  await run(['stop']);await run(['start'])
  const records=await request(home,'conversation',{session,action:'history'})
  assert.deepEqual(records.messages.filter(m=>m.task).map(m=>m.task.id),[a.id,b.id])
  for(const job of [a,b]){
    const saved=await inspect('status',job.id)
    assert.equal(saved.events[0].approval,job.pending.id)
    assert.equal(saved.events[0].status,'verified')
    assert.equal(saved.events[0].change.path,job.pending.details.path)
  }
})

test('local scoped search, exact copy receipt and quotes use separate IDs',async t=>{
  const f=await sandbox(t)
  await f.run(f.init);await f.run(['start'])
  const session='weekly',draftId=randomUUID(),requestId=randomUUID()
  const info=(action,options={},remote=false)=>request(f.home,'conversation',{action,session,options,remote})
  await request(f.home,'chat',{session,draftId,requestId,prompt:'寻找墨蓝鲸'})
  assert.equal((await info('receipt',{requestId})).state,'done')
  assert.equal((await info('receipt',{requestId:randomUUID()})).state,'missing')
  assert.equal((await request(f.home,'pet',{session,draftId})).draftSent,true)
  assert.equal((await request(f.home,'pet',{session,draftId:randomUUID()})).draftSent,false)
  await info('flags',{pinned:true,archived:true})
  assert.equal((await info('list')).sessions.find(x=>x.name===session).archived,true)
  await request(f.home,'thread',{session,action:'rotate'})
  const {hits}=await info('search',{query:'墨蓝鲸'})
  assert.ok(hits[0].archive)
  for(const action of ['receipt','flags','search'])await assert.rejects(info(action,{},true))
  const body={session,prompt:'/model reset',quote:hits[0].id,requestId:randomUUID()}
  await assert.rejects(request(f.home,'chat',{...body,session:'another',requestId:randomUUID()}))
  const answer=await request(f.home,'chat',body)
  assert.ok(!answer.control)
  assert.match(JSON.stringify(f.calls.at(-1).messages.at(-1)),/墨蓝鲸/)
})
