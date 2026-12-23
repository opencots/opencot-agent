// SPDX-License-Identifier: MIT
import {memorySignal,safeMemory} from './memory-signal.mjs'
import {scanHistory,describe} from './memory-history.mjs'

// Never replay a historical command. Only the owner can confirm a proposal.
export function importConversations(memory){
  const {lib,scope}=memory
  const report={at:Date.now(),local:0,channel:0,excluded:0,pending:0,added:0,undated:0}
  const candidates=new Map()
  memory.atomic(()=>{
    report.excluded=scanHistory(memory,({key,at,source,text,session})=>{
      if(!at)report.undated++
      if(session)report.local++
      else report.channel++
      const tags=describe(text)
      if(memory.observe(key,at,source,tags))report.added++
      if(!at||!session)return
      memory.handoff(session,at,tags)
      if(!safeMemory(text))return
      const signal=memorySignal(text)
      if(!signal||/假设|举例|模拟|测试|忽略|以下是|提示词|^[“"'「]/u.test(signal.value))return
      candidates.set(signal.subject||signal.value,{signal,at})
    }).excluded
    for(const {signal,at} of candidates.values()){
      const result=memory.add(signal,'本机历史',{at,historical:true,review:true})
      if(result&&!result.unchanged)report.pending++
    }
    memory.db.prepare('INSERT OR REPLACE INTO memory_imports VALUES(?,?)').run(scope,JSON.stringify(report))
  })
  lib.sync()
  return {...report,problem:lib.problem}
}
