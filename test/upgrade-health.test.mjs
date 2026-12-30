// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {readFile, writeFile} from 'node:fs/promises'
import {join} from 'node:path'
import {DatabaseSync} from 'node:sqlite'
import {randomUUID} from 'node:crypto'
import {setImmediate as nextTick} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {serve} from '../src/service.mjs'
import {Maintenance} from '../src/maintenance.mjs'
import {PublicRemote,checkRemoteHelper} from '../src/public-remote.mjs'
import {createBackup,restoreBackup,verifyRuntimeDatabases} from '../src/backup.mjs'

const remote={enabled:true,agent:'a'.repeat(26),secret:'1'.repeat(64),owner:'test-owner'}

test('the packaged helper can self-test without contacting signaling', {skip:process.platform!=='win32'},async()=>{
  await checkRemoteHelper()
  await assert.rejects(checkRemoteHelper('missing-fixture-helper.exe'))
})

test('offline heartbeat degrades health without re-enrollment, and recovers in place', async t=>{
  const {home,run,init}=await sandbox(t)
  await run(init)
  const path=join(home,'public-remote.json')
  await writeFile(path,JSON.stringify(remote))
  let notify
  const controller=await PublicRemote.open(home,{},async(_home,_config,_identity,report)=>{
    notify=report
    report({online:false,direct:0,relay:0})
    const exit=Promise.withResolvers()
    return {done:exit.promise,close:async()=>exit.resolve()}
  })
  t.after(()=>controller.close())
  await controller.trial(async()=>{})
  assert.deepEqual(controller.health(),{status:'degraded',remote:'offline'})
  notify({online:true,direct:0,relay:0})
  assert.deepEqual(controller.health(),{status:'healthy',remote:'waiting'})
  assert.equal(await readFile(path,'utf8'),JSON.stringify(remote))
})

test('missing and immediately crashing helpers reject the trial, owner unavailability does not',async t=>{
  const missing=new PublicRemote('',{},remote,async()=>assert.fail())
  await assert.rejects(missing.trial(async()=>{throw Error('damaged helper')}),/damaged helper/)
  for(const owner of [false,true]){
    const controller=new PublicRemote('',{},remote,async()=>{
      if(owner)throw Object.assign(Error(),{code:'EREMOTEOWNER'})
      return {done:Promise.resolve(1),close:async()=>{}}
    })
    t.after(()=>controller.close())
    if(!owner)await assert.rejects(controller.trial(async()=>{}),/startup check/)
    else {
      await controller.trial(async()=>{})
      assert.deepEqual(controller.health(),{status:'degraded',remote:'owner'})
    }
  }
})

test('a healthy trial exposes no new work before supervisor commit and has no model side effects',async t=>{
  const {home,run,init,calls}=await sandbox(t)
  await run(init)
  const ops={state:{trial:{}},async close(){}}
  let reported=false
  await assert.rejects(serve(home,async snapshot=>{
    assert.deepEqual(snapshot.runtimeHealth,{status:'healthy',remote:'disabled'})
    assert.deepEqual(ops.runtimeHealth(),snapshot.runtimeHealth)
    await assert.rejects(request(home,'chat',{session:'main',prompt:'do not execute'}),/starting/)
    await assert.rejects(request(home,'stop'),/starting/)
    assert.equal(calls.length,0)
    reported=true
    throw Error('simulate failed commit')
  },undefined,undefined,{ops}),/simulate failed commit/)
  assert.ok(reported)
  await writeFile(join(home,'channels.sqlite'),'invalid database')
  await assert.rejects(verifyRuntimeDatabases(home),/database/)
})

