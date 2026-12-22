// SPDX-License-Identifier: MIT
// Only an explicit local acceptance creates a project decision. Sources and
// recipients use separate grants. Their payloads never enter the global library.
import {createHash,randomBytes} from 'node:crypto'
import {ensure} from './work-files.mjs'

const digest=value=>createHash('sha256').update(JSON.stringify(value)).digest('hex')
const id=()=>randomBytes(8).toString('hex')
const norm=x=>x.normalize('NFKC').replace(/\s/gu,'').toLowerCase()
const stale='来源、决定或项目发生变化，请刷新后重新核对。'
const invalid='主题限 24 字，内容限 120 字，请勿填写敏感信息或命令。'
const pair=/^([^=＝\r\n]{1,24})[=＝]([^\r\n]{1,120})$/u
const hours=n=>Number.isInteger(n)&&n>=1&&n<=168

export class ProjectMemory {
  constructor(projects,clean){
    this.projects=projects
    this.db=projects.db
    this.clean=clean
    this.db.exec(
      'CREATE TABLE IF NOT EXISTS project_sources(id TEXT PRIMARY KEY,profile TEXT,project TEXT UNIQUE,session TEXT,expires INTEGER,observe INTEGER,UNIQUE(profile,session));'+
      'CREATE TABLE IF NOT EXISTS project_audience(grant_id TEXT PRIMARY KEY,propose INTEGER,selected TEXT);'+
      'CREATE TABLE IF NOT EXISTS project_context(project TEXT,recipient TEXT,selected TEXT,PRIMARY KEY(project,recipient));'+
      'CREATE TABLE IF NOT EXISTS project_decisions(id TEXT PRIMARY KEY,project TEXT,topic TEXT,subject TEXT,value TEXT,state TEXT,'+
        'prior TEXT,origin TEXT,source TEXT,ref TEXT,at INTEGER,changed INTEGER,quote TEXT,pointer TEXT,UNIQUE(project,ref));'+
      "CREATE UNIQUE INDEX IF NOT EXISTS project_current ON project_decisions(project,topic) WHERE state='active';"+
      'CREATE INDEX IF NOT EXISTS project_states ON project_decisions(project,state,changed)')
  }
  active(project){
    return this.db.prepare("SELECT * FROM project_decisions WHERE project=? AND state='active' ORDER BY changed DESC,rowid DESC").all(project)
  }
  source(p,now){
    return this.db.prepare('SELECT * FROM project_sources WHERE profile=? AND project=? AND expires>?').get(p.profile,p.id,now)
  }
  permissions(grant){
    const row=this.db.prepare('SELECT * FROM project_audience WHERE grant_id=?').get(grant)
    return {handoff:!!row,propose:!!row?.propose,decisions:row?JSON.parse(row.selected):[]}
  }
  allow(p,g,o){
    const selected=o.decisions??[]
    ensure((o.propose===undefined||typeof o.propose==='boolean')&&Array.isArray(selected)&&selected.length<=4&&
      new Set(selected).size===selected.length,stale)
    const active=new Set(this.active(p.id).map(d=>d.id))
    ensure(selected.every(x=>active.has(x)),stale)
    this.db.prepare('INSERT INTO project_audience VALUES(?,?,?)').run(g,Number(o.propose===true),JSON.stringify(selected))
  }
  // A session may opt into live decisions. Plans get a frozen selection of IDs
  // which is always intersected with current versions at the point of use.
  bind(p,recipient,share){
    this.db.prepare('DELETE FROM project_context WHERE project=? AND recipient=?').run(p.id,recipient)
    if(share)this.db.prepare('INSERT INTO project_context VALUES(?,?,?)')
      .run(p.id,recipient,recipient==='chat'?'live':JSON.stringify(this.active(p.id).map(d=>d.id)))
  }
  selection(project,recipient){
    return this.db.prepare('SELECT selected FROM project_context WHERE project=? AND recipient=?').get(project,recipient)?.selected
  }
  context(project,recipient){
    const selected=this.selection(project,recipient)
    if(!selected)return []
    const ids=selected==='live'?null:JSON.parse(selected)
    return this.active(project).filter(d=>!ids||ids.includes(d.id)).map(({subject,value,id})=>({subject,value,version:id}))
  }
  authorized(p,d,now){
    if(!d.source)return false
    if(d.origin.startsWith('session:'))return this.source(p,now)?.id===d.source
    const g=this.db.prepare('SELECT * FROM project_grants WHERE id=? AND profile=? AND project=? AND expires>?')
      .get(d.source,p.profile,p.id,now)
    return !!g&&this.permissions(g.id).propose&&this.projects.target(g.channel)?.pin===g.binding
  }
  // Never reuse a receiving session as a source for a different project.
  checkSession(p,session,now){
    const bound=this.db.prepare('SELECT id FROM owner_projects WHERE profile=? AND session=? AND id!=?').get(p.profile,session,p.id)
    const source=this.db.prepare('SELECT id FROM project_sources WHERE profile=? AND session=? AND project!=? AND expires>?').get(p.profile,session,p.id,now)
    ensure(!bound&&!source,'此会话已关联其他项目。')
  }
  needsReview(p){
    return this.db.prepare("SELECT DISTINCT origin,source FROM project_decisions WHERE project=? AND state IN ('pending','conflict')").all(p.id)
      .some(d=>this.authorized(p,d,Date.now()))
  }
  view(p,now=Date.now()){
    const source=this.source(p,now)
    const active=this.active(p.id)
    const pending=this.db.prepare("SELECT * FROM project_decisions WHERE project=? AND state IN ('pending','conflict') ORDER BY at DESC,rowid DESC")
      .all(p.id).filter(d=>this.authorized(p,d,now)).map(d=>{
        const current=active.find(x=>x.topic===d.topic)
        return {...d,current:current?.id??null,conflict:d.state==='conflict'||(current?.id??null)!==d.prior}
      })
    const history=this.db.prepare("SELECT * FROM project_decisions WHERE project=? AND state IN ('replaced','withdrawn') ORDER BY changed DESC,rowid DESC LIMIT 80").all(p.id)
    return {source:source&&{session:source.session,expires:source.expires,observe:!!source.observe},active,pending,history,live:this.selection(p.id,'chat')==='live'}
  }
  // A candidate is a verbatim, bounded key/value pair. No model, historic
  // message sweep or pointer into another session is needed for ingestion.
  validate(subject,value){
    ensure(this.clean(subject,24)&&this.clean(value,120)&&norm(subject)&&!/[=＝]/u.test(subject),invalid)
  }
  // Optional passive mode scans *new owner text only*. Capture the specific
  // source generation before sending a chat, then recheck it on success. Never
  // parse the reply, files, failed requests, background posts or remote chats.
  observe(session,prompt){
    if(prompt.length>2400||!/(?:决定|更正|改为|定为)/u.test(prompt))return
    const src=this.db.prepare('SELECT * FROM project_sources WHERE profile=? AND session=? AND expires>? AND observe=1')
      .get(this.projects.profile,session,Date.now())
    if(!src||this.projects.row(src.project).phase!=='open')return
    const declarations=[]
    for(const raw of prompt.split(/[\n。]/u).slice(0,16)){
      const quote=raw.trim()
      const m=/^(?:我们|我)?(?:已)?(?:决定|更正)[：:\s]*(?:将|把)?([^=＝，,。！？!?：:\n]{1,24}?)(?:[=＝]|定为|改为|调整为|更正为)([^，,。！？!?\n]{1,120})$/u.exec(quote)
      if(m&&this.clean(quote,160))declarations.push({pair:m[1].trim()+'='+m[2].trim(),quote})
    }
    if(!declarations.length)return
    return run=>{
      const p=this.projects.row(src.project)
      if(this.source(p,Date.now())?.id!==src.id||p.phase!=='open')return
      return this.capture(p,'session:'+session,src.id,declarations.map(x=>x.pair).join('\n'),run,declarations)
    }
  }
  capture(p,origin,source,body,event,declarations){
    const lines=body.trim().split(/\r?\n/)
    const now=Date.now()
    const bad='未记录。请逐行填写“主题=内容”，每次最多 8 条。请勿附带任何敏感信息。'
    if(p.phase!=='open'||!lines.length||lines.length>8)return bad
    try{
      let added=0
      this.projects.tasks.transaction(()=>{
        const active=this.active(p.id)
        const pending=this.db.prepare("SELECT topic,value,source,state FROM project_decisions WHERE project=? AND state IN ('pending','conflict')").all(p.id)
        const seen=new Set()
        for(const [i,line] of lines.entries()){
          const m=pair.exec(line.trim())
          ensure(m,bad)
          const subject=m[1].trim(),value=m[2].trim(),topic=norm(subject)
          this.validate(subject,value)
          ensure(!seen.has(topic),bad)
          seen.add(topic)
          const prior=active.find(x=>x.topic===topic)
          if(prior?.value===value||pending.some(x=>x.state==='pending'&&x.source===source&&x.topic===topic&&x.value===value))continue
          ensure(pending.length+added<40,'请先在本机核对待处理的项目决定。')
          const quote=declarations?.[i].quote||line
          const ref=digest([source,event||id(),i,quote])
          added+=this.db.prepare("INSERT OR IGNORE INTO project_decisions VALUES(?,?,?,?,?,'pending',?,?,?,?,?,?,?,?)")
            .run(id(),p.id,topic,subject,value,prior?.id??null,origin,source,ref,now,now,quote,declarations&&event?event:null).changes
        }
        if(added)this.projects.write(p,'name=name')
      })
      return added?'已收录 '+added+' 条候选决定，需在本机项目详情确认。':'本次没有新的候选决定。'
    }catch{return bad}
  }
  chat(text,session){
    const m=text.trim().match(/^项目(?:决定|更正)(?:[\s:：]+([\s\S]+))?$/u)
    if(!m)return /^项目(?:决定|更正)/u.test(text.trim())?'请发送“项目决定 主题=内容”。':undefined
    const row=this.db.prepare('SELECT * FROM project_sources WHERE profile=? AND session=? AND expires>?')
      .get(this.projects.profile,session,Date.now())
    if(!row||!m[1])return '请在本机项目详情中选择本机会话为来源，随后发送“项目决定 主题=内容”。'
    return this.capture(this.projects.row(row.project),'session:'+session,row.id,m[1])
  }
  command(p,o,now){
    ensure(p.revision===o.revision,stale)
    if(o.op==='source'){
      this.db.prepare('DELETE FROM project_sources WHERE project=?').run(p.id)
      if(o.session){
        const n=o.hours??24
        ensure(typeof o.session==='string'&&/^(?!probe-)[a-zA-Z0-9_-]{1,64}$/.test(o.session)&&hours(n),stale)
        this.db.prepare('DELETE FROM project_sources WHERE expires<=?').run(now)
        this.checkSession(p,o.session,now)
        this.db.prepare('INSERT INTO project_sources VALUES(?,?,?,?,?,?)').run(id(),p.profile,p.id,o.session,now+n*3600000,Number(o.observe===true))
      }else ensure(o.session==='',stale)
      return
    }
    const current=this.active(p.id)
    if(o.op==='withdraw'){
      ensure(typeof o.entry==='string'&&this.db.prepare("UPDATE project_decisions SET state='withdrawn',changed=? WHERE project=? AND id=? AND state='active'")
        .run(now,p.id,o.entry).changes,stale)
      return
    }
    let candidate
    if(o.op==='accept'||o.op==='dismiss'){
      candidate=typeof o.entry==='string'&&this.db.prepare("SELECT * FROM project_decisions WHERE project=? AND id=? AND state IN ('pending','conflict')").get(p.id,o.entry)
      ensure(candidate&&this.authorized(p,candidate,now),stale)
      if(o.op==='dismiss'){
        this.db.prepare("UPDATE project_decisions SET state='dismissed',subject='',value='',topic='',quote=NULL,pointer=NULL,changed=? WHERE id=?").run(now,candidate.id)
        return
      }
    }
    const {subject,value}=candidate||o
    this.validate(subject,value)
    const topic=norm(subject),old=current.find(d=>d.topic===topic)
    ensure((old?.id??null)===(o.prior??null)&&(!candidate||candidate.state==='pending'&&candidate.prior===(old?.id??null)),stale)
    ensure(old||current.length<20,'每个项目最多 20 条有效决定，请先撤销过期决定。')
    ensure(old?.value!==value.trim(),'当前决定已生效。')
    if(old)this.db.prepare("UPDATE project_decisions SET state='replaced',changed=? WHERE id=?").run(now,old.id)
    if(candidate)this.db.prepare("UPDATE project_decisions SET state='active',changed=? WHERE id=?").run(now,candidate.id)
    else this.db.prepare("INSERT INTO project_decisions VALUES(?,?,?,?,?,'active',?,'local',NULL,?,?,?,NULL,NULL)")
      .run(id(),p.id,topic,subject.trim(),value.trim(),old?.id??null,digest([p.id,subject,value,id()]),now,now)
    // Invalidate competing suggestions even if the adopted version is
    // subsequently withdrawn and the subject once again has no current row.
    this.db.prepare("UPDATE project_decisions SET state='conflict' WHERE project=? AND topic=? AND state='pending'").run(p.id,topic)
  }
  prune(now){
    this.db.prepare("DELETE FROM project_sources WHERE expires<=? OR project IN (SELECT id FROM owner_projects WHERE phase='archived')").run(now)
    this.db.exec(
      'DELETE FROM project_audience WHERE NOT EXISTS (SELECT 1 FROM project_grants WHERE id=grant_id);'+
      "DELETE FROM project_decisions WHERE state IN ('pending','conflict') AND NOT EXISTS (SELECT 1 FROM project_sources WHERE id=source) "+
      'AND NOT EXISTS (SELECT 1 FROM project_grants WHERE id=source)')
  }
}
