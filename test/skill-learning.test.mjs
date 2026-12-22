// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {mkdtemp,realpath,rm,writeFile} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {Studio} from '../src/studio.mjs'
import {Tasks} from '../src/tasks.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {setTimeout as wait} from 'node:timers/promises'
import {operation,permitted} from '../src/web-access.mjs'

const hour=3600000
const approved={confirm:true}
function fixture(t,workspace=process.cwd()){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const tasks=new Tasks(db,{workspace,providerId:'p'},()=>null,()=>null)
  const primary={providerId:'p',name:'primary',model:'test'}
  const calls=[]
  const core={call:async(method,{after})=>{assert.equal(method,'schedule.next');return {next:after+hour}}}
  const plugins={models:{primary,supported:s=>s===primary,prepare:async()=>primary,refresh:async()=>{}},list:()=>[]}
  const studio=new Studio(tasks,plugins)
  studio.ask=async(_,name,prompt,signal,selection)=>{
    if(selection)assert.equal(selection,primary)
    calls.push(prompt)
    return 'finished '+calls.length
  }
  const invoke=(action,id,options)=>studio.command(core,action,id,options)
  const gather=async()=>{
    await invoke('offer',null,{...approved,enabled:true})
    for(let i=0;i<3;i++)studio.observe('main','请整理项目周报 发到飞书 '+i,'ignored')
    const [suggestion]=(await invoke('learning')).suggestions
    return invoke('workflow',suggestion.id)
  }
  const trial=async flow=>{
    const {id}=await invoke('trial',flow.id,{...approved,spec:flow.spec,revision:flow.revision})
    await studio.runs.tick(core)
    return invoke('show',id)
  }
  const adopt=async row=>invoke('adoptTrial',row.id,{...approved,ticket:row.outcome.ticket})
  return {db,studio,tasks,core,calls,plugins,gather,invoke,trial,adopt}
}

test('task families are opt-in, scoped, local-only, and never reuse raw owner text or agent replies as instructions',async t=>{
  const {studio,db,invoke,calls}=fixture(t)
  const collect=()=>studio.observe('main','帮我整理本周周报，发送飞书 PrivateName','翻译机密材料')
  for(let i=0;i<3;i++)collect()
  assert.equal((await invoke('learning')).suggestions.length,0)
  await assert.rejects(invoke('offer',null,{enabled:true}))
  await invoke('offer',null,{enabled:true,...approved})
  for(let i=0;i<4;i++)studio.observe('main','请翻译密码 abc','answer')
  assert.equal(collect(),undefined)
  assert.equal(collect(),undefined)
  assert.match(collect(),/技能建议/)
  assert.equal(collect(),undefined)
  const {suggestions}=await invoke('learning')
  assert.equal(suggestions.length,1)
  assert.equal(suggestions[0].seen,4)
  const flow=await invoke('workflow',suggestions[0].id)
  assert.deepEqual(flow.channels,[{id:'feishu',ready:false}])
  assert.doesNotMatch(JSON.stringify(flow),/PrivateName|机密材料/)
  assert.doesNotMatch(JSON.stringify(db.prepare('SELECT * FROM skill_patterns').all()),/PrivateName|机密材料/)
  assert.equal((await invoke('attention')).count,1)
  assert.match(await studio.goalPrompt('有哪些技能建议？','main'),/4 次/)
  assert.equal(calls.length,0)
  await invoke('ignoreFlow',flow.id,approved)
  for(let i=0;i<4;i++)collect()
  await assert.rejects(invoke('workflow',flow.id))
  await invoke('offer',null,{enabled:false,...approved})
  assert.equal(db.prepare('SELECT count(*) n FROM skill_patterns').get().n,0)
})

