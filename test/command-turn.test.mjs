// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {ConversationIndex} from '../src/conversation-index.mjs'
import {history,findText,citation} from '../src/transcript.mjs'
import {request} from '../src/ipc.mjs'
import {companion} from '../src/pet-bridge.mjs'
import {sandbox} from './fixture.mjs'
import {commandLabels} from '../src/command-turn.mjs'

test('pet, CLI and web share complete local exchanges across retries, refresh, model traffic and restart',async t=>{
  const {run,init,calls,home}=await sandbox(t)
  await run([...init,'--auth','none']);await run(['start'])
  const pet=companion(home),session='pet'
  const inspect=(action,options={})=>request(home,'conversation',{session,action,options})
  const send=prompt=>request(home,'chat',{prompt,session,requestId:randomUUID()})
  const prompt='昨天我们聊了什么？',requestId=randomUUID(),draftId=randomUUID()
  const first=await send('整理一下文件列表')
  const data={session,requestId,prompt,draftId}
  const [a,b]=await Promise.all([pet({...data,op:'send'}),request(home,'chat',data)])
  assert.equal(a.reply,b.reply)
  const pair=await inspect('history')
  assert.deepEqual(pair.messages.map(m=>m.text),['整理一下文件列表',first.reply,prompt,a.reply])
  assert.deepEqual(pair.messages.map(m=>m.role),['user','assistant','user','assistant'])
  assert.equal(pair.notice,undefined)
  const same=await request(home,'chat',{...data,requestId:randomUUID()})
  assert.ok(same.replayed)
  assert.equal(same.reply,a.reply)
  assert.deepEqual((await inspect('history',{after:pair.messages[1].id})).messages,pair.messages.slice(2))
  const third=await send('换个话题来聊聊')
  assert.equal(calls.length,2)
  assert.ok(!JSON.stringify(calls[1].messages).includes(prompt))
  assert.ok(!JSON.stringify(calls[1].messages).includes(a.reply))
  await run(['chat','你有什么模型？','--session',session])
  const fourth=await send('谁是你的主人')
  const log=await inspect('history')
  assert.equal(log.messages.length,10)
  assert.equal(log.messages[5].text,third.reply)
  assert.equal(log.messages[7].control,'model')
  assert.equal(log.messages[9].text,fourth.reply)
  assert.equal(new Set(log.messages.map(m=>m.id)).size,10)
  assert.equal((await inspect('search',{query:prompt})).hits[0].id,pair.messages[2].id)
  assert.deepEqual((await inspect('history',{anchor:pair.messages[3].id})).messages,pair.messages)
  const remote=await request(home,'conversation',{action:'history',session,remote:true})
  assert.equal(remote.messages.length,4)
  assert.ok(!JSON.stringify(remote).includes(prompt))
  await run(['stop']);await run(['start'])
  assert.deepEqual((await inspect('history')).messages,log.messages)
  const repeated=await request(home,'chat',data)
  assert.equal(repeated.replayed,true)
  assert.equal(repeated.reply,a.reply)
  const fromPet=(await pet({op:'history',session})).messages
  assert.deepEqual(fromPet.map(m=>[m.id,m.role,m.text]),log.messages.map(m=>[m.id,m.role,m.text]))
  assert.equal((await inspect('history')).rev,log.rev)
  await assert.rejects(request(home,'chat',{...data,prompt:'不同的问题'}))
  await send(prompt)
  assert.equal((await inspect('history')).messages.filter(x=>x.text===prompt).length,2)
  assert.equal((await run(['library','backfill','--confirm'])).local,2)
})

test('stable page cursors across rotations and same-millisecond commands, all command families, private scopes',async t=>{
  const db=new DatabaseSync(':memory:');t.after(()=>db.close())
  const inbox=new ConversationIndex({db,profile:'profile-a'}),other=new ConversationIndex({db,profile:'profile-b'})
  const root='agent-main',target=root+'-rot-123'
  const core={call:async(_,{sessionId:id})=>({session:{id,parentSessionId:id===root?null:root,workspaceId:'agent'},messages:[]})}
  t.mock.method(Date,'now',()=>1700000000123)
  const kinds=Object.keys(commandLabels)
  for(let i=0;i<60;i++){
    const control=kinds[i%kinds.length]
    inbox.record('main','指令'+i,{control,reply:'答复'+i,proof:'not-part-of-history'},i<20?root:target)
  }
  const latest=await history(core,'main',target,{},inbox)
  assert.equal(latest.messages.length,100)
  assert.equal(latest.truncated,true)
  const older=await history(core,'main',target,{before:latest.messages[0].id},inbox)
  const rows=[...older.messages,...latest.messages]
  assert.equal(new Set(rows.map(x=>x.id)).size,120)
  assert.deepEqual(rows.map(x=>x.text),Array.from({length:60},(_,i)=>['指令'+i,'答复'+i]).flat())
  assert.equal(rows[0].archive,'初始会话')
  assert.equal(rows.at(-1).archive,undefined)
  assert.match(await citation(core,'main',target,rows[11].id,inbox),/答复5/)
  assert.equal((await findText(core,['main'],()=>target,'答复59',inbox)).hits.length,1)
  assert.equal((await history(core,'main',target,{},other)).messages.length,0)
  assert.equal((await history(core,'main',target,{before:rows[0].id},inbox)).messages.length,0)
  assert.doesNotMatch(JSON.stringify(rows),/not-part-of-history/)
})

test('supervisor challenges are displayed on their originating owner device only',t=>{
  const db=new DatabaseSync(':memory:');t.after(()=>db.close())
  const inbox=new ConversationIndex({db,profile:'owner'})
  const desktop='a'.repeat(16),phone='b'.repeat(16)
  for(const [device,code] of [[desktop,'654321'],[phone,'123456']]){
    const prompt='确认授权 '+code
    const delivery=inbox.claim({},randomUUID(),'main',prompt,false,undefined,undefined,undefined,undefined,false,device)
    inbox.record('main',prompt,{control:'supervisor',reply:'请回复「确认授权 '+code+'」'},'agent-main',delivery)
  }
  const view=device=>JSON.stringify(inbox.withPhoneCommands({messages:[]},'main','agent-main',device,undefined,undefined,desktop).messages.map(m=>m.text))
  assert.match(view(),/654321/)
  assert.doesNotMatch(view(),/123456/)
  assert.match(view(phone),/123456/)
  assert.doesNotMatch(view(phone),/654321/)
  for(const turn of inbox.commands('main','agent-main'))assert.doesNotMatch(turn.prompt+turn.reply,/123456|654321/)
  assert.doesNotMatch(inbox.row('main').snippet,/123456|654321/)
})

test('failed receipt update rolls back both the local pair and its index',async t=>{
  const db=new DatabaseSync(':memory:');t.after(()=>db.close())
  const inbox=new ConversationIndex({db,profile:'a'}),id=randomUUID()
  const delivery=inbox.claim({},id,'main','查看记忆',false)
  db.exec("CREATE TRIGGER refuse BEFORE UPDATE ON chat_delivery BEGIN SELECT RAISE(ABORT,'simulated failure'); END")
  assert.throws(()=>inbox.record('main','查看记忆',{control:'owner',reply:'none'},'agent-main',delivery),/simulated failure/)
  delivery.fail(Error('write failed'))
  assert.equal(inbox.delivery(id).state,'accepted')
  assert.equal(inbox.view('main').rev,0)
  assert.equal([...inbox.commands('main','agent-main')].length,0)
  await assert.rejects(inbox.claim({},id,'main','查看记忆',false).replay,/已接收/)
})
