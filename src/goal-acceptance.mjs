// SPDX-License-Identifier: MIT
// The planner and reviewer can never supply owner checks, source rows or prices.
import {aggregate,sha,signature} from './workflow-proof.mjs'
import {ensure} from './work-files.mjs'

const field=v=>typeof v==='string'&&!!v.trim()&&v.length<=120&&!/[\x00-\x1f\u202a-\u202e\u2066-\u2069]/u.test(v)
const keys=(o,allowed)=>o&&typeof o==='object'&&!Array.isArray(o)&&Object.keys(o).every(k=>allowed.includes(k))
export function ownerChecks(options){
  const {required,sum,rates}=options
  const frozen={}
  if(required!==undefined){
    ensure(Array.isArray(required)&&required.length>=1&&required.length<=10&&required.every(field),'必含内容每行 1 至 120 字，最多 10 行。')
    frozen.required=[...new Set(required.map(s=>s.trim()))]
  }
  if(sum!==undefined){
    ensure(options.files?.length&&keys(sum,['column','key','equals'])&&field(sum.column)&&
      (sum.key===undefined||field(sum.key))&&(sum.equals===undefined||keys(sum.equals,['column','value'])&&
        field(sum.equals.column)&&field(sum.equals.value)),'表格重算需要文件、数值列，以及可选的去重列或筛选条件。')
    frozen.sum=structuredClone(sum)
  }
  if(rates!==undefined){
    ensure(keys(rates,['input','output'])&&[rates.input,rates.output].every(n=>Number.isFinite(n)&&n>=0&&n<=1000000)&&
      !options.fallback&&!options.runtime&&!options.engines&&!options.roles&&(!options.expert||options.expert===options.main),
      '单价仅支持单模型目标，请填写每百万输入、输出 Token 的美元单价。')
    frozen.rates={input:rates.input,output:rates.output}
  }
  return frozen
}

export function constraintsFor(r){
  return {必含原文:r.required,表格重算:r.sum?{...r.sum,格式:'用单独一行输出 合计=数值，保留两位小数'}:undefined}
}

// Recognise an unambiguous sum only. No eval, floating point or inference from
// the reviewer's answer. Unsupported data formats stay pending for a person.
const summarize=/(?:汇总|总数|合计|总额|总计|求和|加起来|一共|总和|\b(?:sum|total)\b)/iu
const money=value=>{
  if(!/^-?\d{1,26}(?:\.\d{1,2})?$/.test(value))return
  const [a,b='']=value.replace(/^-/,'').split('.')
  return BigInt(a+b.padEnd(2,'0'))*(value.startsWith('-')?-1n:1n)
}
const totalPattern=/(?:合计|总计|总额|总和|总数|一共|共计|\btotal\b)\s{0,8}(?:应为|应是|为|是|[:：=])?\s{0,8}[¥￥$]?\s{0,8}(-?\d{1,26}(?:\.\d{1,8})?)(?!\d|[.,]\d|[eE%])/giu
const claimed=text=>[...text.matchAll(totalPattern)].map(m=>m[1])
const asMoney=n=>{
  const amount=n<0n?-n:n
  return (n<0n?'-':'')+String(amount/100n)+'.'+String(amount%100n).padStart(2,'0')
}
function inlineSum(input){
  if(!summarize.test(input)||!/\d/.test(input))return
  const chain=/-?\d{1,26}(?:\.\d{1,6})?(?:\s{0,8}(?:个|元|件|项|只|笔)?\s{0,8}(?:[和与加+＋、]|以及|and)\s{0,8}-?\d{1,26}(?:\.\d{1,6})?)+/giu
  input=input.replace(totalPattern,'')
  const matches=[...input.matchAll(chain)]
  if(matches.length!==1||/\d/.test(input.replace(chain,'')))return
  const parts=matches[0][0].match(/-?\d+(?:\.\d+)?/g).map(money)
  if(parts.every(n=>n!=null))return asMoney(parts.reduce((n,v)=>n+v,0n))
}
const effects=/(?:已(?:经)?(?:成功)?(?:发送|送达|提交|支付|转账|上传|下载|推送|写入|保存到|发布|删除|下单|付款|安装)|\b(?:sent|submitted|uploaded|downloaded|paid|deployed|delivered|published|deleted)\b)/iu

const requestHash=r=>signature([r.input,r.required,r.sum,r.plan,(r.materials||[]).map(m=>[m.sha256,m.first,m.last,m.text])])
export function accepted(r,answer){
  return r.passed===true&&['reviewed','checked'].includes(r.acceptance?.state)&&typeof answer==='string'&&
    sha(answer)===r.acceptance.answerHash&&requestHash(r)===r.acceptance.requestHash
}

