// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as wait} from 'node:timers/promises'
import {Computer} from '../src/computer.mjs'
import {approvedTool} from '../src/execution.mjs'
import {selectTool} from '../src/goal-tools.mjs'
import {advanceTools} from '../src/goal-coordination.mjs'
import {prepareAction} from '../src/computer-actions.mjs'
import {StudioRuns} from '../src/studio-runs.mjs'
import {FollowUps} from '../src/goal-follow.mjs'
import {sandbox} from './fixture.mjs'

const pin=({name,model,providerId})=>({name,model,providerId})
const routes=choices=>({planner:pin(choices[1]),executor:pin(choices[0]),assessor:pin(choices[2])})
const plan=JSON.stringify({steps:[{title:'整理交付',task:'按要求列清单',level:'complex',method:'按清单核对'}],checks:['核对时间']})
const review=quote=>JSON.stringify({results:[{pass:true,note:'时间已核对',quote}]})
const answers=[plan,'周五发布',review('周五')]
function owner(t){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const profiles=['writer','plan','judge'].map(name=>({name,providerId:'provider-'+name,model:'model-'+name,auth:'none',slot:'DO_NOT_COPY'}))
  const calls=[]
  const models={profiles,primary:profiles[0],supported:()=>true,refresh:async()=>{},prepare:async(_,source)=>source}
  const studio={db,jobs:0,profile:'owner',plugins:{models},tasks:{config:{}},
    ask:async(_,title,prompt,signal,model)=>{
      calls.push({title,prompt,model:model.name})
      return answers[(calls.length-1)%3]
    }}
  const runs=studio.runs=new StudioRuns(studio)
  const roles=routes(profiles)
  const preview=(extra={})=>runs.goal({input:'核对周报',roles,...extra},null,true)
  return {studio,runs,db,calls,models,roles,preview}
}

test('only reviewed, exact catalog pins are accepted; changed roles stop a queued goal before any submission',async t=>{
  const {runs,db,calls,models,roles,preview}=owner(t)
  await assert.rejects(runs.goal({input:'test',roles}),/预览/)
  await assert.rejects(preview({roles:{...roles,elevated:true}}))
  await assert.rejects(preview({roles:{...roles,planner:models.primary}}))
  await assert.rejects(preview({roles:{...roles,executor:{...roles.executor,providerId:'no'}}}))
  await assert.rejects(preview({fallback:'writer'}))
  await assert.rejects(preview({limit:2}))
  const checked=await preview({continuous:true})
  assert.deepEqual(checked.roles,roles)
  assert.equal(checked.models.length,3)
  checked.roles.planner.name='changed'
  const {id}=runs.command('submit',null,{ticket:checked.ticket,roles:{}})
  assert.throws(()=>runs.command('submit',null,{ticket:checked.ticket}))
  assert.deepEqual(runs.show(id).execution.routes,roles)
  models.profiles[2].providerId='new'
  await runs.tick({})
  assert.equal(runs.show(id).state,'interrupted')
  assert.equal(calls.length,0)
  assert.doesNotMatch(db.prepare('SELECT request FROM studio_runs').get().request,/DO_NOT_COPY/)
})

