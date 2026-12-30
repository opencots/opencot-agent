// SPDX-License-Identifier: MIT
// Version numbers describe wire schemas. They do not grant owner rights.
export const contracts=Object.freeze({projectPlan:1,jointReceipt:1,projectProgress:1,routeChecks:1,leadDevelopment:1,leadDispatch:1,accountReconciliation:1})
export const unsupported='客户端与服务版本不兼容，请更新后重试。历史记录仍可查看。'
export function contractFor(o={}){
  if(o.op==='lead-run'&&(o.development!==undefined||o.packet!==undefined)||
     ['lead-revise','lead-answer','lead-confirm','lead-write','lead-retest','lead-resume'].includes(String(o.op)))return 'leadDevelopment'
  if(['lead-run','lead-accept','lead-cancel'].includes(String(o.op)))return 'leadDispatch'
  if(['project-reconcile','project-link-debit','project-soft-limit'].includes(String(o.op)))return 'accountReconciliation'
  if(o.op==='plan'&&o.version!==undefined&&o.version!==1||['adopt-plan','discard-plan','reorder-plan','answer'].includes(o.op))
    return 'projectPlan'
  if(['joint-bind','joint-run','joint-repair','joint-measurement','joint-patch'].includes(o.op))return 'jointReceipt'
  if(['route-preview','route-probe','route-require'].includes(o.op))return 'routeChecks'
}
export function negotiate(o,offered,server=false){
  const name=contractFor(o)
  if(!name)return {}
  if(offered?.[name]!==contracts[name]||(server&&!['routeChecks','leadDispatch','accountReconciliation'].includes(name)||o.contractVersion!==undefined)&&o.contractVersion!==contracts[name]||
     o.op==='plan'&&o.version!==2)throw Error(unsupported)
  return {contractVersion:contracts[name]}
}
export function checkReceipt(o,result){
  if(contractFor(o)&&result?.contractVersion!==1)throw Error(unsupported+'本次结果待核对，请先查看原回执，勿重复提交。')
  return result
}
export function verifyVersion(name,v){
  if(v!==undefined&&v!==contracts[name])throw Error(unsupported)
}
