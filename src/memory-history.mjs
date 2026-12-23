// SPDX-License-Identifier: MIT
// Read-only source adapter used by both backfill and on-demand recall.
// Never replay an input or copy a transcript into the memory database.
import {DatabaseSync} from 'node:sqlite'
import {join} from 'node:path'
import {lstatSync} from 'node:fs'
import {memoryTopics} from './memory-signal.mjs'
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
export function describe(text){
  const tags=memoryTopics(text)
  if(/帮我连接(?:一下)?微信/u.test(text))tags.push('曾提出连接微信')
  if(/谁是你的主人|主人.{0,4}概念/u.test(text))tags.push('询问智能体如何识别主人')
  if(/工作区|工作目录/u.test(text))tags.push('讨论工作目录的设置')
  return tags.length?tags:['其他对话']
}

export function scanHistory(memory,visit,{channel,localOnly=false,limit=-1,start=0,end=Number.MAX_SAFE_INTEGER}={}){
  const {lib,tasks}=memory
  const runtime=open(lib.home,'runtime.sqlite')
  let excluded=0,truncated=false
  const record=(key,at,source,text,session)=>{
    if(!key||typeof text!=='string'||!text.trim()||skip.test(text)){excluded++;return}
    visit({key,at,source,text,session})
  }
  try{
    const lanes=new Map()
    const archived=new Set()
    for(const r of memory.db.prepare('SELECT name,archived FROM chat_index LEFT JOIN chat_flags USING(scope,name) WHERE scope=?').iterate(tasks.profile)){
      if(r.archived)archived.add(r.name)
      else lanes.set('agent-'+r.name,r.name)
    }
    for(const r of memory.all('SELECT root,target FROM threads WHERE scope=?')){
      if(!r.root.startsWith('agent-'))continue
      const session=r.root.slice(6)
      if(!archived.has(session)){
        lanes.set(r.root,session)
        lanes.set(r.target,session)
      }
    }
    const channelTimes=new Map()
    const count=limit<0?-1:limit+1
    let seen=0
    for(const r of runtime.prepare(`SELECT m.session_id,m.run_id,m.created_at,
      CASE WHEN length(m.content_json)<=6000 THEN m.content_json END content
      FROM session_messages m JOIN logical_sessions s ON s.id=m.session_id
      WHERE s.workspace_id='agent' AND m.role='user' AND m.created_at BETWEEN ? AND ?
      ORDER BY m.created_at `+(limit<0?'ASC,m.rowid ASC':'DESC,m.rowid DESC')+' LIMIT ?').iterate(start,end,count)){
      if(limit>=0&&++seen>limit){truncated=true;break}
      if(!r.run_id)continue
      const session=lanes.get(r.session_id)
      if(!session){if(!r.session_id.startsWith('agent-'))channelTimes.set(r.run_id,r.created_at);continue}
      if(channel)continue
      if(rejectSession.test(session)){excluded++;continue}
      record(r.run_id,time(r.created_at),'本机',parse(r.content)?.text,session)
    }
    if(localOnly)return {excluded,truncated}
    const plugins=tasks.plugins
    for(const [id] of plugins.destinations()){
      if(id.startsWith('adapter-')||(channel&&id!==channel))continue
      const binding=plugins.binding(id),dm=plugins.destination(id)
      if(!binding||!dm||!plugins.canNotify(id))continue
      seen=0
      for(const r of plugins.db.prepare(`SELECT run,started,received,payload FROM mail WHERE binding=? AND session=?
        AND dispatch IS NULL AND state='sent' AND coalesce(urgent,0)=0 ORDER BY seq DESC LIMIT ?`).iterate(binding,dm.session,count)){
        if(limit>=0&&++seen>limit){truncated=true;break}
        const msg=parse(r.payload)
        if(msg?.conversationKind==='dm'&&!msg.quoted&&!msg.reply_to_message)
          record(r.run,time(r.received,r.started,channelTimes.get(r.run)),'主人私聊 · '+id,msg.text)
      }
    }
    if((!channel||channel==='telegram')&&tasks.binding&&tasks.channel?.()?.snapshot().verified){
      const tel=open(lib.home,'telegram.sqlite')
      try{
        seen=0
        for(const r of tel.prepare("SELECT run,message,started FROM inbox WHERE binding=? AND control=0 AND state='done' ORDER BY rowid DESC LIMIT ?").iterate(tasks.binding,count)){
          if(limit>=0&&++seen>limit){truncated=true;break}
          const msg=parse(r.message)
          if(msg&&!msg.quoted&&!msg.reply_to_message)record(r.run,time(r.started,channelTimes.get(r.run)),'主人私聊 · telegram',msg.text)
        }
      }finally{tel.close()}
    }
    return {excluded,truncated}
  }finally{runtime.close()}
}
