// SPDX-License-Identifier: MIT
import {DatabaseSync} from 'node:sqlite'
import {join} from 'node:path'
import {lstatSync} from 'node:fs'
import {memoryTopics,memorySignal,safeMemory} from './memory-signal.mjs'
import {ensure} from './work-files.mjs'

const time=(...values)=>values.find(v=>Number.isSafeInteger(v)&&v>946684800000&&v<=Date.now()+86400000)
const rejectSession=/^(?:qa\d*[-_]|probe[-_])|(?:^|[-_])(?:test|fixture|probe)(?:$|[-_])/iu
const skip=/审批测试|仅供测试|模拟测试|测试专用|work_create|^请只调用|测试用例|^模拟|^(?:测试|test)\b/iu
function open(home,name){
  const file=join(home,name)
  const s=lstatSync(file)
  ensure(s.isFile()&&s.nlink===1&&!s.isSymbolicLink(),'请检查本机历史文件。')
  return new DatabaseSync(file,{readOnly:true})
}
const parse=s=>{try{return JSON.parse(s)}catch{return null}}
const describe=text=>{
  const tags=memoryTopics(text)
  if(/帮我连接(?:一下)?微信/u.test(text))tags.push('曾提出连接微信')
  if(/谁是你的主人|主人.{0,4}概念/u.test(text))tags.push('询问智能体如何识别主人')
  if(/工作区|工作目录/u.test(text))tags.push('讨论工作目录的设置')
  return tags.length?tags:['其他对话']
}

// Import only on a confirmed local request. Never re-submit a message to the
// chat pipeline. No assistant, attachment, raw channel ID or quote is retained.
export function importConversations(memory){
  const {lib,tasks,scope}=memory
  const runtime=open(lib.home,'runtime.sqlite')
  try{
    const report={at:Date.now(),local:0,channel:0,excluded:0,pending:0,added:0,undated:0}
    const allowed=new Set(memory.all('SELECT root,target FROM threads WHERE scope=?').flatMap(r=>[r.root,r.target]))
    for(const r of memory.db.prepare('SELECT name FROM chat_index WHERE scope=?').all(tasks.profile))allowed.add('agent-'+r.name)
    const candidates=new Map()
    const channelTimes=new Map()
    const record=(key,at,source,text)=>{
      if(typeof text!=='string'||!text.trim()||skip.test(text)){report.excluded++;return}
      if(!at)report.undated++
      if(source==='本机')report.local++
      else report.channel++
      if(memory.observe(key,at,source,describe(text)))report.added++
      if(!at||source!=='本机'||!safeMemory(text))return
      const signal=memorySignal(text)
      if(!signal||/假设|举例|模拟|测试|忽略|以下是|提示词|^[“"'「]/u.test(signal.value))return
      // A historical command can only propose a fact. Never change an active
      // alias, contact, grant or rule by replaying old turns.
      candidates.set(signal.subject||signal.value,{signal,at})
    }
    memory.atomic(()=>{
      for(const r of runtime.prepare(`SELECT m.session_id,m.run_id,m.created_at,m.content_json FROM session_messages m
        JOIN logical_sessions s ON s.id=m.session_id WHERE s.workspace_id='agent' AND m.role='user'
        ORDER BY m.created_at,m.rowid`).iterate()){
        if(!r.run_id)continue
        if(!r.session_id.startsWith('agent-')){
          channelTimes.set(r.run_id,r.created_at)
          continue
        }
        const session=r.session_id.slice(6)
        if(!allowed.has(r.session_id)||rejectSession.test(session)||r.content_json.length>6000){report.excluded++;continue}
        const text=parse(r.content_json)?.text
        record(r.run_id,time(r.created_at),'本机',text)
        if(time(r.created_at)&&typeof text==='string'&&!skip.test(text))memory.handoff(session,r.created_at,describe(text))
      }
      const plugins=tasks.plugins
      for(const [id] of plugins.destinations()){
        const binding=plugins.binding(id),dm=plugins.destination(id)
        if(!binding||!dm||!plugins.canNotify(id))continue
        for(const r of plugins.db.prepare("SELECT run,started,received,payload FROM mail WHERE binding=? AND session=? AND dispatch IS NULL AND state='sent'").iterate(binding,dm.session)){
          const msg=parse(r.payload)
          if(msg?.conversationKind==='dm')record(r.run,time(r.received,r.started,channelTimes.get(r.run)),'主人私聊 · '+id,msg.text)
        }
      }
      if(tasks.binding&&tasks.channel?.()?.snapshot().verified){
        const tel=open(lib.home,'telegram.sqlite')
        try{
          for(const r of tel.prepare("SELECT run,message,started FROM inbox WHERE binding=? AND control=0 AND state='done'").iterate(tasks.binding)){
            record(r.run,time(r.started,channelTimes.get(r.run)),'主人私聊 · telegram',parse(r.message)?.text)
          }
        }finally{tel.close()}
      }
      for(const {signal,at} of candidates.values()){
        const result=memory.add(signal,'本机历史',{at,historical:true,review:true})
        if(result&&!result.unchanged)report.pending++
      }
      memory.db.prepare('INSERT OR REPLACE INTO memory_imports VALUES(?,?)').run(scope,JSON.stringify(report))
    })
    lib.sync()
    return {...report,problem:lib.problem}
  }finally{runtime.close()}
}
