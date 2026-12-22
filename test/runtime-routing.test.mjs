// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createHash} from 'node:crypto'
import {readFile,realpath,writeFile} from 'node:fs/promises'
import {join,dirname} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {compile} from '../src/workflow-spec.mjs'

const digest=b=>createHash('sha256').update(b).digest('hex')
const json=x=>({input:JSON.stringify(x)})
const native={planner:'native',executor:'native',assessor:'native'}
const plan={steps:[{title:'核对',task:'output CHECKED',level:'simple',method:'逐条核对'}],checks:['有结果']}
const verified={results:[{pass:true,note:'已核对',quote:'CHECKED'}]}
const docker=process.env.OPENCOT_TEST_DOCKER,image=process.env.OPENCOT_TEST_IMAGE
async function done(run,id,type='studio'){
  for(let i=0;i<80;i++){
    const v=await run([type,'show',id])
    if(!['queued','running'].includes(v.state))return v
    await wait(180)
  }
  assert.fail('run still active')
}

test('owner pause holds the journal, stale or used handoff permits cannot run or change the budget',{timeout:75000},async t=>{
  const {run,init,home,blocked,release,calls}=await sandbox(t,(_,prompt)=>({role:'assistant',
    content:prompt.includes('【规划】')?JSON.stringify(plan):prompt.includes('【复核】')?JSON.stringify(verified):'CHECKED'}))
  await run(init);await run(['start'])
  const {id}=await run(['studio','goal'],json({input:'hold-this-turn',limit:5}))
  await blocked.promise
  const pause=run(['runtime','pause',id,'--confirm'])
  t.after(()=>release.resolve())
  assert.equal((await pause).state,'interrupted')
  release.resolve()
  const get=()=>run(['runtime','route',id],json({engines:native}))
  const p=await get(),other=await get()
  assert.equal(p.used,1)
  assert.equal(p.materials.目标,'hold-this-turn')
  assert.equal(p.limit,5)
  await assert.rejects(request(home,'runtime',{action:'switch',id,options:{confirm:true,ticket:p.ticket},remote:true}))
  const change=ticket=>['runtime','switch',id,ticket,'--confirm']
  assert.equal((await run(change(p.ticket))).remaining,4)
  await run(change(p.ticket),{fail:true});await run(change(other.ticket),{fail:true})
  assert.equal(calls.length,1)
  await run(['studio','resume',id])
  const result=await done(run,id)
  assert.equal(result.state,'completed',result.reason)
  assert.equal(result.calls.length,4)
  assert.equal(result.calls[0].status,'cancelled')
  assert.equal(result.switches.length,1)
  assert.equal(result.limit,5)
  await run(['runtime','route',id],{...json({engines:native}),fail:true})
})

test('isolated dialogs fence conversations, stale previews, restart, and tool access',{timeout:60000},async t=>{
  const {run,init,calls}=await sandbox(t)
  await run(init);await run(['start'])
  const get=(session,input)=>run(['runtime','dialog','native'],json({session,input}))
  const turn=ticket=>['runtime','turn','native',ticket,'--confirm']
  const a=await get('x','unique-mark'),b=await get('x','second question')
  assert.equal(calls.length,0)
  assert.ok((await run(turn(a.ticket))).output)
  await run(turn(a.ticket),{fail:true});await run(turn(b.ticket),{fail:true})
  assert.match((await get('x','next')).input,/unique-mark/)
  assert.doesNotMatch((await get('y','next')).input,/unique-mark/)
  assert.equal(calls.length,1)
  assert.deepEqual(calls[0].tools,[])
  await run(['stop']);await run(['start'])
  assert.equal((await get('x','next')).prior,0)
})

