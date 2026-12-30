// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {mkdtempSync,rmSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {answer} from '../src/core.mjs'
import {evidence} from '../src/board-joint.mjs'
import {ProjectExperts} from '../src/project-experts.mjs'
import {Engines} from '../src/engines.mjs'
import {nativeUsage} from '../src/board-billing.mjs'
import {boardCommand,boardReserve,boardRun,boardExtras,boardSettle,boardChangeReceipt,recoverBoardDebits,pauseForBudget,settledRound} from '../src/board-integration.mjs'
const route={providerId:'test',model:'gpt-6-luna',baseUrl:'https://dev.opencot.ai/v1',accountId:'demo',auth:'account'}
const debit=(id='a',charge='0.00000001')=>({version:1,currency:'USD',model:route.model,eventHash:id.repeat(64),charge})
const usage={inputTokens:12,outputTokens:3,totalCost:999}
const event=(id,d)=>({id,runId:'work-job',type:'assistant.completed',payload:{responseId:id,text:'ok',usage,accountDebit:d}})
const fixture=t=>{
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const b={db,profile:'test',wb:{instance:'agent',getOwnerAccount:()=>route.accountId,tasks:{},experts:{list:()=>[]}}}
  const data={scope:'scope',session:'s',core:{},directory:{},board:{team:{reserveMicros:12,members:[]},external:[],cards:[]}}
  function reserve(id,r=route){
    const job={id}
    boardReserve(b,data,job,'reviewer',r)
    return job
  }
  const view=()=>boardExtras(b,data,data.board).execution
  const read=id=>view().calls.find(c=>c.job===id)
  function settle(id,events,r=route,ok=true){
    const job=reserve(id,r),meter=nativeUsage(r)
    for(const e of events)meter.add(e.payload.usage,e.id,e.payload.accountDebit)
    if(ok)meter.finish?.()
    boardSettle(b,data,job,{ok,usage:{...meter.result(),wireModel:r.model}})
    return read(id)
  }
  return {db,b,data,view,reserve,settle,read}
}

test('exact AccountPort charges survive an assistant replay and count once per event, never per card or forwarded receipt',async t=>{
  const {db,b,data,view,reserve,settle,read}=fixture(t)
  const job=reserve('first'),meter=nativeUsage(route)
  boardRun(b,data,job,'work-job','session',route)
  const a=event('first-message',debit()),second=event('next-message',debit('b','0.00123456'))
  const fake={call:async()=>({events:[a,a,{...second,runId:'another'},event('duplicate',debit()),second,
    {...a,payload:{...a.payload,ownerReceipt:true,accountDebit:debit('e')}}]})}
  await answer(fake,'session','work-job',meter.add)
  meter.finish()
  const measured={...meter.result(),wireModel:route.model}
  assert.doesNotMatch(JSON.stringify(measured),/first-message|accountDebit|totalCost|aaaaaaa/)
  boardSettle(b,data,job,{ok:true,usage:measured})
  boardSettle(b,data,job,{ok:false,usage:{}})
  assert.equal(read(job.id).charge,null)
  assert.equal(read(job.id).usage.inputTokens,24)
  assert.deepEqual(read(job.id).usage.accountDebit,
    {version:1,currency:'USD',charge:'0.00123457',items:2,expected:2,complete:true})
  assert.deepEqual(view().totals.accountDebit,read(job.id).usage.accountDebit)
  assert.equal(view().totals.micros,1235)
  assert.equal(view().totals.heldMicros,0)
  assert.equal(view().totals.unknown,0)
  assert.equal(db.prepare('SELECT count(*) n FROM board_account_runs').get().n,0)
  assert.doesNotMatch(JSON.stringify(view()),/first-message|demo|aaaaaaa|eventHash/)
  assert.equal(settle('forwarded',[a]).usage.accountDebit.charge,null)
  assert.equal(view().totals.accountDebit.charge,'0.00123457')
  assert.equal(view().totals.unknown,1)
})
test('nested provider data, serialized tasks, CLI and mismatched account receipts cannot claim verified charges',t=>{
  const {b,data,reserve,settle,view}=fixture(t)
  for(const [i,invalid] of [undefined,{currency:'EUR'},{charge:1},{charge:'-0.00000001'},{charge:'1.00'},
    {model:'different'},{version:2},{eventHash:'wrong'}].entries()){
    const bad=event('id',invalid&&{...debit(),...invalid})
    bad.payload.usage={...usage,accountDebit:debit()}
    assert.equal(settle('invalid'+i,[bad]).usage.accountDebit.charge,null)
  }
  const same=event('key',debit())
  assert.equal(settle('wrong-auth',[same],{...route,auth:'env'}).usage.accountDebit,undefined)
  assert.equal(settle('wrong-endpoint',[same],{...route,baseUrl:route.baseUrl+'.invalid'}).usage.accountDebit,undefined)
  assert.equal(settle('cli',[same],{...route,kind:'codex'}).usage.accountDebit,undefined)
  const fake=reserve('task')
  boardSettle(b,data,fake,{ok:true,usage:{...usage,cost:{total:4},accountDebit:{...debit(),complete:true}}})
  assert.equal(view().calls[0].usage.accountDebit.charge,null)
  const meter=nativeUsage({...route,accountId:'other'})
  meter.add(usage,'same',debit());meter.finish()
  boardSettle(b,data,reserve('wrong-owner'),{ok:true,usage:meter.result()})
  assert.equal(view().totals.accountDebit.charge,null)
  assert.equal(view().totals.reportedMicros,2997000000)
})
test('unknown replies remain unresolved, partial and failed debits retain their verified subtotal and the budget counts each hold once',t=>{
  const {settle,view}=fixture(t)
  const partial=settle('partial',[event('a',debit()),event('b')])
  assert.deepEqual(partial.usage.accountDebit,{version:1,currency:'USD',charge:'0.00000001',items:1,expected:2,complete:false})
  assert.equal(view().totals.micros,12)
  assert.equal(settle('failed',[event('c',debit('c','0.00003005'))],route,false).usage.accountDebit.complete,false)
  assert.equal(view().totals.accountDebit.charge,'0.00003006')
  assert.equal(view().totals.unknown,2)
  assert.equal(view().totals.micros,43)
  assert.equal(settle('conflict',[event('d',debit('d')),event('d',debit('f'))]).usage.accountDebit.charge,null)
  assert.equal(settle('empty',[]).usage.accountDebit.charge,null)
})
test('recovery reads only the original owner, session and kernel run, even when a task receipt was lost',async t=>{
  const {db,b,data,reserve,view,read}=fixture(t)
  const job=reserve('proposal/review')
  db.prepare('INSERT INTO board_proposals(scope,request) VALUES(?,?)').run(data.scope,'proposal')
  boardChangeReceipt(b,'proposal','review-started',{run:'work-job',session:'session',route})
  boardChangeReceipt(b,'proposal','end','unknown')
  assert.equal(read(job.id).status,'unknown')
  let count=0
  const core={call:async(method,args)=>{
    count++
    assert.equal(args.runId,'work-job')
    if(method==='run.status')return {status:'completed'}
    assert.equal(method,'event.replay')
    assert.equal(args.sessionId,'session')
    if(!args.afterSeq)return {events:[{...event('id',debit('d')),runId:'wrong'}],has_more:true,next_cursor:7}
    assert.equal(args.afterSeq,7)
    return {events:[event('actual',debit())]}
  }}
  b.wb.getOwnerAccount=()=>null
  await recoverBoardDebits(b,core)
  assert.equal(count,0)
  b.wb.getOwnerAccount=()=>route.accountId
  await recoverBoardDebits(b,core,true)
  assert.equal(recoverBoardDebits(b,core,true),undefined)
  assert.equal(count,3)
  boardSettle(b,data,job,{ok:true,usage:{accountDebit:debit('d','1.00000000'),totalCost:1}})
  assert.equal(read(job.id).status,'unknown')
  assert.equal(view().totals.accountDebit.charge,'0.00000001')
  assert.equal(view().totals.unknown,0)
  assert.equal(db.prepare('SELECT count(*) n FROM board_account_debits').get().n,1)
})