test('a fabricated quote cannot pass; an explicit extra call resumes only the unverified assessment',async t=>{
  const {runs,calls,studio,preview}=owner(t)
  const {ticket}=await preview({limit:3})
  const {id}=runs.command('submit',null,{ticket})
  const ask=studio.ask
  studio.ask=async(...args)=>{
    const value=await ask(...args)
    return calls.length===3?review('周三'):value
  }
  await runs.tick({})
  const failed=runs.show(id)
  assert.equal(failed.state,'interrupted')
  assert.equal(failed.answer,null)
  assert.equal(failed.execution.budget.remaining,0)
  assert.deepEqual(failed.execution.usage,{planner:1,executor:1,assessor:1})
  assert.deepEqual(failed.execution.checks,[])
  assert.throws(()=>runs.command('draft',id))
  assert.throws(()=>runs.command('resume',id))
  const newer=new StudioRuns(studio)
  studio.ask=async(...args)=>{await ask(...args);return review('周五')}
  newer.command('resume',id,{extra:1})
  await newer.tick({})
  const r=newer.show(id)
  assert.equal(r.state,'completed')
  assert.deepEqual(r.execution.budget,{used:4,remaining:0,limit:4})
  assert.equal(r.execution.checks[0].evidence,'周五')
  assert.deepEqual(calls.map(c=>c.model),['plan','writer','judge','judge'])
})
test('follow-ups keep the reviewed role list including the independent assessor',async t=>{
  const {runs,studio,calls,preview,roles}=owner(t)
  const {ticket}=await preview()
  const {id}=runs.command('submit',null,{ticket})
  await runs.tick({})
  const tracks=new FollowUps(studio)
  const track=tracks.start(id,{direction:'继续',hours:1,rounds:1,limit:3,confirm:true})
  tracks.tick(track.due+1)
  const child=tracks.get(id).latest
  assert.notEqual(child,id)
  await runs.tick({})
  assert.deepEqual(runs.show(child).execution.routes,roles)
  assert.deepEqual(calls.map(c=>c.model),['plan','writer','judge','plan','writer','judge'])
})
test('one model may fill each role without receiving tool authority',async t=>{
  const {runs,preview,calls,roles}=owner(t)
  const {ticket,models}=await preview({roles:{planner:roles.executor,executor:roles.executor,assessor:roles.executor}})
  assert.equal(models.length,1)
  const {id}=runs.command('submit',null,{ticket})
  await runs.tick({})
  assert.equal(runs.show(id).state,'completed')
  assert.deepEqual(calls.map(c=>c.model),['writer','writer','writer'])
})

async function desktop(t,respond){
  const {studio,roles,models}=owner(t)
  const calls=[],actions=[],worker={}
  const window={id:'notes',pid:2222,app:'notes',title:'测试窗口',focused:true,lanes:['semantic']}
  const runtime={
    connection:{},worker:()=>worker,info:()=>({connected:true}),stop:async()=>{},
    call:async(op,args)=>{
      if(op==='windows')return {windows:[window]}
      if(op==='observe')return {root:'notes',lane:'semantic',state:'s0',sha256:'a'.repeat(64),
        controls:[{ref:'body',role:'edit',name:'内容',value:actions.length?'周五发布':'待定',actions:['set_text']}]}
      assert.equal(op,'act')
      actions.push(args)
      return {status:'dispatched'}
    }
  }
  const core={config:models.primary,call:async(method,{model,prompt})=>{
    assert.equal(method,'computer.infer')
    const ctx=JSON.parse(prompt.split('\n').at(-1))
    calls.push({method,model,prompt,ctx})
    const result=respond?.(calls.length,ctx)||[
      {plan:['填入日期','确认保存结果']},
      {step:1,action:{kind:'set_text',ref:'body',text:'周五发布'}},
      {answer:'已填入日期',evidence:[ctx.latest]},
      {checks:[{id:ctx.latest,note:'已见周五',pass:true}]}
    ][calls.length-1]
    return {text:JSON.stringify(result)}
  }}
  const pc=new Computer(studio,runtime)
  t.after(()=>pc.close())
  const command=async(action,options={},id)=>{
    const result=await pc.command(core,action,id,options)
    await pc.finished
    return result
  }
  const prepare=async()=>{
    await command('windows')
    const frame=await command('preview',{root:'notes',lane:'semantic'})
    return {ticket:frame.id,roles,goal:'填入日期',limit:8,confirm:true,...roles.executor}
  }
  return {pc,command,prepare,roles,calls,actions,models}
}

