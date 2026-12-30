// SPDX-License-Identifier: MIT
// A service can learn only from evidence selected for completed, authorised
// conversations. Private journals and customer messages never enter the pool.
import {createHash} from 'node:crypto'
import {supportReview} from './guest-review.mjs'
import {authorizedGuestSnapshot} from './guest-knowledge.mjs'
import {resolveSupportExpert} from './guest-delegation.mjs'
import {expertDefaults} from './expert-defaults.mjs'
import {extractLesson,safeLesson,selectLessons} from './service-lesson.mjs'
import {serviceReflection,serviceReviewScope,setupReflections,groupServiceLessons} from './expert-open-review.mjs'

const hash=(...parts)=>createHash('sha256').update(JSON.stringify(parts)).digest('hex')
const key=(app,env,row,binding)=>hash(app.tasks.profile,env.scope,row.subject,row.service,binding.revision)
const reviewing=tasks=>!!(tasks.conversationMemory?.review?.settings()?.enabled??expertDefaults.review)

export function setupServiceMemory(db){
  setupReflections(db)
  db.exec('CREATE TABLE IF NOT EXISTS expert_service_reviews(grant_key TEXT PRIMARY KEY,reviewed INTEGER,checks TEXT,through_event INTEGER);'+
    'CREATE TABLE IF NOT EXISTS expert_service_calls(grant_key TEXT,event INTEGER,at INTEGER,refs TEXT,context_count INTEGER,PRIMARY KEY(grant_key,event))')
}

function enabled(app,binding){
  if(!binding.expertUid||app.closed||!app.bindingOK(binding))return false
  return !app.tasks.workbench?.ownership||!!resolveSupportExpert(app.tasks,binding).entry.runtime.memory
}
export const canReviewService=(app,binding)=>reviewing(app.tasks)&&enabled(app,binding)

// Preserve only coordinates into the authorised release, never raw Q&A.
// Reading a review always requires an intact, current release.
export function reviewServiceGrant(app,env,row,binding,checks){
  if(!row.service||row.status!=='active'||!canReviewService(app,binding))return
  const pointers=checks.filter(extractLesson).map(({source,at,ranges})=>({source,at,ranges}))
  app.db.prepare('INSERT INTO expert_service_reviews VALUES(?,?,?,?) ON CONFLICT(grant_key) DO UPDATE SET '+
    'reviewed=excluded.reviewed,checks=excluded.checks,through_event=excluded.through_event '+
    'WHERE checks IS NOT excluded.checks OR through_event IS NOT excluded.through_event')
    .run(key(app,env,row,binding),Date.now(),JSON.stringify(pointers),latestAnswer(app,env,row))
}

function latestAnswer(app,env,row){
  return app.db.prepare("SELECT max(rowid) AS id FROM support_events WHERE scope=? AND subject=? AND service=? AND event='answered'")
    .get(env.scope,row.subject,row.service).id
}

function grants(app,env,match){
  const result=[],access=new Map()
  if(!env||app.closed||app.environment()?.scope!==env.scope)return result
  for(const row of app.clients(env)){
    if(!row.service||row.status!=='active'||!row.binding)continue
    const binding=JSON.parse(row.binding)
    if(!match(binding))continue
    // Recheck the disk-backed expert once per identical release per read.
    // No cached permission survives this synchronous operation.
    if(!access.has(row.binding))access.set(row.binding,enabled(app,binding))
    if(access.get(row.binding))result.push({binding,row,grant:key(app,env,row,binding)})
  }
  return result
}

function verified(app,env,active){
  const select=app.db.prepare('SELECT reviewed,checks,through_event FROM expert_service_reviews WHERE grant_key=?')
  const releases=new Map(),pool=[]
  let backfill
  for(const {row,binding,grant} of active){
    let data=select.get(grant)
    let pointers=data?JSON.parse(data.checks):[]
    // Upgrade topic-only indexes from the original authorised receipts.
    // Preserve old call references; never claim a new lesson was used then.
    if(reviewing(app.tasks)&&(!data||data.through_event!==latestAnswer(app,env,row)||pointers.some(p=>!p.ranges))){
      backfill??=supportReview(app,env)
      reviewServiceGrant(app,env,row,binding,backfill.review(row,binding,'').verifiedChecks)
      data=select.get(grant)
      pointers=data?JSON.parse(data.checks):[]
    }
    if(!data)continue
    if(!releases.has(binding.revision)){
      const texts=new Map()
      for(const {id,chunks} of authorizedGuestSnapshot(app.tasks,binding).sources)
        for(const {ref,text} of chunks)texts.set(id+'/'+ref,text.slice(0,1800))
      releases.set(binding.revision,texts)
    }
    const texts=releases.get(binding.revision)
    const checks=pointers.map(({source,at,ranges})=>({source,at,ranges,text:texts.get(source.slice(13))})).filter(extractLesson)
    if(checks.length)pool.push({grant,binding,checks,reviewed:data.reviewed})
  }
  return pool
}

// Used by the bounded, asynchronous model reviewer. This never invokes a
// model itself, including during cold start, grant migration, or recall.
export function servicePool(app,env){
  if(!reviewing(app.tasks))return []
  return verified(app,env,grants(app,env,()=>true))
}

const version=(basis,{topic,summary,reviewedBy,source})=>hash(basis,topic,summary,reviewedBy,source).slice(0,16)
const published=({ref,topic,summary,reviewedBy,count,source})=>({ref,topic,summary,reviewedBy,count,source})

