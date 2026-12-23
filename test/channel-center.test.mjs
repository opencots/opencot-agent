// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {join} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {channelCenter} from '../src/channel-center.mjs'
import {Mailbox} from '../src/mailbox.mjs'
import {permitted} from '../src/web-access.mjs'

async function until(fn){
  for(let n=0;n<110;n++){if(await fn())return;await wait(120)}
  assert.fail('channel timed out')
}
test('channel center keeps topics isolated and sends once through the verified queue',async t=>{
  const {home,run,init,calls}=await sandbox(t)
  await run(init);await run(['start'])
  const call=(action,options,id='loopback')=>request(home,'plugin',{action,id,options})
  await call('install');await call('configure',{groups:['room']});await call('enable');await call('probe')
  for(const topic of ['A','B'])await call('inject',{conversationId:'room',group:true,topic,text:'正文 '+topic,messageId:'17'})
  await until(async()=> (await call('inbox')).threads.filter(x=>x.status==='sent').length===2)
  const list=await call('inbox')
  const a=list.threads.find(x=>x.title.includes('…A '))
  const b=list.threads.find(x=>x.key!==a.key)
  const history=async(id=a.key,o)=> (await call('history',o,id)).rows
  assert.equal((await history())[0].incoming,'正文 A')
  assert.equal((await history(b.key))[0].incoming,'正文 B')
  assert.equal(a.writable,true)
  const options={text:'手动'.repeat(720),requestId:randomUUID()}
  await assert.rejects(call('reply',{...options,route:'elsewhere'},a.key))
  await assert.rejects(call('history',{},'x'))
  for(const action of ['inbox','history','reply']){
    assert.equal(permitted('owner','plugin.'+action),false)
    await assert.rejects(request(home,'plugin',{remote:true,action,id:a.key,options}))
  }
  const replies=await Promise.all([call('reply',options,a.key),call('reply',options,a.key)])
  assert.equal(replies.filter(x=>x.duplicate).length,1)
  await until(async()=> (await history()).at(-1).state==='sent')
  const rows=await history()
  assert.equal(rows.length,2)
  assert.equal(rows[1].author,'owner')
  assert.equal(rows[1].incoming,null)
  assert.equal(rows[1].outgoing,options.text)
  assert.equal(rows[1].part,2)
  assert.equal((await history(b.key)).length,1)
  assert.equal(calls.length,2)
  await assert.rejects(call('reply',{...options,text:'changed'},a.key))
  const db=new DatabaseSync(join(home,'channels.sqlite'))
  try{
    for(let i=0;i<45;i++)db.prepare(`INSERT INTO mail(binding,run,session,payload,route,state,body)
      SELECT binding,?,session,payload,route,'sent',? FROM mail WHERE seq=1`).run('legacy-'+i,'旧消息 '+i)
  }finally{db.close()}
  const found=await history(a.key,{query:'旧消息 14'})
  assert.equal(found.length,1)
  let before,records=[]
  do{
    const result=await call('history',{before},a.key)
    records.push(...result.rows.map(r=>r.seq));before=result.before
  }while(before)
  assert.equal(new Set(records).size,47)
  assert.equal(records.length,47)
  await run(['stop']);await run(['start']);await call('probe')
  assert.ok((await call('reply',options,a.key)).duplicate)
  await call('disable')
  assert.equal((await call('history',{},a.key)).thread.writable,false)
  await assert.rejects(call('reply',{...options,requestId:randomUUID()},a.key))
  await call('configure',{groups:[]})
  await assert.rejects(history())
  await assert.rejects(call('reply',options,a.key))
})

test('Telegram timeline includes approvals, manual pushes and multipart receipts without credentials',()=>{
  const db=new DatabaseSync(':memory:')
  db.exec('CREATE TABLE paired_adapters(id,binding,enabled,profile)')
  const binding={id:'sensitive-binding',ownerId:64312137}
  const box=new Mailbox(db,binding)
  const host={home:'test',db,tasks:{profile:'p',binding:binding.id},list:()=>[],telegram:()=>({mailbox:box,snapshot:()=>({verified:true})})}
  const api=(op,id,o)=>channelCenter(host,op,id,o)
  try{
    box.receive(3,{message_id:1,text:'hi'},{authorized:true,runId:'r',sessionId:'s'})
    const row=box.next(),code=randomUUID()
    box.waitForApproval(row,{code,expires:Date.now()+50000},'批准\n/approve '+code)
    box.finish(row,'长'.repeat(4200))
    const {key}=api('inbox').threads[0]
    const post={requestId:randomUUID(),text:'manual'}
    api('reply',key,post)
    assert.ok(api('reply',key,post).duplicate)
    const result=api('history',key)
    assert.deepEqual(result.rows.map(x=>x.author),['agent','approval','agent','agent','owner'])
    for(const secret of [code,binding.id,'64312137'])assert.ok(!JSON.stringify(result).includes(secret))
    host.home='second'
    assert.throws(()=>api('reply',key,post))
  }finally{db.close()}
})

test('forwarded owner review shows only its own tool decision and suppresses live codes',async t=>{
  const f=await sandbox(t,(data,prompt)=>prompt.includes('approval-fixture')&&!data.messages.some(m=>m.role==='tool')?
    {role:'assistant',tool_calls:[{index:0,id:'one',type:'function',function:{name:'work_create',arguments:JSON.stringify({path:'proof.txt',content:'ok'})}}]}:
    {role:'assistant',content:'done'})
  await f.run(f.init);await f.run(['start'])
  const plugin=(action,options,id='loopback')=>request(f.home,'plugin',{id,action,options})
  await plugin('install');await plugin('configure',{});await plugin('enable');await plugin('probe')
  await plugin('inject',{text:'hello',messageId:'1'})
  await until(async()=> (await plugin('inbox')).threads[0]?.status==='sent')
  const {key}=(await plugin('inbox')).threads[0]
  const work=(action,id,options)=>request(f.home,'work',{session:'main',action,id,options})
  const task=request(f.home,'chat',{session:'main',prompt:'approval-fixture',execute:true})
  await until(async()=>!!(await work('status')).pending)
  const {id}=(await work('status')).pending
  await work('forward',id,{channel:'loopback'})
  await until(async()=> (await plugin('inbox')).threads[0]?.status==='sent')
  const review=async()=> (await plugin('history',{},key)).rows.find(r=>r.author==='approval')
  assert.match((await review()).outgoing,/审批码已隐藏/)
  await work('deny',id)
  await task
  const result=await review()
  assert.ok(result.events.some(r=>r.tool==='work_create'&&r.type==='tool'))
  assert.ok(result.events.some(r=>r.type==='approval'&&r.state==='denied'))
  assert.doesNotMatch(JSON.stringify(result),/\/approve [a-f0-9-]{36}/)
})
