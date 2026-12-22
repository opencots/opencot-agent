// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as wait} from 'node:timers/promises'
import {StudioRuns} from '../src/studio-runs.mjs'
import {operation,permitted} from '../src/web-access.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'

const plan=(levels=['simple'])=>JSON.stringify({skillName:'周报编写',steps:levels.map((level,i)=>({
  title:'任务'+i,task:'完成任务'+i,level,method:'按进度、风险和后续计划整理'})),checks:['覆盖全部事项']})
const review=(pass,quote='稿')=>JSON.stringify({results:[{pass,quote,note:pass?'已覆盖':'遗漏计划'}],lesson:'逐项核对时间和负责人'})
function setup(t,respond){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const profiles=['base','expert','backup'].map(name=>({providerId:'provider-'+name,baseUrl:'http://localhost:3333',
    model:'model-'+name,name,auth:'none',slot:'DO-NOT-STORE'}))
  const models={profiles,primary:profiles[0],refresh:async()=>{},supported:()=>true,
    prepare:async(_,source)=>source,current:()=>({source:profiles[0]})}
  const calls=[]
  const studio={profile:'owner',db,jobs:0,plugins:{models},ask:async(core,role,prompt,signal,route)=>{
    calls.push({role,model:route.name,prompt})
    return respond(prompt,calls.length,route,signal)
  }}
  const runs=new StudioRuns(studio)
  return {db,studio,runs,models,calls}
}

test('role routing, one corrective pass, separate review and a reusable draft without raw answers',async t=>{
  const {runs,calls,db}=setup(t,(prompt,n)=>[plan(['simple','complex']),'私有过程','初稿',review(false),'修订稿',review(true)][n-1])
  const {id}=await runs.goal({input:'仅供本次使用的特定资料',expert:'expert',fallback:'backup'})
  await runs.tick({})
  const r=runs.show(id)
  assert.equal(r.state,'completed')
  assert.equal(r.answer,'修订稿')
  assert.equal(r.done,6)
  assert.deepEqual(calls.map(c=>c.model),['expert','base','expert','expert','expert','expert'])
  assert.match(calls[2].prompt,/私有过程/)
  assert.match(calls[4].prompt,/遗漏计划/)
  assert.match(calls[5].prompt,/修订稿/)
  const draft=runs.command('draft',id)
  assert.equal(draft.steps.length,3)
  assert.match(draft.steps.at(-1),/逐项核对/)
  assert.doesNotMatch(JSON.stringify(draft),/私有过程|特定资料|修订稿/)
  assert.doesNotMatch(db.prepare('SELECT request FROM studio_runs').get().request,/DO-NOT-STORE|localhost:3333/)
})

test('fallback and invalid plan both count, restart and explicit top-up do not replay successful calls',async t=>{
  const {runs,studio,calls}=setup(t,(prompt,n)=>{
    if(n===1)return '{"steps":[]}'
    return [null,plan(),'初稿',review(true)][n-1]
  })
  const {id}=await runs.goal({input:'写周报',fallback:'backup',limit:3})
  await runs.tick({})
  const r=runs.show(id)
  assert.equal(r.state,'interrupted')
  assert.match(r.reason,/上限/)
  assert.equal(r.done,2)
  assert.deepEqual(r.calls.map(c=>c.status),['failed','completed','completed'])
  assert.equal(r.calls[1].fallback,true)
  const restarted=new StudioRuns(studio)
  assert.throws(()=>restarted.command('resume',id))
  assert.throws(()=>restarted.command('resume',id,{extra:100}))
  restarted.command('resume',id,{extra:1})
  await restarted.tick({})
  assert.equal(restarted.show(id).state,'completed')
  assert.equal(restarted.show(id).answer,'初稿')
  assert.deepEqual(calls.map(c=>c.model),['base','backup','base','base'])
})

test('no implicit fallback, no new endpoints or silent route drift, no skill from a failed check',async t=>{
  const {runs,models,calls}=setup(t,(prompt,n)=>[plan(),'初稿',review(false),'修订稿',review(false)][n-1])
  await assert.rejects(runs.goal({input:'x',main:'not-in-catalog'}))
  await assert.rejects(runs.goal({input:'x',main:'base',pins:{main:'outdated'}}))
  await assert.rejects(runs.goal({input:'x',limit:11}))
  const {id}=await runs.goal({input:'x'})
  await runs.tick({})
  assert.equal(calls.length,5)
  assert.equal(runs.show(id).state,'needs_review')
  assert.throws(()=>runs.command('draft',id))
  assert.throws(()=>runs.command('resume',id))
  const drift=await runs.goal({input:'y'})
  models.profiles[0].providerId='replacement'
  await runs.tick({})
  assert.equal(calls.length,5)
  assert.equal(runs.show(drift.id).state,'interrupted')
  assert.match(runs.show(drift.id).reason,/模型/)
})

