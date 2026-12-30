// SPDX-License-Identifier: MIT
// Local reports only. Reports are never used as input to a prompt, a
// knowledge release, a visitor API or the general owner's memory index.
import {render,skillVersion} from './opencot-memory.mjs'
import {serviceInsight} from './expert-service-memory.mjs'
import {safeMemory} from './memory-signal.mjs'
import {fieldName} from './conversation-memory.mjs'

const slots={
  identity:'identity',state:'state',references:'references',procedures:'procedures',
  experience:'experience',decisions:'decisions',sessions:'sessions/recent',
  reviews:'reviews/latest',archive:'archive/INDEX'
}
export function expertPagePath(name){
  if(typeof name!=='string')return false
  const [,uid,path]=/^experts\/([a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12})\/(.+)\.md$/i.exec(name)??[]
  return !!uid&&Object.values(slots).includes(path)&&name==='experts/'+uid+'/'+path+'.md'
}
const stamp=v=>v?new Date(v).toISOString():'Not yet reviewed'
const lines=rows=>rows.map(s=>'- '+s).join('\n')
const plain=s=>typeof s==='string'&&safeMemory(s)?s.replace(/[\p{C}\s]+/gu,' ').slice(0,400):'[withheld]'
const decisionKinds=new Set(['决策','原因','废弃'])
const citation=l=>l.ref+' · '+l.source

function reports(lib,d,e,{journal,notes,privateCalls,service}){
  const uid=e.agentUid
  const {entries=[],learning=[]}=journal??{}
  const lessons=service?.lessons??[]
  const calls=[...privateCalls,...(service?.calls??[])].sort((a,b)=>b.at-a.at)
  const format=([date,kind,text,ref])=>date+' · '+fieldName(kind)+' · '+ref+' · '+plain(text)
  const insight=l=>l.type+' · '+(l.originals??[l]).map(x=>x.ref).join(', ')+' · '+plain(l.summary)
  const rows=lib.db.prepare('SELECT at,ref FROM conversation_memory WHERE scope=? ORDER BY at DESC LIMIT 100 OFFSET 18')
    .all(lib.tasks.workbench.experts.memoryKey(lib.tasks.conversationMemory.uid,d,e))
  const fields={
    version:skillVersion,name:plain(e.name),expert:uid,agent:lib.tasks.conversationMemory.uid,project:d.project,
    memory:'Enabled',reviews:journal?.enabled?'Enabled':'Paused',personal:journal?.reviewed||'Not yet reviewed',
    service:stamp(service?.reviewedAt),count:String(lessons.length),
    entries:lines(entries.filter(r=>!decisionKinds.has(r[1])).map(format)),
    decisions:lines(entries.filter(r=>decisionKinds.has(r[1])).map(format)),
    notes:lines(notes.map(n=>n.id+' · '+plain(n.body))),
    sources:lines(lessons.flatMap(l=>(l.originals??[l]).map(citation))),
    guidance:lines([...new Set(lessons.map(l=>l.topic+' · '+l.summary))]),
    lessons:lines(lessons.map(l=>l.topic+' · '+l.count+' verified · '+l.summary+' · '+(l.originals??[l]).map(citation).join(', '))),
    private:lines(learning.filter(l=>l.type==='lesson').map(insight)),
    reviews:lines(learning.map(insight)),historical:String(service?.historical??0),
    calls:lines(calls.map(c=>[stamp(c.at),c.via,c.id,c.entries.map(item=>item.kind+' '+item.ref).join(', ')||'No recalled items'].join(' · '))),
    references:lines(rows.map(r=>stamp(r.at)+' · '+r.ref))
  }
  return Object.entries(slots).map(([key,path])=>({
    path:'experts/'+uid+'/'+path+'.md',body:render('expert-'+key,fields)+'\n'
  }))
}

export function expertInsights(tasks,directory,expert,journal,notes,{authorized=true}={}){
  const lib=tasks.library,engine=tasks.workbench?.experts
  const info={privateCalls:[]}
  if(!expert.runtime.memory||!engine||!tasks.conversationMemory?.uid)return info
  info.privateCalls=engine.recallHistory(directory,expert)
  if(!authorized)return info
  info.service=serviceInsight(tasks,directory,expert)
  if(!lib?.writeExpertPage||directory.cotSession)return info
  try{
    info.files=reports(lib,directory,expert,{...info,notes,journal}).map(({path,body})=>{
      lib.writeExpertPage(path,body)
      return {path,bytes:Buffer.byteLength(body)}
    })
  }catch{
    // A failed disk mirror must not block read-only inspection or recalls.
    info.files=[]
    lib.expertPageProblem=true
  }
  return info
}

export function publishExpertPages(lib){
  const tasks=lib.tasks,work=tasks.workbench,owner=tasks.conversationMemory?.uid
  if(!owner||!work?.ownership?.home)return
  lib.expertPageProblem=false
  try{
    const directory=work.ownership.home()
    if(!directory||work.ownership.current()?.agentUid!==owner)return
    const engine=work.experts
    for(const expert of engine.list(directory)){
      if(!expert.runtime.memory)continue
      try{
        if(engine.document(directory,expert).revision!==expert.revision)continue
        expertInsights(tasks,directory,expert,engine.journal(directory,expert),engine.runtime.notes(directory,expert))
      }catch{lib.expertPageProblem=true}
    }
  }catch{lib.expertPageProblem=true}
}
