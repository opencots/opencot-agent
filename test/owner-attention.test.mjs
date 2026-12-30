// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {ownerAttention,consoleInbox} from '../src/owner-attention.mjs'
import {ProjectBoard} from '../src/project-board.mjs'
import {attentionLabel} from '../src/web/owner.js'
import {ProjectChanges} from '../src/project-changes.mjs'
import {ProjectReviews} from '../src/project-review.mjs'
import {withActor} from '../src/runtime-authority.mjs'
import {request} from '../src/ipc.mjs'
import {remoteCall} from '../src/remote-peer.mjs'
import {sandbox} from './fixture.mjs'

function fixture(t){
  const db=new DatabaseSync(':memory:'),profile='demo',instance=randomUUID()
  const core={sessionRecovery:true,assistant:{agentUid:randomUUID()}}
  const project=randomUUID(),directory={project,path:'private directory'}
  const wb={db,profile,instance,device:'a'.repeat(16),ownership:{validateThread:b=>assert.notEqual(b.title,'retired')},
    scope:title=>({title,uid:core.assistant.agentUid,directory,folder:'base',workspace:'agent'}),
    inbox:{visible:name=>name!=='deleted',metadata:(_name,title)=>({title})},
    touch(){},draftScope:(_core,_device,session)=>instance+session}
  const tasks=wb.tasks={db,profile,workbench:wb,ownerWork:{live:new Map()},continuity:{thread:target=>({target})}}
  const reviews=new ProjectReviews(tasks,{},new Set()),changes=new ProjectChanges(reviews)
  tasks.plugins={projectReviews:reviews,projectChanges:changes}
  t.after(()=>db.close())
  const add=(session,state,scope=reviews.scope(core,session),expiresAt=Date.now()+90000)=>{
    const token=randomUUID(),id=randomUUID(),revision='a'.repeat(64)
    db.prepare('INSERT INTO project_changes(profile,id,scope,token,session,state,revision,updated) VALUES(?,?,?,?,?,?,?,?)')
      .run(profile,id,scope,token,session,state,revision,Date.now())
    const job={id,state,expiresAt,session,ctx:{root:'private folder',directory},before:{text:'private body'},
      spec:{file:'private name',instruction:'private content'},policy:{retain:false},evidence:{blocked:false,tests:'not-run'},verify(){},decide(){},stop(reason){assert.fail(reason)}}
    changes.active.set(id,job)
    return {token,revision,job}
  }
  const phone=(...names)=>ownerAttention(wb,core,names.map(name=>({name}))).items
  const local=()=>ownerAttention(wb,core).items
  return {db,profile,core,tasks,changes,reviews,add,phone,local,project}
}

test('the queue is scoped, excludes retired and expired requests, and never lists local-only actions on a phone',t=>{
  const {db,profile,tasks,add,phone,local,project}=fixture(t)
  const item=add('project','pending')
  add('retired','outbound')
  add('deleted','pending')
  add('stale','pending','old grant')
  add('expired','pending',undefined,Date.now()-1000)
  add('done','done')
  add('outside','rollback-conflict')
  db.exec('CREATE TABLE owner_review(scope TEXT,session TEXT,id TEXT,state TEXT,expires INTEGER,updated INTEGER)')
  const view={id:randomUUID(),expires:Date.now()+60000}
  tasks.ownerWork.live.set('local',{expert:true,pending:{view}})
  db.prepare("INSERT INTO owner_review VALUES(?,?,?,'pending',?,?)").run(profile,'local',view.id,view.expires,Date.now())
  tasks.externalWaiting=()=>[{id:'external-tab',session:'terminal',state:'waiting',label:'private tab',updated:1}]
  const desktop=local()
  assert.deepEqual(desktop.map(x=>x.session),['local','project','outside','terminal'])
  assert.equal(desktop[1].projectId,project)
  assert.equal(desktop[1].token,item.token)
  assert.equal(JSON.stringify(desktop).includes('private body'),false)
  const result=phone('project','retired','deleted','stale','expired','done','local','terminal')
  assert.deepEqual(result,[{kind:'change',session:'project',state:'pending',expiresAt:item.job.expiresAt,revision:item.revision}])
  tasks.ownerWork.live.clear()
  item.job.expiresAt=Date.now()-100
  assert.deepEqual(phone('project'),[])
  assert.deepEqual(local().map(x=>x.kind),['change','external'])
})

