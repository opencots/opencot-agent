// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {createHash,randomUUID} from 'node:crypto'
import {appendFile,link,mkdir,mkdtemp,rm,unlink,utimes,writeFile} from 'node:fs/promises'
import {join,dirname} from 'node:path'
import {tmpdir} from 'node:os'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {CodexObserver,ServiceObserver} from '../src/codex-observer.mjs'
import {runController} from '../src/user-executor.mjs'
import {DesktopRelay} from '../src/native-desktop.mjs'
import {ProjectBoard} from '../src/project-board.mjs'

async function rollout(root,project){
  const dir=join(root,'2026','12','20'),id=randomUUID()
  await mkdir(dir,{recursive:true})
  const file=join(dir,'rollout-2026-12-20T16-33-18-'+id+'.jsonl')
  const emit=(type,payload)=>appendFile(file,JSON.stringify({type,payload})+'\n')
  await emit('session_meta',{id,cwd:project,secret:'must-not-leak'})
  await emit('event_msg',{type:'task_started'})
  return {id,file,emit}
}

test('project-only Codex observer never follows a replaced log or exposes transcript content',async t=>{
  const base=await mkdtemp(join(tmpdir(),'board-test-'))
  t.after(()=>rm(base,{recursive:true,force:true}))
  const project=join(base,'project'),other=join(base,'other')
  const r=await rollout(base,project)
  const foreign=await rollout(base,other)
  const reader=new CodexObserver(base)
  assert.throws(()=>reader.bind(project,foreign.id))
  assert.throws(()=>reader.bind(project,'../'+r.id))
  assert.equal(reader.discover(project).length,1)
  const binding=reader.bind(project,r.id)
  assert.equal(reader.status(project,binding).state,'running')
  await r.emit('response_item',{type:'function_call',name:'request_user_input',call_id:'input',arguments:'secret-question'})
  const [shown]=reader.discover(project)
  assert.equal(shown.state,'waiting')
  assert.deepEqual(Object.keys(shown).sort(),['codexId','state','updated'])
  await r.emit('response_item',{type:'function_call_output',call_id:'input',output:'private'})
  assert.equal(reader.status(project,binding).state,'running')
  await utimes(r.file,new Date(0),new Date(0))
  assert.equal(reader.status(project,binding).state,'unknown')
  await r.emit('event_msg',{type:'task_complete'})
  assert.equal(reader.status(project,binding).state,'idle')
  const shadow=join(base,'copy')
  await link(r.file,shadow)
  assert.equal(reader.status(project,binding).state,'unknown')
  await unlink(r.file)
  assert.equal(reader.status(project,binding).state,'unknown')
  await r.emit('session_meta',{id:r.id,cwd:project})
  await r.emit('event_msg',{type:'task_started'})
  assert.equal(reader.status(project,binding).state,'unknown')
})

test('a persisted reservation is interrupted once and never replayed or refunded after restart',()=>{
  const db=new DatabaseSync(':memory:')
  try{
    const wb={db,profile:'a'}
    const old=new ProjectBoard(wb)
    old.save({scope:'k',session:'s'},{used:2,job:{id:'first',state:'running'},cards:[{state:'running'}]})
    new ProjectBoard({db,profile:'b'})
    assert.equal(JSON.parse(old.row('k').body).job.state,'running')
    const next=new ProjectBoard(wb)
    const row=next.row('k'),b=JSON.parse(row.body)
    assert.equal(b.used,2)
    assert.equal(b.cards[0].state,'interrupted')
    assert.equal(b.job.state,'interrupted')
    assert.throws(()=>old.save({scope:'k',session:'s',revision:'obsolete'},b))
    assert.deepEqual(new ProjectBoard(wb).row('k'),row)
  }finally{db.close()}
})

