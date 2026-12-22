// SPDX-License-Identifier: MIT
// The companion receives a small view of events, never message bodies,
// approval arguments, service credentials, or reusable action tickets.
import {createHash} from 'node:crypto'
const short=(...values)=>createHash('sha256').update(JSON.stringify(values)).digest('hex').slice(0,24)
const labels={workflow:'工作流',computer:'电脑操作',fleet:'电脑调度',goal:'自主目标',plan:'分步计划',team:'协作任务'}
export function activity(tasks,work,telegram,now=Date.now()){
  const {db,profile}=tasks
  const since=now-120000
  const approvals=[],notifications=[]
  const pending=(id,title,detail)=>{
    approvals.push({id,title,detail})
    notifications.push({id,kind:'approval',text:title})
  }
  for(const {id,kind,state,at,seq} of db.prepare("SELECT id,kind,state,at,seq FROM work_transitions "+
    "WHERE profile=? AND seq IN (SELECT max(seq) FROM work_transitions WHERE profile=? GROUP BY kind,id) "+
    "AND (state IN ('approval','review','receipt','observe','uncertain','needs_review') OR state='completed' AND at>=?) "+
    "ORDER BY state='completed',seq DESC LIMIT 20").all(profile,profile,since)){
    const caption=labels[kind]||'任务'
    const key=short(kind,id,seq)
    if(state==='completed')notifications.push({id:key,kind:'task',text:caption+'已完成'})
    else pending(key,caption+(state==='approval'?'等待审批':'需要核对'),'在调度中心查看任务 '+id.slice(0,8)+' 的完整内容。')
  }
  for(const job of work?.live.values()||[]){
    const p=job.pending?.view
    if(p&&p.expires>now)pending(short('tool',p.expires,p.id),'工具操作等待审批','请在对应的对话中核对工具和参数。')
  }
  if(work?.desk){
    for(const r of work.desk.all("SELECT id,state FROM owner_review WHERE scope=? AND updated>=? AND state IN ('verified','completed','failed','uncertain','deferred') ORDER BY updated DESC LIMIT 5",since)){
      const id=short('review',r.id,r.state)
      if(r.state==='deferred')pending(id,'文件操作等待核对','请查看主人确认。')
      else notifications.push({id,kind:['verified','completed'].includes(r.state)?'task':'message',text:'操作状态已更新，请检查执行结果。'})
    }
  }
  const tg=telegram?.snapshot()
  if(tg?.waiting)pending(short('tg',tg.waiting,tg.bot),'Telegram 有待审批请求','请在已绑定的主人私聊中核对。')
  for(const r of db.prepare("SELECT seq FROM occurrences WHERE state='completed' AND finished>=? ORDER BY seq DESC LIMIT 8").all(since)){
    notifications.push({id:short('scheduled',r.seq),kind:'task',text:'定时任务已完成，打开控制台查看结果。'})
  }
  for(const r of db.prepare("SELECT id FROM dispatch_log WHERE profile=? AND source IN ('telegram','plugin','remote','post') "+
    "AND created>=? AND state NOT IN ('cancelled','revoked','skipped','failed') ORDER BY created DESC LIMIT 8").all(profile,since)){
    notifications.push({id:short('message',r.id),kind:'message',text:'收到新消息，打开控制台查看。'})
  }
  return {notifications,approvals}
}