export function assessGoal(r,answer,results){
  const checks=[]
  const add=(kind,pass,note,details={})=>checks.push({kind,pass,note,...details})
  const sourceRows=r.materials||[]
  const plan=r.plan.checks
  const quotes=results.length===plan.length&&results.every(c=>!c.pass||typeof c.evidence==='string'&&c.evidence.trim()&&
    c.evidence.length<=200&&answer.includes(c.evidence))
  if(!quotes)add('evidence',false,'缺少可在成品中逐字查到的复核引文。')
  if(!results.every(c=>c.pass))add('review',false,'模型复核仍有未通过项。')
  const explicit=[...r.input.matchAll(/(?:必须包含|务必保留|必须写明|必含原文|must include)\s*[:：]?\s*["“「]([^"”」\n]{1,120})["”」]/giu)].map(m=>m[1])
  for(const term of new Set([...(r.required||[]),...explicit])){
    const present=answer.includes(term)
    add('literal',present,(present?'已包含':'未找到')+'「'+term+'」')
  }
  if(sourceRows.length){
    const citation=results.find(c=>c.pass&&field(c.sourceQuote)&&sourceRows.some(m=>m.text.includes(c.sourceQuote)))
    if(citation){
      const file=sourceRows.find(m=>m.text.includes(citation.sourceQuote))
      add('source',true,'已定位文件引文，相关性仍需人工判断。',{quote:citation.sourceQuote,sha256:file.sha256,
        first:file.first+file.text.slice(0,file.text.indexOf(citation.sourceQuote)).split('\n').length-1})
    }else add('source',false,'复核缺少来自已确认文件片段的原文。')
  }
  const tools=[...(r.toolHistory||[])]
  if(r.tool)tools.push({name:r.tool.name,result:r.receipt,trace:r.toolTrace,shared:r.shared})
  for(const tool of tools.filter(t=>t.name!=='inspect')){
    const {result,trace}=tool
    const valid=!!(tool.shared&&trace?.receiptHash&&result&&signature(result)===trace.receiptHash&&
      result.verified!==false&&result.isError!==true&&!result.truncated)
    add('receipt',valid,valid?'已核对共享工具回执摘要。':'工具回执未确认、失败、被截断或已变化。',{id:trace?.id,sha256:trace?.receiptHash})
  }
  const found=claimed(answer)
  const expected=inlineSum(r.input)
  const target=claimed(r.input)
  const planned=plan.flatMap(claimed)
  const compare=(kind,sum,label,details={})=>{
    const expectedMoney=money(sum)
    const valid=expectedMoney!=null&&found.length>0&&found.every(v=>money(v)===expectedMoney)
    add(kind,valid,label+' '+sum+'，'+(valid?'与成品相符。':'成品中的总数不符或未标明。'),{sum,...details})
  }
  if(r.sum){
    try{
      const {count,duplicates,sum}=aggregate(sourceRows.map(m=>m.text),r.sum)
      const exact=answer.split(/\r?\n/).filter(line=>/^合计=/.test(line.trim()))
      compare('sum',sum,'按原始行重算',{count,duplicates})
      if(exact.length!==1||exact[0].trim()!=='合计='+sum)add('sum',false,'请单独一行写明「合计='+sum+'」。')
    }catch{add('source',false,'无法按确认的列和筛选条件重算，请核对表头、数值和去重编号。')}
  }else if(expected)compare('sum',expected,'按输入明细重算')
  for(const value of new Set(target))compare('expected',value,'主人指定总数')
  for(const value of new Set(planned))compare('planned',value,'计划中声明的总数')
  if(!r.sum&&!expected&&!target.length&&(found.length||
      /总数|合计|总额|总计|求和|加起来|一共|总和|\b(?:sum|total)\b/iu.test(r.input)||
      summarize.test(r.input)&&/\d.*\d/.test(r.input.replace(/\d+/g,'0'))))
    add('unsupported',false,'没有可独立核对的总数来源，请指定求和列或人工核对。')
  if(effects.test(answer))add('effect',false,'文本目标无法证明外部操作已完成，请核对外部系统的实际回执。')
  const blocker=checks.find(c=>!c.pass&&['source','effect','unsupported','evidence','receipt'].includes(c.kind))
  const failure=checks.find(c=>!c.pass)
  const state=blocker?'pending':failure?'failed':checks.some(c=>['literal','sum','expected'].includes(c.kind))?'checked':'reviewed'
  return {state,reason:(blocker||failure)?.kind,checks,answerHash:sha(answer),
    requestHash:requestHash(r),
    results:results.map(({check,evidence,pass})=>({check,evidence,pass}))}
}

// Providers may omit streamed accounting. Aggregate only reported usage and
// never infer tokens or dollar prices from message length or wallet deltas.
const tokenFields=['inputTokens','outputTokens','cacheReadTokens','cacheWriteTokens','reasoningTokens','totalTokens']
export function recordUsage(entry,raw){
  const values=Object.fromEntries(tokenFields.map(k=>[k,raw?.[k]??0]))
  if(!Object.values(values).every(v=>Number.isSafeInteger(v)&&v>=0&&v<=1e12)||!Object.values(values).some(Boolean)){
    entry.missingUsage=true
    return
  }
  if(raw?.inputTokens==null||raw?.outputTokens==null)entry.missingUsage=true
  entry.tokens??={}
  for(const key of tokenFields)entry.tokens[key]=(entry.tokens[key]||0)+values[key]
}
export function goalUsage(r){
  const results=r.calls.filter(c=>c.tokens)
  const totals=Object.fromEntries(tokenFields.map(k=>[k,results.reduce((n,c)=>n+c.tokens[k],0)]))
  const reported=results.filter(c=>!c.missingUsage).length
  const priced=r.rates&&reported===r.calls.length&&reported>0&&!totals.cacheReadTokens&&!totals.cacheWriteTokens&&
    results.every(c=>c.tokens.inputTokens+c.tokens.outputTokens>0&&(!c.tokens.totalTokens||c.tokens.totalTokens===c.tokens.inputTokens+c.tokens.outputTokens))
  return {attempts:r.calls.length,reported,tokens:results.length?totals:null,elapsedMs:r.calls.reduce((n,c)=>n+(c.elapsedMs||0),0),
    rates:r.rates,estimatedUSD:priced?(totals.inputTokens*r.rates.input+totals.outputTokens*r.rates.output)/1e6:null}
}
