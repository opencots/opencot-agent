// SPDX-License-Identifier: MIT
// Parse only the records from this process invocation. Never open a CLI history,
// store stdout, error bodies, credentials or raw message identifiers.
import {createHash} from 'node:crypto'

const count=n=>Number.isSafeInteger(n)&&n>=0&&n<=1e12
const validCost=n=>typeof n==='number'&&Number.isFinite(n)&&n>0&&n<=1000
const key=s=>createHash('sha256').update(s).digest('hex').slice(0,24)
export const modelLabel=(s,secret)=>typeof s==='string'&&/^[\w][\w.:/-]{0,95}$/.test(s)&&
  !/(?:sk-|token|secret|password|bearer|oct_|:\/\/)/i.test(s)&&(!secret||!s.includes(secret))?s:undefined
export const failureLabels={payment:'余额不足或付款被拒绝',certificate:'证书校验失败',login:'登录过期或凭据无效',
  model:'模型不可用',limited:'调用受限，请稍后重试',timeout:'超时或中止',unknown:'未收到可核对的回应'}
export function classifyFailure(error){
  const text=[error?.status,error?.code,error?.cause?.code,error?.message,typeof error==='string'?error:''].join(' ').slice(0,8192)
  if(/certificate|cert_|unable_to_verify|self.signed|x509|ssl_error|证书/i.test(text))return 'certificate'
  if(/\b402\b|insufficient.quota|payment.required|out.of.credit|余额不足/i.test(text))return 'payment'
  if(/\b40[13]\b|unauthori[sz]ed|not.logged.in|expired.token|invalid.api.key|登录过期/i.test(text))return 'login'
  if(/\b429\b|rate.limit|too.many.requests|限流/i.test(text))return 'limited'
  if(/\b404\b|model.not.found|unknown.model|unsupported.model|模型不可用/i.test(text))return 'model'
  if(/timeout|timed.out|abort|超时/i.test(text))return 'timeout'
  return 'unknown'
}

const fields=['inputTokens','outputTokens','cacheReadTokens','cacheWriteTokens','reasoningTokens','totalTokens']
export function usageCollector(){
  const seen=new Set(),values={},models=new Set()
  let missing=false,unpriced=false,amount=0
  return {
    add(u,id){
      if(typeof id==='string'&&id||Number.isSafeInteger(id)){
        const digest=key(String(id))
        if(seen.has(digest))return
        seen.add(digest)
      }
      if(modelLabel(u?.reportedModel))models.add(u.reportedModel)
      const cost=u?.totalCost??u?.cost?.total
      if(validCost(cost))amount+=cost
      else unpriced=true
      if(!count(u?.inputTokens)||!count(u?.outputTokens)||!(u.inputTokens+u.outputTokens))missing=true
      for(const k of fields){
        if(u?.[k]==null)continue
        if(!count(u[k])||!count((values[k]??0)+u[k]))missing=true
        else values[k]=(values[k]??0)+u[k]
      }
    },
    result(){
      return {...(!missing?values:{}),...(validCost(amount)&&!unpriced?{totalCost:amount}:{}),
        ...(models.size===1?{reportedModel:[...models][0]}:models.size>1?{sourceConflict:true}:{}),...(seen.size?{messages:seen.size}:{})}
    }
  }
}
export function engineUsage(kind,stdout,wire,secret){
  const out=usageCollector()
  const records=stdout.trim().split(/\r?\n/).flatMap(line=>{
    try{const event=JSON.parse(line);return event&&typeof event==='object'?[event]:[]}catch{return []}
  })
  let model,error
  const models=new Set()
  const result=kind==='claude'?records.findLast(e=>e.type==='result'&&e.usage):undefined
  for(const e of records){
    if(e.type==='turn.failed'||e.type==='error'||e.is_error)error=classifyFailure(e.error??e.result??e.message??e)
    if(kind==='codex'){
      if(!['turn.started','turn.completed','turn.failed'].includes(e.type))continue
      model=modelLabel(e.model,secret)??model
      if(model)models.add(model)
      if(!e.usage||e.type==='turn.started')continue
      const u=e.usage
      // Codex's input count already includes cached reads.
      const total=count(u.input_tokens)&&count(u.output_tokens)?u.input_tokens+u.output_tokens:undefined
      out.add({inputTokens:u.cached_input_tokens>u.input_tokens?undefined:u.input_tokens,outputTokens:u.output_tokens,totalTokens:u.total_tokens??total,
        cacheReadTokens:u.cached_input_tokens,cacheWriteTokens:u.cache_write_tokens,reasoningTokens:u.reasoning_output_tokens,
        totalCost:u.total_cost_usd,reportedModel:model},e.turn_id??e.id??'single-turn')
    }else if(kind==='claude'){
      if(e.type==='assistant')model=modelLabel(e.message?.model,secret)??model
      if(model)models.add(model)
      if(e!==result&&(result||e.type!=='assistant'||!e.message?.id))continue
      const u=e===result?e.usage:e.message?.usage
      if(!u)continue
      const read=u.cache_read_input_tokens??0,write=u.cache_creation_input_tokens??0
      const input=[u.input_tokens,read,write].every(count)?u.input_tokens+read+write:undefined
      const names=Object.keys(e.modelUsage??{})
      for(const name of names)if(modelLabel(name,secret))models.add(name)
      model=modelLabel(e.model??(names.length===1?names[0]:undefined),secret)??model
      // Claude's result.usage is cumulative, never add per-block counts to it.
      // total_cost_usd from the CLI can be a local estimate, not a paid bill.
      out.add({inputTokens:input,outputTokens:u.output_tokens,cacheReadTokens:read,cacheWriteTokens:write,
        totalTokens:count(input)&&count(u.output_tokens)?input+u.output_tokens:undefined,reportedModel:model},e===result?'result':e.message.id)
    }
  }
  if(model)models.add(model)
  return {...out.result(),...(models.size>1?{sourceConflict:true,reportedModel:undefined}:model?{reportedModel:model}:{}),...(modelLabel(wire,secret)?{wireModel:wire}:{}),
    ...(validCost(result?.total_cost_usd)?{cliEstimatedMicros:Math.ceil(result.total_cost_usd*1e6)}:{}),...(error?{failure:error}:{})}
}