test('late receipts reconcile on a throttled board read, skip live work and never lower the number of expected debits',async t=>{
  t.mock.timers.enable({apis:['Date'],now:Date.now()})
  const {db,b,data,reserve,read,view}=fixture(t)
  let replays=0,events=[event('one',debit())]
  const core={call:async method=>{
    if(method==='run.status')return {status:'completed'}
    assert.equal(method,'event.replay')
    replays++
    return {events}
  }}
  await recoverBoardDebits(b,core)
  const job=reserve('late')
  boardRun(b,data,job,'work-job','isolated',route)
  t.mock.timers.tick(16000)
  await recoverBoardDebits(b,core,true)
  assert.equal(replays,0)
  assert.equal(read(job.id).status,'reserved')
  const meter=nativeUsage(route)
  meter.add(usage,'one',debit())
  meter.add(usage,'two',undefined)
  meter.finish()
  boardSettle(b,data,job,{ok:true,usage:meter.result()})
  assert.equal(db.prepare('SELECT COUNT(*) n FROM board_account_runs').get().n,1)
  assert.equal(view().totals.unknown,1)
  assert.equal(recoverBoardDebits(b,core,true),undefined)
  t.mock.timers.tick(16000)
  await Promise.all([recoverBoardDebits(b,core,true),recoverBoardDebits(b,core,true)])
  assert.equal(replays,1)
  assert.equal(read(job.id).usage.accountDebit.expected,2)
  assert.equal(view().totals.unknown,1)
  events=[...events,event('two',debit('b','0.00000100'))]
  t.mock.timers.tick(16000)
  await recoverBoardDebits(b,core,true)
  assert.equal(replays,2)
  assert.equal(view().totals.accountDebit.charge,'0.00000101')
  assert.equal(view().totals.heldMicros,0)
  assert.equal(view().totals.unknown,0)
  assert.equal(read(job.id).status,'completed')
  assert.equal(db.prepare('SELECT COUNT(*) n FROM board_account_runs').get().n,0)
})

