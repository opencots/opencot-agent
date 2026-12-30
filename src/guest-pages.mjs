// SPDX-License-Identifier: MIT
// One-way local projections. These files are never parsed as policy or
// shared knowledge. All visitor data comes from the current grant.
import {render,skillVersion} from './opencot-memory.mjs'
import {safeMemory} from './memory-signal.mjs'
import {supportReview} from './guest-review.mjs'
import {canReviewService,reviewServiceGrant} from './expert-service-memory.mjs'
import {serviceReflection} from './expert-open-review.mjs'

const clean=value=>value.replace(/[<>*_~\[\]#|\\]/g,' ')
const plain=value=>safeMemory(value)?clean(value):''
const stamp=at=>at?new Date(at).toISOString():''
function lines(items){
  let budget=200*1024
  const rows=[]
  for(const item of items){
    budget-=Buffer.byteLength(item)+3
    if(budget<0||rows.length===250){rows.push('- Additional entries omitted.');break}
    rows.push('- '+item)
  }
  return rows.join('\n')
}
const excerpts=items=>lines(items.map(r=>[stamp(r.at),[plain(r.customer),plain(r.previousResponse)].filter(Boolean).join(' → '),r.reference].filter(Boolean).join(' · ')))
const label=row=>[plain(row.name),/^\d{1,20}$/u.test(row.uid)?'UID '+row.uid:'',row.subject].filter(Boolean).join(' · ')
// The runtime supplies fixed audit summaries, never an original command.
// Keep the summary out of model recall, including approval terminology.
const summary=row=>{
  if(!row.summary)return row.workspace&&['granted','resumed'].includes(row.event)?'Read-only product support':''
  return safeMemory(row.summary.replace(/授权/gu,'许可'))?clean(row.summary):''
}
const decision=row=>[stamp(row.at),label(row),row.event,row.channel,
  plain(row.workspace),plain(row.expert),...(row.sourceNames??[]).map(plain),summary(row)].filter(Boolean).join(' · ')

export function publishSupportPages(app,lib,env){
  const users=app.clients(env).filter(row=>row.service&&row.binding)
  const counts=app.db.prepare('SELECT event,count(*) AS n,max(at) AS last FROM support_events WHERE scope=? GROUP BY event').all(env.scope)
  const n=event=>String(counts.find(r=>r.event===event)?.n??0)
  const pagesOut=lib.beginSupport?.(env.scope,users)??lib
  const write=(path,key,fields={})=>pagesOut.writeSupportPage(path+'.md',render(key,fields)+'\n')
  const stats={questions:n('question'),answered:n('answered'),blocked:n('out-of-scope'),missed:n('no-match'),calls:n('expert-call'),
    last:stamp(counts.find(r=>r.event==='question')?.last),active:String(users.filter(r=>r.status==='active').length),
    paused:String(users.filter(r=>r.status==='paused').length),
    followup:+n('no-match')?'Review unmatched requests before considering a knowledge change.':'No unmatched requests recorded.'}
  const grants=[],sources=new Set(),reports=[],review=supportReview(app,env,serviceReflection)
  for(const row of users){
    const b=JSON.parse(row.binding)
    const learn=row.status==='active'&&canReviewService(app,b)
    const {pages,advice,next,report,verifiedChecks}=review.review(row,b,label(row),learn)
    if(learn)reviewServiceGrant(app,env,row,b,verifiedChecks)
    const {state,references:r,journal,sessions,archive,updated}=pages
    const account=row.subject.toLowerCase(),folder='users/'+account+'/'
    const binding=[plain(b.workspaceName),b.workspaceId,...b.sourceNames.map(plain),plain(b.expertName),b.expertUid,b.revision.slice(0,12)].filter(Boolean).join(' · ')
    grants.push([label(row),row.status,binding].join(' · '))
    if(row.status==='active')sources.add(binding)
    reports.push(report)
    write(folder+'profile','visitor-profile',{account,name:plain(row.name),alias:plain(r.preferredName),model:plain(r.deviceModel)})
    write(folder+'state','visitor-state',{status:row.status,last:stamp(updated),caseStatus:plain(state.status),
      issue:plain(state.issue),question:plain(state.lastQuestion),product:plain(state.product),
      advice:advice?plain(advice.previousResponse)+' · '+advice.reference:'',next})
    write(folder+'preferences','visitor-preferences',{language:plain(r.language),format:plain(r.format)})
    write(folder+'sessions/'+journal,'visitor-excerpts',{section:'Recent sessions',entries:excerpts(sessions)})
    write(folder+'archive/'+journal,'visitor-excerpts',{section:'Recall archive',entries:excerpts(archive)})
  }
  const decisions=app.audit(env)
  write('supervisor/profile','supervisor-profile',{instance:plain(app.instanceName),agent:env.agentUid,version:skillVersion})
  write('supervisor/directives','supervisor-directives',{entries:lines(grants)})
  write('supervisor/decisions','supervisor-decisions',{entries:lines(decisions.map(decision))})
  write('supervisor/reports/customer-support','supervisor-report',{entries:lines(reports)})
  write('supervisor/reviews/customer-support','supervisor-review',{...stats,checks:lines(review.checks)})
  const lessons=lines(review.experience(clean))
  for(const file of ['identity','state','references','procedures','experience'])
    write('services/customer-support/'+file,'service-'+file,{...stats,sources:lines([...sources]),lessons})
  pagesOut.finishSupport?.()
}
