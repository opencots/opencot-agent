// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as wait} from 'node:timers/promises'
import {StudioRuns} from '../src/studio-runs.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {permitted,operation} from '../src/web-access.mjs'

const spec={id:'demo-run',version:'1.0.0',name:'草稿',description:'生成并复核',steps:['生成 {{input}}','复核 {{previous}}'],example:'拍摄计划'}
const tasks=[{role:'整理',goal:'first'},{role:'整理',goal:'second'}]
function fixture(t,ask){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const studio={db,jobs:0,profile:'owner',ask,row:()=>({enabled:1,manifest:JSON.stringify(spec)})}
  return {studio,runs:new StudioRuns(studio)}
}
test('parallel checkpoints survive partial results, duplicate roles and an interrupted summary',async t=>{
  let failRole=true,failSummary=true
  const calls=[]
  const {runs}=fixture(t,async(_,role,goal)=>{
    calls.push(goal)
    if(goal==='second'&&failRole||role==='汇总'&&failSummary)throw Error('private model error')
    return goal+' result'
  })
  const {id}=runs.enqueue(null,{kind:'team',tasks})
  await runs.tick({})
  assert.equal(runs.show(id).state,'interrupted')
  assert.equal(runs.show(id).done,1)
  assert.doesNotMatch(runs.show(id).reason,/private model error/)
  failRole=false
  runs.command('resume',id)
  assert.throws(()=>runs.command('resume',id))
  await runs.tick({})
  assert.equal(runs.show(id).done,2)
  assert.equal(runs.show(id).state,'interrupted')
  failSummary=false
  runs.command('resume',id)
  await runs.tick({})
  assert.equal(runs.show(id).state,'completed')
  assert.equal(runs.show(id).done,3)
  assert.deepEqual(calls.slice(0,3),['first','second','second'])
  assert.equal(calls.length,5)
  assert.match(calls.at(-1),/first result.*second result/)
  assert.throws(()=>runs.command('resume',id))
})

test('restart keeps only successful work, checks the skill and never silently retries',async t=>{
  let n=0
  const {studio,runs}=fixture(t,async(_,role,goal)=>{
    n++
    if(n===2)throw Error('network')
    return goal
  })
  const {id}=runs.enqueue(spec.id,{kind:'run',input:'abc'})
  assert.throws(()=>runs.enqueue(spec.id,{kind:'run',input:'abc',review:'older'}))
  const pending=runs.enqueue(null,{kind:'team',tasks})
  await runs.tick({})
  studio.db.prepare("UPDATE studio_runs SET state='running' WHERE id=?").run(id)
  const restored=new StudioRuns(studio)
  assert.equal(restored.show(pending.id).state,'interrupted')
  assert.equal(restored.show(id).done,1)
  assert.equal(restored.tick({}),undefined)
  const row=studio.row
  studio.row=()=>({...row(),enabled:0})
  assert.throws(()=>restored.command('resume',id))
  studio.row=()=>({enabled:1,manifest:JSON.stringify({...spec,version:'1.0.1'})})
  assert.throws(()=>restored.command('resume',id))
  studio.row=row
  restored.command('resume',id)
  await restored.tick({})
  assert.equal(restored.show(id).parts.at(-1).result,'复核 生成 abc')
  assert.equal(n,3)
  const other=new StudioRuns({...studio,profile:'different'})
  assert.deepEqual(other.list(),[])
  assert.throws(()=>other.show(id))
})

test('bounded FIFO with terminal cancellation and no overlapping groups',async t=>{
  const waitFor=Promise.withResolvers()
  const {runs}=fixture(t,async()=>waitFor.promise)
  const options={kind:'run',input:'abc'}
  const rows=Array.from({length:16},()=>runs.enqueue(spec.id,options))
  assert.throws(()=>runs.enqueue(spec.id,options))
  const job=runs.tick({})
  assert.equal(runs.tick({}),undefined)
  assert.equal(runs.show(rows[0].id).state,'running')
  runs.command('cancel',rows[0].id)
  runs.command('cancel',rows[1].id)
  waitFor.resolve('too late')
  await job
  for(const {id} of rows.slice(0,2)){
    assert.equal(runs.show(id).state,'cancelled')
    assert.equal(runs.show(id).done,0)
    assert.throws(()=>runs.command('resume',id))
  }
  await runs.tick({})
  assert.equal(runs.show(rows[2].id).state,'completed')
})

test('an older background trial cannot overwrite a new edit and cancellation survives shutdown',async t=>{
  const waitFor=Promise.withResolvers()
  const {studio,runs}=fixture(t,async()=>waitFor.promise)
  studio.row=()=>undefined
  studio.validateSave=()=>{}
  studio.save=()=>assert.fail('newer change overwritten')
  const trial=runs.enqueue(null,{kind:'save',spec})
  const running=runs.tick({})
  studio.row=()=>({manifest:'newer'})
  waitFor.resolve('result')
  await running
  assert.equal(runs.show(trial.id).state,'interrupted')
  assert.throws(()=>runs.command('resume',trial.id))
  const team=runs.enqueue(null,{kind:'team',tasks})
  runs.tick({})
  runs.command('cancel',team.id)
  await runs.close()
  assert.equal(runs.show(team.id).state,'cancelled')
  assert.equal(runs.active,false)
})

async function until(read,condition){
  for(let i=0;i<100;i++){
    const data=await read()
    if(condition(data))return data
    await wait(125)
  }
  assert.fail('background task did not reach expected state')
}

test('background CLI and IPC run isolated skill trials and expose progress without blocking the console',async t=>{
  const {run,home,init,calls,release}=await sandbox(t)
  await run([...init,'--auth','none'])
  await run(['start'])
  const command=(action,id,options)=>request(home,'studio',{action,id,options})
  const read=id=>()=>command('show',id)
  const trial=await run(['studio','enqueue','save'],{input:JSON.stringify(spec)})
  assert.equal(trial.state,'queued')
  await until(read(trial.id),r=>r.state==='completed')
  assert.equal((await command('list')).skills.find(s=>s.id===spec.id).enabled,false)
  await assert.rejects(command('enqueue',spec.id,{kind:'run',input:'text'}))
  await command('enable',spec.id)
  const {id}=await run(['studio','enqueue','run',spec.id,'hold-this-turn'])
  await until(read(id),r=>r.parts[0].state==='running')
  const team=await run(['studio','enqueue','team'],{input:JSON.stringify({tasks})})
  assert.equal((await command('list')).runs[0].id,id)
  assert.equal((await command('show',team.id)).state,'queued')
  assert.equal((await run(['chat','你有哪些插件？'])).control,'plugin')
  for(const action of ['show','enqueue','resume','cancel']){
    await assert.rejects(request(home,'studio',{action,id,remote:true}))
    const op=operation('studio',{action})
    assert.equal(op,'studio.'+action)
    for(const role of ['viewer','operator','owner'])assert.equal(permitted(role,op),false)
  }
  await run(['studio','cancel',id])
  release.resolve()
  await until(read(id),r=>r.state==='cancelled')
  const final=await until(read(team.id),r=>r.state==='completed')
  assert.equal(final.done,3)
  assert.ok(calls.every(c=>!c.tools.length))
  await run(['stop'])
  await run(['start'])
  assert.equal((await run(['studio','show',team.id])).parts.at(-1).result,final.parts.at(-1).result)
  assert.equal((await command('list')).jobs.length,0)
})