test('round exports include all 43 reservations, exclude older rounds and never expose raw IDs or hashes',t=>{
  const {b,data,settle,view}=fixture(t)
  Object.assign(data.board,{round:2,attempts:[],used:43})
  data.changes=[]
  settle('old',[event('private',debit('a','0.10000000'))])
  for(let i=0;i<43;i++)settle('job-'+i,[event('private-'+i,{...debit(),eventHash:i.toString(16).padStart(64,'0')})])
  assert.equal(view().calls.length,40)
  assert.equal(view().totals.accountDebit.charge,'0.10000043')
  assert.equal(view().roundDebit.charge,'0.00000043')
  assert.equal(view().roundLedger.breakdown[0].calls,43)
  const report=evidence(b,data)
  assert.equal(report.calls.length,43)
  assert.equal(report.completeCosts,true)
  assert.deepEqual(report.accountDebit,view().roundDebit)
  assert.doesNotMatch(JSON.stringify(report),/private-|eventHash|accountId/)
  settle('last',[])
  data.board.used++
  assert.equal(evidence(b,data).completeCosts,false)
  assert.equal(view().roundDebit.complete,false)
  assert.equal(view().roundDebit.charge,'0.00000043')
})

test('native pending hashes reconcile only with the same account, remote ID, model and token counts',async t=>{
  t.mock.timers.enable({apis:['Date'],now:Date.now()})
  const {db,b,data,reserve,view}=fixture(t)
  const job=reserve('awaiting'),counts={...usage,cacheReadTokens:0}
  boardRun(b,data,job,'work-job','bound-session',route)
  const pending={...debit(),pending:true}
  delete pending.charge
  const meter=nativeUsage(route)
  meter.add(counts,'local-id',pending)
  meter.finish()
  boardSettle(b,data,job,{ok:true,usage:meter.result()})
  const walletRow={eventHash:pending.eventHash,model:route.model,prompt:12,completion:3,cached:0,charge:'0.07416000'}
  let items=[walletRow],lookups=0
  const core={config:{...route,accountId:'other'},call:async(method,p)=>{
    if(method==='run.status')return {status:'completed'}
    assert.equal(method,'event.replay')
    assert.equal(p.sessionId,'bound-session')
    return {events:[{runId:'work-job',type:'assistant.completed',payload:{usage:counts,responseId:'local-id',accountDebit:pending}}]}
  },balance:async()=>{lookups++;return {usage:{currency:'USD',items}}}}
  await recoverBoardDebits(b,core)
  assert.equal(lookups,0)
  assert.equal(view().totals.unknown,1)
  core.config={...route,desktop:true}
  t.mock.timers.tick(1800001)
  await recoverBoardDebits(b,core)
  assert.equal(lookups,0)
  core.config=route
  for(const change of [{model:'wrong'},{completion:4},{prompt:8},{cached:1},{eventHash:'a'.repeat(63)+'b'},{charge:'1'}]){
    items=[{...walletRow,...change}]
    t.mock.timers.tick(1800001)
    await recoverBoardDebits(b,core)
    assert.equal(view().totals.unknown,1)
  }
  items=[walletRow,walletRow]
  t.mock.timers.tick(1800001)
  await recoverBoardDebits(b,core)
  assert.equal(view().totals.unknown,1)
  items=[walletRow]
  t.mock.timers.tick(1800001)
  await recoverBoardDebits(b,core)
  assert.equal(view().totals.accountDebit.charge,'0.07416000')
  assert.equal(view().totals.unknown,0)
  assert.equal(db.prepare('SELECT COUNT(*) n FROM board_account_runs').get().n,0)
})

test('late fourth-page charge survives restart, UTC rollover and sealing with an immutable original and one correction',async t=>{
  t.mock.timers.enable({apis:['Date'],now:Date.UTC(2026,11,30,23,59,59)})
  const {db,b,data,reserve,view}=fixture(t)
  Object.assign(data.board,{attempts:[],round:'sealed',used:1})
  data.changes=[]
  const job=reserve('later'),counts={...usage,cacheReadTokens:0}
  const pending={...debit(),pending:true}
  delete pending.charge
  boardRun(b,data,job,'work-job','bound-session',route)
  const meter=nativeUsage(route)
  meter.add(counts,'only',pending)
  meter.finish()
  boardSettle(b,data,job,{ok:true,usage:meter.result()})
  const saved={...data.board,evidence:evidence(b,data)},original=JSON.stringify(saved)
  Object.assign(data.board,{round:'new',used:0})
  const lookups=[]
  const core={config:route,call:async method=>{
    if(method==='run.status')return {status:'completed'}
    assert.equal(method,'event.replay')
    return {events:[{runId:'work-job',type:'assistant.completed',payload:{usage:counts,responseId:'only',accountDebit:pending}}]}
  },balance:async before=>{
    lookups.push(before)
    const index=Number(before??1)
    const row={eventHash:pending.eventHash,model:route.model,prompt:12,completion:3,cached:0,charge:'0.01234567'}
    return {usage:{currency:'USD',items:index===4?[row]:[],next:String(index+1)}}
  }}
  await recoverBoardDebits(b,core)
  assert.deepEqual(lookups,[undefined,'2','3'])
  const restarted={...b}
  await recoverBoardDebits(restarted,core)
  assert.equal(lookups.length,3)
  assert.equal(settledRound(b,data,'sealed',saved).roundLedger.unknown,1)
  t.mock.timers.tick(16000)
  const background=recoverBoardDebits(restarted,core,true,true)
  assert.equal(recoverBoardDebits(restarted,core,true),undefined)
  await background
  assert.deepEqual(lookups,[undefined,'2','3','4'])
  assert.equal(view().totals.calls,0)
  assert.equal(view().roundLedger.calls,0)
  const result=settledRound(restarted,data,'sealed',saved)
  assert.equal(result.corrections.length,1)
  assert.equal(result.corrections[0].kind,'automatic')
  assert.equal(result.evidence.calls[0].usage.accountDebit.charge,'0.01234567')
  assert.equal(result.evidence.completeCosts,true)
  assert.equal(result.evidence.sealedCosts.completeCosts,false)
  assert.equal(result.roundLedger.accountDebit.charge,'0.01234567')
  assert.equal(JSON.stringify(saved),original)
  assert.equal(db.prepare('SELECT COUNT(*) n FROM board_debit_retry').get().n,0)
  assert.equal(db.prepare('SELECT COUNT(*) n FROM board_debit_cursor').get().n,0)
  assert.doesNotMatch(JSON.stringify(result),/eventHash|bound-session/)
})