test('pipeline text action requires approval, exact output, and explicit parent evidence',{timeout:60000},async t=>{
  const {run,init,calls}=await sandbox(t,()=>({role:'assistant',content:'ANSWER'}))
  await run(init);await run(['start'])
  const a={id:'first',op:'runtime',engine:'native',input:'test one',expected:'ANSWER'}
  const b={...a,id:'second',input:'test two',expected:'ANS',after:['first'],parents:true}
  assert.throws(()=>compile({title:'test',steps:[{...a,parents:true}]}))
  assert.throws(()=>compile({title:'test',steps:[{...a,expected:''}]}))
  const {id}=await run(['flow','create','--confirm'],json({title:'test',steps:[a,b]}))
  for(let i=0;i<2;i++){
    const v=await done(run,id,'flow'),n=v.steps[i]
    assert.equal(v.state,'approval',n.issue)
    assert.equal(calls.length,i)
    assert.equal(n.review.input.includes('ANSWER'),!!i)
    const approve=['flow','approve',id,String(v.updated),'--confirm']
    const opts=json({step:n.id,ticket:n.ticket})
    await run(approve,opts)
    await run(approve,{...opts,fail:true})
  }
  const v=await done(run,id,'flow')
  assert.equal(v.state,'failed')
  assert.equal(v.steps[1].evidence.matched,false)
  assert.equal(v.used,2)
  assert.equal(calls.length,2)
})

test('Docker drives all stages, two simultaneous workers, then replaces an interrupted native assessor',{timeout:120000,skip:!docker||!image},async t=>{
  const {run,home,init,calls}=await sandbox(t,(_,prompt)=>({role:'assistant',
    content:prompt.includes('【规划】')?JSON.stringify(plan):prompt.includes('【执行】')?'CHECKED':'invalid'}))
  await run(init);await run(['start'])
  const entry=join(await realpath(dirname(home)),'stage.mjs')
  const organized={...plan,roles:['a','b'].map(role=>({role,task:'read',level:'simple'}))}
  const script='console.log(input.startsWith("【规划】")?'+JSON.stringify(JSON.stringify(organized))+
    ':input.startsWith("【复核】")?'+JSON.stringify(JSON.stringify(verified))+':"CHECKED")'
  await writeFile(entry,script)
  await run(['runtime','register','local','--confirm'],json({entry,kind:'docker',image,docker,
    sha256:digest(script),clientSha256:digest(await readFile(docker))}))
  const enable=()=>run(['runtime','enable','local','--confirm'])
  await enable()
  const engines={planner:'local',executor:'local',assessor:'local'}
  const options={engines,offline:true,input:'test',continuous:true,teamwork:true}
  for(const change of [{engines:native},{tools:true},{engines:{planner:'local'}},{fallback:'test'},{channels:['telegram']}]){
    await run(['studio','preview'],{...json({...options,...change}),fail:true})
  }
  const review=await run(['studio','preview'],json(options))
  assert.equal(review.models.length,1)
  const isolated=await done(run,(await run(['studio','submit',review.ticket])).id)
  assert.equal(isolated.state,'completed',isolated.reason)
  assert.equal(calls.length,0)
  assert.deepEqual(isolated.calls.map(x=>x.stage),['planner','executor','executor','executor','assessor'])
  const {id}=await run(['studio','goal'],json({input:'select task model'}))
  const partial=await done(run,id)
  assert.equal(partial.state,'interrupted')
  assert.equal(partial.calls.length,3)
  const handoff=()=>run(['runtime','route',id],json({engines}))
  const change=x=>['runtime','switch',id,x.ticket,'--confirm']
  const old=await handoff()
  assert.equal(old.materials.已有结果[1],'CHECKED')
  await enable()
  await run(change(old),{fail:true})
  const ticket=await handoff()
  await writeFile(entry,'console.log("altered")')
  await run(change(ticket),{fail:true})
  await writeFile(entry,script)
  const v=await handoff()
  await run(change(v))
  await run(['studio','resume',id])
  const result=await done(run,id)
  assert.equal(result.calls.length,4)
  assert.equal(result.calls[3].engine,'docker')
  assert.equal(calls.length,3)
  assert.equal(result.state,'completed')
})
