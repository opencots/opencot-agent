// SPDX-License-Identifier: MIT
// Host-side projection only. Adapters never choose the thread or reply address.
import {createHash} from 'node:crypto'
const digest=parts=>createHash('sha256').update(JSON.stringify(parts)).digest('hex')
const safe=s=>String(s).replace(/[\p{C}\s]+/gu,' ').trim()
export function channelThread(scope,source,kind,id,topic=''){
  if(!scope||!source.binding||!id||!['dm','group'].includes(kind))throw Error('Invalid channel address')
  const key=digest([scope,source.id,source.binding,kind,id,topic])
  const suffix=safe(id).slice(-6)
  const title=(kind==='group'?'群聊':'私聊')+' · '+(suffix?'…'+suffix:'')+
    (topic?' · 话题 …'+safe(topic).slice(-12):'')+' · #'+key.slice(0,6)
  return {key,title,kind,label:safe(source.label).slice(0,48),state:source.state}
}

// History is a read-only record, never a second surface for live consent.
export function historyText(value){
  return String(value??'').replace(/\/(approve|deny)\s+[\w-]+/gi,'/$1 [审批码已隐藏]')
    .replace(/(电脑批准\s+\S+)\s+\S+/g,'$1 [审批码已隐藏]')
}
export function directDispatch(key,requestId){
  if(!/^[a-f0-9]{64}$/.test(key)||typeof requestId!=='string'||
    !/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(requestId))throw Error('无效的回复编号。')
  return 'owner-web-'+digest([key,requestId])
}
export const manualReply=dispatch=>/^owner-web-[a-f0-9]{64}$/.test(dispatch)
export function replyBody(text){
  if(typeof text!=='string'||!text.trim()||text.length>3500||text.includes('\0')||!text.isWellFormed())
    throw Error('请填写 1 至 3500 字的纯文本。')
  return text
}
