// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import test from 'node:test'
import {randomUUID} from 'node:crypto'
import {once} from 'node:events'
import {link, mkdtemp, readFile, rm} from 'node:fs/promises'
import {createConnection} from 'node:net'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as wait} from 'node:timers/promises'
import {lockHome, save} from '../src/profile.mjs'
import {joinOrStart, listen, request, status} from '../src/ipc.mjs'
import {Maintenance} from '../src/maintenance.mjs'
import {sandbox} from './fixture.mjs'

async function temp(t) {
  const home=await mkdtemp(join(tmpdir(),'oc-peer-'))
  t.after(()=>rm(home,{recursive:true,force:true,maxRetries:5}))
  return home
}

async function raw(path,packet) {
  const socket=createConnection(path)
  try {
    await once(socket,'connect')
    socket.write(JSON.stringify(packet)+'\n')
    let line=''
    for await (const chunk of socket) line+=chunk
    return JSON.parse(line)
  } finally {socket.destroy()}
}

test('control handshake binds a request to one profile, user and protocol before dispatch',async t=>{
  const home=await temp(t), other=await temp(t)
  const identity={instance:randomUUID(),agentUid:randomUUID()}
  const file=join(home,'control.json')
  let path,calls=0
  const close=await listen(home,async packet=>{
    assert.equal(packet.token,undefined)
    assert.equal(packet.handshake,undefined)
    calls++
    return {home,state:'ready'}
  },p=>{path=p},false,identity)
  try {
    const {token,handshake}=JSON.parse(await readFile(file))
    assert.equal(handshake.protocol,2)
    assert.equal(handshake.instance,identity.instance)
    assert.equal(handshake.agentUid,identity.agentUid)
    assert.equal(handshake.principal,process.platform==='win32'?'windows-acl':'uid:'+process.getuid())
    assert.equal((await status(home)).state,'ready')
    for(const patch of [{protocol:3},{instance:randomUUID()},{agentUid:randomUUID()},{home:other},{principal:'different'}]){
      const hello={...handshake,...patch}
      const packet=await raw(path,{method:'chat',token,handshake:hello})
      assert.equal(packet.ok,false)
      assert.ok(!packet.error.includes(token))
      await save(file,{token,handshake:hello})
      await assert.rejects(joinOrStart(home,()=>assert.fail('unexpected launch')),/protocol|instance changed/i)
    }
    await save(join(other,'control.json'),{token,handshake})
    await assert.rejects(request(other,'chat'),{code:'IPC_INSTANCE'})
    assert.equal(calls,1)
    // Older supported launchers still speak the one-line protocol.
    assert.equal((await raw(path,{method:'status',token})).data.state,'ready')
    await save(file,{token})
    await request(home,'chat')
    assert.equal(calls,4) // legacy status preflight and one command
    await save(file,{token:'invalid'})
    await assert.rejects(joinOrStart(home,()=>assert.fail('unexpected launch')),/Invalid control/)
  } finally {await close()}
})

test('a control pipe gap waits for the existing supervisor and a stale generation cannot act',async t=>{
  const home=await temp(t)
  const unlock=await lockHome(home)
  let seen=false
  let close=await listen(home,async()=>{seen=true;return {home,state:'updating'}})
  const original=JSON.parse(await readFile(join(home,'control.json'))).token
  let trials=0
  const caller=joinOrStart(home,()=>{trials++})
  try {
    for(let n=0;n<60&&!seen;n++)await wait(25)
    assert.equal(seen,true)
    await close()
    await wait(180)
    close=await listen(home,async()=>({home,state:'ready',kernelPid:123}))
    assert.equal((await caller).kernelPid,123)
    assert.equal(trials,0)
    await assert.rejects(request(home,'chat',{},original),/Controller changed/)
  } finally {await close();unlock()}
})

test('a second profile cannot use a linked runtime or lock as an independent writer',async t=>{
  const home=await temp(t), other=await temp(t)
  const db=new DatabaseSync(join(home,'runtime.sqlite'))
  db.close()
  await link(join(home,'runtime.sqlite'),join(other,'runtime.sqlite'))
  await assert.rejects(lockHome(other),/linked/)
})

test('handoff rechecks work after draining and refuses a downgrade with unresolved receipts',async t=>{
  const home=await temp(t)
  const ops=new Maintenance(home,join(home,'updates'))
  await ops.init()
  let busy=false,rotations=0
  ops.begin(()=>!busy,()=>{rotations++},async()=>{assert.ok(ops.copying);busy=true})
  const old={version:'0.9.80'},previous={version:'0.9.81'}
  const db=new DatabaseSync(join(home,'runtime.sqlite'))
  try {
    await ops.rotateWhenIdle(previous)
    assert.equal(ops.copying,false)
    assert.equal(rotations,0)
    assert.equal(ops.switchTo,undefined)
    busy=false
    ops.drain=async()=>{}
    db.exec('CREATE TABLE session_active_work(pending INTEGER); INSERT INTO session_active_work VALUES(1)')
    assert.equal(ops.canReadSessions(old),false)
    assert.equal(ops.canReadSessions(previous),true)
    db.exec('UPDATE session_active_work SET pending=0')
    assert.equal(ops.canReadSessions(old),true)
    await ops.rotateWhenIdle(old)
    assert.equal(rotations,1)
    db.exec("CREATE TABLE job_runs(finished_at INTEGER,status TEXT); INSERT INTO job_runs VALUES(NULL,'needs_review')")
    await ops.prepare()
    assert.equal(ops.state.failed,'incompatible')
    assert.equal(ops.state.trial,undefined)
    assert.equal(ops.canReadSessions(previous),true)
  } finally {db.close();await ops.close()}
})

test('independent CLI clients starting one profile return the same daemon and kernel',{timeout:90_000},async t=>{
  const {run,home,init}=await sandbox(t)
  await run([...init,'--auth','none'])
  const peers=await Promise.all(Array.from({length:4},()=>run(['start'])))
  const current=await status(home)
  assert.ok(current.kernelPid)
  assert.ok(peers.every(peer=>peer.pid===current.pid && peer.kernelPid===current.kernelPid))
  const {handshake}=JSON.parse(await readFile(join(home,'control.json')))
  const catalog=await request(home,'workbench',{action:'catalog'})
  assert.equal(handshake.instance,catalog.instance)
  assert.equal(handshake.agentUid,catalog.assistantUid)
  assert.equal((await run(['doctor'])).kernelPid,current.kernelPid)
})
