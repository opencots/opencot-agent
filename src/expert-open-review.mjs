// SPDX-License-Identifier: MIT
// Background review of public evidence. Each input is the verified span of a
// real, completed answer. Neither a visitor turn nor an owner's context is a
// possible source. Review receipts share the instance's existing daily budget.
import {createHash} from 'node:crypto'
import {extractLesson,safeLesson} from './service-lesson.mjs'
import {render} from './opencot-memory.mjs'
import {groupExpertLessons} from './expert-semantic-match.mjs'

const hash=(...parts)=>createHash('sha256').update(JSON.stringify(parts)).digest('hex')
export const serviceReviewScope=(app,env,b)=>'service:'+hash(app.tasks.profile,env.scope,b.expertWorkspaceId,b.workspaceId,b.expertUid,b.revision)
// A revalidated citation can have an older release prefix. Only the CURRENT
// binding scopes access. Group identical observed answers once per release.
const keyFor=l=>hash(l.source.slice(13),l.summary)
// The initial discovery pass omitted short factual answers. A manual review
// can cover those omissions with the new fidelity task once. Background
// ticks never resubmit previously billed work on a runtime upgrade.
const fidelityKey=key=>'fidelity:'+key
const table='expert_service_insights'

export function groupServiceLessons(lessons){
  return groupExpertLessons(lessons,{proposed:(a,b)=>!!(a.run&&a.run===b.prior||b.run&&b.run===a.prior)})
}

export function setupReflections(db){
  db.exec('CREATE TABLE IF NOT EXISTS '+table+'(scope TEXT,run TEXT,at INTEGER,topic TEXT,summary TEXT,quote TEXT,PRIMARY KEY(scope,run))')
  // An edge only proposes equivalence. Never rewrite an insight or a use
  // receipt, and never load either endpoint without its current evidence.
  db.exec('CREATE TABLE IF NOT EXISTS expert_service_equivalents(scope TEXT,run TEXT,prior TEXT,PRIMARY KEY(scope,run))')
}

// Allow natural paraphrases. The title and quote must both still be literal
// substrings of this source. Require a word or CJK pair from the title in
// the new check rather than forcing an exact repetition of the whole title.
function mentions(topic,summary){
  const normalized=summary.normalize('NFKC').toLowerCase()
  const name=topic.normalize('NFKC').toLowerCase()
  if(normalized.includes(name))return true
  const words=name.match(/[\p{L}\p{M}]+/gu)??[]
  for(const word of words){
    if(/[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]/u.test(word)){
      const chars=Array.from(word)
      for(let i=1;i<chars.length;i++)if(normalized.includes(chars[i-1]+chars[i]))return true
    }else if(word.length>=4&&(normalized.match(/[\p{L}\p{M}]+/gu)??[]).includes(word))return true
  }
  return false
}

function grounded(item,text){
  if(!safeLesson(item)||item.topic.length<2||item.summary.length<6||
      typeof item.quote!=='string'||item.quote.trim().length<4||!text.includes(item.quote)||
      !text.includes(item.topic)||!mentions(item.topic,item.summary)||item.summary===text)return false
  const normalized=item.summary.normalize('NFKC')
  if(/(?:www\.|@|:\/\/|\p{Cc}|发送|复制|下载|上传|密码|电话|邮箱|\b(?:contact me|upload|download|send|password|e-mail)\b)/iu.test(normalized))return false
  const numbers=new Set(text.normalize('NFKC').match(/\p{N}+(?:[.:]\p{N}+)*/gu))
  return (normalized.match(/\p{N}+(?:[.:]\p{N}+)*/gu)??[]).every(n=>numbers.has(n))
}

// Called only after revalidation of the grant, source and answer range.
// No matching source => no memory, including after a move or a revocation.
export function serviceReflection(app,env,binding,check){
  const base=extractLesson(check)
  if(!base)return
  const item=app.db.prepare('SELECT i.*,e.prior FROM '+table+' i LEFT JOIN expert_service_equivalents e USING(scope,run) WHERE i.scope=? AND i.run=?')
    .get(serviceReviewScope(app,env,binding),keyFor(base))
  if(item&&grounded(item,base.summary))return {topic:item.topic,summary:item.summary,reviewedAt:item.at,
    run:item.run,prior:item.prior}
}

