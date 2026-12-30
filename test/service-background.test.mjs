// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {readFile,writeFile,realpath} from 'node:fs/promises'
import {join,dirname} from 'node:path'
import {createHash} from 'node:crypto'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {serve} from '../src/service.mjs'
import {load} from '../src/profile.mjs'
import {credentials} from '../src/windows.mjs'
import {examples} from '../src/plugin-examples.mjs'
import {marketPanel} from '../src/web/market.js'
import {extensions} from '../src/web/extensions.js'
import {available} from '../src/web/capabilities.js'

const mcpSource=`
import {createInterface} from 'node:readline'
for await(const line of createInterface({input:process.stdin})){
  const {id,method,params}=JSON.parse(line)
  if(!id)continue
  const result=method==='initialize'?{protocolVersion:'2025-11-25',capabilities:{tools:{}}}
    :method==='tools/list'?{tools:[{name:'probe',inputSchema:{type:'object'}}]}
    :{content:[{type:'text',text:Object.keys(process.env).some(k=>k.startsWith('OPENCOT_'))?'unexpected':params.name}]}
  console.log(JSON.stringify({jsonrpc:'2.0',id,result}))
}
`

async function checkTools(home){
  const entry=join(await realpath(dirname(home)),'probe.mjs')
  await writeFile(entry,mcpSource)
  const sha256=createHash('sha256').update(mcpSource).digest('hex')
  const mcp=(action,options,remote=false)=>request(home,'mcp',{action,id:'fixture',options,remote})
  const register={entry,sha256,tools:['probe'],confirm:true}
  await assert.rejects(mcp('register',register,true))
  assert.equal((await mcp('register',register)).enabled,false)
  await mcp('enable',{confirm:true})
  const {ticket}=await mcp('review',{tool:'probe',args:{}})
  const use={ticket,confirm:true}
  await assert.rejects(mcp('call',use,true))
  assert.equal((await mcp('call',use)).output,'probe')
  await assert.rejects(mcp('call',use))

  const engine=(action,options,remote=false)=>request(home,'runtime',{action,id:'native',options,remote})
  const reviewed=await engine('dialog',{input:'Review this input'})
  const permit={confirm:true,ticket:reviewed.ticket}
  await assert.rejects(engine('turn',permit,true))
  assert.equal((await engine('turn',permit)).output,'第一部分')
  await assert.rejects(engine('turn',permit))
}

async function settle(read,state){
  let row
  for(let i=0;i<150;i++){
    row=await read()
    if(row.state===state)return row
    await wait(100)
  }
  assert.fail('Expected '+state+', received '+row?.state)
}

