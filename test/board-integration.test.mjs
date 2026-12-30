// SPDX-License-Identifier: MIT
import {DatabaseSync} from 'node:sqlite'
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {boardReviewer,boardTeam,checkTeam,boardReserve,boardSettle,boardExtras,boardCommand,boardProposalMatches} from '../src/board-integration.mjs'
import {ProjectReferences} from '../src/project-references.mjs'
function setup(t){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const entries=['lead','fw','ui','review'].map((agentUid,i)=>({agentUid,revision:String(i),name:i===3?'WS Reviewer':agentUid,read:true}))
  const engine=id=>({id,kind:id,model:'model-'+id,grant:id})
  const tickets=new Map()
  const engines={pin:engine,pinProject:engine,rows:()=>[],issue:(k,id,value)=>{const ticket=randomUUID();tickets.set(ticket,value);return {ticket}},
    take:ticket=>{const v=tickets.get(ticket);tickets.delete(ticket);return v}}
  const b={db,profile:'local',active:new Map(),origin:()=>({route:engine('review')}),
    wb:{experts:{list:()=>entries,runtime:{source:e=>engine(e.agentUid)}},
      tasks:{transaction:f=>{db.exec('BEGIN');try{f();db.exec('COMMIT')}catch(e){db.exec('ROLLBACK');throw e}},plugins:{engines}}}}
  const data={scope:'x',directory:{},core:{},session:'s',stamp:'stamp',board:{cards:[],external:[]}}
  const roles=entries.map(({agentUid:uid},i)=>({roleName:uid,memberId:'member'+i,uid,...(i===1||i===2?{folder:uid,engine:i===1?'codex':'claude'}:{})}))
  const bind=()=>boardTeam(b,data,{lead:'lead',budget:4,members:roles.map(r=>r.uid)},{crew:{id:'team',source:'desktop',version:'1',reviewerUid:'review',roles}},data.board)
  const team=data.board.team=bind()
  data.board.used=0
  b.data=()=>data;b.view=()=>({});b.save=()=>{}
  const command=o=>boardCommand(b,{},data,{...o,confirm:true,revision:data.stamp},new Set(),()=>{})
  return {b,entries,roles,team,bind,data,command}
}
test('Crew pins experts, engines and disjoint developer directories',t=>{
  const {b,data,team,entries,roles,bind}=setup(t)
  assert.equal(team.crew.roles[2].kind,'claude')
  roles[2].folder='FW/sub'
  assert.throws(bind,/互不重叠/)
  roles[2].folder='../ui'
  assert.throws(bind)
  entries[2].revision='changed'
  assert.throws(()=>checkTeam(b,data,team),/专家已变化/)
})
test('missing token counts cannot be reported as free or as measured zero',t=>{
  const {b,data}=setup(t)
  for(const [id,usage] of [['absent',{inputTokens:0,outputTokens:0,totalTokens:0}],['reported',{inputTokens:4,outputTokens:0}]]){
    boardReserve(b,data,{id},'fw',{model:'test'})
    boardSettle(b,data,{id},{ok:true,usage})
  }
  const {calls,totals}=boardExtras(b,data,data.board).execution
  assert.equal(calls.find(x=>x.job==='absent').usage.inputTokens,undefined)
  assert.equal(calls.find(x=>x.job==='reported').usage.outputTokens,0)
  assert.equal(totals.unknown,2)
})
test('a shared cap refuses a second board and rolls back a partial reservation',t=>{
  const {b,data,command}=setup(t)
  command({op:'project-policy',policy:{calls:1,micros:0}})
  const reserve=(id,scope)=>boardReserve(b,{...data,scope},{id},'fw',{model:'test'})
  assert.throws(()=>b.wb.tasks.transaction(()=>{reserve('1','a');reserve('2','b')}),/上限/)
  reserve('3','x')
  assert.throws(()=>reserve('4','b'),/上限/)
  boardSettle(b,data,{id:'3'},{ok:true,usage:{inputTokens:4}})
  boardSettle(b,data,{id:'3'},null)
  const {calls,totals}=boardExtras(b,data,data.board).execution
  assert.equal(calls[0].usage.inputTokens,4)
  assert.equal(calls[0].charge,null)
  assert.equal(totals.calls,1)
  command({op:'project-policy',policy:{calls:0,micros:50000}})
  assert.throws(()=>reserve('5','c'),/暂停/)
})
test('source preview belongs to its exact role, request, card and file',t=>{
  const {b,data,command}=setup(t)
  let sent=0
  b.wb.tasks.plugins.projectChanges={status:()=>({state:'external'}),command:(_,op)=>op==='preview-change'?{ticket:'permit'}:sent++}
  data.board.cards.push({id:'a',uid:'fw',state:'queued',title:'check'})
  const o={op:'project-prepare',id:'a',requestId:randomUUID(),file:'fw/foo.c'}
  assert.throws(()=>command({...o,file:'ui/foo.c'}))
  const act=()=>({...o,op:'project-execute',ticket:command(o).preview.ticket})
  assert.throws(()=>command({...act(),file:'fw/old.c'}))
  const valid=act()
  command(valid)
  assert.throws(()=>command(valid))
  assert.equal(sent,1)
  assert.equal(data.board.used,2)
  assert.ok(boardProposalMatches(b,data,'a',o.requestId))
  assert.ok(!boardProposalMatches(b,data,'b',o.requestId))
})
test('two handoffs and older than 40, no stale excerpts after removal, no foreign parents',async t=>{
  const {b:{db}}=setup(t)
  const session='wb-'+'a'.repeat(32),root='agent-'+session,next=root+'-rot-1',target=next+'-rot-2'
  const parents={[target]:next,[next]:root}
  const wb={db,scope:()=>({uid:'A'}),board:{context:()=>({scope:'one'}),view:()=>({})},tasks:{continuity:{thread:()=>({target})}}}
  const refs=new ProjectReferences(wb)
  const messages=Array.from({length:50},(_,i)=>({id:String(i),role:'user',text:i?'recent':'first choice',createdAt:Date.UTC(2026,1,1)}))
  const core={workbench:wb,call:async(_,{sessionId:id})=>({session:{id,agentUid:'A',workspaceId:'agent',parentSessionId:parents[id]},messages:id===root?messages:[]})}
  const collect=history=>refs.collect(core,{scope:'one'},session,undefined,history)
  const page={}
  assert.equal((await collect(page)).length,40)
  const [hit]=await collect({query:'choice',day:'2026-02-01'})
  assert.ok(hit.label.includes('前 2 段'))
  assert.equal((await collect({cursor:page.nextCursor})).at(-1).version,hit.version)
  assert.equal((await collect(hit.id))[0].version,hit.version)
  messages.shift()
  assert.equal((await collect(hit.id)).length,0)
  parents[next]='agent-wb-foreign'
  await assert.rejects(collect(hit.id))
})

