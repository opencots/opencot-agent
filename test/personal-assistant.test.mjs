// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {readFile} from 'node:fs/promises'
import {join} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {DatabaseSync} from 'node:sqlite'
import {sandbox} from './fixture.mjs'
import {Core,chat} from '../src/core.mjs'
import {load} from '../src/profile.mjs'
import {request} from '../src/ipc.mjs'
import {remoteCall} from '../src/remote-peer.mjs'

async function connect(f){
  await f.run(['start'])
  const call=(action,options)=>request(f.home,'workbench',{action,options})
  const {instance}=await call('catalog')
  const base=await call('open',{instance,folder:'base'})
  const info=await call('personal',base)
  return {base,info,call}
}
async function done(read){
  for(let i=0;i<100;i++){
    const receipt=await read()
    if(receipt.state==='done')return
    assert.equal(receipt.state,'accepted')
    await wait(80)
  }
  assert.fail('timed out')
}
test('the personal UID survives restarts, same-name agents and edits without rewriting legacy turns',{timeout:60000},async t=>{
  const f=await sandbox(t)
  await f.run(f.init)
  const config=()=>readFile(join(f.home,'config.json'),'utf8')
  const before=await config()
  const core=new Core(f.home,await load(f.home))
  let namesake
  try{
    await core.bootstrap()
    namesake=(await core.call('agent.create',{workspaceId:'agent',name:'个人助手',permissionLevel:'ask',modelId:'test-model'})).agent
    await chat(core,'main','old conversation')
  }finally{await core.close()}
  const {info,call,base}=await connect(f)
  const {agentUid}=info
  assert.equal((await call('catalog')).assistantUid,agentUid)
  assert.match(agentUid,/^[0-9a-f-]{36}$/)
  assert.notEqual(namesake.agentUid,agentUid)
  assert.equal(base.agents.length,2)
  assert.deepEqual(base.agents.filter(a=>a.personal).map(a=>a.agentUid),[agentUid])
  assert.equal((await call('list',base)).sessions.find(s=>s.name==='main').agentUid,agentUid)
  const patch={...base,...info,name:'我的助手',description:'项目之外',body:'PERSONAL_ROLE_X'}
  await assert.rejects(call('personal-update',{...patch,instance:randomUUID()}))
  await assert.rejects(call('personal-update',{...patch,agentUid:namesake.agentUid}))
  await assert.rejects(call('personal-update',{...patch,workspaceId:'different'}))
  await assert.rejects(request(f.home,'workbench',{action:'personal-update',options:patch,remote:true}))
  await assert.rejects(request(f.home,'folders',{action:'agent-delete',options:{
    id:'base',workspaceId:'agent',agentUid,confirm:true}}))
  const saved=await call('personal-update',patch)
  assert.equal(saved.name,patch.name)
  await assert.rejects(call('personal-update',patch))
  const roster=async(action,name)=>request(f.home,'folders',{action,options:{
    id:'base',workspaceId:'agent',agentUid,confirm:true,name}})
  const current=await roster('manage')
  assert.equal(current.agents.find(a=>a.personal).name,patch.name)
  assert.equal(current.agents.find(a=>a.agentUid===namesake.agentUid).name,namesake.name)
  await roster('agent-rename','独立端改名')
  const changed=await call('personal',base)
  assert.equal(changed.agentUid,agentUid)
  assert.equal(changed.name,'独立端改名')
  await assert.rejects(call('personal-update',{...base,...saved,name:'stale edit'}))
  const first={...base,session:'main',requestId:randomUUID(),prompt:'continue from desktop'}
  const count=f.calls.length
  await call('send',first)
  await done(()=>call('receipt',first))
  await call('send',first)
  assert.equal(f.calls.length,count+1)
  assert.ok(JSON.stringify(f.calls.at(-1).messages).includes(patch.body))
  assert.ok(f.calls.at(-1).messages.some(m=>m.content==='old conversation'))
  await f.run(['stop'])
  const again=await connect(f)
  assert.deepEqual(again.info,changed)
  assert.equal(again.base.agents.length,2)
  assert.equal((await call('receipt',first)).state,'done')
  const phone=(action,options={})=>remoteCall(f.home,'beef123456781234',{action,session:'main',...options})
  const requestId=randomUUID()
  await phone('send',{requestId,prompt:'now on phone'})
  await done(()=>phone('receipt',{requestId}))
  assert.equal(f.calls.length,count+2)
  const history=await call('history',{...base,session:'main'})
  assert.equal(history.messages.length,6)
  assert.deepEqual((await phone('history')).messages,history.messages)
  const fresh=await request(f.home,'chat',{session:'new',prompt:'fresh personal turn',requestId:randomUUID()})
  assert.ok(fresh.reply)
  assert.equal(f.calls.length,count+3)
  assert.ok(JSON.stringify(f.calls.at(-1).messages).includes(patch.body))
  const options={...base,requestId:randomUUID(),title:'from desktop'}
  const created=await call('create',options)
  assert.deepEqual(await call('create',{...options,agentUid}),created)
  assert.equal((await call('list',base)).sessions.find(s=>s.name===created.name).agentUid,agentUid)
  await f.run(['stop'])
  const db=new DatabaseSync(join(f.home,'runtime.sqlite'),{readOnly:true})
  try{
    const uid=id=>db.prepare('SELECT agent_uid FROM agent_session_compositions WHERE session_id=?').get('agent-'+id)?.agent_uid
    assert.equal(uid('main')??null,null)
    assert.equal(uid('new'),agentUid)
    assert.equal(uid(created.name),agentUid)
  }finally{db.close()}
  assert.equal(await config(),before)
  const restarted=new Core(f.home,await load(f.home))
  try{
    await restarted.bootstrap()
    const metadata=await restarted.call('session.get',{workspaceId:'agent',sessionId:'agent-new',metadataOnly:true})
    assert.equal(metadata.session.agentUid,agentUid)
    assert.ok(!('messages' in metadata))
  }finally{await restarted.close()}
})

test('separate standalone profiles allocate independent assistant UIDs',async t=>{
  const ids=await Promise.all([1,2].map(async()=>{
    const f=await sandbox(t)
    await f.run(f.init)
    return (await connect(f)).info.agentUid
  }))
  assert.notEqual(ids[0],ids[1])
})
