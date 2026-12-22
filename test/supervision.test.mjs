// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {Tasks} from '../src/tasks.mjs'
import {Studio} from '../src/studio.mjs'
import {StudioRuns} from '../src/studio-runs.mjs'
import {Computer} from '../src/computer.mjs'
import {Fleet} from '../src/fleet.mjs'
import {Supervision} from '../src/supervision.mjs'
import {Dispatch} from '../src/dispatch.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {setTimeout as wait} from 'node:timers/promises'

const answer=(_,role,prompt)=>prompt.includes('【规划】')?
  JSON.stringify({steps:[{title:'分解',task:'列出明细',level:'simple',method:'检查'}],checks:['合计']}):
  prompt.includes('【复核】')?JSON.stringify({results:[{pass:true,note:'通过',quote:'第一部分'}]}):'第一部分'
function setup(t){
  const db=new DatabaseSync(':memory:')
  const tasks=new Tasks(db,{workspace:process.cwd(),providerId:'p'},()=>null,()=>null)
  const primary={providerId:'test',name:'test',model:'test'}
  const plugins=tasks.plugins={home:process.cwd(),models:{primary,current:()=>({source:primary}),
    refresh:async()=>{},prepare:async(_,s)=>s,profiles:[primary],supported:()=>true},
    destinations:()=>[],list:()=>[]}
  const studio=plugins.studio=new Studio(tasks,plugins)
  const pc=plugins.computer=new Computer(studio,{},false)
  const fleet=plugins.fleet=new Fleet(pc,()=>null)
  t.after(()=>{clearInterval(fleet.timer);db.close()})
  const sup=tasks.supervision=new Supervision(tasks,plugins)
  const {runs}=studio
  studio.ask=answer
  const goal=async()=>runs.command('submit',null,{ticket:(await runs.goal({input:'private draft',continuous:true},'main',true)).ticket})
  return {db,tasks,plugins,studio,pc,fleet,sup,runs,goal,primary}
}

test('journal follows canonical plans atomically, bounds history and cannot grant a second resume',async t=>{
  const {db,tasks,plugins,sup}=setup(t)
  const dispatch=new Dispatch(tasks)
  const make=()=>tasks.continuity.plans('add',null,['review','draft'])
  const {id}=make()
  assert.equal(sup.command('show',id).steps[0].state,'queued')
  const change=db.prepare('UPDATE plans SET state=? WHERE id=?')
  db.exec('BEGIN IMMEDIATE')
  change.run('running',id)
  assert.equal(sup.command('show',id).state,'running')
  db.exec('ROLLBACK')
  assert.deepEqual(sup.command('show',id).history.map(h=>h.state),['queued'])
  change.run('running',id)
  db.prepare("UPDATE plans SET results='[\"first\"]', state='interrupted' WHERE id=?").run(id)
  const row=sup.command('show',id.slice(0,8))
  assert.equal(row.done,1)
  assert.equal(row.steps[0].result,'first')
  assert.equal(row.canResume,true)
  assert.throws(()=>sup.command('resume',id.slice(0,8)))
  assert.throws(()=>sup.command('resume',id,{revision:row.revision-1}))
  assert.deepEqual(sup.summary(),{attention:1,stale:0})
  await assert.rejects(dispatch.command('resume',id,{}))
  assert.equal((await dispatch.command('resume',id,{confirm:true})).state,'queued')
  await assert.rejects(dispatch.command('resume',id,{confirm:true}))
  assert.deepEqual(tasks.continuity.plans('show',id).results,['first'])
  assert.deepEqual(sup.summary(),{attention:0,stale:0})
  assert.deepEqual(sup.summary(Date.now()+901000),{attention:1,stale:1})
  assert.equal(new Supervision(tasks,plugins).command('show',id).history.length,4)
  for(let i=0;i<100;i++)change.run(i%2?'running':'queued',id)
  assert.equal(sup.command('show',id).history.length,64)
  const other=new Supervision({...tasks,profile:'other'},plugins)
  assert.throws(()=>other.command('show',id))
  assert.equal(other.command('list').items.length,0)
  await dispatch.close()
})

test('session handoff never shares inputs or outputs and only responds to a relevant local request',async t=>{
  const {studio,db,runs,goal,sup}=setup(t)
  const {id}=await goal()
  await runs.tick({})
  const row=sup.command('show',id)
  assert.equal(row.state,'completed')
  assert.equal(row.done,3)
  assert.equal(row.budget,4)
  assert.equal(row.used,3)
  const compact=sup.context('继续上次的任务','main')
  assert.match(compact,/已完成/)
  assert.ok(compact.includes(id.slice(0,8)))
  assert.doesNotMatch(compact,/private|第一部分/)
  assert.equal(sup.context('继续上次的数据库迁移','main'),undefined)
  assert.equal(sup.context('继续上次的任务','another'),undefined)
  assert.equal(sup.context('继续上次的任务',undefined),undefined)
  assert.match(await studio.goalPrompt('查看工作交接','main'),/private draft/)
  assert.ok((await studio.goalPrompt('查看交接 '+id.slice(0,8),'main')).includes(id))
  assert.doesNotMatch(JSON.stringify(db.prepare('SELECT * FROM work_transitions').all()),/private|第一部分/)
})

