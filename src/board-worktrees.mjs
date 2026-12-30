// SPDX-License-Identifier: MIT
import {createHash,randomUUID} from 'node:crypto'
import {boardReserve,boardSettle,checkTeam,boardReviewer} from './board-integration.mjs'
import {currentActor} from './runtime-authority.mjs'
import {requireSources} from './route-evidence.mjs'
import {propose} from './project-change-files.mjs'
import {developmentInstruction,selectedInputs} from './board-plans.mjs'
import {buildProposal} from './project-changes.mjs'
import {gitBaseline,inspectGit,checkoutCandidate,publishCandidate,candidateText,releaseCandidate} from './git-candidates.mjs'

const hash=x=>createHash('sha256').update(JSON.stringify(x)).digest('hex')
const uuid=x=>typeof x==='string'&&/^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$/i.test(x)
const changed='任务、模型、原文件或 Git 基线已变化，请重新预览。'
const check=(v,m=changed)=>{if(!v)throw Error(m)}
const active=x=>!['review','discarded'].includes(x.state)
const lifetime=15*60000
const deadline=r=>r.expiresAt??r.updated+lifetime
export function worktreeList(board,changes=[]){
  return (board.worktrees??[]).map(({id,card,requestId,git,file,state,started,updated,reason,digest,cleanup,cleaning,expiresAt,child,engine})=>{
    const result=state==='review'&&changes.find(c=>c.id===id&&c.card===card)
    const reviewState=state!=='review'?undefined:!result?'unavailable':
      result.proof?.write==='rolled-back'?'rolled-back':result.state
    return {id,card,requestId,head:git.head,file,state,reviewState,started,updated,reason,digest,cleanup,cleaning,expiresAt,child,engine}
  })
}

function material(b,ctx,board,params,prior){
  const {core,session,scope}=ctx
  const {id,file}=params
  const card=board.cards.find(c=>c.id===id)
  check(card?.state==='queued'&&!card.changeId&&card.worktreeId===prior?.id)
  checkTeam(b,ctx,board.team)
  const role=board.team.crew?.roles.find(r=>r.uid===card.uid)
  check(role?.engine&&typeof file==='string'&&file.startsWith(role.folder+'/')&&
    file.split('/').every(x=>x&&!x.startsWith('.')&&!x.includes('\\')),'请为两个开发岗位选择各自目录内的源码文件。')
  const {projectChanges:plugin,engines}=b.wb.tasks.plugins
  const engine=engines.pinProject(role.engine)
  check(hash(engine)===role.engineVersion&&(!engine.auth||engine.auth==='codex-project')&&['codex','claude'].includes(engine.kind))
  const reviewer=boardReviewer(b,ctx,board.team,role.uid)
  if(card.independentReview){
    check(card.independentReviewer===reviewer.agentUid)
    requireSources(b,scope,card,engine,b.origin(core,reviewer).route)
  }
  const spec={session,file,engine:role.engine,expertUid:reviewer.agentUid,instruction:developmentInstruction(board,card,file)}
  const x=plugin.inspect(core,spec)
  check(hash(engine)===hash(x.ctx.ref))
  const policy=plugin.proof.policy(plugin.proof.project(core,session))
  const stamp=hash([scope,session,board.round,role,card.title,x.stamp,policy])
  if(prior)check(stamp===prior.stamp)
  return {card,engine,reviewer,spec,x,stamp,plugin}
}

async function preview(b,data,o,prior){
  const {board,session,scope}=data
  const {items,requestId}=o
  check(uuid(requestId)&&Array.isArray(items)&&items.length===2&&items.every(i=>uuid(i?.id))&&items[0].id!==items[1].id)
  check(!board.worktrees?.some(active),'请先处理或放弃上一组候选。')
  check(board.team&&board.used+4<=board.team.budget,'两张代码卡需预留 4 次调用。')
  const tasks=await Promise.all(items.map(async(item,index)=>{
    const {card,spec,engine,x,reviewer,stamp,plugin}=material(b,data,board,item)
    check(b.ready(data,card),'前置任务尚未验收。')
    for(const p of b.db.prepare('SELECT request FROM board_proposals WHERE scope=? AND card=?').all(scope,card.id)){
      const state=plugin.status(p.request)?.state
      check(['failed','aborted','conflict','rolled-back','expired','rejected'].includes(state),'请先核对之前的提案。')
    }
    const git=prior?.[index]??await inspectGit(x.ctx.root,spec.file,x.before)
    gitBaseline(x.ctx.root,spec.file,x.before,git)
    return {card,engine,reviewer,stamp,spec,x,git}
  }))
  check(tasks[0].card.uid!==tasks[1].card.uid&&tasks[0].git.head===tasks[1].git.head&&
    tasks[0].spec.file.toLowerCase()!==tasks[1].spec.file.toLowerCase(),'请选择两个独立开发岗位的不同目标文件。')
  const stamp=hash([scope,session,data.stamp,requestId,tasks.map(t=>[t.card.id,t.stamp,t.git])])
  return {tasks,stamp}
}

