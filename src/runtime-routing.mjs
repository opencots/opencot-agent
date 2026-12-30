// SPDX-License-Identifier: MIT
// Only the local owner can approve a change of recipients. A saved goal
// never relies on a global "current engine", including after a restart.
import {randomUUID,createHash} from 'node:crypto'
import {ensure} from './work-files.mjs'
import {checkedFile} from './engine-runner.mjs'
import {context,roleResults} from './goal-coordination.mjs'
import {publicTools} from './goal-tools.mjs'
import {modelChanged} from './execution.mjs'

const stages=['planner','executor','assessor']
const invalid='请分别指定规划、执行和验收引擎。本次授权不能与备用模型、单价或其他路由混用。'
const stale='交接内容、引擎授权或任务状态已变化，请重新预览。'
const digest=x=>createHash('sha256').update(JSON.stringify(x)).digest('hex')
const external=r=>r.engineRoutes?Object.values(r.engineRoutes).filter(Boolean):r.runtime?[r.runtime]:[]
const allExternal=r=>external(r).length===3
const refs=r=>r.engineRoutes||{planner:null,executor:r.runtime||null,assessor:null}

export function bindEngines(pool,options,offline=false){
  const ids=options.engines
  ensure(pool&&ids&&typeof ids==='object'&&Object.keys(ids).length===3&&stages.every(k=>Object.hasOwn(ids,k))&&
    !options.roles&&!options.fallback&&!options.rates&&!options.runtime,invalid)
  const routes=Object.fromEntries(stages.map(k=>[k,ids[k]==='native'?null:pool.pin(ids[k])]))
  if(offline)ensure(Object.values(routes).every(e=>e?.kind==='docker')&&!options.tools&&!options.channels,
    '离线任务须全程使用隔离容器，不能启用工具或渠道提醒。')
  return routes
}

export function verifyEngines(pool,r,files=false){
  const done=new Set()
  for(const ref of external(r)){
    ensure(pool,'外部引擎不可用，请检查本机实例状态。')
    const e=pool.verify(ref)
    if(files&&!done.has(e.id)){
      checkedFile(e,pool.workspace)
      if(e.kind==='docker')checkedFile({kind:'client',entry:e.docker,sha256:e.clientSha256},pool.workspace)
      done.add(e.id)
    }
  }
}

export function recipients(r){
  const native=allExternal(r)?[]:Object.values(r.models).filter(Boolean).map(x=>x.name+' · '+x.model)
  return [...new Set([...native,...external(r).map(x=>x.kind+' · '+x.id+' · '+x.model)])]
}

export function canRoute(row){
  const r=row.request
  return row.kind==='goal'&&!r.follow&&!r.project&&!r.channel&&!r.rates&&!r.routing&&
    (!r.approved||!!r.shared)&&(!r.toolTicket||!!r.shared)&&row.outputs.includes(null)
}

async function target(pool,studio,r,o){
  const engineRoutes=bindEngines(pool,o,r.offline)
  const next={...r,engineRoutes,external:true,runtime:Object.values(engineRoutes).find(Boolean),
    models:{...r.models,fallback:null}}
  if(!allExternal(next)){
    const models=studio.plugins.models
    await models.refresh()
    // A switch may replace a missing native model only through a new preview.
    const pick=pin=>{
      const m=models.profiles.find(m=>m.providerId===pin?.providerId&&m.model===pin.model&&m.name===pin.name)
      ensure(m&&models.supported(m),modelChanged)
      return {providerId:m.providerId,name:m.name,model:m.model}
    }
    next.models.main=pick(o.main||r.models.main||models.primary)
    next.models.expert=pick(o.expert||(o.main?next.models.main:r.models.expert)||next.models.main)
  }else next.models={main:null,expert:null,fallback:null}
  studio.runs.check('goal',next)
  verifyEngines(pool,next,true)
  return next
}

