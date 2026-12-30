// SPDX-License-Identifier: MIT
import {createHash} from 'node:crypto'
import {failureLabels,modelLabel} from './route-usage.mjs'

// A model name alone, localhost relay, subscription, alias or plugin cannot
// attest a different operator. Only exact first-party TLS routes are eligible.
const authorities=new Map([['https://api.openai.com/v1','openai'],['https://api.anthropic.com','anthropic'],
  ['https://api.anthropic.com/v1','anthropic'],['https://api.deepseek.com/v1','deepseek'],['https://api.deepseek.com','deepseek']])
export function transport(route){
  const tool=['codex','claude'].includes(route?.kind)?route.kind:'native'
  let target,endpoint
  try{
    const url=new URL(route.baseUrl)
    endpoint=createHash('sha256').update(url.origin).digest('hex').slice(0,16)
    const first=authorities.get(url.href.replace(/\/$/,''))
    if(tool==='native'&&['env','stored'].includes(route.auth))target=first
    // Only the pinned, bare CLI with an explicit Anthropic endpoint can
    // qualify. A CLI login does not reveal its actual provider.
    if(tool==='claude'&&first==='anthropic'&&route.grant&&/^[a-f0-9]{64}$/.test(route.sha256))target=first
  }catch{}
  return {tool,...(endpoint?{endpoint}:{}),...(target?{target}:{})}
}

export function receiptDetails(route,usage,ok){
  const wireModel=modelLabel(usage?.wireModel),reportedModel=modelLabel(usage?.reportedModel)
  const failure=typeof usage?.failure==='string'&&Object.hasOwn(failureLabels,usage.failure)?usage.failure:undefined
  const conflict=usage?.sourceConflict===true||!!(reportedModel&&route?.target&&(
    route.target==='anthropic'&&!/^claude[-.]/i.test(reportedModel)||
    route.target==='openai'&&!/^(gpt-|o\d|chatgpt-)/i.test(reportedModel)||
    route.target==='deepseek'&&!/^deepseek-/i.test(reportedModel)))
  // These fields are evidence of the direct destination, never of undisclosed
  // infrastructure behind an endpoint. Do not accept an issuer from the reply.
  const direct=ok&&!conflict&&!failure&&route?.target&&wireModel&&wireModel===route.model&&
    (route.tool==='native'||route.tool==='claude'&&reportedModel)
  return {...(wireModel?{wireModel}:{}),...(reportedModel?{reportedModel}:{}),...(failure?{failure}:{}),
    ...(conflict?{sourceConflict:true}:{}),...(direct?{source:route.target}:{})}
}

export function independence(a,b){
  const roles=!!a?.uid&&!!b?.uid&&a.uid!==b.uid
  const x=a?.usage?.source,y=b?.usage?.source
  const shared=!!a?.route?.endpoint&&a.route.endpoint===b?.route?.endpoint
  const state=a?.usage?.sourceConflict||b?.usage?.sourceConflict?'conflict':
    x&&y?x===y?'shared':'distinct':shared?'same-endpoint':'unknown'
  return {roles,state,passed:roles&&state==='distinct'&&a.status==='completed'&&b.status==='completed'}
}

export function compareReview(db,scope,id,card){
  const rows=db.prepare('SELECT job,uid,route,status,usage FROM board_calls WHERE scope=? AND job IN (?,?)')
    .all(scope,id,id+'/review').map(x=>({...x,route:JSON.parse(x.route),usage:JSON.parse(x.usage??'{}')}))
  const a=rows.find(x=>x.job===id),b=rows.find(x=>x.job===id+'/review')
  if(card&&(a?.uid!==card.uid||b?.uid!==card.independentReviewer||!a?.route.independent||!b?.route.independent))
    return {roles:false,state:'unknown',passed:false}
  return independence(a,b)
}

export function requireSources(b,scope,card,engine,review){
  if(!card?.independentReview)return
  if(!card.uid||!card.independentReviewer||card.uid===card.independentReviewer)throw Error('复核岗位不可与开发岗位相同。')
  const a=transport(engine),c=transport(review)
  if(!a.target||!c.target||a.target===c.target)throw Error('该卡要求独立来源。共享或未核实的上游无法派单。')
  for(const [r,uid] of [[engine,card.uid],[review,card.independentReviewer]]){
    const valid=recentProbe(b,scope,uid,r)
    if(!valid)throw Error('要求独立来源，请先在费用页分别核验开发和复核路由。')
  }
}

export function routeStamp(r){
  return createHash('sha256').update(JSON.stringify([r?.kind,r?.model,r?.auth,r?.grant,r?.sha256,r?.providerId,
    r?.accountId,r?.slot,r?.baseUrl])).digest('hex')
}
const probes=new WeakMap()
export function markProbe(b,scope,uid,r,ok){
  let map=probes.get(b)
  if(!map){map=new Map();probes.set(b,map)}
  const key=JSON.stringify([scope,uid,routeStamp(r)])
  map.delete(key)
  if(ok){
    while(map.size>=96)map.delete(map.keys().next().value)
    map.set(key,Date.now()+15*60*1000)
  }
}
export function recentProbe(b,scope,uid,r){
  return (probes.get(b)?.get(JSON.stringify([scope,uid,routeStamp(r)]))??0)>Date.now()
}