test('Windows relay observes only matching descriptors under the user account and discards revoked bindings',async t=>{
  const base=await mkdtemp(join(tmpdir(),'board-observer-'))
  const previous=process.env.CODEX_HOME
  process.env.CODEX_HOME=base
  t.after(async()=>{
    if(previous===undefined)delete process.env.CODEX_HOME
    else process.env.CODEX_HOME=previous
    await rm(base,{recursive:true,force:true})
  })
  const dir=join(base,'sessions'),project=join(base,'project')
  const fixture=await rollout(dir,project)
  await rollout(dir,join(base,'private'))
  const agentUid=randomUUID(),relay=new DesktopRelay(()=>{}),events=[]
  const executor={enabled:true,online:true,revocations:0,pc:{runtime:{nativeWorker:relay}}}
  const observer=new ServiceObserver(executor)
  const ready=Promise.withResolvers()
  const call=async(action,id,options)=>{
    if(action==='discover')return {enabled:true,agentUid,codexObserver:1}
    if(action==='attach'){
      relay.codexObserver=options.codexObserver===1
      ready.resolve()
      return {agentUid,id:relay.id}
    }
    if(action==='next'){
      const r=await relay.poll(id,options)
      if(r.packet)events.push(r.packet)
      return r
    }
  }
  const fake={call:async op=>{assert.equal(op,'health');return {ready:true}},close(){}}
  const controller=runController(call,new AbortController().signal,{open:()=>fake})
  try{
    await ready.promise
    assert.deepEqual((await observer.discover(project)).map(r=>r.codexId),[fixture.id])
    const binding=await observer.bind(project,fixture.id)
    const rows=[{...binding,label:'编码测试',id:randomUUID()}]
    assert.doesNotMatch(JSON.stringify([rows,events]),/rollout-|must-not-leak|private|board-observer-/)
    assert.ok(events.every(e=>e.op==='codex-observe'))
    await observer.refresh('scope',project,rows)
    assert.equal(observer.observe('scope',project,rows)[0].state,'running')
    executor.revocations++
    assert.equal(observer.observe('scope',project,rows)[0].state,'unknown')
    await assert.rejects(relay.observeCodex({project:'../unsafe'}))
    executor.enabled=false
    await assert.rejects(observer.discover(project))
  }finally{
    relay.close()
    await controller
  }
})

async function setup(t){
  const lead=randomUUID(),worker=randomUUID()
  const f=await sandbox(t,(_,prompt)=>{
    if(prompt.includes('clarify-me'))return {role:'assistant',content:'```opencot-question\n{"question":"选择格式","choices":["清单","表格"]}\n```'}
    if(prompt.includes('model-fixture-error'))return {fixtureRejected:true}
    const content=prompt.includes('BAD-PLAN')?JSON.stringify([{uid:worker,title:'first'},{uid:'wrong',title:'no'}]):
      prompt.includes('拆成')?JSON.stringify([{uid:worker,title:'提出实施建议'}]):
      prompt.includes('评审')?'应补充测试证据':'已提交建议，尚未执行。'
    return {role:'assistant',content}
  },{prompt_tokens:11,completion_tokens:5,total_tokens:16})
  const previous=process.env.CODEX_HOME
  const base=dirname(f.home)
  process.env.CODEX_HOME=join(base,'codex')
  t.after(()=>{if(previous!==undefined)process.env.CODEX_HOME=previous;else delete process.env.CODEX_HOME})
  await f.run(f.init)
  await f.run(['start'])
  const call=(action,options)=>request(f.home,'workbench',{action,options})
  const {instance,assistantUid}=await call('catalog')
  const projectId=randomUUID(),projectRoot=join(base,'demo')
  const root=join(projectRoot,'.opencot')
  const experts=[]
  for(const [name,uid] of [['Lead',lead],['Writer',worker]]){
    const id='agent.'+name.toLowerCase()
    const content='---\nname: '+name+'\nmodel: \npermission: ask\n---\n\nROLE_'+name
    const dir=join(root,'agents',id)
    await mkdir(dir,{recursive:true})
    await writeFile(join(dir,'AGENT.md'),content)
    experts.push({id,name,agentUid:uid,modelId:'',read:true,revision:createHash('sha256').update(content).digest('hex')})
  }
  await writeFile(join(root,'workspace.json'),JSON.stringify({id:projectId,registrationId:randomUUID(),rootPath:projectRoot}))
  const baseArgs={instance,folder:'base',workspaceId:'agent',agentUid:assistantUid,projectRoot,projectId}
  const create=()=>call('create-project',{...baseArgs,requestId:randomUUID()})
  const {name:session}=await create()
  const target={...baseArgs,session}
  await call('sync-experts',{...target,experts})
  const op=(op,extra={})=>call('board',{...target,op,...extra})
  const change=(operation,row,extra={})=>op(operation,{confirm:true,revision:row.revision,...extra})
  const settle=async()=>{
    for(let i=0;i<130;i++){
      const row=await op('show')
      if(row.job?.state!=='running')return row
      await wait(60)
    }
    assert.fail('timeout awaiting board job')
  }
  const team={name:'研发',lead,members:[lead,worker],minutes:2,budget:4,objective:'明确验证条件'}
  return {lead,worker,f,team,op,change,settle,session,call,create,target,base}
}