test('trial is inert until explicit adoption, no scripts, stale reviews, credential inputs or repeat approvals',async t=>{
  const {studio,invoke,calls,gather,trial,adopt}=fixture(t)
  const flow=await gather()
  await assert.rejects(invoke('trial',flow.id,{...flow}))
  for(const extra of [{script:'node extra.js'},{example:'token=redacted'},{steps:['{{input}}']},{version:'9.9.9'}]){
    await assert.rejects(invoke('trial',flow.id,{...flow,...approved,spec:{...flow.spec,...extra}}))
  }
  await assert.rejects(invoke('trial',flow.id,{...flow,...approved,revision:'old'}))
  const r=await trial(flow)
  assert.equal(r.state,'completed')
  assert.equal(r.kind,'trial')
  assert.equal(calls.length,2)
  assert.ok(calls[1].includes('finished 1'))
  assert.ok(r.outcome.ticket)
  assert.equal(studio.row(flow.spec.id),undefined)
  await assert.rejects(invoke('adoptTrial',r.id,{ticket:'bad',...approved}))
  const result=await adopt(r)
  assert.equal(result.enabled,false)
  await assert.rejects(adopt(r))
  const saved=studio.row(result.id)
  assert.deepEqual(JSON.parse(saved.manifest),flow.spec)
  assert.equal(saved.enabled,0)
  await invoke('feedback',r.id,{...approved,helpful:false})
  const info=await invoke('learning')
  assert.deepEqual(info.suggestions,[])
  assert.equal(info.reports[0].votes,1)
  assert.equal(info.reports[0].helpful,0)
  await invoke('offer',null,{...approved,enabled:false})
  const update=await gather()
  assert.equal(update.spec.version,'1.0.1')
  await adopt(await trial(update))
  await invoke('rollback',result.id)
  assert.deepEqual(JSON.parse(studio.row(result.id).manifest),flow.spec)
  assert.equal(studio.row(result.id).enabled,0)
})

test('trial grants are invalidated when disabled or restored; model drift and changed schedules do not run',async t=>{
  const {studio,db,plugins,core,invoke,calls,gather,trial,adopt}=fixture(t)
  const flow=await gather()
  const row=await trial(flow)
  db.exec('DELETE FROM skill_trials')
  await assert.rejects(adopt(row))
  const grant=await invoke('trial',flow.id,{...flow,...approved})
  await invoke('offer',null,{...approved,enabled:false})
  await studio.runs.tick(core)
  assert.equal((await invoke('show',grant.id)).state,'interrupted')
  assert.equal(calls.length,2)
  const next=await gather()
  const drift=await invoke('trial',next.id,{...next,...approved})
  plugins.models.primary.model='changed'
  await studio.runs.tick(core)
  assert.equal((await invoke('show',drift.id)).state,'interrupted')
  assert.equal(calls.length,2)
})

test('two different poor results can propose a new version, but only a reviewed second trial can install it',async t=>{
  const {studio,core,gather,invoke,trial,adopt}=fixture(t)
  const flow=await gather()
  const {id}=await adopt(await trial(flow))
  await invoke('enable',id)
  for(let i=0;i<2;i++){
    const run=await invoke('enqueue',id,{kind:'run',input:'材料 '+i})
    await studio.runs.tick(core)
    for(let vote=0;vote<2;vote++)await invoke('feedback',run.id,{...approved,helpful:false})
    assert.equal((await invoke('learning')).suggestions.length,i)
  }
  const revision=await invoke('workflow',flow.id)
  assert.equal(revision.revise,true)
  assert.deepEqual(revision.spec.steps.slice(0,-1),flow.spec.steps)
  const result=await trial(revision)
  assert.equal(studio.row(id).enabled,1)
  assert.equal((await adopt(result)).version,'1.0.1')
  assert.equal(studio.row(id).enabled,0)
  await invoke('rollback',id)
  assert.equal(JSON.parse(studio.row(id).manifest).version,'1.0.0')
})