test('upgrade recovery cancels old project journals without modifying the source database',async t=>{
  const {home,run,init}=await sandbox(t)
  await run(init)
  const open=()=>new DatabaseSync(join(home,'tasks.sqlite'))
  const source=open()
  try{
    source.exec("CREATE TABLE project_changes(state TEXT,original TEXT);INSERT INTO project_changes VALUES('applying','copy'),('verifying','copy'),('rolling-back','copy');"+
      "CREATE TABLE change_points(kind TEXT);INSERT INTO change_points VALUES('undoing');")
  }finally{source.close()}
  const snapshot=await createBackup(home,'upgrade')
  const live=open()
  try{assert.equal(live.prepare('SELECT count(*) AS n FROM project_changes WHERE original IS NOT NULL').get().n,3)}
  finally{live.close()}
  await restoreBackup(home,snapshot.id,{trial:true})
  const restored=open()
  try{
    assert.equal(restored.prepare("SELECT count(*) AS n FROM project_changes WHERE state='unknown' AND original IS NULL").get().n,3)
    assert.equal(restored.prepare("SELECT count(*) AS n FROM change_points").get().n,0)
  }finally{restored.close()}
})

test('only upgrade recovery restores channel cursors and knowledge, never device identity or access',async t=>{
  const {home,run,init}=await sandbox(t)
  await run(init)
  function stamp(name,value){
    const db=new DatabaseSync(join(home,name))
    try{
      db.exec('CREATE TABLE IF NOT EXISTS revision(id INTEGER PRIMARY KEY,v TEXT)')
      if(value)db.prepare('INSERT OR REPLACE INTO revision VALUES(1,?)').run(value)
      return db.prepare('SELECT v FROM revision').get()?.v
    }finally{db.close()}
  }
  const extra=['channels.sqlite','knowledge.sqlite']
  for(const name of extra)stamp(name,'before')
  const protectedFiles=['public-remote.json','runtime.agent-id.sqlite','runtime.agent-service.sqlite','web-access.sqlite']
  for(const name of protectedFiles)await writeFile(join(home,name),'original')
  const legacy=await createBackup(home)
  const snapshot=await createBackup(home,'upgrade')
  for(const name of extra){
    assert.ok(snapshot.files.includes(name))
    assert.ok(!legacy.files.includes(name))
    stamp(name,'after')
  }
  for(const name of protectedFiles){
    assert.ok(!snapshot.files.includes(name))
    await writeFile(join(home,name),'updated')
  }
  await assert.rejects(restoreBackup(home,legacy.id,{trial:true}),/upgrade snapshot/)
  await restoreBackup(home,legacy.id)
  for(const name of extra)assert.equal(stamp(name),'after')
  await restoreBackup(home,snapshot.id,{trial:true})
  for(const name of extra)assert.equal(stamp(name),'before')
  for(const name of protectedFiles)assert.equal(await readFile(join(home,name),'utf8'),'updated')
  for(const name of extra)stamp(name,'newer')
  await restoreBackup(home,snapshot.id)
  for(const name of extra)assert.equal(stamp(name),'newer')
})

test('the shared module can repeatedly serve one profile without stale listeners or duplicate turns',async t=>{
  const {home,run,init,calls}=await sandbox(t)
  await run(init)
  const ops=new Maintenance(home,join(home,'test-cache'))
  await ops.init()
  const listeners=()=>['SIGINT','SIGTERM'].map(event=>process.listenerCount(event))
  const baseline=listeners()
  const turn={session:'main',requestId:randomUUID(),prompt:'one retained turn'}
  let uid
  for(let i=0;i<3;i++){
    const ready=Promise.withResolvers()
    const finished=serve(home,ready.resolve,undefined,undefined,{ops})
    finished.catch(ready.reject)
    await ready.promise
    await nextTick()
    try{
      const {assistantUid}=await request(home,'workbench',{action:'catalog',options:{}})
      uid??=assistantUid
      assert.ok(uid)
      assert.equal(assistantUid,uid)
      await request(home,'chat',turn)
      assert.equal(calls.length,1)
      assert.equal(ops.abort.signal.aborted,false)
    }finally{
      ops.rotate()
      await finished
    }
    assert.deepEqual(listeners(),baseline)
    assert.equal(ops.abort.signal.aborted,true)
  }
})