test('preflight recovery for a pinned model yields to other work and survives a restart without redoing steps',async t=>{
  const {goal,studio,runs,plugins,sup,primary}=setup(t)
  const {id}=await goal()
  const asked=[]
  studio.ask=(...args)=>{
    asked.push(args[1])
    if(asked.length===1)plugins.models.profiles=[]
    return answer(...args)
  }
  await runs.tick({})
  const row=sup.command('show',id)
  assert.equal(row.state,'queued')
  assert.equal(row.done,1)
  assert.ok(row.retryAt>=row.at+14990)
  const restart=studio.runs=new StudioRuns(studio)
  assert.equal(restart.tick({}),undefined)
  assert.throws(()=>sup.command('resume',id))
  plugins.models.profiles=[primary]
  const b=await restart.goal({input:'unrelated'})
  await restart.tick({})
  assert.equal(restart.show(b.id).state,'completed')
  await restart.tick({},row.retryAt)
  assert.equal(restart.show(id).state,'completed')
  assert.equal(asked.filter(r=>r==='拆解目标').length,2)
  assert.equal(sup.command('show',id).used,3)
})

test('repeated preflight failures stop at the retry cap; a submitted call never retries automatically',async t=>{
  const {goal,runs,studio,plugins,sup,primary}=setup(t)
  const {id}=await goal()
  plugins.models.profiles=[]
  let now=Date.now()
  for(let i=1;i<=3;i++){
    await runs.tick({},now)
    const row=runs.read(id)
    assert.equal(row.request.retryCount,i)
    assert.equal(row.state,'queued')
    now=row.request.retryAt
  }
  await runs.tick({},now)
  assert.equal(sup.command('show',id).state,'interrupted')
  assert.equal(sup.command('show',id).used,0)
  plugins.models.profiles=[primary]
  let calls=0
  studio.ask=()=>{calls++;throw Error('no answer')}
  sup.command('resume',id)
  await runs.tick({})
  assert.equal(sup.command('show',id).state,'interrupted')
  assert.equal(runs.tick({}),undefined)
  assert.equal(calls,1)
  assert.equal(sup.command('show',id).used,1)
})

test('stalled model cancels through its controller and leaves an accountable interrupted checkpoint',async t=>{
  const {goal,runs,studio,sup}=setup(t)
  const {id}=await goal()
  const started=Promise.withResolvers()
  studio.ask=(_,role,prompt,signal)=>new Promise((ok,fail)=>{
    signal.addEventListener('abort',()=>fail(signal.reason),{once:true})
    started.resolve()
  })
  const executing=runs.tick({})
  await started.promise
  sup.tick()
  assert.equal(runs.read(id).state,'running')
  sup.tick(Date.now()+181000)
  await executing
  const row=sup.command('show',id)
  assert.equal(row.state,'interrupted')
  assert.match(row.reason,/三分钟/)
  assert.equal(row.used,1)
  assert.equal(runs.tick({}),undefined)
})

test('never recovers a previously dispatched action or exposes a desktop ticket through handoff',async t=>{
  const {db,studio,sup,pc,goal,fleet}=setup(t)
  const {id}=await goal()
  const p='eeeeeeeeeeeeeeee',f='bbbbbbbbbbbbbbbb'
  pc.save({id:p,requirements:['calculate'],calls:2,limit:5,events:[],target:'private'},'dispatch')
  fleet.put('job',{id:f,kind:'transfer',updated:Date.now(),state:'uncertain',calls:0,lease:'private',output:'private',input:'private',name:'test'})
  db.prepare("UPDATE studio_runs SET state='tool_running' WHERE id=?").run(id)
  studio.runs=new StudioRuns(studio)
  studio.plugins.computer=new Computer(studio,{},false)
  assert.equal(sup.command('list').attention,3)
  for(const k of [id,p,f]){
    const row=sup.command('show',k)
    assert.equal(row.state,'uncertain')
    assert.equal(row.canResume,false)
    assert.throws(()=>sup.command('resume',k))
    if(k!==id)assert.doesNotMatch(JSON.stringify(row),/private/)
  }
  assert.equal(studio.runs.tick({}),undefined)
})

test('isolated daemon keeps an interrupted handoff through restore, rejects remote access and resumes locally',async t=>{
  let first=true
  const {run,init,home,calls}=await sandbox(t,(_,prompt)=>{
    const content=first?'invalid first plan':answer(null,null,prompt)
    first=false
    return {role:'assistant',content}
  })
  await run([...init,'--auth','none'])
  await run(['start'])
  const {id}=await run(['studio','goal','prepare handoff'])
  const settle=async state=>{
    let row
    for(let i=0;i<90;i++){
      row=await request(home,'dispatch',{action:'show',id})
      if(row.state===state)return row
      await wait(125)
    }
    assert.fail(row?.state)
  }
  const before=await settle('interrupted')
  assert.equal(before.canResume,true)
  assert.equal(before.used,1)
  await assert.rejects(request(home,'dispatch',{action:'show',id,remote:true}))
  const backup=await run(['backup','create'])
  await run(['stop'])
  await run(['backup','restore',backup.id,'--confirm'])
  await run(['start'])
  const restored=await run(['dispatch','show',id])
  assert.equal(restored.state,'interrupted')
  assert.deepEqual(restored.history,before.history)
  assert.equal(calls.length,1)
  await run(['dispatch','resume',id],{fail:true})
  await run(['dispatch','resume',id,'--confirm'])
  const result=await settle('completed')
  assert.equal(result.done,3)
  assert.equal(result.used,4)
  assert.equal(calls.length,4)
  assert.equal((await run(['dispatch','list'])).work.items[0].id,id)
})