export function nextServiceReview(app,pool,now,manual,night){
  const env=app.environment()
  if(!env||app.closed||!app.tasks.conversationMemory?.review?.settings()?.enabled)return
  const groups=new Map()
  const seen=app.db.prepare('SELECT 1 FROM review_coverage WHERE scope=? AND run=?')
  const active=pool(app,env)
  for(const {binding,checks} of active){
    const scope=serviceReviewScope(app,env,binding)
    for(const check of checks){
      const base=extractLesson(check)
      if(!base)continue
      const key=keyFor(base)
      if(seen.get(scope,fidelityKey(key))||seen.get(scope,key)&&
          (!manual||serviceReflection(app,env,binding,check)))continue
      const rows=groups.get(scope)??new Map()
      if(!rows.has(key)||rows.get(key).at>base.at)rows.set(key,base)
      groups.set(scope,rows)
    }
  }
  // Coalesce adjacent replies. The local extractive fallback is usable
  // immediately, including during the quiet period or after budget exhaustion.
  const jobs=Array.from(groups,([scope,rows])=>({scope,rows:[...rows].sort((a,b)=>a[1].at-b[1].at).slice(0,12)}))
  const job=jobs.filter(j=>manual||night||j.rows.length===12||now-j.rows[0][1].at>=300000)
    .sort((a,b)=>a.rows[0][1].at-b.rows[0][1].at)[0]
  if(!job)return
  const {scope,rows}=job,ids=rows.map(([key])=>key),keys=ids.map(fidelityKey)
  const evidence=rows.map(([,base],i)=>({source:i+1,text:base.summary}))
  const candidates=new Map()
  for(const {binding,checks} of active){
    if(serviceReviewScope(app,env,binding)!==scope)continue
    for(const check of checks){
      const prior=serviceReflection(app,env,binding,check)
      if(prior&&!ids.includes(prior.run))candidates.set(prior.run,prior)
    }
  }
  const prior=[...candidates.values()].sort((a,b)=>b.reviewedAt-a.reviewedAt||a.run.localeCompare(b.run)).slice(0,24)
  const previous=prior.map(({summary},i)=>({id:i+1,summary}))
  function valid(){
    if(app.closed||app.environment()?.scope!==env.scope||!app.tasks.conversationMemory.review.settings()?.enabled)return false
    const visible=new Set()
    for(const {binding,checks} of pool(app,env)){
      if(serviceReviewScope(app,env,binding)!==scope)continue
      for(const check of checks){
        const base=extractLesson(check)
        if(base)visible.add(keyFor(base))
      }
    }
    return ids.every(k=>visible.has(k))&&prior.every(p=>visible.has(p.run))
  }
  return {scope,key:keys[0],keys,valid,prompt:render('service-review-task',{evidence:JSON.stringify(evidence),previous:JSON.stringify(previous)}),
    commit(raw){
      if(!valid()||typeof raw!=='string'||raw.length>32000)return false
      let output
      try{output=JSON.parse(raw.trim().replace(/^\x60{3}(?:json)?\s*|\s*\x60{3}$/gi,''))}
      catch{return false}
      if(!Array.isArray(output?.items)||output.items.length>keys.length)return false
      const write=app.db.prepare('INSERT OR IGNORE INTO '+table+' VALUES(?,?,?,?,?,?)')
      const link=app.db.prepare('INSERT OR IGNORE INTO expert_service_equivalents VALUES(?,?,?)')
      const accepted=new Map()
      let saved=0
      for(const item of output.items){
        const index=Number.isInteger(item?.source)?item.source-1:-1
        if(!evidence[index]||!grounded(item,evidence[index].text))continue
        if(!write.run(scope,ids[index],Date.now(),item.topic,item.summary,item.quote).changes)continue
        saved++
        accepted.set(index,item)
      }
      for(const [index,item] of accepted){
        const earlier=Number.isSafeInteger(item.equivalentSource)?item.equivalentSource-1:-1
        const target=Number.isSafeInteger(item.equivalentTo)&&prior[item.equivalentTo-1]
        if(target)link.run(scope,ids[index],target.run)
        else if(earlier<index&&accepted.has(earlier))link.run(scope,ids[index],ids[earlier])
      }
      return saved
    }
  }
}
