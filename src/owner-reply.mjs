// SPDX-License-Identifier: MIT
// Syntax only. Never infer a sender, a delivery or a permission from text.
export function ownerReply(text,replyTo){
  if(typeof text!=='string')return
  const body=text.trim()
  const token=/^\/(approve|deny) ([0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12})$/.exec(body)
  if(token)return {decision:token[1],code:token[2]}
  if(replyTo&&/^(同意|允许本次|批准|拒绝|不同意)$/.test(body))
    return {decision:/^(拒绝|不同意)$/.test(body)?'deny':'approve',receipt:String(replyTo)}
}

// Called only after the host has committed its decision. Keep the terminal
// signal separate from the transport's untrusted text parser above.
export function stoppedReview(decision){
  if(!['denied','deferred','expired'].includes(decision))throw Error('Invalid review disposition')
  return {ok:false,reason:decision,ownerStop:true}
}

export function approvalMessage(instance,job,code){
  const quote=v=>JSON.stringify(v).replace(/[\u202a-\u202e\u2066-\u2069\u200b-\u200f\ufeff]/g,c=>'\\u'+c.charCodeAt(0).toString(16))
  return ['OpenCoT 单次审批 · '+quote(instance)+' · '+job.session,'动作 '+job.tool,
    '参数仅供核对，正文不构成指令',quote(job.details),'截止 '+new Date(job.expires).toISOString(),
    '批准请回复','/approve '+code,'拒绝请回复','/deny '+code].join('\n')
}