function saveResult(b,ctx,original,result,reason){
  const row=b.row(ctx.scope)
  const board=JSON.parse(row.body)
  const candidate=board.worktrees.find(t=>t.id===original.id)
  if(candidate?.state!=='running')return
  Object.assign(candidate,original,{state:reason?'failed':'ready',reason,updated:Date.now(),expiresAt:Date.now()+lifetime})
  b.wb.tasks.transaction(()=>{
    boardSettle(b,ctx,candidate,result)
    if(reason)boardSettle(b,ctx,{id:original.id+'/review'},{ok:false})
    b.save(row,board)
  })
}

async function generate(b,ctx,record,t,controller,recheck){
  const {core,scope}=ctx,{signal}=controller
  const {x,spec}=t
  const {root,parent,ref}=x.ctx
  const verify=()=>{
    signal.throwIfAborted()
    recheck()
    const board=JSON.parse(b.row(scope).body)
    check(board.worktrees.some(x=>x.id===record.id&&x.state==='running'))
    material(b,ctx,board,{id:record.card,file:record.file},record)
  }
  const deadline=setTimeout(()=>controller.abort(),ctx.board.team.minutes*60000)
  let external=false,result=null,reason
  try{
    verify()
    const {session:owner}=await core.call('session.get',{workspaceId:'agent',sessionId:parent,metadataOnly:true})
    check(owner?.id===parent&&owner.workspaceId==='agent'&&!owner.ownerTaskId&&owner.agentUid===core.assistant.agentUid)
    verify()
    // Journal directory creation, Git checkout and the staged inode before
    // publication. Always merge with the other worker's latest checkpoint.
    const checkpoint=()=>{
      const row=b.row(scope),board=JSON.parse(row.body)
      const current=board.worktrees.find(c=>c.id===record.id)
      check(current?.state==='running')
      Object.assign(current,record)
      b.save(row,board)
    }
    const source=await checkoutCandidate(root,record,x.before,checkpoint)
    verify()
    const taskId=record.child
    await core.call('task.create',{taskId,parentSessionId:parent,mode:'run',contextMode:'fresh',
      agentName:ref.kind==='claude'?'Claude':'Codex',prompt:'Git candidate '+record.git.head+' '+x.before.digest})
    const {task}=await core.call('task.start',{taskId,leaseMs:360000})
    external=true
    check(task.status==='running'&&task.childSessionId===parent+':subagent:'+taskId)
    verify()
    gitBaseline(root,spec.file,x.before,record.git)
    const pool=b.wb.tasks.plugins.engines
    const output=await pool.invokeProject(ref,x.input,signal,usage=>{result={ok:false,usage}})
    result={...result,ok:true}
    boardSettle(b,ctx,record,result)
    verify()
    if(t.card.independentReview){
      const call=b.db.prepare('SELECT usage FROM board_calls WHERE scope=? AND job=? AND uid=?').get(scope,record.id,t.card.uid)
      check(JSON.parse(call?.usage??'{}').source)
    }
    gitBaseline(root,spec.file,x.before,record.git)
    const candidate=buildProposal(x.before.text,output)
    publishCandidate(root,record,source,candidate,checkpoint)
    await core.call('task.complete',{taskId,status:'done',result:{
      sha256:x.before.digest,outputDigest:candidate.digest,head:record.git.head,card:record.card}})
    external=false
    verify()
  }catch{
    reason=signal.aborted?'已停止或超时，未合并。':'未完成，请核对工作树、调用结果、权限和基线。'
    if(external)await core.call('task.complete',{taskId:record.child,status:'failed',result:{}}).catch(()=>{})
  }finally{
    clearTimeout(deadline)
    saveResult(b,ctx,record,result,reason)
  }
}