test('only a linked generation-zero kernel failure can rule out dispatch, without minting a debit or refunding a call',async t=>{
  const home=mkdtempSync(join(tmpdir(),'opencot-debit-test-'))
  const runtime=new DatabaseSync(join(home,'runtime.sqlite'))
  t.after(()=>{runtime.close();rmSync(home,{recursive:true,force:true})})
  const {b,db,data,reserve,settle,view,read}=fixture(t)
  Object.assign(data.board,{round:'preflight',used:2,attempts:[]})
  data.changes=[]
  settle('verified',[event('one',debit())])
  const job=reserve('rejected')
  const run='work-job',session='bound-child',lane='main',error='agent error: 无法验证 OpenCoT 账号，请检查连接并重新登录。'
  boardRun(b,data,job,run,session,route)
  boardSettle(b,data,job,{ok:false,usage:{wireModel:route.model,failure:'unknown',dispatch:'account-rejected'}})
  assert.equal(view().roundLedger.unknown,1)
  assert.equal(read(job.id).usage.dispatch,undefined)
  const original=evidence(b,data)
  const events=['run.accepted','run.started','run.failed'].map((type,i)=>({runId:run,sessionId:session,laneId:lane,
    type,eventId:'e'+i,sessionSeq:i+1,payload:i===2?{error}:{}}))
  const end=events[2].eventId
  const core={home,config:route,call:async method=>{
    if(method==='run.status')return {id:run,sessionId:session,laneId:lane,status:'failed',checkpointEventId:end}
    assert.equal(method,'event.replay')
    return {events,has_more:false,next_cursor:3}
  }}
  runtime.exec(`CREATE TABLE runs(id,session_id,lane_id,status,request_metadata_json,checkpoint_event_id);
    CREATE TABLE agent_events(run_id,session_id,lane_id,operation_id,event_id,session_seq,event_type,payload_json);
    CREATE TABLE run_checkpoints(run_id,last_event_id,last_session_seq,state_json);`)
  runtime.prepare('INSERT INTO runs VALUES(?,?,?,?,?,?)').run(run,session,lane,'failed',
    JSON.stringify({providerId:'opencot-account-'+route.accountId,model:route.model}),end)
  const insert=runtime.prepare('INSERT INTO agent_events VALUES(?,?,?,NULL,?,?,?,?)')
  for(const e of events)insert.run(run,session,lane,e.eventId,e.sessionSeq,JSON.stringify(e.type),JSON.stringify(e.payload))
  const save=patch=>{
    runtime.exec('DELETE FROM run_checkpoints')
    runtime.prepare('INSERT INTO run_checkpoints VALUES(?,?,?,?)').run(run,end,3,JSON.stringify({runId:run,status:'failed',
      lastEventId:end,messages:[{role:'user'}],generation:0,pendingToolCalls:[],...patch}))
  }
  const restart=()=>recoverBoardDebits({...b},core)
  save({generation:1})
  await restart()
  db.prepare('UPDATE board_debit_retry SET next=?').run(Date.now()+1800000)
  for(const patch of [{generation:1},{generation:undefined},{generation:false},{lastEventId:'different'},
    {messages:[{role:'assistant'}]},{pendingToolCalls:[{}]},{compaction:{}},{partialResponse:{}},{completedToolCalls:['one']}]){
    save(patch)
    await restart()
    assert.equal(view().roundLedger.unknown,1)
  }
  save({})
  core.config={...route,accountId:'other'}
  await restart()
  assert.equal(view().roundLedger.unknown,1)
  core.config=route
  events[2].payload.error='LLM_FAILURE '+error
  await restart()
  assert.equal(view().roundLedger.unknown,1)
  events[2].payload.error=error
  insert.run(run,session,lane,'hidden',4,'"assistant.completed"','{}')
  await restart()
  assert.equal(view().roundLedger.unknown,1)
  runtime.exec("DELETE FROM agent_events WHERE event_id='hidden'")
  await restart()
  await restart()
  assert.equal(read(job.id).charge,null)
  assert.deepEqual(read(job.id).usage,{failure:'login',dispatch:'account-rejected'})
  for(const l of [view().roundLedger,view().totals]){
    assert.equal(l.calls,2)
    assert.equal(l.accountRejected,1)
    assert.equal(l.unknown,0)
    assert.equal(l.heldMicros,0)
    assert.equal(l.accountDebit.items,1)
    assert.equal(l.accountDebit.charge,'0.00000001')
  }
  const audit=settledRound(b,data,data.board.round,{...data.board,evidence:original}).evidence
  assert.equal(audit.calls[0].usage.accountDebit,undefined)
  assert.equal(audit.sealedCosts.roundLedger.unknown,1)
  assert.equal(audit.corrections.length,1)
  assert.equal(db.prepare('SELECT COUNT(*) n FROM board_account_debits').get().n,1)
  assert.equal(db.prepare('SELECT COUNT(*) n FROM board_account_runs').get().n,0)
  db.exec("INSERT INTO board_caps SELECT owner,'v1','{\"calls\":2,\"micros\":0}' FROM board_calls LIMIT 1")
  assert.throws(()=>reserve('must-not-refund'),/调用已达上限/)
})

