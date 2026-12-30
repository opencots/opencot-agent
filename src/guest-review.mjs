// SPDX-License-Identifier: MIT
// Reusable lessons are extracted solely from the authorized passages
// selected in actual conversations. Never copy guest text into this index.
import {guestCitations} from './guest-knowledge.mjs'
import {extractLesson} from './service-lesson.mjs'
import {groupServiceLessons,serviceReviewScope} from './expert-open-review.mjs'

const stamp=at=>new Date(at).toISOString()

export function supportReview(app,env,reflection){
  const lessons=new Map(),checks=[],releases=new Map()
  const events=app.db.prepare("SELECT rowid,at,expert FROM support_events WHERE scope=? AND subject=? AND service=? AND event='answered' ORDER BY at DESC,rowid DESC LIMIT 128")
  const changes=app.db.prepare('SELECT through_event,previous,revision FROM support_expert_changes WHERE scope=? AND subject=? AND service=? ORDER BY through_event DESC')
  const counts=app.db.prepare("SELECT event,count(*) AS n,max(at) AS last FROM support_events WHERE scope=? AND subject=? AND service=? GROUP BY event")

  function review(row,binding,account,learn=true){
    const key=[env.scope,row.subject,row.service]
    const totals=new Map(counts.all(...key).map(r=>[r.event,r]))
    const n=event=>totals.get(event)?.n??0
    const answered=events.all(...key)
    // Only an unbroken sequence of expert-only changes proves that the
    // original evidence remains authorized. Preserve the original citation.
    let release=binding
    for(const change of changes.iterate(...key)){
      if(change.revision!==release.revision)break
      release=JSON.parse(change.previous)
      for(const event of answered)if(event.rowid<=change.through_event)event.release=release
    }
    const current=row.status==='active'&&app.valid(env,row)
    if(current&&answered.length&&!releases.has(binding.revision)){
      try{releases.set(binding.revision,guestCitations(app.tasks,binding))}
      catch{releases.set(binding.revision,null)} // Superseded or unavailable release.
    }
    const locate=current&&releases.get(binding.revision)
    const verifiedChecks=[]
    const pages=app.memory.pages(app.thread(env,row),({answer,created,changed})=>{
      // GuestMemory permits only one in-flight turn in a grant. A terminal
      // event and exact passage in the same release are both mandatory.
      if(!locate)return
      const verified=answered.find(event=>event.at>=created&&event.at<=changed&&
        event.expert===((event.release??binding).expertUid??null))
      if(!verified)return
      const source=locate(answer)
      if(!source)return
      const reference=[(verified.release??binding).revision.slice(0,12),source.sourceId,source.ref].join('/')
      if(!learn)return reference
      const check={source:reference,at:verified.at,text:source.text,ranges:source.ranges}
      verifiedChecks.push(check)
      const extracted=extractLesson(check)
      if(extracted){
        const {topic,summary,reviewedAt,run,prior}=reflection?.(app,env,binding,check)??extracted
        const scope=serviceReviewScope(app,env,binding)
        const id=JSON.stringify([scope,reference,extracted.summary])
        const lesson=lessons.get(id)??{scope,topic,summary,reference,reviewedAt,run,prior,quote:extracted.summary,n:0,at:0}
        lesson.n++
        lesson.at=Math.max(lesson.at,check.at)
        lessons.set(id,lesson)
      }
      return reference
    })
    const open=Boolean(pages.state.issue)
    const recent=[...pages.archive,...pages.sessions].reverse()
    const last=recent.find(r=>r.reference&&r.previousResponse&&
      (!open||r.customer===pages.state.issue))
    const next=current&&open?'Confirm with the visitor whether the issue persists.':''
    if(current&&open)checks.push(account+' · '+next)
    if(n('out-of-scope'))checks.push(account+' · '+stamp(totals.get('out-of-scope').last)+
      ' · Review '+n('out-of-scope')+' blocked request(s) in private history. Keep the current scope.')
    if(n('no-match'))checks.push(account+' · '+stamp(totals.get('no-match').last)+
      ' · Triage '+n('no-match')+' unverified request(s). Check relevance before adding product documentation.')
    const report=[account,n('question')+' questions',n('expert-call')+' expert calls',
      n('answered')+' verified answers',n('out-of-scope')+' blocked',n('no-match')+' unverified',
      n('question')?stamp(totals.get('question').last):''].filter(Boolean).join(' · ')
    return {pages,report,advice:last,next,verifiedChecks}
  }
  function experience(format=text=>text){
    const ordered=[...lessons.values()].sort((a,b)=>b.at-a.at)
    return groupServiceLessons(ordered).map(group=>({
      ...(group.find(l=>l.reviewedAt)??group[0]),n:group.reduce((sum,l)=>sum+l.n,0),
      reference:[...new Set(group.map(l=>l.reference))].join(', ')
    })).sort((a,b)=>b.n-a.n).slice(0,50)
      .map(l=>[format(l.topic),l.n+' verified answer(s)',format(l.summary),
        l.reviewedAt?'Model review · '+stamp(l.reviewedAt):'Local excerpt',l.reference].join(' · '))
  }
  return {review,experience,checks}
}