test('scheduled skills check pins, cap calls, suppress duplicate ticks and stop on disable',async t=>{
  const {studio,core,invoke,calls,gather,trial,adopt}=fixture(t)
  const {id,version}=await adopt(await trial(await gather()))
  const rule={cron:'0 * * * *',zone:'UTC',rounds:3,input:'report {{date}}',version}
  const schedule=o=>invoke('routine',id,{...rule,...approved,...o})
  await assert.rejects(schedule({}))
  await invoke('enable',id)
  for(const extra of [{confirm:false},{rounds:13},{version:'2.0.0'},{review:'old'},{file:'f'},{model:{model:'other'}}]){
    await assert.rejects(schedule(extra))
  }
  const routine=await schedule({})
  await assert.rejects(schedule({}))
  assert.equal(routine.maxCalls,6)
  await studio.runs.tick(core,routine.due)
  await studio.runs.tick(core,routine.due)
  assert.equal(calls.length,4)
  assert.match(calls[2],/report \d{4}-\d\d-\d\d/)
  await studio.runs.tick(core,routine.due+hour+60001)
  assert.equal(calls.length,4)
  await invoke('disable',id)
  await invoke('enable',id)
  await studio.runs.tick(core,routine.due+2*hour)
  assert.equal(calls.length,4)
  const [r]=(await invoke('learning')).routines
  assert.equal(r.state,'paused')
  assert.equal(r.issued,1)
  await invoke('stopRoutine',routine.id,approved)
  await assert.rejects(invoke('stopRoutine',routine.id,approved))
})

test('scheduled file must be explicit and remains filtered at every occurrence',async t=>{
  // Match profile.checkWorkspace even when macOS gives us an alias of /private/var.
  const root=await realpath(await mkdtemp(join(tmpdir(),'opencot-skill-')))
  t.after(()=>rm(root,{recursive:true,force:true}))
  const {studio,core,invoke,calls,gather,trial,adopt}=fixture(t,root)
  const {id,version}=await adopt(await trial(await gather()))
  await invoke('enable',id)
  const schedule=file=>invoke('routine',id,{...approved,version,file,cron:'0 * * * *',zone:'UTC',rounds:3})
  await assert.rejects(schedule('../report.md'))
  const path=join(root,'report.md')
  await writeFile(path,'original')
  const run=await schedule('report.md')
  await writeFile(path,'fresh material')
  await studio.runs.tick(core,run.due)
  assert.match(calls[2],/fresh material/)
  await writeFile(path,'password=redacted')
  await studio.runs.tick(core,run.due+hour)
  assert.equal(calls.length,4)
  assert.equal((await invoke('learning')).routines[0].state,'paused')
})

test('owner CLI with isolated daemon handles discovery, trial, adoption, scheduling and backup revocation',{timeout:90000},async t=>{
  const {home,run,init,calls}=await sandbox(t)
  await run([...init,'--auth','none'])
  await run(['start'])
  const submit=(action,id,options)=>run(['studio',action,...(id?[id]:[]),'--confirm'],{input:JSON.stringify(options)})
  for(const action of ['learning','workflow','offer','ignoreFlow','trial','feedback','adoptTrial','routine','stopRoutine']){
    const op=operation('studio',{action})
    assert.equal(op,'studio.'+action)
    for(const role of ['viewer','operator','owner'])assert.equal(permitted(role,op),false)
    await assert.rejects(request(home,'studio',{action,remote:true}))
  }
  assert.equal((await run(['studio','learning'])).enabled,false)
  await submit('offer',null,{enabled:true})
  for(let i=0;i<3;i++)await run(['chat','请整理项目周报 '+i])
  const {suggestions}=await run(['studio','learning'])
  assert.equal(suggestions.length,1)
  const flow=await run(['studio','workflow',suggestions[0].id])
  assert.equal(calls.length,3)
  const job=await submit('trial',flow.id,{revision:flow.revision,spec:flow.spec})
  let row
  for(let i=0;i<100;i++){
    row=await request(home,'studio',{action:'show',id:job.id})
    if(row.state==='completed')break
    await wait(125)
  }
  assert.equal(row.state,'completed')
  const {id,version}=await submit('adoptTrial',job.id,{ticket:row.outcome.ticket})
  assert.equal(calls.length,5)
  await run(['studio','enable',id])
  await submit('routine',id,{version,rounds:3,input:'例行整理 {{date}}',cron:'0 9 * * 5',zone:'Asia/Shanghai'})
  const backup=await run(['backup','create'])
  await run(['stop'])
  await run(['backup','restore',backup.id,'--confirm'])
  await run(['start'])
  const restored=await run(['studio','learning'])
  assert.equal(restored.enabled,false)
  assert.equal(restored.routines[0].state,'paused')
  assert.equal(calls.length,5)
})