test('desktop planning cannot dispatch an action and every executor action needs a fresh owner ticket',async t=>{
  const {pc,command,prepare,roles,calls,actions}=await desktop(t)
  const input=await prepare()
  await assert.rejects(command('start',{...input,limit:2}))
  await assert.rejects(command('start',{...input,...roles.planner}))
  const {id}=await command('start',input)
  const proposal=pc.show(id)
  assert.equal(proposal.state,'approval')
  assert.equal(actions.length,0)
  assert.deepEqual(proposal.execution.routes,roles)
  assert.equal(proposal.execution.steps[0].state,'approval')
  assert.deepEqual(proposal.execution.usage,{planner:1,executor:1,assessor:0})
  const consent={ticket:proposal.pending.ticket,confirm:true}
  await command('approve',consent,id)
  await assert.rejects(command('approve',consent,id))
  const receipt=pc.show(id)
  assert.equal(receipt.state,'receipt')
  assert.equal(actions.length,1)
  assert.equal(calls.length,2)
  await command('share',{ticket:receipt.pending.ticket,confirm:true},id)
  const checked=pc.show(id)
  assert.equal(checked.state,'review')
  assert.equal(checked.execution.checks[0].evidence,checked.evidence.at(-1).id)
  assert.deepEqual(calls.map(c=>c.model),['model-plan','model-writer','model-writer','model-judge'])
  assert.deepEqual(checked.execution.budget,{used:4,limit:8,remaining:4})
  await command('accept',{ticket:checked.pending.ticket,confirm:true},id)
  assert.equal(pc.show(id).state,'completed')
})
test('malformed planner output cannot trigger desktop input and a resume cannot change or drop routes',async t=>{
  const {pc,command,prepare,roles,calls,actions}=await desktop(t,()=>({plan:['伪造计划'],action:{kind:'press',ref:'body'}}))
  const {id}=await command('start',await prepare())
  assert.equal(pc.show(id).state,'paused')
  const next=await prepare()
  await assert.rejects(command('resume',{...next,roles:undefined},id))
  await assert.rejects(command('resume',{...next,roles:{...roles,assessor:roles.executor}},id))
  assert.equal(actions.length,0)
  assert.equal(calls.length,1)
})
test('desktop approval invalidated on model replacement, missing evidence cannot be accepted',async t=>{
  const changed=await desktop(t)
  const first=await changed.command('start',await changed.prepare())
  changed.models.profiles[2].providerId='other'
  await changed.command('approve',{ticket:changed.pc.show(first.id).pending.ticket,confirm:true},first.id)
  assert.equal(changed.pc.show(first.id).state,'paused')
  assert.equal(changed.actions.length,0)
  const x=await desktop(t,(i,ctx)=>i===2?{answer:'完成',evidence:[ctx.latest]}:
    i===3?{checks:[{id:'forged',note:'虚构',pass:true}]}:null)
  const {id}=await x.command('start',await x.prepare())
  assert.equal(x.pc.show(id).state,'paused')
  assert.equal(x.pc.show(id).answer,undefined)
  assert.equal(x.pc.show(id).execution.usage.assessor,1)
})

test('one-shot invocation binds the reviewed parameters before dispatch and rejects missing receipts',async()=>{
  let issued=0
  const op={review:{input:'first'},run:async()=>{issued++;return {output:'checked'}}}
  assert.throws(()=>approvedTool(op,{input:'changed'}))
  const blocked=approvedTool(op)
  op.review.input='different'
  const signal=new AbortController().signal
  await assert.rejects(blocked.run(signal))
  const once=approvedTool(op)
  assert.equal((await once.run(signal)).output,'checked')
  assert.equal(once.trace.receiptHash.length,64)
  await assert.rejects(once.run(signal))
  assert.equal(issued,1)
  await assert.rejects(approvedTool({...op,run:async()=>null}).run(signal))
})

