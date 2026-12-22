// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {createHash} from 'node:crypto'
import {Tasks} from '../src/tasks.mjs'
import {Studio} from '../src/studio.mjs'
import {StudioRuns} from '../src/studio-runs.mjs'
import {goalTools,selectTool,prepare} from '../src/goal-tools.mjs'
import {prepareExtension} from '../src/connections.mjs'
import {evidence} from '../src/goal-coordination.mjs'

const input={url:'https://fixture.invalid/',allowPost:true,steps:[
  {action:'fill',selector:'#note',value:'Only owner sees this'},
  {action:'click',role:'button',name:'Submit',post:'/save',receipt:{selector:'#receipt'}}
]}
const tool={name:'browser_flow',args:input}
const sha=b=>createHash('sha256').update(b).digest('hex')
function setup(t,uncertain=false){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const calls=[],requests=[]
  const tasks=new Tasks(db,{workspace:process.cwd(),providerId:'p'},()=>null,()=>null)
  const model={name:'default',providerId:'mock',model:'local'}
  const browser={id:'browser',state:'ready',installed:'1.2.0'}
  const worker={state:'ready',request:async(type,args)=>{
    requests.push({type,args})
    if(uncertain)throw Error('response missing')
    return {status:'completed',verified:true,results:['discarded content',true],
      receipts:[{action:'post',step:1,tab:'main',status:201,sha256:sha('response'),id:'PRIVATE-42'}]}
  }}
  const plugins={home:process.cwd(),models:{primary:model,profiles:[model],refresh:async()=>{},prepare:async(_,s)=>s,supported:()=>true},
    list:()=>[browser],row:()=>({meta:JSON.stringify(browser)}),binding:()=>null,destinations:()=>[],
    workers:new Map([['browser',worker]]),prepareExtension:(action,args)=>prepareExtension(plugins,action,args)}
  const studio=new Studio(tasks,plugins)
  studio.ask=async(_,role,prompt)=>{
    calls.push(prompt)
    if(prompt.startsWith('【规划】'))return JSON.stringify({
      steps:[{title:'检查',task:'汇总',level:'simple',method:'核验'}],checks:['有结果'],tool})
    if(prompt.startsWith('【复核】'))return JSON.stringify({results:[{pass:true,note:'已核对',quote:'已提交'}]})
    return '已提交'
  }
  const {runs}=studio
  const start=async()=>{
    const {ticket}=await runs.goal({input:'核对网站提交回执',tools:true},null,true)
    const {id}=runs.command('submit',null,{ticket})
    await runs.tick({})
    return id
  }
  return {browser,studio,runs,start,calls,requests}
}

test('a goal needs separate approvals to execute and share the filtered browser proof',async t=>{
  const {runs,start,calls,requests}=setup(t)
  const id=await start()
  const approval=runs.show(id)
  assert.equal(approval.state,'approval')
  assert.deepEqual(approval.tool.review.parameters,input)
  assert.equal(approval.tool.review.destination,'https://fixture.invalid/save')
  assert.equal(requests.length,0)
  assert.throws(()=>runs.command('approve',id,{ticket:'other'}))
  await runs.command('approve',id,{ticket:approval.tool.ticket})
  assert.equal(requests.length,1)
  const receipt=runs.show(id)
  assert.equal(receipt.state,'receipt')
  assert.equal(calls.length,1)
  assert.equal(evidence(runs.read(id).request),undefined)
  assert.throws(()=>runs.command('share',id,{ticket:approval.tool.ticket}))
  runs.command('share',id,{ticket:receipt.tool.ticket})
  const shared=JSON.stringify(evidence(runs.read(id).request))
  assert.match(shared,/receiptHash/)
  assert.doesNotMatch(shared,/Only owner|PRIVATE-42|discarded|fixture\.invalid/)
  await runs.tick({})
  assert.equal(requests.length,1)
  assert.match(calls.at(-1),/receiptHash/)
  assert.doesNotMatch(calls.at(-1),/Only owner|PRIVATE-42|discarded|fixture\.invalid/)
})

test('a failed browser submission stops a goal and remains uncertain after restart',async t=>{
  const {runs,start,requests,studio}=setup(t,true)
  const id=await start()
  const ticket=runs.show(id).tool.ticket
  await runs.command('approve',id,{ticket})
  const restored=new StudioRuns(studio)
  assert.equal(restored.show(id).state,'uncertain')
  assert.throws(()=>restored.command('approve',id,{ticket}))
  assert.throws(()=>restored.command('resume',id))
  await restored.tick({})
  assert.equal(requests.length,1)
})

test('goals reject browser uploads, changed plugin or parameters, second POST and unverified interactions',async t=>{
  const {studio,browser,requests}=setup(t)
  const tools=goalTools(studio,false)
  const selected=selectTool(tool,{tools})
  for(const args of [
    {...input,steps:[{action:'upload',path:'a.txt',value:'/upload'}]},
    {...input,steps:[{...input.steps[1],post:'//other.invalid'}]},
    {url:input.url,steps:[input.steps[0]]}
  ])assert.throws(()=>selectTool({...tool,args},{tools}))
  assert.throws(()=>selectTool(tool,{tools,tool:selected}))
  assert.throws(()=>prepare(studio,{...selected,args:{...input,url:'https://else.invalid'}}))
  browser.installed='1.2.1'
  assert.throws(()=>prepare(studio,selected))
  assert.equal(requests.length,0)
})

test('download paths and response data never enter an autonomous browser receipt',async t=>{
  const {studio}=setup(t)
  const args={url:input.url,steps:[{action:'download',value:'/report.csv'}]}
  const tools=goalTools(studio,false)
  const choice=selectTool({...tool,args},{tools})
  studio.plugins.prepareExtension=()=>({review:{parameters:args},run:async()=>({
    status:'completed',verified:true,result:'private body',download:{file:'private.bin'},
    receipts:[{action:'download',step:0,status:200,sha256:sha('demo'),bytes:4,file:'private.bin'}]
  })})
  const result=await prepare(studio,choice).run(new AbortController().signal)
  assert.equal(result.output.checks[0].bytes,4)
  assert.doesNotMatch(JSON.stringify(result),/private/)
})
