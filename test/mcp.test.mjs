// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {realpath,writeFile} from 'node:fs/promises'
import {join,dirname} from 'node:path'
import {createHash} from 'node:crypto'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {operation,permitted} from '../src/web-access.mjs'

const source=String.raw`
import {createInterface} from 'node:readline'
let ready=false
for await(const line of createInterface({input:process.stdin})){
 const {method,id,params}=JSON.parse(line)
 const reply=result=>console.log(JSON.stringify({id,jsonrpc:'2.0',result}))
 if(method==='initialize')reply({protocolVersion:'2025-11-25',capabilities:{tools:{}},serverInfo:{name:'fake',version:'1'}})
 else if(method==='notifications/initialized')ready=true
 else if(ready&&method==='tools/list'){
   if(!params.cursor)reply({tools:[],nextCursor:'second'})
   else reply({tools:[{name:'echo',description:'Echo',inputSchema:{type:'object',properties:{text:{type:'string'}},required:['text']}}]})
 }else if(ready&&method==='tools/call'&&params.name==='echo'){
   reply({content:[{type:'text',text:process.env.OPENCOT_AGENT_API_KEY?'leaked':params.arguments.text}]})
 }
}
`
const hash=s=>createHash('sha256').update(s).digest('hex')
const cfg=entry=>JSON.stringify({entry,sha256:hash(source),tools:['echo']})
test('MCP is local only, requires explicit enrollment, isolates credentials, binds one review to one call and disables on restore',{timeout:60000},async t=>{
  const {home,run,init}=await sandbox(t)
  await run([...init,'--auth','none'])
  await run(['start'],{key:'test-key'})
  const entry=join(await realpath(dirname(home)),'demo.mjs')
  await writeFile(entry,source)
  const register=['mcp','register','demo','--confirm']
  const review=['mcp','review','demo','echo']
  const args={input:JSON.stringify({text:'hello'})}
  await run(register,{input:cfg(entry).replace(hash(source),'0'.repeat(64)),fail:true})
  await run(register.slice(0,-1),{input:cfg(entry),fail:true})
  const info=await run(register,{input:cfg(entry)})
  assert.equal(info.enabled,false)
  assert.equal(info.catalog[0].tool,'echo')
  await run(review,{...args,fail:true})
  await run(['mcp','enable','demo','--confirm'])
  await assert.rejects(request(home,'mcp',{remote:true,action:'list'}))
  for(const action of ['list','review','call','enable','register']){
    assert.equal(permitted('owner',operation('mcp',{action})),false)
  }
  for(const bad of [{other:'ok'},{text:1},{text:'secret=abc'},{text:'ok',extra:true}]){
    await run(review,{input:JSON.stringify(bad),fail:true})
  }
  const {ticket,review:r}=await run(review,args)
  assert.deepEqual(r.args,{text:'hello'})
  const call=['mcp','call','demo',ticket,'--confirm']
  assert.equal((await run(call)).output,'hello')
  await run(call,{fail:true})
  const stale=await run(review,args)
  await run(['mcp','disable','demo','--confirm'])
  await run(['mcp','enable','demo','--confirm'])
  await run(['mcp','call','demo',stale.ticket,'--confirm'],{fail:true})
  const backup=await run(['backup','create'])
  await run(['stop'])
  await run(['start'])
  assert.equal((await run(['mcp','list'])).servers[0].enabled,true)
  const p=await run(review,args)
  await writeFile(entry,source+'\n')
  await run(['mcp','call','demo',p.ticket,'--confirm'],{fail:true})
  await run(['stop'])
  await run(['backup','restore',backup.id,'--confirm'])
  await run(['start'])
  assert.deepEqual((await run(['mcp','list'])).servers,[])
})