test('soft threshold never charges a hold, stops a later wave once and requires explicit owner action to raise it',t=>{
  const {b,data,reserve,view}=fixture(t)
  Object.assign(data,{stamp:'fresh'})
  Object.assign(data.board,{attempts:[],round:'limited',used:0,lead:{id:'lead',state:'working'}})
  Object.assign(data.board.team,{budget:8,softMicros:1})
  const one=reserve('first'),two=reserve('second')
  data.board.used=2
  assert.equal(pauseForBudget(b,data),false)
  for(const [job,id,cost] of [[one,'a','0.00000099'],[two,'b','0.00000001']]){
    const meter=nativeUsage(route)
    meter.add(usage,id,debit(id,cost));meter.finish()
    boardSettle(b,data,job,{ok:true,usage:meter.result()})
    assert.equal(pauseForBudget(b,data),job===two)
  }
  const first=structuredClone(data.board.lead)
  assert.equal(first.state,'interrupted')
  assert.equal(pauseForBudget(b,data),true)
  assert.deepEqual(data.board.lead,first)
  assert.throws(()=>reserve('next'),/费用软阈值/)
  assert.equal(view().roundLedger.spentMicros,1)
  Object.assign(b,{active:new Map(),data:()=>data,save(){},view})
  const adjust=(softMicros,confirm=true,revision=data.stamp)=>boardCommand(b,{},data,{op:'project-soft-limit',
    policy:{softMicros},confirm,revision},new Set(),()=>{})
  assert.throws(()=>adjust(5,false))
  assert.throws(()=>adjust(5,true,'old'))
  assert.throws(()=>adjust(-1))
  b.active.set(data.scope,true)
  assert.throws(()=>adjust(5))
  b.active.clear()
  adjust(5)
  assert.equal(pauseForBudget(b,data,true),false)
  assert.equal(data.board.lead.state,'interrupted')
  reserve('next')
  assert.equal(view().totals.calls,3)
})

test('free preview enumerates all six roles, the current payer only and remaining repair capacity',t=>{
  const {b,data,view}=fixture(t)
  const members=['owner','firmware','desktop','hardware','test','review']
  const roles=members.map(uid=>({uid,roleName:uid,expertRevision:'rev'}))
  data.board.team={members,lead:members[0],budget:12,crew:{roles,reviewerUid:'review'}}
  Object.assign(data.board,{used:0,round:'free'})
  data.core.config={...route,desktop:true}
  b.wb.models={profiles:[data.core.config,{...data.core.config,model:'other'},{...route,model:'foreign',accountId:'other'}]}
  b.wb.experts={list:()=>members.map(agentUid=>({agentUid,revision:'rev'})),runtime:{source:()=>data.core.config}}
  const {preview,totals}=view()
  assert.equal(totals.calls,0)
  assert.equal(preview.bindings.length,6)
  assert.equal(preview.retrySlots,3)
  assert.equal(preview.estimateMicros,undefined)
  assert.equal(preview.calls,7)
  assert.deepEqual(preview.choices,[route.model,'other'])
  assert.ok(preview.bindings.every(x=>x.enabled&&x.route.accountOrigin==='desktop'))
  assert.doesNotMatch(JSON.stringify(preview),/foreign|accountId|demo/)
})