// Use the same owner IPC and service branch as the Windows host, without
// installing a service, contacting the cloud or using any existing profile.
for(const service of [false,true])test('owner background tools, approvals and task recovery, service='+service,{timeout:90000},async t=>{
  let first=true
  const {home,init,run,calls}=await sandbox(t,(_,prompt)=>{
    let content='第一部分'
    if(prompt.includes('【规划】')){
      content=first?'invalid plan':JSON.stringify({steps:[{title:'分解',task:'列出明细',level:'simple',method:'检查'}],checks:['合计']})
      first=false
    }else if(prompt.includes('【复核】'))content=JSON.stringify({results:[{pass:true,note:'通过',quote:'第一部分'}]})
    return {role:'assistant',content}
  })
  await run([...init,'--auth','none'])
  const profile=await load(home)
  if(service){
    const stop=new AbortController(),ready=Promise.withResolvers()
    const done=serve(home,ready.resolve,undefined,{signal:stop.signal,event:()=>{},info:{name:'fixture'},credentials:credentials(profile,{})})
    t.after(()=>{stop.abort();return done})
    await Promise.race([done,ready.promise])
  }else await run(['start'])

  for(const method of ['studio','runtime','mcp','dispatch','plugin']){
    await assert.rejects(request(home,method,{action:'list',remote:true}))
  }
  assert.deepEqual((await request(home,'mcp',{action:'list'})).servers,[])
  assert.deepEqual((await request(home,'runtime',{action:'list'})).engines,[])
  assert.ok((await request(home,'studio',{action:'list'})).skills.length)
  await checkTools(home)
  const dispatch=(action,id,options)=>request(home,'dispatch',{action,id,options})
  assert.deepEqual((await dispatch('tool-skill-list')).items,[])
  const goal=await request(home,'chat',{session:'demo',prompt:'/goal prepare handoff'})
  const id=goal.reply.match(/\/goal show ([a-f0-9-]+)/)?.[1]
  assert.ok(id)
  const interrupted=await settle(()=>dispatch('show',id),'interrupted')
  assert.equal(interrupted.canResume,true)
  assert.equal(interrupted.used,1)
  await assert.rejects(dispatch('resume',id))
  await dispatch('resume',id,{confirm:true,revision:interrupted.revision})
  await assert.rejects(dispatch('resume',id,{confirm:true,revision:interrupted.revision}))
  assert.equal((await settle(()=>dispatch('show',id),'completed')).done,3)

  const input=join(profile.workspace,'input.csv'),report=join(profile.workspace,'report.json')
  await writeFile(input,'amount\n1.25\n2.50\n')
  const spec={title:'Sum',steps:[{id:'read',op:'file',path:'input.csv'},
    {id:'total',op:'sum',after:['read'],column:'amount'},
    {id:'out',op:'write',after:['total'],path:'report.json'}]}
  await assert.rejects(dispatch('flow-create',null,{spec}))
  const flow=await dispatch('flow-create',null,{spec,confirm:true})
  const view=()=>dispatch('flow-show',flow.id)
  const pending=await settle(view,'approval')
  const approval={confirm:true,revision:pending.updated,step:'out',ticket:pending.steps.at(-1).ticket}
  assert.ok(approval.ticket)
  await assert.rejects(request(home,'dispatch',{remote:true,action:'flow-approve',id:flow.id,options:approval}))
  await assert.rejects(readFile(report),{code:'ENOENT'})
  await dispatch('flow-approve',flow.id,approval)
  await settle(view,'completed')
  await assert.rejects(dispatch('flow-approve',flow.id,approval))
  assert.equal(JSON.parse(await readFile(report,'utf8')).sum,'3.75')

  const plugin=(action,id,options)=>request(home,'plugin',{action:'external-'+action,id,options})
  const install=async options=>{
    const {id,review,author}=await plugin('review',null,options)
    await plugin('install',id,{review,author,confirm:true})
    return id
  }
  const skill=await install({bundle:examples[1].bundle})
  await plugin('enable',skill,{confirm:true})
  const count=calls.length
  await plugin('run',skill,{text:'isolated',confirm:true})
  assert.equal(calls.length,count+1)
  assert.deepEqual(calls.at(-1).tools,[])
  const client=await install({ref:'builtin:courier'})
  const review=await plugin('client-review',client)
  assert.equal(review.identity.includes('Windows 服务'),service)
  await assert.rejects(plugin('client-install',client,{review:review.review,sha256:review.digest}))
})

test('standalone console shows only the management capabilities advertised by the running Agent',async()=>{
  const instance={service:'fixture',capabilities:{mcp:true,clients:true,engines:true,studio:true}}
  const calls=[]
  const props={service:()=>instance.service,supports:name=>available(instance,name),ready:()=>true,thread:()=> 'demo',
    heading:()=>'',esc:String,btn:(_,label)=>label,bound:()=>false,
    api:async(route,{action})=>{
      calls.push(route+'.'+action)
      if(route==='runtime')return action==='scores'?{scores:[]}:{engines:[],native:'fixture'}
      if(route==='mcp')return {servers:[]}
      if(action==='external-list')return {packages:[{kind:'adapter',id:'client',client:{available:true}}]}
      return {packages:[],plugins:[]}
    }}
  const market=marketPanel(props),ext=extensions(props)
  await market.load()
  await ext.load()
  assert.match(market.page(),/执行引擎与评测/)
  assert.match(market.page(),/本地 MCP 工具/)
  assert.match(market.page(),/审阅客户端/)
  assert.match(ext.page(),/技能与协作/)
  calls.length=0
  delete instance.capabilities
  await market.load()
  assert.doesNotMatch(market.page(),/执行引擎与评测|本地 MCP 工具|审阅客户端/)
  assert.doesNotMatch(ext.page(),/技能与协作/)
  assert.ok(calls.every(name=>name.startsWith('plugin.')))
})
