// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {Engines} from '../src/engines.mjs'
import {classifyFailure,engineUsage,usageCollector} from '../src/route-usage.mjs'
import {boardCommand,boardReserve,boardSettle,boardChangeReceipt} from '../src/board-integration.mjs'
import {markProbe,requireSources,receiptDetails,transport,compareReview,independence} from '../src/route-evidence.mjs'

const claude={kind:'claude',baseUrl:'https://api.anthropic.com',model:'claude-x',grant:'ok',sha256:'a'.repeat(64)}
const native={providerId:'test',auth:'env',baseUrl:'https://api.openai.com/v1',model:'gpt-example'}
const development={wireModel:claude.model,reportedModel:'claude-x'}
const review={wireModel:native.model}
const card={id:'card',uid:'dev',independentReviewer:'rev',independentReview:true}
const json=(...items)=>items.map(x=>JSON.stringify(x)).join('\n')
const fixture=t=>{
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const engines=new Engines({db,profile:'a',config:{workspace:'project'}})
  const data={scope:'test',stamp:'v1',session:'main',core:{config:native},board:{
    used:0,cards:[card],team:{members:['rev','dev'],budget:10}}}
  const b={db,profile:'a',active:new Set(),data:()=>data,view:()=>({ok:true}),save(){},origin:()=>({route:data.core.config}),
    wb:{instance:'agent',experts:{list:()=>[{agentUid:'rev'}]},tasks:{plugins:{engines},transaction:fn=>fn()}}}
  const row=id=>db.prepare('SELECT * FROM board_calls WHERE job=?').get(id)
  return {b,data,db,row}
}