test('malformed review and cancelled model call cannot pass or start an unauthorized repair',async t=>{
  const gate=Promise.withResolvers(),started=Promise.withResolvers()
  const {runs,calls}=setup(t,async(prompt,n)=>{
    if(n===1)return plan()
    if(n===2)return '初稿'
    if(n===3)return '{"results":[]}'
    started.resolve()
    return gate.promise
  })
  const {id}=await runs.goal({input:'样例'})
  await runs.tick({})
  assert.equal(runs.show(id).state,'interrupted')
  assert.match(runs.show(id).reason,/复核/)
  runs.command('resume',id)
  const run=runs.tick({})
  await started.promise
  runs.command('cancel',id)
  gate.resolve(review(true))
  await run
  assert.equal(calls.length,4)
  assert.equal(runs.show(id).state,'cancelled')
  assert.throws(()=>runs.command('draft',id))
})

test('learned skill is opt-in, checked again at dispatch and never sends its old trial example',async t=>{
  const {runs,studio,calls}=setup(t,(_,n)=>[plan(),'新成品',review(true,'新成品')][n-1])
  const spec={id:'test-draft',name:'参考技能',description:'检查报告',version:'1.0.0',steps:['按清单复核 {{input}}'],example:'旧样例数据'}
  const row={enabled:0,manifest:JSON.stringify(spec)}
  studio.row=()=>row
  const options={input:'本次材料',reference:spec.id}
  await assert.rejects(runs.goal(options))
  row.enabled=1
  await assert.rejects(runs.goal({...options,referenceReview:'stale'}))
  const {id}=await runs.goal({...options,referenceReview:row.manifest})
  row.enabled=0
  await runs.tick({})
  assert.equal(calls.length,0)
  assert.equal(runs.show(id).state,'interrupted')
  row.enabled=1
  runs.command('resume',id)
  await runs.tick({})
  assert.match(calls[0].prompt,/按清单复核/)
  assert.doesNotMatch(calls[0].prompt,/旧样例数据/)
  assert.equal(runs.show(id).reference,'参考技能')
  assert.equal(runs.show(id).state,'completed')
})

test('failure on selected route only uses an explicit backup, and secret-looking methods block draft export',async t=>{
  const {runs,calls}=setup(t,(prompt,n)=>{
    if(n===1)throw Error('opaque provider error')
    return [null,plan().replace('按进度、风险和后续计划整理','提取密码'),'交付稿',review(true)][n-1]
  })
  const {id}=await runs.goal({input:'测试目标',fallback:'backup'})
  await runs.tick({})
  assert.deepEqual(calls.map(c=>c.model),['base','backup','base','base'])
  assert.equal(runs.show(id).state,'completed')
  assert.throws(()=>runs.command('draft',id),/敏感/)
  assert.doesNotMatch(JSON.stringify(runs.show(id)),/opaque provider error/)
})

test('isolated kernel uses the chosen chat model without changing other sessions or enabling tools',async t=>{
  const {home,run,init,calls}=await sandbox(t,(_,prompt)=>({role:'assistant',content:
    prompt.includes('【规划】')?plan():prompt.includes('【复核】')?review(true):'周报定稿'}))
  await run([...init,'--auth','none'])
  await run(['models','add','expert','--model','expert-model','--base-url',init[2],'--auth','none'])
  await run(['start'])
  const studio=(action,id,options)=>request(home,'studio',{action,id,options})
  const waitFor=async id=>{
    for(let i=0;i<100;i++){
      const r=await studio('show',id)
      if(!['queued','running'].includes(r.state))return r
      await wait(120)
    }
    assert.fail('no result')
  }
  for(const action of ['models','goal','draft']){
    const op=operation('studio',{action})
    assert.equal(op,'studio.'+action)
    for(const role of ['owner','operator','viewer'])assert.equal(permitted(role,op),false)
    await assert.rejects(request(home,'studio',{action,remote:true}))
  }
  const begin=await run(['studio','goal'],{input:JSON.stringify({input:'按进度整理',expert:'expert'})})
  const result=await waitFor(begin.id)
  assert.equal(result.state,'completed',JSON.stringify(result))
  assert.deepEqual(calls.map(c=>c.model),['expert-model','test-model','expert-model'])
  const chat=prompt=>run(['chat','--session','chosen',prompt])
  await chat('/model use expert')
  const msg=await chat('/goal 撰写本周进度')
  assert.equal(msg.control,'goal')
  const id=msg.reply.match(/\/goal show ([0-9a-f-]+)/)[1]
  const r=await waitFor(id)
  assert.equal(r.answer,'周报定稿')
  assert.ok(calls.slice(3).every(c=>c.model==='expert-model'))
  assert.ok(calls.every(c=>!c.tools.length))
  assert.match((await chat('/goal show '+id)).reply,/周报定稿/)
  const draft=await run(['studio','draft',id])
  assert.match(draft.steps[0],/\{\{input\}\}/)
  assert.equal((await studio('list')).skills.some(s=>s.id===draft.id),false)
  await run(['chat','普通问题'])
  assert.equal(calls.at(-1).model,'test-model')
})
