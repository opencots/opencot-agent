// SPDX-License-Identifier: MIT
import {projectTitle,topicId,subjectOf,queryInfo,relevance} from './memory-topics.mjs'
import {render} from './opencot-memory.mjs'
import {fieldName} from './conversation-memory.mjs'

const folder={project:'projects',decision:'decisions'}
export const patternPath='users/owner/thinking-patterns.md'
export const correctionPath='reference/corrections.jsonl'
export const pagePath=p=>/^handoffs\/[a-f0-9]{24}\/handoff\.md$/.test(p)||p===patternPath||p===correctionPath||
  /^(?:reference\/(?:projects|decisions|reviews|lessons)\/(?:INDEX|[a-f0-9]{24})|archive\/projects\/[a-f0-9]{24}|diaries\/(?:undated|\d{4}-\d\d-\d\d))\.md$/.test(p)
const size=s=>Buffer.byteLength(s)
const pageCap=24576
function page(header,lines){
  let length=size(header)+2
  const chosen=[]
  for(const line of lines){
    const n=size(line)+1
    if(length+n>pageCap-128)break
    chosen.push(line)
    length+=n
  }
  if(chosen.length<lines.length)chosen.push('- Additional entries in the source · '+(lines.length-chosen.length))
  return header+'\n\n'+chosen.join('\n')+'\n'
}
function md(text){return text.replace(/([\\<>\[\]*_`])/g,'\\$1')}
const evidence=r=>[r.source,r.date,r.id].filter(Boolean).join(' · ')

// Page paths are derived only from a digest, never from a model-supplied name.
// A page is a private projection of active, approved facts and manual notes.
// Removing the last source also removes the generated page on the next sync.
export function publishPages(lib,records,now,projects=[]){
  const paths=new Set()
  const publish=(path,text)=>{
    paths.add(path)
    lib.put(path,'',text,now)
  }
  const pages=new Map(),diary=new Map(),corrections=[],patterns=[],index={project:[],decision:[]}
  for(const row of lib.db.prepare('SELECT day,turns,checkpoints FROM library_daily WHERE scope=?').all(lib.scope)){
    diary.set(row.day,['Local turns · '+row.turns+' · Handoff checkpoints · '+row.checkpoints])
  }
  for(const r of lib.tasks.personal?.all('SELECT lane,body FROM memory_handoffs WHERE scope=?')||[]){
    publish('handoffs/'+r.lane+'/handoff.md',page('# Session Handoff',[r.body]))
  }
  const revisions=new Map((lib.tasks.personal?.all("SELECT fact,prior FROM memory_changes WHERE scope=? AND prior IS NOT NULL AND action='更新' ORDER BY seq")||[]).map(r=>[r.fact,r.prior]))
  for(const [day,tags] of lib.tasks.personal?.daily()||[]){
    if(!diary.has(day))diary.set(day,[])
    diary.get(day).push('','## Topics',...tags,'','## Memory Changes')
  }
  for(const r of records){
    if(r.cold){
      publish('archive/projects/'+r.token+'.md',page('# Archived Project',['- '+md(r.text),'  '+md(evidence(r))]))
      continue
    }
    if(r.date){
      if(!diary.has(r.date))diary.set(r.date,[])
      diary.get(r.date).push('- '+md(r.text)+' · '+md(r.source))
    }
    if(r.kind==='correction'||revisions.has(r.id))corrections.push(JSON.stringify({previous:revisions.get(r.id),date:r.date,source:r.source,note:r.text,quote:r.quote,id:r.id}))
    if(r.kind==='pattern')patterns.push('- '+md(r.text)+'\n  '+md(evidence(r)))
    if(!Object.hasOwn(folder,r.kind))continue
    const path='reference/'+folder[r.kind]+'/'+r.token+'.md'
    if(!pages.has(path))pages.set(path,{title:projectTitle(r.text,r.subject),kind:r.kind,items:[]})
    const entry=pages.get(path)
    entry.items.push('- '+md(r.text)+'\n  '+md(evidence(r))+(r.quote&&r.quote!==r.text?'\n  原话 · '+md(r.quote):''))
  }
  const reviews=[],lessons=[]
  for(const {id,name,entries,review} of projects){
    const title=md(name)+' · '+id.slice(0,6)
    const path='reference/projects/'+id+'.md'
    const fields={workspace:title}
    if(review&&(review.items.length||review.recent.length)){
      const file=id+'.md',link='- ['+title+'](./'+file+')'
      const list=type=>review.items.filter(e=>e.type===type).map(e=>'- '+e.day+' · '+md(e.summary)+(e.rationale?' · Rationale · '+md(e.rationale):'')+
        (e.summary===e.text?'':' · Evidence · '+md(e.text))+' ['+e.ref+']')
      const excerpts=categories=>review.recent.filter(e=>categories.includes(e.category))
        .map(e=>'- '+e.day+' · '+e.category+' · '+md(e.text)+' ['+e.ref+']').join('\n')
      const decisions=list('decision'),learned=list('lesson')
      if(decisions.length){
        publish('reference/decisions/'+file,page('# '+title+' · Decisions',decisions))
        index.decision.push(link)
      }
      if(learned.length){
        publish('reference/lessons/'+file,page('# '+title+' · Lessons Learned',learned))
        lessons.push(link)
      }
      const report=render('retrospective',{workspace:title,date:review.date,method:review.state,turns:String(review.turns),
        decisions:decisions.slice(0,6).join('\n'),lessons:learned.slice(0,6).join('\n'),
        progress:excerpts(['Reported completion','Current focus','Assistant report (unverified)','Expert tool receipt','Expert observation (unverified)']),
        pending:excerpts(['Blocker','Next step','Previous request','Expert verification proposal (unverified)']),checks:list('check').join('\n')})
      publish('reference/reviews/'+file,report+'\n')
      fields.review='[Latest retrospective](../reviews/'+file+') · '+review.date
      reviews.push(link)
    }
    for(const [section,types] of [
      ['progress',['当前重点','阻塞','下一步','已完成']],
      ['decisions',['决策','原因','废弃']],
      ['preferences',['记住','偏好']],
      ['evidence',['最近请求（非决策）','上次回复（待核实）','想法（未定）','工具记录（自动）','专家观察（待核实）','验证建议（待核实）']]
    ]){
      fields[section]=entries.filter(([,kind])=>types.includes(kind)).map(([day,kind,text,ref])=>'- '+day+' · '+fieldName(kind)+' · '+md(text)+' ['+ref+']').join('\n')
    }
    publish(path,render('handoff',fields)+'\n')
    index.project.push('- ['+title+'](./'+id+'.md)')
  }
  if(reviews.length)publish('reference/reviews/INDEX.md',page('# Project Retrospectives',reviews))
  if(lessons.length)publish('reference/lessons/INDEX.md',page('# Lessons Learned',lessons))
  for(const [path,entry] of pages){
    const title=md(entry.title)
    publish(path,page('# '+title,entry.items))
    index[entry.kind].push('- ['+title+'](./'+path.split('/').at(-1)+')')
  }
  for(const kind of ['project','decision']){
    publish('reference/'+folder[kind]+'/INDEX.md',page(kind==='project'?'# Project Index':'# Decision Index',index[kind]))
  }
  for(const [date,entries] of diary)publish('diaries/'+date+'.md',page('# '+date+' · Conversations and Confirmed Changes',entries))
  publish(patternPath,page('# Decision Patterns',patterns))
  let n=0
  publish(correctionPath,corrections.filter(s=>(n+=size(s)+1)<=524288).map(s=>s+'\n').join(''))
  for(const row of lib.db.prepare('SELECT path,disk FROM library_docs WHERE scope=?').all(lib.scope)){
    if(pagePath(row.path)&&!paths.has(row.path)){
      lib.retired.push([row.path,row.disk])
      lib.dirty.delete(row.path)
      lib.db.prepare('DELETE FROM library_docs WHERE scope=? AND path=?').run(lib.scope,row.path)
    }
  }
}

export function record(kind,text,meta={}){
  const subject=subjectOf(kind,text,meta.subject)
  return {...meta,kind,text,subject,token:topicId(kind,subject)}
}

// Exact lexical matches and an offline bilingual concept lexicon share a
// score. A bare continuation can reuse a known topic from this session, but
// a named continuation must earn its own match.
export function relevant(records,prompt,session,anchor){
  const query=queryInfo(prompt)
  const hits=[]
  if(query.bare&&(!query.follow||anchor===''))return hits
  for(const r of records){
    const local=!!session&&r.source==='session:'+session
    const previous=r.token===anchor
    if(query.bare&&(!previous&&(!local||anchor!=null)||!['project','decision'].includes(r.kind)))continue
    const score=query.bare?1:relevance(query,r.text,r.subject)
    if(score)hits.push({r,weight:score+(local?0.25:0)+(previous?0.75:0)})
  }
  hits.sort((a,b)=>b.weight-a.weight)
  if(query.bare&&hits.length){
    const token=hits[0].r.token
    return hits.filter(h=>h.r.token===token).slice(0,4)
  }
  return hits.slice(0,8)
}