test('Lead plans, worker delivers, Lead advises and only the local owner accepts; budget shared across sessions and restarts',{timeout:70000},async t=>{
  const {f,op,change,create,team,session,target,settle,worker}=await setup(t)
  const listed=await f.run(['board','list'])
  assert.equal(listed[0].session,session)
  const first=await f.run(['board','show',session])
  assert.equal(first.team,null)
  await assert.rejects(request(f.home,'workbench',{remote:true,action:'board',options:{...target,op:'show'}}))
  await assert.rejects(op('show',{projectId:randomUUID()}))
  await assert.rejects(change('team',first,{team:{...team,lead:randomUUID()}}))
  let board=await f.run(['board','team',session,'--confirm'],{input:JSON.stringify({team,revision:first.revision})})
  await assert.rejects(change('plan',first,{title:'stale'}))
  assert.equal((await op('show',{session:(await create()).name})).revision,board.revision)
  await change('plan',board,{title:'目标一'})
  board=await settle()
  assert.equal(board.job.state,'done',JSON.stringify(board.job))
  assert.equal(board.used,1)
  assert.equal(board.cards[0].state,'queued')
  assert.equal(board.cards[0].uid,worker)
  assert.equal(f.calls.length,1)
  const {id}=board.cards[0]
  await assert.rejects(change('accept',board,{id}))
  const selected=await change('run',board,{id})
  assert.equal(selected.cards[0].state,'running')
  await assert.rejects(change('run',board,{id}))
  board=await settle()
  assert.equal(board.cards[0].state,'review')
  assert.match(board.cards[0].result,/已提交/)
  await change('review',board,{id})
  board=await settle()
  assert.equal(board.cards[0].state,'review')
  assert.match(board.cards[0].advice,/测试证据/)
  board=await change('return',board,{id,reason:'补充验证'})
  assert.equal(board.cards[0].state,'returned')
  await change('run',board,{id})
  board=await settle()
  assert.equal(board.used,4)
  assert.equal(board.cards[0].advice,undefined)
  await assert.rejects(change('review',board,{id}),/额度/)
  await assert.rejects(change('close',board))
  assert.equal(f.calls.length,4)
  assert.ok(f.calls.every(x=>!x.tools.length))
  assert.match(JSON.stringify(f.calls[0]),/ROLE_Lead/)
  assert.match(JSON.stringify(f.calls[1]),/ROLE_Writer/)
  assert.match(JSON.stringify(f.calls[3]),/补充验证/)
  await f.run(['stop'])
  await f.run(['start'])
  board=await op('show')
  assert.equal(board.used,4)
  board=await change('accept',board,{id})
  assert.equal(board.cards[0].state,'accepted')
  assert.match(board.summary,/全部验收完成/)
  board=await change('close',board)
  assert.equal(board.used,0)
  assert.deepEqual(board.team,team)
  assert.equal((await op('history')).rounds[0].cards[0].state,'accepted')
})

