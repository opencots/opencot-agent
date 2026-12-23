// SPDX-License-Identifier: MIT
import {createHash} from 'node:crypto'
import {learningRules,feedbackCue,safeMemory} from './memory-signal.mjs'
import {scanHistory} from './memory-history.mjs'

const digest=s=>createHash('sha256').update(s).digest('hex')
const hints=Object.fromEntries(learningRules.map(([tag,label])=>[tag,label]))

function propose(memory,{value,kind,subject},tag,{n,first,last,lo,hi}){
  const source='本机重复反馈 · '+first+' 至 '+last+' · '+n+' 次 · '+lo.slice(0,10)+' / '+hi.slice(0,10)
  const result=memory.add({value,kind,subject},source,{review:true,historical:true})
  if(result?.state==='review')memory.db.prepare("UPDATE reflection_meta SET source=?,quote=? WHERE scope=? AND id=? AND source LIKE '本机重复反馈%'")
    .run(source,tag+'（独立发言 '+n+' 次）',memory.scope,result.id)
}

// A single request or a repeated delivery of the same event never qualifies.
// Confirmation and forgetting use the normal, scoped personal-memory API.
export function reviewPatterns(memory,until){
  const rows=memory.all(`SELECT j.value AS tag,count(DISTINCT event) n,min(day) first,max(day) last,min(event) lo,max(event) hi
    FROM memory_observations o,json_each(o.topics) j WHERE scope=? AND day<=? AND source='本机' AND day<>'undated'
    GROUP BY j.value HAVING count(DISTINCT event)>=2`,until)
  for(const r of rows){
    if(Object.hasOwn(hints,r.tag))propose(memory,{value:'思考方式：'+hints[r.tag],kind:'pattern',subject:r.tag},r.tag,r)
  }
}

// Match repeated corrections and non-explicit preferences during local
// reconciliation. Read only user inputs with an existing trusted observation.
// No new raw transcript copy, tools, cloud request or historical replay.
export function reviewFeedback(memory,until){
  if(!memory.get("SELECT 1 FROM memory_observations WHERE scope=? AND source='本机' AND day<=? LIMIT 1",until))return
  const groups=new Map()
  const observed=memory.db.prepare("SELECT day FROM memory_observations WHERE scope=? AND event=? AND source='本机' AND day<=?")
  scanHistory(memory,({key,text,session})=>{
    if(!session)return
    const event=digest(key),stamp=observed.get(memory.scope,event,until)
    if(!stamp||!safeMemory(text))return
    const cue=feedbackCue(text)
    if(!cue||!safeMemory(cue.value))return
    const value=cue.value
    if(!groups.has(value))groups.set(value,{cue,events:new Map()})
    groups.get(value).events.set(event,stamp.day)
  },{localOnly:true,limit:3000})
  for(const {cue,events} of groups.values()){
    if(events.size<2)continue
    const days=[...events.values()].sort(),ids=[...events.keys()]
    propose(memory,{...cue,subject:cue.value},cue.value,{n:ids.length,first:days[0],last:days.at(-1),lo:ids[0],hi:ids.at(-1)})
  }
}

export function needsReview(tags){
  return tags.some(tag=>Object.hasOwn(hints,tag))
}
