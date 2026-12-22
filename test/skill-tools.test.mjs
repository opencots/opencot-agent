// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {mkdtempSync,mkdirSync,writeFileSync,realpathSync,rmSync,existsSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {join,dirname} from 'node:path'
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as delay} from 'node:timers/promises'
import {request} from '../src/ipc.mjs'
import {sandbox} from './fixture.mjs'
import {Tasks} from '../src/tasks.mjs'
import {Supervision} from '../src/supervision.mjs'
import {Dispatch} from '../src/dispatch.mjs'
import {sha} from '../src/workflow-proof.mjs'
import {compareShapes,strengthen} from '../src/skill-fixture.mjs'
import {toolShape} from '../src/skill-tools.mjs'

const raw='personalField\n12.20\n'
const plan=(i,strict=false)=>({title:'personalTitle',limit:5,steps:[
  {id:'personala',op:'file',path:'personal.csv',...(strict?{sha256:sha(raw)}:{})},
  {id:'total',op:'sum',after:['personala'],column:'personalField',...(strict?{expected:'12.20'}:{})},
  {id:'out',op:'write',path:'personal'+i+'.json',after:['total']}
]})
function setup(t){
  const root=realpathSync.native(mkdtempSync(join(tmpdir(),'oc-tool-')))
  const home=join(root,'private')
  mkdirSync(home)
  const db=new DatabaseSync(':memory:')
  const tasks=new Tasks(db,{workspace:root,providerId:'p'},()=>null,()=>null)
  const plugins=tasks.plugins={home}
  const dispatch=tasks.dispatch=new Dispatch(tasks)
  tasks.supervision=new Supervision(tasks,plugins)
  const flow=tasks.workflows,school=dispatch.toolSkills
  writeFileSync(join(root,'personal.csv'),raw)
  t.after(async()=>{
    await flow.close()
    await dispatch.close()
    db.close()
    if(dirname(root)===realpathSync.native(tmpdir()))rmSync(root,{recursive:true,force:true,maxRetries:5,retryDelay:100})
  })
  const finish=async(id,approve=true)=>{
    for(let i=0;i<15;i++){
      flow.tick()
      await Promise.all(flow.running)
      const v=flow.view(id)
      if(['completed','failed','needs_review'].includes(v.state)||!approve&&v.state==='approval'){
        await Promise.all(dispatch.background)
        return v
      }
      if(v.state==='approval'){
        const n=v.steps.find(x=>x.ticket)
        flow.command('approve',id,{confirm:true,step:n.id,ticket:n.ticket,revision:v.updated})
        await Promise.all(flow.running)
      }
    }
    assert.fail(flow.view(id).state)
  }
  const seed=async i=>{
    const {id}=flow.create(plan(i))
    assert.equal((await finish(id)).state,'completed')
    return id
  }
  const act=(op,v,o={})=>school.command(op,v?.id,{confirm:true,revision:v?.revision,...o})
  return {db,root,flow,school,seed,finish,act,dispatch}
}

test('learn from three verified runs, preserve gates, compare versions, measure and roll back',async t=>{
  const {db,root,flow,school,seed,finish,act,dispatch}=setup(t)
  const old=flow.create(plan(0))
  assert.throws(()=>school.command('enable'))
  assert.equal((await dispatch.command('tool-skill-enable',null,{confirm:true})).enabled,true)
  await finish(old.id)
  assert.equal(school.list().items.length,0)
  const id=await seed(1)
  school.observe(flow.read(id))
  assert.equal(school.list().items[0]?.observed,1)
  await seed(2)
  await seed(3)
  const show=()=>school.command('show',school.list().items[0].id)
  const v=show()
  assert.equal(v.canAdopt,true,school.problem)
  assert.deepEqual(v.trial.suggestion.added,['modified','mismatch'])
  assert.doesNotMatch(JSON.stringify(v)+db.prepare('SELECT body FROM tool_skills').get().body,/personal|12\.20/)
  const one=act('adopt',v)
  assert.equal(one.active,1)
  assert.throws(()=>act('adopt',v))
  assert.throws(()=>act('preview',one,{spec:one.template}))
  assert.throws(()=>act('preview',one,{spec:{...plan(4),limit:6}}))
  assert.throws(()=>act('preview',one,{spec:plan(4,true)}))
  const {ticket}=act('preview',one,{spec:plan(4)})
  const run=act('start',one,{ticket})
  assert.throws(()=>act('start',one,{ticket}))
  assert.equal((await finish(run.id,false)).state,'approval')
  assert.equal(existsSync(join(root,'personal4.json')),false)
  assert.equal((await finish(run.id)).state,'completed')
  assert.equal(show().stats[0].rate,1)
  const stronger=await act('test',one,{mode:'strict'})
  assert.equal(stronger.trial.comparison.passed,true)
  const two=act('adopt',stronger)
  assert.equal(two.active,2)
  assert.throws(()=>act('preview',two,{spec:plan(5)}))
  writeFileSync(join(root,'personal.csv'),raw+' ')
  for(let i=5;i<8;i++){
    const preview=act('preview',two,{spec:plan(i,true)})
    const {id}=act('start',two,{ticket:preview.ticket})
    assert.equal((await finish(id)).state,'failed')
  }
  assert.equal(show().rollbackSuggested,true)
  const weaker=await act('test',two,{mode:'observed'})
  assert.ok(weaker.trial.comparison.regressions.includes('modified'))
  assert.ok(weaker.trial.comparison.regressions.includes('mismatch'))
  assert.equal(weaker.canAdopt,false)
  assert.throws(()=>act('adopt',weaker))
  const pending=act('preview',weaker,{spec:plan(8,true)})
  const back=act('rollback',weaker)
  assert.equal(back.active,1)
  assert.throws(()=>act('start',back,{ticket:pending.ticket}))
  assert.equal(act('disable').items.length,1)
  act('forget',back)
  assert.equal(school.list().items.length,0)
  assert.equal(flow.view(id).state,'completed')
})