test('explicit read-only Codex binding, attention and unbinding are scoped to this project',{timeout:45000},async t=>{
  const {op,call,target,f,base,change}=await setup(t)
  const fixture=await rollout(join(base,'codex','sessions'),target.projectRoot)
  const row=await op('discover')
  assert.equal(row.sessions[0]?.codexId,fixture.id)
  const board=await change('bind',row,{codexId:fixture.id,label:'本机审阅'})
  assert.equal(board.external[0].state,'running')
  await fixture.emit('response_item',{type:'function_call',name:'request_user_input',call_id:'input',arguments:'private-question'})
  const show=await op('show')
  assert.equal(show.external[0].state,'waiting')
  const attention=await call('attention',{instance:target.instance})
  assert.equal(attention.items.find(x=>x.kind==='external')?.state,'waiting')
  assert.doesNotMatch(JSON.stringify([show,attention]),/must-not-leak|private-question|rollout-|\.jsonl/)
  await f.run(['stop'])
  await f.run(['start'])
  const after=await op('show')
  assert.equal(after.external[0].state,'waiting')
  await unlink(fixture.file)
  assert.equal((await op('show')).external[0].state,'unknown')
  assert.deepEqual((await change('unbind',after,{id:after.external[0].id})).external,[])
  assert.equal(f.calls.length,0)
})

test('bad decompositions are atomic, cancellation fences a held worker and never retries',{timeout:45000},async t=>{
  const {op,change,worker,team,f,settle}=await setup(t)
  const first=await change('team',await op('show'),{team})
  await change('plan',first,{title:'BAD-PLAN'})
  let board=await settle()
  assert.equal(board.job.state,'failed')
  assert.equal(board.cards.length,0)
  board=await change('add',board,{uid:worker,title:'hold-this-turn'})
  const start=await change('run',board,{id:board.cards[0].id})
  await Promise.race([f.blocked.promise,wait(2000)])
  await change('cancel',start,{id:start.job.id})
  f.release.resolve()
  board=await settle()
  assert.equal(board.job.state,'cancelled')
  assert.equal(board.cards[0].state,'cancelled')
  assert.equal(board.used,2)
  assert.equal(f.calls.length,2)
})

test('two tool-free calls overlap, hand off once, and require the independent owner decisions',{timeout:65000},async t=>{
  const {op,change,lead,worker,team,f,call,target,settle}=await setup(t)
  let b=await change('team',await op('show'),{team})
  b=await change('add',b,{uid:lead,title:'hold-this-turn'})
  b=await change('add',b,{uid:worker,title:'fast-two'})
  const ids=b.cards.map(c=>c.id)
  b=await change('add',b,{uid:lead,title:'汇总',after:ids})
  const merge=b.cards[2].id
  await assert.rejects(change('run',b,{id:merge}))
  await assert.rejects(change('batch',b,{ids:[ids[0],merge]}))
  const requestId=randomUUID(),input=b
  b=await change('batch',input,{ids,requestId})
  assert.equal(b.jobs.length,2)
  assert.equal((await change('batch',input,{ids,requestId})).replayed,true)
  await assert.rejects(change('batch',input,{ids:ids.slice().reverse(),requestId}))
  try{
    for(let i=0;i<100;i++){
      b=await op('show')
      if(b.cards[1].state==='review')break
      await wait(55)
    }
    assert.equal(b.cards[0].state,'running')
    assert.equal(b.cards[1].state,'review',JSON.stringify(b.attempts))
    assert.equal(f.calls.length,2)
  }finally{f.release.resolve()}
  b=await settle()
  const alerts=async()=>(await call('attention',{instance:target.instance})).items.filter(x=>x.kind==='board')
  assert.deepEqual((await alerts()).map(a=>a.token).sort(),ids.slice().sort())
  assert.ok((await alerts()).every(a=>a.state==='review'&&a.revision.length===64))
  b=await change('accept',b,{id:ids[1]})
  assert.deepEqual((await alerts()).map(a=>a.token),[ids[0]])
  assert.equal(b.cards[2].blocked,true)
  b=await change('accept',b,{id:ids[0]})
  assert.equal(b.cards[2].blocked,false)
  const args={id:merge,requestId:randomUUID()}
  await change('run',b,args)
  assert.equal((await change('run',b,args)).replayed,true)
  b=await settle()
  assert.equal(b.used,3)
  assert.ok(b.attempts.every(j=>j.run.startsWith('work-')&&j.executed>=j.started&&j.finished>=j.executed))
  assert.equal(b.execution.calls.length,3)
  assert.ok(b.execution.calls.every(c=>c.usage.inputTokens===11&&c.usage.outputTokens===5),JSON.stringify(b.execution.calls))
  assert.doesNotMatch(JSON.stringify(b.attempts),/hold-this-turn|fast-two|ROLE_|revisionToken|Bearer/)
  assert.equal(f.calls.length,3)
  assert.match(JSON.stringify(f.calls.at(-1)),/证据缺口/)
  assert.ok(f.calls.every(c=>!c.tools.length))
  b=await change('accept',b,{id:merge})
  await change('close',b)
  assert.equal((await change('run',b,args)).replayed,true)
  assert.equal(f.calls.length,3)
})

