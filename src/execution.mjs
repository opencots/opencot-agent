// SPDX-License-Identifier: MIT
// Shared orchestration for owner-approved goals and local desktop jobs. A role
// grants a model access to the reviewed inputs only, never to tool execution.
import {ensure} from './work-files.mjs'
import {createHash,randomUUID} from 'node:crypto'

const stages=['planner','executor','assessor']
export const modelChanged='所选模型已变化或当前不可用，请检查模型配置和登录状态。'
export const exhausted='已达到本次模型调用上限。核对已有结果后可增加次数并继续。'
const badRoles='请从预览中选择规划、执行和验收模型，逐一核对接收方。'
const fields=(obj,names)=>obj&&typeof obj==='object'&&!Array.isArray(obj)&&
  Object.keys(obj).length===names.length&&names.every(k=>Object.hasOwn(obj,k))
const match=(src,pin)=>src.name===pin.name&&src.model===pin.model&&src.providerId===pin.providerId

export function bindRoles(roles,choices){
  ensure(fields(roles,stages),badRoles)
  return Object.fromEntries(stages.map(role=>{
    const pin=roles[role]
    ensure(fields(pin,['name','model','providerId'])&&Object.values(pin).every(s=>typeof s==='string'&&s.trim()),badRoles)
    const source=choices.find(m=>match(m,pin))
    ensure(source,modelChanged)
    const {name,model,providerId}=source
    return [role,{name,model,providerId}]
  }))
}

export function checkRoles(models,routing){
  if(routing)for(const role of stages){
    const source=models.profiles.find(m=>match(m,routing[role]))
    ensure(source&&models.supported(source),modelChanged)
  }
}

export function executionView(r,steps,checks=[]){
  if(!r.routing)return
  const entries=r.attempts||r.calls
  const usage=Object.fromEntries(stages.map(s=>[s,entries.filter(x=>x.stage===s).length]))
  return {routes:r.routing,usage,steps,checks,budget:{used:entries.length,limit:r.limit,remaining:r.limit-entries.length}}
}

// Only untrusted model output enters this function, not a client-supplied
// verifier callback. Exact count, order and evidence are checked by the host.
export function validateChecks(requirements,results,verify,message,limit=600){
  ensure(Array.isArray(results)&&results.length===requirements.length&&requirements.length>0,message)
  return results.map((result,index)=>{
    ensure(typeof result?.pass==='boolean'&&typeof result.note==='string'&&result.note.trim()&&
      result.note.length<=limit&&!result.note.includes('\0'),message)
    const evidence=result.pass?verify(result,index):undefined
    ensure(!result.pass||evidence,message)
    return {requirement:requirements[index],pass:result.pass,note:result.note,evidence}
  })
}

const sha=value=>createHash('sha256').update(JSON.stringify(value)).digest('hex')

// A tool is bound to the reviewed invocation after a single-use owner ticket
// has been consumed. Both job stores commit the trace before run() and an
// interrupted side effect is retained for manual reconciliation.
export function approvedTool(operation,reviewed=operation.review){
  const trace={id:randomUUID(),paramsHash:sha(reviewed)}
  const stale='工具参数已变化或授权已使用，请重新核对。'
  ensure(typeof operation.run==='function'&&operation.review&&sha(operation.review)===trace.paramsHash,stale)
  let started=false
  return {trace,run:async signal=>{
    signal.throwIfAborted()
    ensure(!started&&sha(operation.review)===trace.paramsHash,stale)
    started=true
    const receipt=await operation.run(signal)
    signal.throwIfAborted()
    ensure(receipt&&typeof receipt==='object'&&!Array.isArray(receipt),'工具回执异常，请先核对实际结果。')
    trace.receiptHash=sha(receipt)
    return receipt
  }}
}

// Shared preflight and journal. A request is charged before model submission.
// Preserve the historical explicit main/expert/fallback policy only for old
// jobs. Once a role map has been approved, a failed route never changes.
export async function invokeStage({models,core,request:r,stage,route,signal,save,check,invoke,
  metadata={},reserve=0,unavailable,reason=()=>unavailable}){
  ensure(stages.includes(stage))
  const journal=r.attempts||r.calls
  const chosen=r.routing?.[stage]||route
  const backup=!r.routing&&r.models?.fallback
  const choices=backup&&chosen.providerId!==backup.providerId?[chosen,backup]:[chosen]
  const ceiling=r.limit-reserve
  let failure
  for(const candidate of choices){
    signal.throwIfAborted()
    if(journal.length>=ceiling&&failure)break
    ensure(journal.length<ceiling,exhausted)
    let selected
    try{
      await models.refresh()
      checkRoles(models,r.routing)
      const source=models.profiles.find(m=>m.providerId===candidate.providerId&&m.model===candidate.model&&
        (!r.routing||m.name===candidate.name))
      ensure(source&&models.supported(source),modelChanged)
      selected=await models.prepare(core,source)
      ensure(selected,modelChanged)
    }catch{
      signal.throwIfAborted()
      failure=modelChanged
      continue
    }
    signal.throwIfAborted()
    check()
    // Several specialists can finish preflight concurrently.
    ensure(journal.length<ceiling,exhausted)
    const entry={...metadata,stage,model:candidate.model,name:candidate.name,
      fallback:candidate!==chosen,status:'started'}
    journal.push(entry)
    if(r.attempts)r.calls=journal.length
    save()
    try{
      const start=Date.now()
      let result
      try{result=await invoke(selected,entry)}
      finally{entry.elapsedMs=Math.max(0,Date.now()-start)}
      signal.throwIfAborted()
      check()
      entry.status='completed'
      return result
    }catch(e){
      entry.status=signal.aborted?'cancelled':'failed'
      failure=reason(e)
      save()
      signal.throwIfAborted()
    }
  }
  throw Error(failure||unavailable)
}