test('unenrollment clears drafts, modified origins and unsupported side effects are not accepted',async t=>{
  const {school,seed,act,flow}=setup(t)
  act('enable')
  const id=await seed(1)
  await seed(2)
  await seed(3)
  const v=school.list().items[0]
  const r=flow.read(id)
  r.nodes[0].trace.receiptHash=sha('changed')
  flow.save(r)
  assert.throws(()=>act('adopt',v))
  assert.equal(act('disable').items.length,0)
  assert.throws(()=>toolShape({title:'a',steps:[{id:'a',op:'browser',args:{url:'https://example.org',
    steps:[{action:'download',value:'https://other.example.org/file'}]}}]}))
  assert.throws(()=>toolShape({title:'a',steps:[{id:'a',op:'runtime'}]}))
})

test('project-bound samples and forgotten in-flight replays cannot seed a skill',async t=>{
  const {act,school,flow,db,dispatch,finish,seed}=setup(t)
  act('enable')
  const {id}=flow.create(plan(0))
  db.prepare('INSERT INTO project_links VALUES(?,?,?,?,?,?,?)').run(dispatch.profile,'project',id,0,0,null,null)
  await finish(id)
  assert.equal(school.list().items.length,0)
  for(let i=1;i<=3;i++)await seed(i)
  const active=act('adopt',school.list().items[0])
  const first=act('preview',active,{spec:plan(4)})
  const second=act('preview',active,{spec:plan(5)})
  assert.throws(()=>act('start',active,{ticket:first.ticket}))
  const replay=act('start',active,{ticket:second.ticket})
  act('forget',active)
  assert.equal((await finish(replay.id)).state,'completed')
  assert.equal(school.list().items.length,0)
})

test('offline deck exercises download, command, release, report and notification without real transports',async()=>{
  const shape=[{op:'browser',after:[]},{op:'sum',after:[0]},{op:'write',after:[1]},{op:'notify',after:[2]}]
  for(const steps of [shape,[{op:'command',artifact:true,after:[]}],[{op:'release',assets:2,after:[]}]]){
    const report=await compareShapes(strengthen(steps),steps,6)
    assert.equal(report.passed,true,JSON.stringify(report))
  }
})
test('daemon CLI: restore keeps adopted structure, withdraws enrollment and old tickets',{timeout:90000},async t=>{
  const {home,run,init,calls}=await sandbox(t)
  const workspace=join(realpathSync.native(dirname(home)),'data')
  mkdirSync(workspace)
  writeFileSync(join(workspace,'personal.csv'),raw)
  await run([...init,'--auth','none','--workspace',workspace])
  await run(['start'])
  const cli=(...args)=>run(['tool-skill',...args])
  const send=(action,id,options)=>request(home,'dispatch',{action,id,options})
  const create=spec=>send('flow-create',null,{confirm:true,spec})
  const spec=plan(1)
  spec.steps.pop()
  await cli('enable','--confirm')
  for(let i=0;i<3;i++)await create(spec)
  for(let i=0;i<100;i++){
    if((await send('tool-skill-list')).items[0]?.tested)break
    await delay(160)
  }
  const [first]=(await cli('list')).items
  assert.equal(first.tested,true)
  const {id,revision}=await cli('adopt',first.id,first.revision,'--confirm')
  const test=await cli('test',id,revision,'strict','--confirm')
  assert.equal(test.canAdopt,true)
  await create({...spec,steps:[spec.steps[0]]})
  const preview=()=>run(['tool-skill','preview',id,test.revision,'--confirm'],{input:JSON.stringify(spec)})
  const {ticket}=await preview()
  for(let i=0;i<60;i++){
    if((await send('tool-skill-list')).items.length===2)break
    await delay(160)
  }
  assert.equal((await cli('list')).items.length,2)
  const backup=await run(['backup','create'])
  await run(['stop'])
  await run(['backup','restore',backup.id,'--confirm'])
  await run(['start'])
  const restored=await cli('list')
  assert.equal(restored.enabled,false)
  assert.equal(restored.items.length,1)
  assert.equal(restored.items[0].active,1)
  assert.equal(restored.items[0].tested,false)
  await run(['tool-skill','start',id,test.revision,ticket,'--confirm'],{fail:true})
  assert.equal(calls.length,0)
})