export async function changeRoute(pool,studio,action,id,o){
  const runs=studio.runs,row=runs.read(id),r=row.request
  ensure(canRoute(row),'此目标的授权范围不允许交接，请核对工具回执或新建目标。')
  if(action==='pause'){
    ensure(o.confirm===true&&['queued','running'].includes(row.state),stale)
    if(row.state==='running'){
      const job=runs.current
      ensure(job?.id===id&&!job.cancelled,stale)
      job.paused=true
      job.controller.abort()
      await job.finished
    }else ensure(runs.db.prepare("UPDATE studio_runs SET state='interrupted',updated=?,reason=? WHERE id=? AND profile=? AND state='queued'")
      .run(Date.now(),'主人已暂停。',id,runs.profile).changes===1,stale)
    return {id,state:runs.read(id).state}
  }
  ensure(row.state==='interrupted'&&(r.switches?.length||0)<24,stale)
  const revision=digest(row)
  const switching=action==='switch'
  const permit=switching?pool.take(o.ticket,'route',id):null
  if(switching)ensure(o.confirm===true&&permit.revision===revision,stale)
  const options=switching?permit.options:o
  const next=await target(pool,studio,r,options)
  ensure(digest(runs.read(id))===revision,stale)
  const pin=digest([next.engineRoutes,next.models])
  if(!switching){
    const ticket=pool.issue('route',id,{revision,pin,options:{engines:options.engines,main:next.models.main,expert:next.models.expert}})
    return {...ticket,id,from:refs(r),engineRoutes:next.engineRoutes,models:recipients(next),previous:recipients(r),
      used:r.calls.length,limit:r.limit,offline:!!r.offline,
      materials:{目标:r.input,...context(r),参考技能:r.reference?.steps,允许的工具:publicTools(r.tools),计划:r.plan,角色意见:roleResults(r),已有结果:row.outputs}}
  }
  ensure(permit.pin===pin,stale)
  const at=Date.now()
  next.switches=[...(r.switches||[]),{at,used:r.calls.length,from:recipients(r),to:recipients(next),routes:next.engineRoutes}]
  ensure(runs.db.prepare("UPDATE studio_runs SET request=?,updated=?,reason=? WHERE id=? AND profile=? AND state='interrupted' AND updated=?")
    .run(JSON.stringify(next),Math.max(row.updated+1,at),'已更换引擎。请核对剩余预算并继续。',id,runs.profile,row.updated).changes===1,stale)
  return {id,state:'interrupted',remaining:r.limit-r.calls.length,models:recipients(next)}
}

function native(studio){
  const models=studio.plugins.models,m=models.primary
  ensure(m&&models.supported(m),modelChanged)
  return {id:'native',kind:'native',model:m.model,name:m.name,providerId:m.providerId}
}

// Shared path for explicitly reviewed, tool-free messages and pipeline nodes.
export function textAction(pool,studio,core,id,input){
  ensure(pool&&typeof input==='string'&&input.trim()&&input.length<=30000&&!input.includes('\0'),'请核对引擎与输入长度。')
  const engine=id==='native'?native(studio):pool.pin(id)
  return {review:{engine,input},run:async signal=>{
    if(id!=='native')return pool.invoke(engine,input,signal)
    const models=studio.plugins.models
    await models.refresh()
    ensure(digest(native(studio))===digest(engine),modelChanged)
    const model=await models.prepare(core,models.primary)
    signal.throwIfAborted()
    ensure(model&&digest(native(studio))===digest(engine),modelChanged)
    const result=await studio.ask(core,'独立文本任务',input,signal,model,false)
    ensure(typeof result==='string'&&result.trim()&&result.length<=10000,'没有可用文本。')
    return result.trim()
  }}
}

export async function dialog(pool,studio,core,action,id,o){
  const permit=action==='turn'?pool.take(o.ticket,'dialog',id):null
  const {input,session='default'}=permit||o
  ensure(typeof session==='string'&&/^[a-zA-Z0-9_-]{1,48}$/.test(session)&&typeof input==='string'&&
    input.trim()&&input.length<=8000,'请填写独立会话名和本轮内容。')
  const key=id+':'+session
  const previous=pool.dialogs.get(key)
  const engine=id==='native'?native(studio):pool.pin(id)
  const history=previous&&previous.until>Date.now()&&previous.pin===digest(engine)?previous.history:[]
  const prompt=history.length?'以下仅为本会话的问答记录，作为上下文。\n'+JSON.stringify(history)+'\n当前问题\n'+input:input
  const op=textAction(pool,studio,core,id,prompt)
  const revision=digest([previous?.id,op.review])
  if(!permit)return {...pool.issue('dialog',id,{session,input,revision}),...op.review,session,prior:history.length}
  ensure(o.confirm===true&&permit.revision===revision&&!pool.conversations.has(key),stale)
  pool.conversations.add(key)
  try{
    const output=id==='native'?await pool.withLock(null,s=>op.run(s),true):await op.run(AbortSignal.timeout(100000))
    const kept=[...history,{input,output}].slice(-3)
    while(kept.length&&JSON.stringify(kept).length>21000)kept.shift()
    while(pool.dialogs.size>=16)pool.dialogs.delete(pool.dialogs.keys().next().value)
    const record={id:randomUUID(),pin:digest(engine),history:kept,until:Date.now()+1800000}
    pool.dialogs.set(key,record)
    const token=record.id
    setTimeout(()=>{if(pool.dialogs.get(key)?.id===token)pool.dialogs.delete(key)},1800000).unref()
    return {session,output}
  }finally{pool.conversations.delete(key)}
}