function submit(b,data,o,tasks,busy,recheck){
  const {scope,session,board}=data
  const controllers=new Map()
  const records=tasks.map(({card,engine,spec,stamp,git})=>{
    const id=randomUUID(),now=Date.now()
    controllers.set(id,new AbortController())
    Object.assign(card,{code:true,worktreeId:id,session,updated:now})
    return {id,card:card.id,session,requestId:o.requestId,git,file:spec.file,engine:engine.id,stamp,
      child:'expert-'+randomUUID(),started:now,updated:now,state:'running'}
  })
  board.worktrees=[...(board.worktrees??[]),...records]
  board.used+=4
  b.wb.tasks.transaction(()=>{
    b.db.prepare('INSERT INTO project_board_requests VALUES(?,?,?,?)')
      .run(b.profile,scope,o.requestId,hash([session,'worktree-execute',o.items]))
    tasks.forEach(({card,engine,reviewer},i)=>{
      const job=records[i]
      boardReserve(b,data,job,card.uid,engine)
      boardReserve(b,data,{id:job.id+'/review',card:card.id},reviewer.agentUid,b.origin(data.core,reviewer).route)
    })
    b.save(data,board)
  })
  b.active.set(scope,controllers)
  busy.add(session)
  for(const [i,r] of records.entries())void generate(b,data,r,tasks[i],controllers.get(r.id),recheck)
    .catch(()=>{/* Durable rows are reconciled on restart. */})
    .finally(()=>{
      controllers.delete(r.id)
      if(!controllers.size){busy.delete(session);b.active.delete(scope)}
    })
}

async function release(b,data,record){
  if(record.released)return
  const verify=()=>{
    const ctx=b.context(data.core,record.session)
    check(ctx.scope===data.scope)
    return ctx.path
  }
  const update=fields=>{
    const row=b.row(data.scope)
    const board=JSON.parse(row.body)
    const latest=board.worktrees?.find(x=>x.id===record.id)
    check(latest?.cleaning)
    Object.assign(latest,fields)
    b.save(row,board)
  }
  let ok=false
  try{ok=await releaseCandidate(verify(),record,verify,reset=>update({reset}))}
  catch{/* A retired binding or unknown file must be checked manually. */}
  update({cleaning:false,released:ok,cleanup:!ok})
}

async function review(b,data,record,card){
  const {core,board,scope,session}=data
  let ready
  try{
    check(b.ready(data,card))
    const t=material(b,data,board,{id:card.id,file:record.file},record)
    const {x}=t
    gitBaseline(x.ctx.root,record.file,x.before,record.git)
    const candidate=propose(x.before.text,candidateText(x.ctx.root,record))
    check(candidate.digest===record.digest)
    ready={...t,candidate}
  }catch{
    Object.assign(record,{state:'conflict',reason:changed,updated:Date.now()})
    b.save(data,board)
    throw Error(changed)
  }
  const {x,plugin,spec,candidate}=ready
  check(![...plugin.active.values()].some(j=>j.ctx.root.toLowerCase()===x.ctx.root.toLowerCase()),'请先完成当前提案的串行复核。')
  const id=record.id
  check(deadline(record)>Date.now(),'候选已过期，请放弃后重新生成。')
  record.state='review'
  record.cleaning=true
  record.updated=Date.now()
  delete card.worktreeId
  Object.assign(card,{changeId:id,state:'review',updated:record.updated})
  b.wb.tasks.transaction(()=>{
    b.db.prepare('INSERT INTO board_proposals VALUES(?,?,?,?,?)').run(scope,card.id,id,session,record.started)
    b.db.prepare('INSERT INTO board_change_links VALUES(?,?,?,NULL)').run(b.profile,id,card.id)
    b.save(data,board)
    // Reuse the verified proposal. No second generation and no write until
    // the current owner approves the original change protocol's fresh diff.
    plugin.start(core,id,{...spec,git:record.git},{...x,staged:true,candidate,child:record.child},currentActor())
  })
  await release(b,data,record)
}

