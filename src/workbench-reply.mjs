// SPDX-License-Identifier: MIT
import {createHash} from 'node:crypto'
import {modelLabel} from './route-usage.mjs'

const digest=value=>createHash('sha256').update(JSON.stringify(value)).digest('hex')
const count=n=>Number.isSafeInteger(n)&&n>=0&&n<=1e12
const fields=['inputTokens','outputTokens','cacheReadTokens']
const amount=value=>typeof value==='string'&&/^(?:0|[1-9][0-9]{0,9})\.[0-9]{8}$/.test(value)
const category=name=>['read','read_file','list_directory'].includes(name)?'read':
  ['search','grep','find_files','search_files'].includes(name)?'search':
  ['write','write_file','edit','edit_file','apply_patch'].includes(name)?'write':
  ['exec','shell','run_in_terminal'].includes(name)?'execute':'tool'
const usd=n=>String(n/100000000n)+'.'+String(n%100000000n).padStart(8,'0')
const bill=(total,items,expected)=>({version:1,currency:'USD',charge:items?usd(total):null,items,expected,complete:items===expected})
export const replyId=(scope,target,id)=>digest([scope,target,id]).slice(0,32)

// Page through exactly the already authorized kernel conversation, merging
// only eligible command pairs. Resolve the opaque anchor locally. It never
// becomes a session name or a SQL filter supplied by a remote client.
export function desktopPage(messages,commands,scope,target,before,project){
  const recent=[]
  let index=messages.length-1,skip=before,budget=2*1024*1024
  function* kernel(until){
    while(index>=0){
      const m=messages[index]
      const at=typeof m.createdAt==='number'?m.createdAt:Date.parse(m.createdAt)||0
      if(at<=until)break
      index--
      yield {id:replyId(scope,target,m.id),m}
    }
  }
  function* rows(){
    for(const command of commands){
      const {id,at,reply,prompt}=command
      yield* kernel(at)
      yield {id:replyId(scope,target,['cmd',id,1]),role:'assistant',text:reply,at}
      yield {id:replyId(scope,target,['cmd',id,0]),role:'user',text:prompt,at}
    }
    yield* kernel(-Infinity)
  }
  for(const row of rows()){
    if(skip){
      if(row.id===skip)skip=undefined
      continue
    }
    const item=row.m?project(row.m):row
    budget-=Buffer.byteLength(JSON.stringify(item))
    if(budget<0||recent.length===100)return {messages:recent.reverse(),truncated:true}
    recent.push(item)
  }
  if(skip)throw Error('这段会话已变化，请重新加载记录。')
  return {messages:recent.reverse(),truncated:false}
}

// Observe only this turn's already verified native replay. Never infer cost
// from provider prices, a model's reply, a tool result or the current picker.
export function replyMeter(sessionId,runId,model,providerId,startedAt){
  const account=providerId?.startsWith('opencot-account-')
  const route={model:modelLabel(model),provider:account?'OpenCoT Account':modelLabel(providerId)}
  const calls=[],receipts=new Map(),seen=new Map(),tools=new Map()
  let first,conflict=false
  return {
    event(e){
      if(e.sessionId!==sessionId||e.runId!==runId)return
      const p=e.payload
      if(e.type==='tool.requested'&&typeof p?.invocationId==='string'&&!tools.has(p.invocationId)&&tools.size<64){
        tools.set(p.invocationId,{kind:category(p.toolName),state:'requested'})
      }
      if(e.type==='tool.completed'&&tools.has(p?.invocationId)){
        const tool=tools.get(p.invocationId)
        tool.state=p.isError?'failed':'completed'
      }
      if(e.type==='assistant.delta'&&p?.text&&first===undefined&&Number.isSafeInteger(e.occurredAt)&&e.occurredAt>=startedAt)
        first=e.occurredAt-startedAt
      if(e.type!=='assistant.completed'||p?.ownerReceipt)return
      const id=digest([runId,e.eventId||e.id||e.sessionSeq]).slice(0,24)
      const debit=p?.accountDebit
      const confirmed=account&&debit?.version===1&&debit.pending!==true&&debit.currency==='USD'&&debit.model===model&&
        typeof debit.eventHash==='string'&&/^[0-9a-f]{64}$/.test(debit.eventHash)&&amount(debit.charge)
      const signature=confirmed?debit.eventHash+':'+debit.charge:null
      if(seen.has(id)){
        if(seen.get(id)!==signature)conflict=true
        return
      }
      seen.set(id,signature)
      if(confirmed&&receipts.has(debit.eventHash)){
        if(receipts.get(debit.eventHash)!==debit.charge)conflict=true
        return
      }
      const call={...route,callId:id}
      const usage=p?.usage
      if(count(usage?.inputTokens)&&count(usage.outputTokens)&&usage.inputTokens+usage.outputTokens>0)
        for(const key of fields)if(count(usage[key]))call[key]=usage[key]
      if(account){
        if(confirmed)receipts.set(debit.eventHash,debit.charge)
        call.debit=confirmed?bill(BigInt(debit.charge.replace('.','')),1,1):bill(0n,0,1)
      }
      calls.push(call)
    },
    result(finishedAt){
      if(!calls.length)return
      const info={...route,runId}
      if(tools.size)info.activity=[...tools.values()]
      if(count(finishedAt-startedAt))info.elapsedMs=finishedAt-startedAt
      if(count(first)&&first<=info.elapsedMs)info.firstTokenMs=first
      for(const key of fields){
        const sum=calls.reduce((n,c)=>n+c[key],0)
        if(count(sum))info[key]=sum
      }
      if(account){
        if(conflict){
          for(const call of calls)delete call.debit
          info.debit=bill(0n,0,calls.length)
        }else{
          const total=[...receipts.values()].reduce((n,s)=>n+BigInt(s.replace('.','')),0n)
          info.debit=bill(total,receipts.size,calls.length)
        }
      }
      if(calls.length>1&&calls.length<=64)info.calls=calls
      return info
    }
  }
}

// Persist only public metrics, keyed by the same owner fence as drafts.
// A branch has its own identity and cannot inherit the original charge.
export function replyStore(db){
  db.exec('CREATE TABLE IF NOT EXISTS workbench_reply_info(handle TEXT PRIMARY KEY,info TEXT NOT NULL)')
  const read=db.prepare('SELECT info FROM workbench_reply_info WHERE handle=?')
  const save=db.prepare('INSERT OR IGNORE INTO workbench_reply_info VALUES (?,?)')
  return {
    record(scope,target,info,revisionOf){
      if(info?.runId)save.run(digest([scope,target,info.runId]),JSON.stringify({info,revisionOf}))
    },
    project(scope,target,id,turnId,role){
      const row={id:replyId(scope,target,id)}
      if(role==='assistant'&&turnId?.startsWith('turn:')){
        try{
          const data=read.get(digest([scope,target,turnId.slice(5)]))
          if(data){
            const {info,revisionOf}=JSON.parse(data.info)
            if(info){
              const {activity,...usage}=info
              row.info=usage
              if(activity?.length)row.activity=activity
            }
            if(revisionOf)row.revisionOf=revisionOf
          }
        }catch{/* Damaged metrics must not hide a conversation. */}
      }
      return row
    }
  }
}
