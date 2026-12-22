// SPDX-License-Identifier: MIT
import { randomUUID } from 'node:crypto'
import { ensure } from './work-files.mjs'

export const memoryChanged='引用的记忆已更新、移除或不再可用，请重新核对并新建目标。'
const sensitive=/密码|密钥|验证码|身份证|银行卡|口令|password|secret|bearer|token|api.?key|https?:|[a-z0-9_-]{28,}|\d{7,}|[\w.-]+@|[\x00-\x1f\u202a-\u202e\u2066-\u2069]/iu
const terms=text=>{
  const out=new Set()
  for(const token of text.toLowerCase().match(/[\p{Script=Han}]+|[a-z0-9]{2,}/gu)||[]){
    if(/^[a-z0-9]/.test(token))out.add(token)
    else for(let i=1;i<token.length;i++)out.add(token.slice(i-1,i+1))
  }
  return out
}

// No model, embedding service or network request is needed to choose suggestions.
export function suggestMemory(studio,input){
  const scope=studio.tasks.continuity.scope
  const rows=studio.db.prepare("SELECT f.id,f.note,f.at,f.state,m.kind FROM facts f LEFT JOIN reflection_meta m ON f.id=m.id AND m.scope=f.scope "+
    "WHERE f.scope=? AND f.origin='local' AND f.state IN ('private','shared') ORDER BY f.at DESC,f.rowid DESC LIMIT 250").all(scope)
  const query=terms(input)
  return rows.filter(r=>r.kind!=='todo'&&r.note.length<=320&&!sensitive.test(r.note))
    .map(row=>({row,score:[...terms(row.note)].filter(word=>query.has(word)).length+
      (row.kind==='preference'||row.kind==='profile'||!row.kind?0.25:0)}))
    .filter(v=>v.score>0).sort((a,b)=>b.score-a.score).slice(0,4).map(v=>v.row)
}

export function checkMemory(studio,memories){
  if(!memories?.length)return
  const find=studio.db.prepare("SELECT 1 FROM facts WHERE id=? AND scope=? AND origin='local' AND state=? AND at=? AND note=?")
  ensure(memories.every(m=>['private','shared'].includes(m.state)&&find.get(m.id,studio.tasks.continuity.scope,m.state,m.at,m.note)),memoryChanged)
}

export function candidate(studio,kind,text,source){
  const db=studio.db,scope=studio.tasks.continuity.scope
  const todo=kind==='todo'
  ensure((todo||kind==='lesson')&&typeof text==='string'&&text.trim().length>=2&&text.length<=240&&!sensitive.test(text),
    '请填写 2 至 240 字的单行内容，避免敏感信息。')
  const id=randomUUID(),note=(todo?'【待办】':'【经验】')+text.trim()
  db.exec('BEGIN IMMEDIATE')
  try{
    ensure(db.prepare("INSERT OR IGNORE INTO facts VALUES(?,?,'local',?,'review',?)").run(id,scope,note,Date.now()).changes,
      '该内容已记录，请查看记忆审核。')
    db.prepare('INSERT INTO reflection_meta VALUES(?,?,?,?,?,?)').run(id,kind,kind+'-'+id,source,text.trim(),scope)
    db.exec('COMMIT')
    return {id}
  }catch(e){db.exec('ROLLBACK');throw e}
}

// Derive reminders from current state. A snooze or dismissal applies only to
// the exact revision shown. There is no second queue of private task content.
export class Focus{
  constructor(studio){
    this.studio=studio
    this.db=studio.db
    this.db.exec('CREATE TABLE IF NOT EXISTS studio_reminders(profile TEXT,source TEXT,id TEXT,revision TEXT,until INTEGER,PRIMARY KEY(profile,source,id))')
  }
  todo(source){
    ensure(source&&this.list().some(r=>r.source==='todo'&&r.id===source.id&&r.revision===source.revision),
      '待办已变化或已转为目标，请刷新。')
    return {id:source.id,revision:source.revision}
  }
  list(now=Date.now()){
    const {profile,tasks}=this.studio
    const schedules=" UNION ALL SELECT 'schedule',t.id,'failed',json_extract(t.spec,'$.name'),o.finished,o.seq,2 FROM tasks t "+
      "JOIN occurrences o ON o.seq=(SELECT max(seq) FROM occurrences WHERE task=t.id) WHERE json_extract(t.spec,'$.profile')=? "+
      "AND json_extract(t.spec,'$.remote')=0 AND t.state!='cancelled' AND o.state IN ('failed','interrupted')"
    const query="WITH items(source,id,state,title,at,version,priority) AS ("+
      "SELECT 'run',id,state,title,updated,updated,CASE WHEN state IN ('approval','receipt') THEN 0 WHEN state='completed' THEN 4 ELSE 1 END "+
      "FROM studio_runs WHERE profile=? AND state IN ('approval','receipt','needs_review','interrupted','completed','uncertain') "+
      "UNION ALL SELECT 'todo',f.id,f.state,f.note,f.at,f.at,3 FROM facts f JOIN reflection_meta m ON m.id=f.id AND m.scope=f.scope "+
      "WHERE f.scope=? AND f.origin='local' AND m.kind='todo' AND f.state IN ('review','private','shared') "+
      "AND NOT EXISTS (SELECT 1 FROM studio_todos l JOIN studio_runs g ON g.id=l.run AND g.profile=l.profile "+
      "WHERE l.profile=? AND l.todo=f.id AND l.revision=f.state||'-'||f.at AND g.state!='cancelled')"+schedules+
      "), keyed AS (SELECT *,state||'-'||version AS revision FROM items) "+
      "SELECT i.source,i.id,i.state,i.title,i.at,i.revision FROM keyed i LEFT JOIN studio_reminders r "+
      "ON r.profile=? AND r.source=i.source AND r.id=i.id AND r.revision=i.revision "+
      "WHERE r.id IS NULL OR r.until<=? ORDER BY i.priority,i.at DESC,i.id LIMIT 40"
    return this.db.prepare(query).all(profile,tasks.continuity.scope,profile,profile,profile,now)
  }
  mark(action,id,{source,revision},now=Date.now()){
    const item=this.list(now).find(i=>i.source===source&&i.id===id&&i.revision===revision)
    ensure(item,'提醒已更新，请刷新。')
    ensure(action==='snooze'||action==='dismiss'&&!['approval','receipt'].includes(item.state),'审批必须单独处理。')
    this.db.prepare('INSERT OR REPLACE INTO studio_reminders VALUES(?,?,?,?,?)')
      .run(this.studio.profile,source,id,revision,action==='snooze'?now+3600000:null)
    return {ok:true}
  }
}