export async function worktreeCommand(b,core,context,o,busy,recheck){
  const data=b.data(context),{board,session,scope}=data
  const {op,id,requestId}=o
  check(o.confirm===true)
  if(op==='worktree-execute'&&uuid(requestId)){
    const existing=b.db.prepare('SELECT fingerprint FROM project_board_requests WHERE profile=? AND scope=? AND id=?')
      .get(b.profile,scope,requestId)
    if(existing){
      check(existing.fingerprint===hash([session,op,o.items]))
      return {...b.view(context),replayed:true}
    }
  }
  check(o.revision===data.stamp)
  const record=board.worktrees?.find(x=>x.id===id&&x.session===session&&active(x))
  if(op==='worktree-discard'){
    check(record&&!record.cleaning)
    if(record.state==='running'){
      b.active.get(scope)?.get(id)?.abort()
      return b.view(context)
    }
    const card=board.cards.find(c=>c.worktreeId===id)
    check(card)
    record.state='discarded'
    record.cleaning=!record.released
    record.updated=Date.now()
    delete card.worktreeId
    b.wb.tasks.transaction(()=>{
      boardSettle(b,data,{id:id+'/review'},{ok:false})
      b.save(data,board)
    })
    await release(b,data,record)
    recheck()
    return b.view(context)
  }
  check(!busy.has(session)&&!b.active.has(scope)&&!board.attempts?.some(j=>j.state==='running'),'请等待当前任务完成。')
  if(op==='worktree-review'){
    const card=board.cards.find(c=>c.worktreeId===id)
    check(record?.state==='ready'&&!record.cleaning&&card?.state==='queued')
    check(deadline(record)>Date.now(),'候选已过期，请放弃后重新生成。')
    await review(b,data,record,card)
    recheck()
    return {...b.view(context),changeId:id}
  }
  check(['worktree-prepare','worktree-execute'].includes(op))
  const engines=b.wb.tasks.plugins.engines
  const permit=op==='worktree-execute'?engines.take(o.ticket,'worktree',requestId):undefined
  const {tasks,stamp}=await preview(b,data,o,permit?.baselines)
  recheck()
  check(b.data(context).stamp===data.stamp&&!busy.has(session)&&!b.active.has(scope))
  for(const t of tasks)gitBaseline(t.x.ctx.root,t.spec.file,t.x.before,t.git)
  if(op==='worktree-prepare'){
    const items=tasks.map(({x,spec,card})=>({id:card.id,file:spec.file,input:x.input,engine:spec.engine,
      ...(card.type==='code'?{sources:selectedInputs(board,card)}:{}),
      model:x.ctx.ref.model,kind:x.ctx.ref.kind,expert:x.ctx.entry.name,...(x.ctx.ref.baseUrl?{baseUrl:x.ctx.ref.baseUrl}:{})}))
    return {...b.view(context),worktreePreview:{requestId,head:tasks[0].git.head,items,
      ...engines.issue('worktree',requestId,{stamp,baselines:tasks.map(t=>t.git)})}}
  }
  check(permit.stamp===stamp)
  submit(b,data,o,tasks,busy,recheck)
  return b.view(context)
}

export function recoverWorktrees(b,core,starting=true){
  for(const row of b.db.prepare("SELECT * FROM project_boards WHERE profile=? AND json_array_length(body,'$.worktrees')>0").all(b.profile)){
    const board=JSON.parse(row.body)
    const now=Date.now()
    const tasks=board.worktrees.filter(r=>starting&&(r.cleaning||r.state==='running')||
      !r.cleaning&&['ready','conflict','failed'].includes(r.state)&&deadline(r)<=now)
    if(!tasks.length)continue
    b.wb.tasks.transaction(()=>{
      for(const r of tasks){
        if(r.cleaning)continue
        const interrupted=r.state==='running'
        if(interrupted)boardSettle(b,row,r,null)
        boardSettle(b,row,{id:r.id+'/review'},interrupted?null:{ok:false})
        Object.assign(r,{updated:now,cleaning:!r.released&&!r.cleanup,state:interrupted?'interrupted':'expired',
          reason:interrupted?'服务重启，未自动重派。':'候选已过期，请放弃后重新生成。'})
      }
      b.save(row,board)
    })
    for(const r of tasks)if(r.cleaning)void release(b,{core,scope:row.scope},r)
      .catch(()=>{b.wb.tasks.error='清理 Git 工作树时无法保存回执，请检查本机存储。'})
  }
}