test('one failed child never discards its sibling or leaks questions as actions',{timeout:55000},async t=>{
  const {op,change,worker,team,f,call,target,settle}=await setup(t)
  let b=await change('team',await op('show'),{team})
  for(const title of ['model-fixture-error','ordinary'])b=await change('add',b,{uid:worker,title})
  await change('batch',b,{ids:b.cards.map(c=>c.id)})
  b=await settle()
  assert.deepEqual(b.cards.map(c=>c.state),['failed','review'])
  const alerts=async()=>(await call('attention',{instance:target.instance})).items
  assert.deepEqual((await alerts()).map(x=>x.state).sort(),['failed','review'])
  b=await change('ack-job',b,{id:b.attempts[0].id})
  assert.deepEqual((await alerts()).map(x=>x.state),['review'])
  const chat=prompt=>request(f.home,'chat',{session:'main',prompt,requestId:randomUUID()})
  await chat('clarify-me')
  const q=(await alerts()).find(x=>x.kind==='question')
  assert.equal(q?.session,'main')
  assert.equal(q.state,'waiting')
  assert.doesNotMatch(JSON.stringify(q),/选择格式|清单|表格/)
  await chat('清单')
  assert.equal((await alerts()).find(x=>x.kind==='question'),undefined)
  assert.equal((await op('show')).cards[1].state,'review')
})

test('a completed Lead plan and Lead review are recovered from their own child task without a new call',{timeout:70000},async t=>{
  const {op,change,team,f,settle}=await setup(t)
  let b=await change('team',await op('show'),{team})
  const rewind=async mutate=>{
    await f.run(['stop'])
    const db=new DatabaseSync(join(f.home,'tasks.sqlite'))
    try{
      const board=JSON.parse(db.prepare('SELECT body FROM project_boards').get().body)
      const j=board.attempts.at(-1)
      Object.assign(j,{state:'running',delivery:'pending',finished:undefined})
      mutate(board,j)
      board.job={...j}
      db.prepare('UPDATE project_boards SET body=?').run(JSON.stringify(board))
    }finally{db.close()}
    await f.run(['start'])
    return op('show')
  }
  await change('plan',b,{title:'交付'})
  b=await settle()
  assert.equal(b.cards.length,1)
  b=await rewind((board,j)=>{board.cards=[];delete j.createdCards})
  assert.equal(b.job.recovered,true)
  assert.equal(b.cards.length,1)
  const id=b.cards[0].id
  assert.deepEqual(b.job.createdCards,[id])
  await change('run',b,{id})
  b=await settle()
  await change('review',b,{id})
  b=await settle()
  assert.match(b.cards[0].advice,/测试证据/)
  b=await rewind((board,j)=>{
    const c=board.cards[0]
    delete c.advice
    delete c.reviewChild
    c.pendingReview=j.id
  })
  assert.equal(b.cards[0].state,'review')
  assert.equal(b.cards[0].reviewChild,b.job.id)
  assert.equal(b.job.recovered,true)
  assert.match(b.cards[0].advice,/测试证据/)
  assert.equal(f.calls.length,3)
})