test('a passed follow-up returns only to the original authorized project once',async t=>{
  const {b:{db}}=setup(t)
  db.exec("CREATE TABLE studio_runs(profile TEXT,id TEXT,kind TEXT,state TEXT,request TEXT,outputs TEXT,updated INTEGER,title TEXT)")
  const session='wb-'+'a'.repeat(32)
  const store=db.prepare("INSERT INTO studio_runs VALUES('local',?,'goal','completed',?,?,1,'周期检查')")
  store.run('root',JSON.stringify({originSession:session,originBoard:'A'}),'[]')
  store.run('child',JSON.stringify({follow:{root:'root'},passed:true}),JSON.stringify(['private-goal-body','ok']))
  const wb={db,profile:'local',board:{context:()=>({scope:'A',session,directory:{project:'project'}})},
    draftScope:()=> 'draft',models:{current:()=>({source:{model:'test'}})}}
  const refs=new ProjectReferences(wb),ctx={scope:'A',session},core={assistant:{agentUid:'uid'}}
  const [{delivered,text,...ref}]=refs.followUps(ctx)
  assert.equal(text,'private-goal-body')
  assert.equal(delivered,false)
  assert.equal(refs.followUps({...ctx,scope:'B'}).length,0)
  const o={op:'deliver',session,projectId:'project',draftScope:'draft',agentUid:'uid',ref,modelKey:refs.route(session).key,confirm:true}
  await assert.rejects(refs.command(core,{...o,modelKey:'stale'}))
  assert.equal((await refs.command(core,o)).replayed,false)
  assert.equal((await refs.command(core,o)).replayed,true)
  assert.equal(refs.followUps(ctx)[0].delivered,true)
  assert.doesNotMatch(JSON.stringify(db.prepare('SELECT * FROM project_deliveries').all()),/private-goal-body/)
  db.exec("DELETE FROM studio_runs WHERE id='root'")
  assert.equal(refs.followUps(ctx).length,0)
  await assert.rejects(refs.command(core,o))
})

