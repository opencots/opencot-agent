// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import {test} from 'node:test'
import {mkdtemp,readFile,rm,writeFile} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {DatabaseSync} from 'node:sqlite'
import {Maintenance} from '../src/maintenance.mjs'
import {version,lockHome} from '../src/profile.mjs'
import {inspectService,guardedRestart} from '../src/service-preflight.mjs'
import {manage} from '../src/windows.mjs'
const name='OpenCoTAgent-instance'
const reg={name,installed:true,state:'running'}
const agent={state:'ready',service:{name},version,pid:73,
  transfer:{protocol:1,executor:{supported:true,enabled:true,connected:false}},home:'PRIVATE'}
const inspect=patch=>inspectService(name,reg,{...agent,...patch})
const temp=async t=>{
  const dir=await mkdtemp(join(tmpdir(),'agent-switch-'))
  t.after(()=>rm(dir,{recursive:true,force:true,maxRetries:4}))
  return dir
}
test('system channels stay available without a logged-in executor, accepted work or another writer blocks restart',async()=>{
  const plan=inspect({plugins:[{diagnostics:{residency:'channel'}}]})
  assert.ok(plan.systemService.headless&&plan.canSwitch)
  assert.equal(plan.systemService.channels,1)
  assert.equal(plan.userExecutor.connected,false)
  assert.ok(!JSON.stringify(plan).includes('PRIVATE'))
  for(const patch of [{active:1},{service:null},{service:{name:'other'}},{state:'stopping'},
    {transfer:null},{transfer:{protocol:1,admitted:1}},{transfer:{protocol:1,maintenance:true}},
    {plugins:[{pending:2,review:1}]},{scheduler:{active:1}},{telegram:{waiting:1}}]){
    const check=inspect(patch)
    assert.equal(check.canSwitch,false)
    let called=false
    await assert.rejects(guardedRestart(check,()=>{called=true},()=>{called=true}))
    assert.equal(called,false)
  }
  const events=[]
  await assert.rejects(guardedRestart(plan,()=>events.push('prepare'),()=>{events.push('start');throw Error('boot')}),/OpenCoTAgent-instance/)
  assert.deepEqual(events,['prepare','start'])
  await assert.rejects(guardedRestart(plan,()=>{throw Error('late work')},()=>assert.fail()),/late work/)
  await assert.rejects(guardedRestart(plan,()=>{},()=>({agent})),/尚未就绪/)
  const updated=await guardedRestart(plan,()=>{},()=>({agent:{...agent,pid:85}}))
  assert.equal(updated.preflight.pid,73)
})
test('after a GUI crash the instance lock remains held until the late writer exits',async t=>{
  const home=await temp(t)
  const lock=await lockHome(home)
  try{
    await assert.rejects(lockHome(home),{code:'INSTANCE_BUSY'})
    const during=await manage(home,'preflight')
    assert.equal(during.reason,'writer-unconfirmed')
    assert.ok(!JSON.stringify(during).includes(home))
    assert.equal(inspectService(name,{...reg,state:'stopped'},{state:'stopped'},'held').canSwitch,false)
  }finally{lock()}
  const next=await lockHome(home)
  next()
  assert.equal((await manage(home,'preflight')).writer,'none')
  await writeFile(join(home,'restore.pending'),'test')
  assert.equal((await manage(home,'preflight')).reason,'restore-pending')
  assert.ok(inspectService(name,{...reg,state:'stopped'},{state:'stopped'},'free').canSwitch)
  assert.equal(inspectService(name,reg,{state:'stopped'},'recovery').reason,'restore-pending')
})
test('project data arriving during drain blocks rollback, never rewinds user files',async t=>{
  const dir=await temp(t)
  const ops=new Maintenance(dir,join(dir,'updates'))
  await ops.init()
  const file=join(dir,'user-project.txt')
  await writeFile(file,'latest')
  const previous={version:'0.9.90',digest:'e'.repeat(64)}
  ops.state.previous=previous
  const db=new DatabaseSync(join(dir,'tasks.sqlite'))
  try{
    assert.ok(ops.summary().rollback.compatible)
    ops.switchTo=previous
    db.exec("CREATE TABLE cot_sessions(name); INSERT INTO cot_sessions VALUES('fork')")
    assert.equal(ops.summary().rollback.reason,'unreadable-data')
    assert.equal(ops.previous,undefined)
    await ops.prepare()
    assert.equal(ops.state.failed,'incompatible')
    assert.equal(ops.state.trial,undefined)
    assert.equal(await readFile(file,'utf8'),'latest')
  }finally{db.close()}
})