test('MCP proposals are schema checked for both callers; tool review, sharing, and route approval are distinct',async t=>{
  const {runs,studio,calls,models,preview}=owner(t)
  const tools=[{name:'mcp',server:'local',tool:'stock',required:['item'],fields:{item:{type:'string'},count:{type:'integer'}},pin:'test-pin'}]
  const args={item:'box',count:1}
  const tool={name:'mcp',server:'local',tool:'stock',args}
  let issued=0
  studio.plugins.home=process.cwd()
  studio.plugins.list=()=>[]
  studio.plugins.mcp={choices:()=>tools,prepare:t=>({
    review:{server:t.server,tool:t.tool,args:t.args},run:async()=>{issued++;return {output:'checked-result'}}
  })}
  for(const input of [null,{},[],{item:'a',count:'one'},{item:'a',extra:true}]){
    assert.throws(()=>selectTool({...tool,args:input},{tools}))
    assert.throws(()=>prepareAction(studio,{tools},{},{kind:'mcp',server:'local',tool:'stock',args:input}))
  }
  const op=prepareAction(studio,{tools},{},{kind:'mcp',server:'local',tool:'stock',args})
  assert.deepEqual(op.review.args,args)
  const ask=studio.ask
  studio.ask=async(...params)=>{
    const value=await ask(...params)
    return calls.length===1?JSON.stringify({...JSON.parse(value),tool}):value
  }
  const {ticket}=await preview({tools:true})
  const {id}=runs.command('submit',null,{ticket})
  await runs.tick({})
  const review=runs.show(id).tool
  assert.equal(review.models.length,3)
  assert.deepEqual(review.review.args,args)
  assert.equal(issued,0)
  const key=models.profiles[2].providerId
  models.profiles[2].providerId='changed'
  assert.throws(()=>runs.command('approve',id,{ticket:review.ticket}))
  assert.equal(issued,0)
  models.profiles[2].providerId=key
  await runs.command('approve',id,{ticket:review.ticket})
  const current=runs.show(id).tool
  assert.equal(issued,1)
  assert.equal(current.trace.receiptHash.length,64)
  assert.throws(()=>runs.command('approve',id,{ticket:review.ticket}))
  assert.equal(calls.length,1)
  runs.command('share',id,{ticket:current.ticket})
  await runs.tick({})
  assert.equal(runs.show(id).state,'completed')
  assert.match(calls[1].prompt,/checked-result/)
  assert.doesNotMatch(calls[1].prompt,/test-pin/)
  const r=runs.read(id).request
  r.continuous=true
  delete r.toolsDone
  await assert.rejects(advanceTools(r,async p=>p.parse(JSON.stringify({tool:{...tool,args:{count:1,item:'box'}}})),()=>{}))
  assert.equal(issued,1)
})

test('real isolated daemon sends each stage to its reviewed local test endpoint with no tools',{timeout:45000},async t=>{
  const {run,init,calls}=await sandbox(t,(_,prompt)=>({role:'assistant',content:
    prompt.includes('【规划】')?plan:prompt.includes('【复核】')?review('周五'):'周五发布'}))
  await run([...init,'--auth','none'])
  for(const name of ['plan','judge'])await run(['models','add',name,'--model','mock-'+name,'--base-url',init[2],'--auth','none'])
  await run(['start'])
  const {choices}=await run(['studio','models'])
  const roles=routes(choices)
  const options={input:'核对日期',limit:3,roles}
  const {ticket}=await run(['studio','preview'],{input:JSON.stringify(options)})
  assert.equal(calls.length,0)
  const {id}=await run(['studio','submit',ticket])
  let row
  for(let i=0;i<35;i++){
    row=await run(['studio','show',id])
    if(!['queued','running'].includes(row.state))break
    await wait(100)
  }
  assert.equal(row.state,'completed',row.reason)
  assert.deepEqual(row.execution.routes,roles)
  assert.deepEqual(calls.map(c=>c.model),['mock-plan','test-model','mock-judge'])
  assert.ok(calls.every(c=>!c.tools.length))
  assert.equal(row.answer,'周五发布')
})