for(const sealed of [false,true])test('legacy wallet association is explicit, unique, rechecked and itemized outside automatic evidence '+(sealed?'after close':'while open'),async t=>{
  const {db,b,data,view,reserve,settle}=fixture(t)
  const counts={...usage,cacheReadTokens:0}
  const walletRow={eventHash:'d'.repeat(64),model:route.model,prompt:12,completion:3,cached:0,charge:'0.07416000',
    created:new Date().toISOString()}
  let items=[walletRow]
  const job={id:'expert-app',uid:'role',session:'project',parent:'agent-project',round:'round1',run:'work-job',state:'done',revision:'ref'}
  const runEvent={runId:job.run,type:'assistant.completed',payload:{usage:counts,responseId:'local-id'}}
  const core=data.core={config:route,call:async(method,p)=>{
    if(method==='run.status')return {status:'completed'}
    assert.equal(method,'event.replay')
    assert.equal(p.sessionId,job.parent+':subagent:'+job.id)
    return {events:[runEvent]}
  },balance:async()=>({usage:{currency:'USD',items}})}
  Object.assign(data,{stamp:'fresh',directory:{project:'registered'},changes:[]})
  Object.assign(data.board,{attempts:[job],used:2,round:job.round})
  Object.assign(b,{active:new Map(),context:()=>data,data:()=>({...data,extras:{execution:view()}}),view:()=>({execution:view()})})
  b.wb.tasks.transaction=f=>{db.exec('BEGIN');try{f();db.exec('COMMIT')}catch(e){db.exec('ROLLBACK');throw e}}
  db.exec('CREATE TABLE expert_delegations(profile,task,uid,state,child,run,project,session,parent,revision)')
  db.prepare('INSERT INTO expert_delegations VALUES(?,?,?,?,?,?,?,?,?,?)')
    .run(b.profile,job.id,job.uid,job.state,job.parent+':subagent:'+job.id,job.run,data.directory.project,job.session,job.parent,job.revision)
  settle('paid',[event('earlier',debit('a','0.00000001'))])
  boardReserve(b,data,job,job.uid,route)
  const meter=nativeUsage(route)
  meter.add(counts,'local-id');meter.finish()
  boardSettle(b,data,job,{ok:true,usage:{...meter.result(),wireModel:route.model}})
  const time=Date.parse(walletRow.created)
  db.prepare('UPDATE board_calls SET started=?,finished=? WHERE job=?').run(time-1,time+1,job.id)
  let archive
  if(sealed){
    archive={...structuredClone(data.board),evidence:evidence(b,data)}
    delete archive.attempts[0].session
    delete archive.attempts[0].parent
    db.exec('CREATE TABLE project_board_history(profile,scope,id,body)')
    db.prepare('INSERT INTO project_board_history VALUES(?,?,?,?)').run(b.profile,data.scope,job.round,JSON.stringify(archive))
    data.board={...data.board,round:'next',attempts:[],used:0}
  }
  function invoke(op,extra={}){
    return boardCommand(b,core,data,{op,...(sealed?{id:job.round}:{}),...extra},new Set(),()=>{})
  }
  const suggest=async()=>(await invoke('project-reconcile')).reconciliation.rows
  const link=ticket=>invoke('project-link-debit',{ticket,job:job.id,confirm:true,revision:'fresh'})
  const [first]=await suggest()
  assert.equal(first.amount,walletRow.charge)
  assert.ok(first.ticket)
  assert.doesNotMatch(JSON.stringify(first),/eventHash|local-id|bound-session/)
  assert.equal(view().roundLedger.unknown,sealed?0:1)
  await assert.rejects(invoke('project-link-debit',{ticket:first.ticket,job:job.id,revision:'fresh'}))
  items=[{...walletRow,charge:'0.00000002'}]
  await assert.rejects(link(first.ticket))
  items=[{...walletRow,created:new Date(time+10000).toISOString()}]
  assert.deepEqual(await suggest(),[])
  items=[walletRow,{...walletRow,eventHash:'b'.repeat(64)}]
  assert.ok((await suggest()).every(r=>!r.ticket))
  items=[{...walletRow,eventHash:'a'.repeat(64)}]
  assert.deepEqual(await suggest(),[])
  items=[walletRow]
  const [{ticket}]=await suggest()
  const {execution}=await link(ticket)
  await assert.rejects(link(ticket))
  assert.deepEqual(await suggest(),[])
  const report=settledRound(b,data,job.round,archive??{...data.board,evidence:evidence(b,data)})
  for(const ledger of [execution.totals,report.roundLedger]){
    assert.equal(ledger.unknown,0)
    assert.equal(ledger.heldMicros,0)
    assert.equal(ledger.accountDebit.complete,false)
    assert.equal(ledger.accountDebit.charge,'0.00000001')
    assert.equal(ledger.manualDebit.charge,'0.07416000')
    assert.equal(ledger.reconciledDebit.charge,'0.07416001')
    assert.equal(ledger.reconciledDebit.complete,true)
    assert.equal(ledger.micros,74161)
  }
  assert.equal(execution.calls[0].usage.manualDebit.method,'owner')
  assert.equal(execution.calls[0].usage.accountDebit.charge,null)
  const exported=report.evidence
  assert.equal(exported.completeCosts,false)
  assert.equal(exported.reconciledCosts,true)
  assert.deepEqual(exported.roundLedger.settlement,{automatic:1,manual:1,pending:0,complete:true})
  assert.equal(report.corrections[0].kind,'owner')
  if(sealed){
    assert.equal(archive.evidence.reconciledCosts,false)
    assert.equal(exported.sealedCosts.reconciledCosts,false)
    assert.equal(exported.calls[0].usage.manualDebit.method,'owner')
    assert.equal(JSON.parse(db.prepare('SELECT body FROM project_board_history').get().body).evidence.reconciledCosts,false)
  }
  assert.equal(db.prepare('SELECT COUNT(*) n FROM board_account_debits').get().n,2)
  assert.doesNotMatch(JSON.stringify(execution),/eventHash|local-id/)
})