test('only this CLI stream, one charge per message, cache is kept separate, no raw text or credential retained',()=>{
  const c={type:'turn.completed',turn_id:'private',model:'gpt-example',usage:{input_tokens:12,output_tokens:2,cached_input_tokens:7,reasoning_output_tokens:1}}
  const ans=engineUsage('codex',json(c,c,{type:'error',message:'402 do not leak'}),'gpt-example')
  assert.deepEqual(ans,{inputTokens:12,outputTokens:2,totalTokens:14,cacheReadTokens:7,reasoningTokens:1,
    messages:1,wireModel:'gpt-example',reportedModel:'gpt-example',failure:'payment'})
  assert.equal(engineUsage('codex',json({...c,usage:{...c.usage,cached_input_tokens:90}})).inputTokens,undefined)
  const a={type:'assistant',message:{model:'claude-x',id:'secret',usage:{input_tokens:7,output_tokens:8}}}
  const r={type:'result',total_cost_usd:0.05,usage:{input_tokens:3,output_tokens:4,cache_read_input_tokens:5,cache_creation_input_tokens:6}}
  assert.equal(engineUsage('claude',json(a,a)).inputTokens,7)
  assert.deepEqual(engineUsage('claude',json(a,a,r,r),'claude-x'),{inputTokens:14,outputTokens:4,totalTokens:18,cacheReadTokens:5,cacheWriteTokens:6,
    cliEstimatedMicros:50000,messages:1,wireModel:'claude-x',reportedModel:'claude-x'})
  assert.equal(engineUsage('claude',json(a,{...r,modelUsage:{'claude-a':{},'claude-b':{}}})).sourceConflict,true)
  assert.equal(engineUsage('claude',json(a),'claude-x','claude-x').reportedModel,undefined)
  assert.deepEqual(['402','SELF_SIGNED_CERT_IN_CHAIN','401','model not found','429','timeout','foo'].map(classifyFailure),
    ['payment','certificate','login','model','limited','timeout','unknown'])
  const sink=usageCollector()
  for(const id of ['1','1',2,2])sink.add({inputTokens:2,outputTokens:1,totalCost:.05},id)
  assert.deepEqual(sink.result(),{inputTokens:4,outputTokens:2,totalCost:.1,messages:2})
})
test('settle late classified failures exactly once and keep all eight old receipts byte-for-byte',t=>{
  const {b,data,row,db}=fixture(t)
  for(let i=0;i<8;i++){
    const job={id:String(i)}
    boardReserve(b,data,job,'rev',native)
    boardSettle(b,data,job,{ok:true,usage:{inputTokens:0,outputTokens:0}})
    assert.equal(row(job.id).charge,null)
  }
  const old=()=>JSON.stringify(db.prepare("SELECT * FROM board_calls WHERE length(job)=1 ORDER BY job").all())
  const snapshot=old()
  const job={id:'paid'}
  boardReserve(b,data,job,'rev',native)
  boardSettle(b,data,job,null)
  assert.equal(row(job.id).status,'unknown')
  boardSettle(b,data,job,{ok:false,usage:{totalCost:.1,inputTokens:10,outputTokens:1,failure:'payment',body:'private'}})
  boardSettle(b,data,job,{ok:true,usage:{totalCost:.7}})
  assert.equal(row(job.id).status,'failed')
  assert.equal(row(job.id).charge,100000)
  assert.equal(row(job.id).usage,'{"inputTokens":10,"outputTokens":1,"failure":"payment"}')
  assert.equal(old(),snapshot)
  db.prepare('INSERT INTO board_caps VALUES(?,?,?)').run(row(job.id).owner,'1',JSON.stringify({micros:1000000}))
  assert.throws(()=>boardReserve(b,data,{id:'blocked'},'rev',native),/上限/)
})
test('strict review requires two recent pinned direct routes and actual receipts on the original roles',t=>{
  const {b,data,db}=fixture(t)
  const relay={...claude,baseUrl:'http://127.0.0.1:8223'}
  assert.equal(transport(relay).target,undefined)
  assert.equal(transport({...native,auth:'account'}).target,undefined)
  assert.equal(receiptDetails({...transport(relay),model:claude.model},{...development,source:'anthropic'},true).source,undefined)
  assert.throws(()=>requireSources(b,data.scope,card,relay,native),/共享/)
  assert.throws(()=>requireSources(b,data.scope,card,claude,native),/核验/)
  markProbe(b,data.scope,'rev',native,true)
  markProbe(b,data.scope,'dev',claude,true)
  requireSources(b,data.scope,card,claude,native)
  assert.throws(()=>requireSources(b,data.scope,card,{...claude,grant:'change'},native))
  assert.throws(()=>requireSources(b,'other',card,claude,native))
  const ref={uid:'a',route:transport(relay),status:'completed'}
  assert.equal(independence(ref,{...ref,uid:'b'}).state,'same-endpoint')
  assert.equal(independence({uid:'a'},{uid:'b'}).state,'unknown')
  for(const id of ['yes','no']){
    boardReserve(b,data,{id,card:card.id},'dev',claude)
    boardReserve(b,data,{id:id+'/review',card:card.id},'rev',native)
    db.prepare('INSERT INTO board_proposals VALUES (?,?,?,?,?)').run(data.scope,card.id,id,data.session,1)
    boardChangeReceipt(b,id,'external',{ok:true,usage:development})
  }
  boardChangeReceipt(b,'yes','review',{ok:true,usage:review})
  assert.equal(compareReview(db,data.scope,'yes',card).passed,true)
  assert.equal(compareReview(db,data.scope,'yes',{...card,uid:'other'}).passed,false)
  assert.throws(()=>boardChangeReceipt(b,'no','review',{ok:true,usage:{...review,reportedModel:'claude-x'}}),/冲突/)
  assert.equal(compareReview(db,data.scope,'no').state,'conflict')
})
test('preview is offline, route changes consume the permit, probe is one-use, no project text, failure replay is paginated',async t=>{
  const {b,data,row}=fixture(t)
  let sent=0,fail=false
  data.core.call=async(method,p)=>{
    if(method==='tool.catalog')return {groups:[]}
    if(method==='run.start'){
      sent++
      assert.equal(p.prompt,'Reply with exactly PONG. No tools.')
      assert.equal(p.model,native.model)
      assert.match(p.sessionId,/^helper-/)
      return {runId:'run'}
    }
    if(method==='run.status')return {status:fail?'failed':'completed'}
    if(method==='event.replay')return !p.afterSeq?{events:[{runId:'run',type:'assistant.completed',payload:{
      responseId:'same',text:'PONG',usage:{inputTokens:10,outputTokens:3}}}],has_more:fail,next_cursor:2}:
      {events:[{runId:'run',type:'run.failed',payload:{error:'402 private'}}]}
    return {}
  }
  const invoke=async(op,params)=>boardCommand(b,data.core,data,{...params,op,uid:'rev',confirm:true,revision:'v1'},new Set(),()=>{})
  const stale=await invoke('route-preview')
  assert.equal(sent,0)
  data.core.config={...native,model:'different'}
  await assert.rejects(invoke('route-probe',stale.routeCheck),/路由/)
  data.core.config=native
  await assert.rejects(invoke('route-probe',stale.routeCheck))
  const a=await invoke('route-preview')
  const reply=await invoke('route-probe',a.routeCheck)
  assert.equal(reply.routeCheck.verified,true)
  await assert.rejects(invoke('route-probe',a.routeCheck))
  fail=true
  const denied=await invoke('route-probe',(await invoke('route-preview')).routeCheck)
  const usage=JSON.parse(row(denied.routeCheck.job).usage)
  assert.equal(usage.inputTokens,10)
  assert.equal(usage.failure,'payment')
  assert.equal(denied.routeCheck.verified,false)
  assert.equal(sent,2)
  assert.equal(data.board.used,2)
})