test('team clarification links to the original card, stays local, and never masquerades as terminal input',t=>{
  const {db,profile,tasks,core,phone,local}=fixture(t)
  const card={id:randomUUID(),title:'交付',state:'waiting',updated:Date.now(),
    question:{session:'project',id:randomUUID(),text:'private-question'}}
  const board={round:randomUUID(),cards:[card]}
  db.exec('CREATE TABLE project_boards(profile,scope,body,updated)')
  db.prepare('INSERT INTO project_boards VALUES(?,?,?,?)').run(profile,'scope',JSON.stringify(board),card.updated)
  const wb=tasks.workbench
  const b={db,profile,wb,context:()=>({scope:'scope'})}
  wb.board={attention:core=>ProjectBoard.prototype.attention.call(b,core)}
  const [item]=local()
  assert.equal(item.kind,'board')
  assert.equal(item.state,'clarification')
  assert.equal(item.token,card.id)
  assert.equal(item.session,'project')
  const [row]=consoleInbox(wb,core,{list:()=>({pending:[]})}).attention
  assert.equal(attentionLabel(row),'待主人澄清')
  assert.equal(attentionLabel({...row,state:'waiting'}),'待主人澄清')
  assert.equal(attentionLabel({...row,state:'waiting',label:'请回终端核对 · 交付'}),'回原终端核对')
  assert.equal(attentionLabel({kind:'question',state:'waiting'}),'请回复问题')
  assert.doesNotMatch(JSON.stringify(row),/private-question|token|revision/)
  assert.deepEqual(phone('project'),[])
  db.exec('DELETE FROM project_boards')
  assert.deepEqual(local(),[])
})

test('one Lead review event per revision, with the same opaque identity across owner surfaces, clears on acceptance',t=>{
  const {db,profile,tasks,core,phone,local}=fixture(t)
  const wb=tasks.workbench
  const lead={id:randomUUID(),session:'project',reportCard:randomUUID(),goal:'联调',state:'approval',cycle:0,updated:Date.now()}
  const board={round:randomUUID(),lead,cards:['member','review','report'].map(leadStage=>({
    leadStage,leadId:lead.id,id:leadStage==='report'?lead.reportCard:randomUUID(),child:randomUUID(),
    state:'review',session:lead.session,title:leadStage,updated:lead.updated
  }))}
  db.exec('CREATE TABLE project_boards(profile,scope,body,updated)')
  const store=()=>{
    db.exec('DELETE FROM project_boards')
    db.prepare('INSERT INTO project_boards VALUES(?,?,?,?)').run(profile,'scope',JSON.stringify(board),lead.updated)
  }
  const b={db,profile,wb,context:()=>({scope:'scope'})}
  wb.board={attention:core=>{
    const rows=ProjectBoard.prototype.attention.call(b,core)
    return [...rows,...rows]
  }}
  store()
  const initial=local()
  assert.equal(initial.length,1)
  assert.equal(initial[0].token,lead.reportCard)
  assert.equal(initial[0].state,'review')
  assert.match(initial[0].eventId,/^[0-9a-f]{64}$/)
  assert.equal(consoleInbox(wb,core,{list:()=>({pending:[]})}).attention[0].id,initial[0].eventId)
  assert.deepEqual(phone('project'),[])
  db.exec('CREATE TABLE workbench_thread_projects(thread,project); CREATE TABLE workbench_threads(profile,uid,name,changed)')
  db.prepare("INSERT INTO workbench_thread_projects VALUES('project','one'),('replacement','one')").run()
  db.prepare("INSERT INTO workbench_threads VALUES(?,?,'replacement',1)").run(profile,core.assistant.agentUid)
  wb.inbox.visible=session=>session==='replacement'
  const [moved]=local()
  assert.equal(moved.session,'replacement')
  assert.equal(moved.eventId,initial[0].eventId)
  assert.ok(!('originSession' in moved))
  lead.cycle++
  store()
  assert.notEqual(local()[0].eventId,initial[0].eventId)
  lead.state='accepted'
  store()
  assert.deepEqual(local(),[])
  assert.deepEqual(consoleInbox(wb,core,{list:()=>({pending:[]})}).attention,[])
})