test('one round ledger assigns real debits to the original Lead stages and members across views, retries and model changes',t=>{
  const {db,b,data,view}=fixture(t)
  const team=data.board.team
  Object.assign(team,{budget:10,members:['a','b','c'],crew:{roles:[
    {uid:'a',roleName:'Lead'},{uid:'b',roleName:'Firmware'},{uid:'c',roleName:'Reviewer'}]}})
  Object.assign(data.board,{round:'round1',attempts:[],used:0})
  data.changes=[]
  function invoke(leadStage,uid,id,model,hash,price){
    const job={id,leadStage,op:leadStage==='plan'?'plan':'run'},source={...route,model}
    boardReserve(b,data,job,uid,source)
    data.board.used++
    if(!hash)return
    const meter=nativeUsage(source)
    meter.add(usage,id,{...debit(hash,price),model})
    meter.finish()
    const result={ok:true,usage:meter.result()}
    boardSettle(b,data,job,result)
    boardSettle(b,data,job,result)
  }
  invoke('plan','a','planning','astra','a','0.00000000')
  invoke('member','b','contribute','luna','b','0.00000001')
  invoke('member','b','retry','luna','c','0.01000001')
  invoke('review','c','check','sol','d','0.00001000')
  invoke('report','a','summary','astra','e','0.00000023')
  team.crew.roles[1].roleName='Reassigned'
  const {roundLedger}=view()
  assert.equal(roundLedger.limit,10)
  assert.equal(roundLedger.calls,5)
  assert.equal(roundLedger.unknown,0)
  assert.equal(roundLedger.accountDebit.charge,'0.01001025')
  assert.equal(roundLedger.micros,10011)
  assert.deepEqual(roundLedger.breakdown.map(x=>[x.stage,x.role,x.model,x.calls,x.accountDebit.charge]),[
    ['plan','Lead','astra',1,'0.00000000'],['member','Firmware','luna',2,'0.01000002'],
    ['review','Reviewer','sol',1,'0.00001000'],['report','Lead','astra',1,'0.00000023']])
  assert.deepEqual(boardExtras(b,{...data,session:'other'},data.board).execution.roundLedger,roundLedger)
  assert.deepEqual(evidence(b,data).roundLedger,roundLedger)
  assert.doesNotMatch(JSON.stringify(roundLedger),/accountId|eventHash|Reassigned/)
  invoke('report','a','forwarded','astra','e','0.00000023')
  invoke('report','a','pending','astra')
  const partial=view().roundLedger
  assert.equal(partial.unknown,2)
  assert.equal(partial.heldMicros,24)
  assert.equal(partial.accountDebit.charge,roundLedger.accountDebit.charge)
  assert.equal(partial.accountDebit.complete,false)
  assert.equal(db.prepare('SELECT COUNT(*) n FROM board_account_debits').get().n,5)
  data.board.round='round2'
  assert.equal(view().roundLedger,undefined)
  assert.equal(evidence(b,data).completeCosts,false)
  assert.deepEqual(evidence(b,data).calls,[])
})

test('an isolated Crew child binds its work run and passes evidence to settlement but not task.complete JSON',async t=>{
  const {db,b,data,reserve,read}=fixture(t)
  const job=reserve('expert-job'),parent='agent-s',child=parent+':subagent:'+job.id
  const entry={agentUid:'reviewer',revision:'rev',id:'id',name:'name',runtime:{skills:[]},read:true}
  const experts=new ProjectExperts({db,profile:b.profile},{})
  experts.list=()=>[entry]
  experts.document=()=>entry
  experts.runtime.source=()=>route
  const signal=new AbortController().signal
  const work={start:()=>({id:'work-job',sessionId:child,key:'job',allowed:new Set(),events:[],controller:{signal}}),finish(){}}
  let taskJson
  const core={config:route,call:async(method,p)=>{
    if(method==='task.create')return {task:{id:job.id,parentSessionId:parent,childSessionId:child,status:'planned'}}
    if(method==='task.start')return {task:{status:'running',childSessionId:child}}
    if(method==='session.get')return {session:{id:child,ownerTaskId:job.id,kind:'subagent',workspaceId:'agent',parentSessionId:parent}}
    if(method==='tool.catalog')return {groups:[]}
    if(method==='work.start')return {id:'work-job'}
    if(method==='run.status')return {status:'completed'}
    if(method==='event.replay')return {events:[event('hidden',debit())]}
    if(method==='task.complete')taskJson=JSON.stringify(p)
    return {}
  }}
  const result=await experts.runChild(core,work,{session:'s',parent,entry,directory:{project:'project'},task:'test',body:'test',
    id:job.id,signal,reviewOnly:{verify(){},board:'bound',started:(...args)=>boardRun(b,data,job,...args)}})
  assert.equal(result.ok,true)
  assert.doesNotMatch(taskJson,/hidden|accountDebit|eventHash|totalCost/)
  assert.equal(db.prepare('SELECT run FROM board_account_runs').get().run,'work-job')
  boardSettle(b,data,job,result)
  assert.equal(read(job.id).usage.accountDebit.charge,'0.00000001')
})