test('a revised estimate applies only to a newly reserved matching model, never to strict settlement',t=>{
  const {b,data,command}=setup(t)
  const info=()=>boardExtras(b,data,data.board).execution
  const {identity}=info().routes.find(r=>r.uid==='fw').route
  const price=input=>command({op:'project-tariff',policy:{identity,input,output:3}})
  const reserve=id=>boardReserve(b,data,{id},'fw',b.wb.experts.runtime.source({agentUid:'fw'}))
  price(1)
  reserve('one')
  price(2)
  reserve('two')
  for(const id of ['one','two'])boardSettle(b,data,{id},{ok:true,usage:{inputTokens:25,outputTokens:4}})
  const [two,one]=info().calls
  assert.equal(one.usage.estimatedMicros,37)
  assert.equal(two.usage.estimatedMicros,62)
  assert.notEqual(two.route.rates.revision,one.route.rates.revision)
  assert.equal(info().totals.unknown,2)
  assert.equal(two.charge,null)
})
test('review identity survives namesakes and aliases but not loss of grant, authorship or revocation',t=>{
  const {b,data,team,entries,command}=setup(t)
  entries[3].name='独立复核'
  entries.push({...entries[3],agentUid:'other',name:'WS Reviewer'})
  assert.equal(boardReviewer(b,data,team,'fw').agentUid,'review')
  assert.throws(()=>boardReviewer(b,data,team,'review'),/复核人/)
  for(const reviewerUid of ['other','fw',undefined])assert.throws(()=>boardReviewer(b,data,{...team,crew:{...team.crew,reviewerUid}},'ui'),/复核人/)
  entries[3].read=false
  assert.throws(()=>checkTeam(b,data,team),/复核人/)
  entries[3].read=true
  command({op:'project-revoke'})
  assert.throws(()=>checkTeam(b,data,team),/停用/)
  assert.throws(()=>boardReviewer(b,data,team,'ui'),/复核人/)
})

test('a changed engine grant needs fresh confirmation, with no change to members, budget or old receipts',t=>{
  const {b,data,team,command}=setup(t)
  const original=team.crew.roles.find(x=>x.uid==='ui').engineVersion
  const pool=b.wb.tasks.plugins.engines
  const pin=pool.pinProject
  pool.pinProject=id=>({...pin(id),grant:'new grant'})
  pool.rows=()=>[{...pin('claude'),enabled:true}]
  const engine=boardExtras(b,data,data.board).execution.engines[0]
  const op={op:'project-rebind',uid:'ui',crewVersion:engine.version}
  assert.throws(()=>command({...op,crewVersion:original}),/解锁信息/)
  data.board.cards.push({id:'x',uid:'ui',worktreeId:'pending'})
  assert.throws(()=>command(op),/放弃旧候选/)
  data.board.cards[0]={id:'x',uid:'ui',state:'accepted',artifact:'old'}
  assert.throws(()=>command({...op,uid:'lead'}))
  command(op)
  assert.equal(data.board.engineRebindings[0].from,original)
  assert.equal(data.board.engineRebindings[0].to,engine.version)
  assert.equal(data.board.team.crew.roles.find(x=>x.uid==='ui').engineVersion,engine.version)
  assert.equal(data.board.cards[0].artifact,'old')
  assert.equal(data.board.used,0)
  assert.throws(()=>command(op))
})