test('one version wins across devices and unknown review delivery disappears on acknowledgement',t=>{
  const {db,profile,core,changes,reviews,add,phone,local}=fixture(t)
  const {token,revision,job}=add('project','pending')
  let decisions=0
  job.decide=approved=>{assert.equal(approved,true);decisions++}
  const approve={mode:'approve-change',requestId:randomUUID(),runToken:token,changeRevision:revision}
  const act=(channel,data)=>withActor({changeDevice:{channel,code:'1234ABCD'}},()=>changes.control(core,'project',data))
  assert.equal(phone('project').length,1)
  assert.throws(()=>act('paired',{...approve,changeRevision:'b'.repeat(64)}))
  assert.equal(act('desktop',approve).state,'accepted')
  assert.throws(()=>act('paired',{...approve,requestId:randomUUID()}))
  assert.equal(act('desktop',approve).state,'accepted')
  assert.equal(decisions,1)
  assert.deepEqual(phone('project'),[])
  assert.deepEqual(local(),[])
  const runToken=randomUUID(),id=randomUUID()
  db.prepare("INSERT INTO project_reviews(profile,id,session,state,updated) VALUES(?,?,?,'unknown',?)")
    .run(profile,id,'project',Date.now())
  db.prepare('INSERT INTO project_review_delivery VALUES(?,?,?,?,?,NULL)')
    .run(profile,id,'project',reviews.scope(core,'project'),runToken)
  assert.deepEqual(phone('project'),[{kind:'review',session:'project',state:'unknown'}])
  reviews.control(core,'project',{mode:'ack-review',runToken,requestId:randomUUID()})
  assert.deepEqual(local(),[])
})

test('console adds local deferrals and project references without forwarding a proposal token or duplicating approvals',t=>{
  const {tasks,core,add,phone}=fixture(t)
  const {token,revision}=add('project','pending')
  const expires=Date.now()+7200000
  const pending=[{id:randomUUID(),session:'local',state:'deferred',expires,title:'本机操作'},
    {id:randomUUID(),session:'deleted',state:'deferred',expires,title:'已删除会话'},
    {id:randomUUID(),session:'main',state:'pending',expires:0,title:'已过期'}]
  const data=consoleInbox(tasks.workbench,core,{list:()=>({pending})})
  assert.deepEqual(data.pending,[pending[0]])
  assert.deepEqual(data.attention.map(x=>x.session),['project','local'])
  assert.equal(data.attention[1].id,pending[0].id)
  assert.ok(!JSON.stringify(data).includes(token))
  assert.ok(!JSON.stringify(data).includes(revision))
  assert.deepEqual(phone('local'),[])
})

test('only a local workbench or paired list exposes attention, with an instance check', {timeout:60000},async t=>{
  const f=await sandbox(t)
  await f.run(f.init)
  await f.run(['start'])
  const wb=(action,options)=>request(f.home,'workbench',{action,options})
  const {instance,attentionVersion}=await wb('catalog')
  assert.equal(attentionVersion,1)
  assert.deepEqual((await wb('attention',{instance})).items,[])
  await assert.rejects(wb('attention',{instance:randomUUID()}))
  await assert.rejects(request(f.home,'workbench',{action:'attention',options:{instance},remote:true}))
  await assert.rejects(request(f.home,'work',{action:'inbox',session:'main',remote:true,options:{via:'web'}}))
  const localWeb=await request(f.home,'conversation',{action:'list',remote:true})
  assert.equal(localWeb.attention,undefined)
  const mobile=await remoteCall(f.home,'beef123456781234',{action:'list'})
  if(mobile.recoveryVersion===1)assert.deepEqual(mobile.attention.items,[])
  await assert.rejects(remoteCall(f.home,'beef123456781234',{action:'attention'}))
})