test('route-probe solicits only a mock kernel and records authorized debits even before later failure',async t=>{
  const {db,b,data,view}=fixture(t)
  const engines=new Engines({db,profile:b.profile,config:{workspace:'project'}})
  Object.assign(b,{active:new Set(),data:()=>data,view,save(){},origin:()=>({route})})
  Object.assign(b.wb.tasks,{transaction:f=>f(),plugins:{engines}})
  b.wb.experts.list=()=>[{agentUid:'reviewer'}]
  Object.assign(data.board.team,{budget:10,members:['reviewer']})
  Object.assign(data.board,{used:0})
  data.stamp='v'
  let requests=0
  data.core={config:route,call:async(method,p)=>{
    if(method==='tool.catalog')return {groups:[]}
    if(method==='run.start'){requests++;return {runId:'run-'+requests}}
    if(method==='run.status')return {status:requests===1?'completed':'failed'}
    if(method==='event.replay')return {events:[{...event('msg',debit(requests===1?'d':'e')),runId:p.runId}]}
    return {}
  }}
  const cmd=(op,args)=>boardCommand(b,data.core,data,{...args,uid:'reviewer',op,confirm:true,revision:'v'},new Set(),()=>{})
  const status=await cmd('route-preview')
  assert.equal(requests,0)
  const a=await cmd('route-probe',status.routeCheck)
  assert.equal(a.calls[0].usage.accountDebit.charge,'0.00000001')
  const second=await cmd('route-probe',(await cmd('route-preview')).routeCheck)
  assert.equal(requests,2)
  assert.equal(second.calls[0].status,'failed')
  assert.equal(second.calls[0].usage.accountDebit.complete,false)
  assert.equal(second.roundDebit.charge,'0.00000002')
  assert.equal(second.totals.unknown,1)
})

test('rollback keeps the debit identity reusable after an interrupted database write, and explicit zero needs proof',t=>{
  const {db,b,data,reserve,read,view}=fixture(t)
  const job=reserve('attempt'),meter=nativeUsage(route)
  meter.add(usage,'first',debit('e','0.00000000'))
  meter.finish()
  const commit=()=>boardSettle(b,data,job,{ok:true,usage:meter.result()})
  db.exec("CREATE TRIGGER stop_charge BEFORE UPDATE ON board_calls BEGIN SELECT RAISE(ABORT,'interrupted'); END")
  assert.throws(commit,/interrupted/)
  assert.equal(read(job.id).status,'reserved')
  assert.equal(db.prepare('SELECT COUNT(*) n FROM board_account_debits').get().n,0)
  assert.equal(view().totals.accountDebit.charge,null)
  db.exec('DROP TRIGGER stop_charge')
  commit()
  assert.equal(read(job.id).usage.accountDebit.charge,'0.00000000')
  assert.equal(view().totals.unknown,0)
})

test('a reopened SQLite file keeps pending run bindings and durable deduplication without changing historic costs',async t=>{
  const dir=mkdtempSync(join(tmpdir(),'opencot-debit-test-'))
  const dbPath=join(dir,'scratch.sqlite')
  const {b,data}=fixture(t)
  let board={...b,db:new DatabaseSync(dbPath)}
  t.after(()=>{board.db.close();rmSync(dir,{recursive:true,force:true})})
  const open=()=>{
    board.db.close()
    board={...b,db:new DatabaseSync(dbPath)}
  }
  const original={id:'legacy'}
  boardReserve(board,data,original,'old',{...route,auth:'env'})
  boardSettle(board,data,original,{ok:true,usage:{totalCost:0.1234}})
  const historical=()=>JSON.stringify(board.db.prepare("SELECT * FROM board_calls WHERE job='legacy'").get())
  const saved=historical()
  const job={id:'in-flight'}
  boardReserve(board,data,job,'review',route)
  boardRun(board,data,job,'work-job','isolated',route)
  open()
  let replays=0
  const core={call:async method=>{
    if(method==='run.status')return {status:'completed'}
    assert.equal(method,'event.replay')
    replays++
    return {events:[event('raw-id',debit())]}
  }}
  await recoverBoardDebits(board,core)
  open()
  await recoverBoardDebits(board,core)
  const second={id:'repeat'}
  const meter=nativeUsage(route)
  meter.add(usage,'another-id',debit());meter.finish()
  boardReserve(board,data,second,'review',route)
  boardSettle(board,data,second,{ok:true,usage:meter.result()})
  const {totals,calls}=boardExtras(board,data,data.board).execution
  assert.equal(replays,1)
  assert.equal(totals.accountDebit.charge,'0.00000001')
  assert.equal(totals.reportedMicros,123400)
  assert.equal(calls.find(c=>c.job==='repeat').usage.accountDebit.charge,null)
  assert.equal(historical(),saved)
})