function collect(app,env,active){
  const lessons=new Map()
  let reviewedAt=null
  for(const {binding,checks,reviewed} of verified(app,env,active)){
    const scope=serviceReviewScope(app,env,binding)
    reviewedAt=Math.max(reviewedAt??0,reviewed)
    for(const check of checks){
      const {source,topic,summary,at}=extractLesson(check)
      // One passage may cover multiple distinct problems. A migration may
      // preserve that passage under a different release prefix.
      const basis=hash(app.tasks.profile,env.scope,binding.revision,source.slice(13),summary)
      let lesson=lessons.get(basis)
      if(!lesson){
        lesson={scope,basis,topic,summary,source,reviewedBy:'local',quote:summary,passage:check.text,count:0,at:0,first:at}
        lessons.set(basis,lesson)
        const model=serviceReflection(app,env,binding,check)
        if(safeLesson(model)){
          Object.assign(lesson,{topic:model.topic,summary:model.summary,reviewedBy:'model',run:model.run,prior:model.prior})
          if(Number.isSafeInteger(model.reviewedAt))reviewedAt=Math.max(reviewedAt,model.reviewedAt)
        }
      }
      if(at<lesson.first)Object.assign(lesson,{first:at,source})
      lesson.count++
      lesson.at=Math.max(lesson.at,at)
    }
  }
  for(const [basis,lesson] of lessons)lesson.ref=version(basis,lesson)
  const ordered=[...lessons.values()].sort((a,b)=>b.at-a.at||a.ref.localeCompare(b.ref))
  // Derive the view only from currently eligible records. Revoking a grant
  // removes its contribution immediately, including from a merged group.
  const groups=groupServiceLessons(ordered)
  return {reviewedAt,lessons:ordered,groups}
}

function displayLesson(members){
  if(members.length===1)return published(members[0])
  const representative=members.find(l=>l.reviewedBy==='model')??members[0]
  return {...published(representative),count:members.reduce((sum,l)=>sum+l.count,0),
    originals:members.map(l=>({...published(l),quote:l.quote}))}
}

// A later review may supersede the advice actually supplied to the model.
// Display a snapshot only if its content hash and evidence still validate.
function entries(refs,lessons){
  const list=[]
  for(const item of refs){
    const ref=typeof item==='string'?item:item?.ref
    if(typeof ref!=='string'||!/^[a-f0-9]{16}$/.test(ref))continue
    const entry={kind:'service',ref,summary:''}
    const active=lessons.find(l=>l.ref===ref)
    if(active){
      entry.summary=active.summary
      if(typeof item==='string')entry.lesson=published(active)
    }
    if(item?.basis&&safeLesson(item)&&['local','model'].includes(item.reviewedBy)&&
      Number.isSafeInteger(item.count)&&item.count>0&&version(item.basis,item)===ref&&
      lessons.some(l=>l.basis===item.basis&&l.source===item.source)){
      entry.summary=item.summary
      entry.lesson=published(item)
    }
    list.push(entry)
  }
  return list
}

export function serviceInsight(tasks,directory,expert){
  const app=tasks.support,env=app?.environment()
  if(!env||!expert.runtime?.memory||app.closed)return
  const active=grants(app,env,b=>b.expertUid===expert.agentUid&&(b.expertWorkspaceId??b.workspaceId)===directory.project)
  if(!active.length)return
  const {reviewedAt,lessons,groups}=collect(app,env,active)
  const usage=app.db.prepare('SELECT c.* FROM expert_service_calls c WHERE grant_key=? ORDER BY event DESC LIMIT 12')
  const missing=app.db.prepare("SELECT count(*) n FROM support_events e WHERE scope=? AND subject=? AND service=? AND event='expert-call' "+
    'AND NOT EXISTS (SELECT 1 FROM expert_service_calls c WHERE c.grant_key=? AND c.event=e.rowid)')
  const calls=[]
  let historical=0
  for(const {grant,row} of active){
    historical+=missing.get(env.scope,row.subject,row.service,grant).n
    for(const use of usage.all(grant)){
      calls.push({id:hash(grant,use.event).slice(0,16),at:use.at,via:'guest',
        entries:entries(JSON.parse(use.refs),lessons),contextCount:use.context_count})
    }
  }
  return {reviewedAt,lessons:groups.slice(0,20).map(displayLesson),historical,calls:calls.sort((a,b)=>b.at-a.at).slice(0,12)}
}

export function recallService(app,env,row,binding,query,hits,contextCount,prompt=query){
  const active=grants(app,env,b=>b.revision===binding.revision&&b.expertUid===binding.expertUid&&
    b.workspaceId===binding.workspaceId&&b.expertWorkspaceId===binding.expertWorkspaceId)
  const grant=active.find(g=>g.row.subject===row.subject&&g.row.service===row.service)?.grant
  if(!grant)return
  const {lessons,groups}=collect(app,env,active)
  // Rank every source first. A match on a secondary passage must cite
  // that passage, not the representative shown by the desktop.
  const membership=new Map()
  for(const group of groups)for(const item of group)membership.set(item,group)
  const selected=selectLessons(lessons,hits,prompt,query,membership)
  const checks=selected.map(({evidenceId,lesson})=>({evidenceId,topic:lesson.topic,check:lesson.summary}))
  const snapshots=selected.map(({lesson})=>({...published(lesson),basis:lesson.basis}))
  return {
    text:checks.length?'Reviewed support checks for evidence selection only. Revalidate against this question and the current evidence. Never quote a check as an answer.\n'+
      JSON.stringify(checks)+'\n':'',
    record(event){
      if(!event)return
      app.db.prepare('INSERT OR IGNORE INTO expert_service_calls VALUES(?,?,?,?,?)')
        .run(grant,event.id,event.at,JSON.stringify(snapshots),contextCount??0)
    }
  }
}
