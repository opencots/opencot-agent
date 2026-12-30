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
    const uid=tasks.conversationMemory?.uid
    const archived=new Set(memory.db.prepare('SELECT name FROM chat_flags WHERE scope=? AND archived=1').all(tasks.profile).map(r=>r.name))
    // Workbench names are reserved. Only positively identified personal
    // threads belong here, never another agent, a project or an orphan.
    const personal=new Set(uid?memory.db.prepare(`SELECT t.name FROM workbench_threads t
      WHERE t.profile=? AND t.uid=? AND t.workspace='agent' AND t.folder='base'
      AND NOT EXISTS (SELECT 1 FROM workbench_thread_projects p WHERE p.thread=t.name)`)
      .all(tasks.profile,uid).map(r=>r.name):[])
    const allowed=name=>!archived.has(name)&&(!/^wb-[a-f0-9]{32}$/i.test(name)||personal.has(name))
    for(const r of memory.db.prepare('SELECT name FROM chat_index WHERE scope=?').iterate(tasks.profile)){
      if(allowed(r.name))lanes.set('agent-'+r.name,r.name)
    }
    for(const r of memory.all('SELECT root,target FROM threads WHERE scope=?')){
      if(!r.root.startsWith('agent-'))continue
      const session=r.root.slice(6)
      if(allowed(session)){
        lanes.set(r.root,session)
        lanes.set(r.target,session)
      }
    }
    const channelTimes=new Map()
    const count=limit<0?-1:limit+1
    let seen=0
    // The same lane can contain a local turn and a phone turn. Paired
    // devices use shared ConversationMemory and never supply local facts.
    const remote=tasks.workbench&&memory.db.prepare("SELECT 1 FROM chat_delivery WHERE run=? AND id GLOB 'remote:*' AND id NOT GLOB ? LIMIT 1")
    const desktop='remote:'+tasks.workbench?.device+':*'
    // Legacy unpinned personal sessions stay readable. A pinned agent whose
    // identity cannot be resolved must not be inferred from its display name.
    const columns=runtime.prepare('PRAGMA table_info(agent_session_compositions)').all().map(r=>r.name)
    const pin=columns.includes('agent_id')
    for(const r of runtime.prepare(`SELECT m.session_id,m.run_id,m.created_at,
      ${pin?'c.agent_id':'NULL'} AS agent_id,${pin&&columns.includes('agent_uid')?'c.agent_uid':'NULL'} AS agent_uid,
      CASE WHEN length(m.content_json)<=6000 THEN m.content_json END content
      FROM session_messages m JOIN logical_sessions s ON s.id=m.session_id
      ${pin?'LEFT JOIN agent_session_compositions c ON c.session_id=m.session_id':''}
      WHERE s.workspace_id='agent' AND m.role='user' AND m.created_at BETWEEN ? AND ?
      ORDER BY m.created_at `+(limit<0?'ASC,m.rowid ASC':'DESC,m.rowid DESC')+' LIMIT ?').iterate(start,end,count)){
      if(limit>=0&&++seen>limit){truncated=true;break}
      if(!r.run_id)continue
      const session=lanes.get(r.session_id)
      if(!session){if(!r.session_id.startsWith('agent-'))channelTimes.set(r.run_id,r.created_at);continue}
      if(channel)continue
      if(rejectSession.test(session)||((r.agent_id||r.agent_uid)&&(!uid||r.agent_uid!==uid))||remote?.get(r.run_id,desktop)){
        excluded++
        continue
      }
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
