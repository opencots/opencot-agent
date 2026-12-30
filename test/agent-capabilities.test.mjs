// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {setTimeout as wait} from 'node:timers/promises'
import {readFile} from 'node:fs/promises'
import {join} from 'node:path'
import {sandbox} from './fixture.mjs'
import {load,lockHome} from '../src/profile.mjs'
import {request,listen} from '../src/ipc.mjs'
import {serve,waitForStop,stopAndWait} from '../src/service.mjs'
import {credentials} from '../src/windows.mjs'
import {desktopManagement} from '../src/web.mjs'
import {agentCapabilities,requireLocal} from '../src/agent-capabilities.mjs'
import {available} from '../src/web/capabilities.js'

test('lost stop acknowledgement only polls for termination',async t=>{
  const {home,run,init}=await sandbox(t)
  await run([...init,'--auth','none'])
  let stops=0
  const close=await listen(home,async ({method})=>{
    if(method==='stop')stops++
    await close()
  })
  assert.equal((await stopAndWait(home)).state,'stopped')
  assert.equal(stops,1)
})

test('a missing IPC pipe alone does not mean the supervisor has stopped',async t=>{
  const {home,run,init}=await sandbox(t)
  await run([...init,'--auth','none'])
  const unlock=await lockHome(home)
  let stopped=false
  const done=waitForStop(home).then(()=>{stopped=true})
  try{
    await wait(320)
    assert.equal(stopped,false)
  }finally{unlock()}
  await done
  const release=await lockHome(home)
  release()
})

test('old daemons and missing modules fail closed for service controls',()=>{
  assert.equal(available({service:'old'},'work'),false)
  assert.equal(available({},'work'),true)
  const caps=agentCapabilities()
  assert.equal(available({capabilities:caps},'work'),false)
  assert.throws(()=>requireLocal(caps,'work',false))
  assert.throws(()=>requireLocal({work:true},'work',true))
})

for (const service of [true,false]) test('fresh agent management and one-shot task approval, service='+service,{timeout:60000},async t=>{
  const session='main'
  const {home,init,run}=await sandbox(t,data=>data.messages.some(m=>m.role==='tool')
    ?{role:'assistant',content:'done'}
    :{role:'assistant',tool_calls:[{index:0,id:'create',type:'function',function:{
      name:'work_create',arguments:JSON.stringify({path:'result.txt',content:'ok'})}}]})
  await run([...init,'--auth','none'])
  if(service){
    const stop=new AbortController(),ready=Promise.withResolvers()
    const done=serve(home,ready.resolve,undefined,{signal:stop.signal,event:()=>{},info:{name:'fixture'},credentials:credentials(await load(home),{})})
    t.after(()=>{stop.abort();return done})
    await Promise.race([done,ready.promise])
  }else await run(['start'])

  const api=await desktopManagement(home)
  t.after(()=>api.close())
  const detail=await request(home,'agent-center',{action:'detail'})
  assert.equal(detail.service,service)
  const {instance}=await api.call('overview',{})
  assert.deepEqual(instance.capabilities,detail.capabilities)
  for(const name of ['personalMemory','projectMemory','review','studio','work','mcp','dispatch','clients','folders','engines']){
    assert.equal(available(instance,name),true,name)
  }
  for (const route of ['folders','mcp','runtime','studio','dispatch']){
    await api.call(route,{action:'list'})
    await assert.rejects(request(home,route,{action:'list',remote:true}))
  }
  await assert.rejects(request(home,'chat',{session,execute:true,prompt:'run',remote:true}))
  const file=join(home,'workspace','result.txt')
  const reply=request(home,'chat',{session,execute:true,prompt:'create result.txt'})
  reply.catch(()=>{})
  let pending
  for(let i=0;i<200&&!pending;i++){
    await wait(50)
    pending=(await api.call('work',{action:'status',session})).pending
  }
  assert.equal(pending?.tool,'work_create')
  await assert.rejects(readFile(file),{code:'ENOENT'})
  const approval={action:'approve',session,id:pending.id}
  await assert.rejects(request(home,'work',{...approval,remote:true}))
  await api.call('work',approval)
  await reply
  assert.equal(await readFile(file,'utf8'),'ok')
  await assert.rejects(api.call('work',approval))
})
