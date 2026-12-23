// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {openConsole} from '../src/web.mjs'
import {companion} from '../src/pet-bridge.mjs'

test('local chat handoff is short-lived, one-use and bound to the console, previous owner tab retains its own expiry',async t=>{
  const {home}=await sandbox(t)
  const app=await openConsole(home)
  t.after(()=>app.close())
  let now=Date.now()
  t.mock.method(Date,'now',()=>now)
  const info={session:'pet-north',draft:'保留草稿 🐜\n请核对',review:true}
  const {origin,hash}=new URL(app.url)
  const post=async(route,bearer,expected=200)=>{
    const res=await fetch(origin+'/api/'+route,{method:'POST',headers:{Origin:origin,'Content-Type':'application/json',Authorization:'Bearer '+bearer},body:'{}'})
    assert.equal(res.status,expected)
    return res.json()
  }
  const first=await post('login',hash.slice(1))
  const url=new URL(app.renew(info))
  assert.equal(url.origin,origin)
  assert.match(url.hash,/^#[a-f0-9]{64}$/)
  assert.equal(url.search,'')
  const next=await post('login',url.hash.slice(1))
  assert.deepEqual(next.chat,info)
  await post('login',url.hash.slice(1),401)
  await post('overview',first.session)
  await post('overview',next.session)
  assert.throws(()=>app.renew({...info,session:'probe-trap'}))
  assert.throws(()=>app.renew({...info,draft:'a'.repeat(12001)}))
  const later=new URL(app.renew(info))
  now+=90001
  await post('login',later.hash.slice(1),401)
  await post('logout',next.session)
  await post('overview',first.session,401)
})

test('deduplication across clients and restart, stable message ids, scoped titles, unread cursor, and model turns',{timeout:90000},async t=>{
  const {home,run,init,calls}=await sandbox(t)
  await run(init)
  await run(['start'])
  const session='chat-'+randomUUID().replaceAll('-','')
  const payload={session,requestId:randomUUID(),prompt:'今天的工作清单'}
  const inspect=(action,options)=>request(home,'conversation',{action,session,options})
  const pet=companion(home)
  const first=await request(home,'chat',payload)
  assert.equal((await request(home,'chat',payload)).reply,first.reply)
  assert.equal(calls.length,1)
  await assert.rejects(request(home,'chat',{...payload,prompt:'其他内容'}))
  await assert.rejects(request(home,'chat',{...payload,session:'other'}))
  const list=async()=>(await inspect('list')).sessions
  const item=async()=>(await list()).find(s=>s.name===session)
  assert.equal((await list())[0].name,'main')
  assert.equal((await item()).title,payload.prompt)
  assert.equal((await item()).unread,true)
  const a=await inspect('history')
  assert.equal(a.messages.length,2)
  assert.equal(new Set(a.messages.map(m=>m.id)).size,2)
  const tail=await inspect('history',{after:a.messages[0].id})
  assert.equal(tail.size,2)
  assert.deepEqual(tail.messages,[a.messages[1]])
  assert.deepEqual((await inspect('history',{after:'missing'})).messages,a.messages)
  assert.equal((await pet({op:'history',session})).messages[0].id,a.messages[0].id)
  await inspect('seen',{rev:a.rev-1})
  assert.equal((await item()).unread,true)
  await inspect('seen',{rev:a.rev})
  assert.equal((await item()).unread,false)
  await inspect('rename',{title:'新标题 · 收件箱'})
  const labels=(await pet({op:'sessions'})).items
  assert.equal(labels.find(s=>s.id===session).title,'新标题 · 收件箱')
  await assert.rejects(request(home,'conversation',{session,action:'rename',remote:true,options:{title:'失败'}}))
  await assert.rejects(request(home,'conversation',{session:'probe-x',action:'rename',options:{title:'失败'}}))
  const remote=await request(home,'conversation',{session,action:'history',remote:true})
  assert.deepEqual(Object.keys(remote.messages[0]).sort(),['at','role','text'])
  const external=await request(home,'conversation',{action:'list',remote:true})
  assert.ok(external.sessions.every(x=>!x.snippet&&!x.title))
  await run(['stop'])
  await run(['start'])
  assert.equal((await request(home,'chat',payload)).replayed,true)
  assert.equal(calls.length,1)
  const b=await inspect('history')
  assert.equal(b.title,'新标题 · 收件箱')
  assert.deepEqual(b.messages,a.messages)
  assert.notEqual(a.boot,b.boot)
  await request(home,'chat',{session,prompt:'你有什么模型？'})
  const model=(await inspect('history')).messages.slice(-2)
  assert.deepEqual(model.map(x=>[x.role,x.control]),[['user','model'],['assistant','model']])
  assert.equal(model[0].text,'你有什么模型？')
  assert.equal((await inspect('pulse')).rev,a.rev+1)
})