test('restart delivers the matching kernel task once and fences missing, cancelled and replaced results',{timeout:90000},async t=>{
  const {op,change,worker,team,f,settle}=await setup(t)
  let b=await change('team',await op('show'),{team})
  b=await change('add',b,{uid:worker,title:'recovery fixture'})
  const id=b.cards[0].id,requestId=randomUUID()
  await change('run',b,{id,requestId})
  b=await settle()
  assert.equal(b.cards[0].state,'review')
  const rewind=async mutate=>{
    await f.run(['stop'])
    const db=new DatabaseSync(join(f.home,'tasks.sqlite'))
    try{
      const board=JSON.parse(db.prepare('SELECT body FROM project_boards').get().body)
      const j=board.attempts[0],c=board.cards[0]
      Object.assign(j,{state:'running',delivery:'pending',finished:undefined})
      Object.assign(c,{state:'running',result:undefined})
      mutate(j,c)
      board.job={...j}
      db.prepare('UPDATE project_boards SET body=?').run(JSON.stringify(board))
      db.exec("UPDATE board_calls SET status='reserved',finished=NULL")
    }finally{db.close()}
    await f.run(['start'])
    return op('show')
  }
  let after=await rewind(()=>{})
  assert.equal(after.cards[0].state,'review',JSON.stringify(after.attempts))
  assert.equal(after.cards[0].result,b.cards[0].result)
  assert.equal(after.attempts[0].recovered,true)
  assert.equal(after.attempts[0].delivery,'delivered')
  assert.equal(after.execution.calls[0].status,'completed')
  assert.equal((await change('run',b,{id,requestId})).replayed,true)
  after=await rewind((j,c)=>{c.state='returned'})
  assert.equal(after.cards[0].state,'returned')
  assert.equal(after.attempts[0].delivery,'superseded')
  after=await rewind(j=>{j.stop=Date.now()})
  assert.equal(after.cards[0].state,'cancelled')
  after=await rewind((j,c)=>{delete j.stop;j.id=c.child='expert-'+randomUUID()})
  assert.equal(after.cards[0].state,'interrupted')
  assert.equal(after.used,1)
  assert.equal(f.calls.length,1)
})

test('a mandatory workflow checks current artifact bytes again before acceptance and close',{timeout:60000},async t=>{
  const {f,op,change,worker,team,settle,session}=await setup(t)
  const {workspace}=await request(f.home,'status')
  const proof=join(workspace,'evidence.txt')
  await writeFile(proof,'fixture-visible')
  const {id:workflowId}=await f.run(['flow','create','--confirm'],{input:JSON.stringify({
    title:'检查交付条件',steps:[{id:'verify',op:'file',path:'evidence.txt',contains:'fixture-visible'}]
  })})
  for(let i=0;i<90;i++){
    const flow=await request(f.home,'dispatch',{action:'flow-show',id:workflowId,options:{}})
    if(flow.state==='completed')break
    await wait(80)
  }
  const {flows}=await f.run(['board','flows',session])
  assert.equal(flows.find(r=>r.id===workflowId).state,'completed')
  assert.doesNotMatch(JSON.stringify(flows),/fixture-visible|evidence.txt/)
  let board=await change('team',await op('show'),{team:{...team,workflowId}})
  assert.equal(board.workflow.verified,true)
  board=await change('add',board,{title:'核对方案',uid:worker})
  const {id}=board.cards[0]
  await change('run',board,{id})
  board=await settle()
  await change('review',board,{id})
  board=await settle()
  assert.match(board.cards[0].advice,/测试证据/)
  await writeFile(proof,'changed after successful workflow')
  await assert.rejects(change('accept',board,{id}))
  board=await op('show')
  assert.equal(board.workflow.verified,false)
  await assert.rejects(change('accept',board,{id}),/工作流/)
  await assert.rejects(change('team',board,{team}),/验收目标/)
  await writeFile(proof,'fixture-visible')
  board=await change('accept',await op('show'),{id})
  assert.ok(board.cards[0].receipt)
  await writeFile(proof,'changed again')
  board=await op('show')
  assert.doesNotMatch(board.summary,/全部验收完成/)
  await assert.rejects(change('close',board),/工作流/)
  assert.equal(f.calls.length,2)
})
