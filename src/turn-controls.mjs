// SPDX-License-Identifier: MIT
import {createHash,randomUUID} from 'node:crypto'
import {setTimeout as wait} from 'node:timers/promises'
import {chatRequestKey} from './live-chat.mjs'

const fingerprint=value=>createHash('sha256').update(JSON.stringify(value)).digest('hex')
const check=value=>{if(!value)throw Error('Task or authorization changed. Refresh this conversation.')}

// An opaque, process-local token identifies one running, shared owner turn.
// The submitting device's receipt id never becomes another device's authority.
// Only the hash of the queued command is stored here. After a service restart
// the browser still owns the draft, and the old grant cannot start new work.
export class TurnControls {
  constructor(inbox){
    this.inbox=inbox
    this.db=inbox.db
    this.scope=inbox.scope
    this.active=new Map()
    this.db.exec('CREATE TABLE IF NOT EXISTS chat_control(scope TEXT,id TEXT,session TEXT,digest TEXT,state TEXT,PRIMARY KEY(scope,id))')
    this.get=this.db.prepare('SELECT session,digest,state FROM chat_control WHERE scope=? AND id=?')
    this.insert=this.db.prepare('INSERT INTO chat_control VALUES(?,?,?,?,?)')
    this.update=this.db.prepare('UPDATE chat_control SET state=? WHERE scope=? AND id=?')
    this.db.prepare("UPDATE chat_control SET state=CASE state WHEN 'queued' THEN 'failed' ELSE 'unknown' END "+
      "WHERE scope=? AND state IN ('queued','stopping')").run(this.scope)
  }
  begin(session,live,delivery,verify,core){
    const runs=new Map(),stops=new Map()
    const turn={session,live,delivery,verify,runs,token:randomUUID(),
      cancel:runId=>{
        if(!stops.has(runId))stops.set(runId,core.call('run.cancel',{runId},3000).catch(()=>{}))
        return stops.get(runId)
      },
      track:(id,target,work)=>{runs.set(id,{target,work})}}
    this.active.set(session,turn)
    return turn
  }
  view(turn){
    if(!turn||this.active.get(turn.session)!==turn||!turn.runs.size)return
    try{turn.verify()}catch{return}
    return {runToken:turn.token,stopping:turn.live.signal.aborted,queueToken:turn.next?.token}
  }
  lookup(session,id){
    const turn=this.active.get(session)
    if(turn?.delivery.id===id&&turn.live.signal.aborted)return {state:'accepted'}
    const row=this.get.get(this.scope,id)
    if(!row)return
    if(row.session!==session)return {state:'unknown'}
    switch(row.state){
      case 'queued':return {state:'accepted',queued:true}
      case 'stopping':return {state:'accepted',queued:false}
      case 'stopped':return {state:'failed',stopped:true}
      case 'submitted':return // The existing chat receipt is now authoritative.
      default:return {state:row.state}
    }
  }
  reserved(id){return !!this.get.get(this.scope,id)}
  command(session,device,{requestId,mode,runToken,prompt},verify,submit){
    const id=chatRequestKey(requestId,device)
    const message=mode==='queue'||mode==='stop-send'
    check((message||mode==='stop'||mode==='drop')&&typeof runToken==='string'&&
      (message?typeof prompt==='string'&&prompt.trim()&&Buffer.byteLength(prompt)<=100000:prompt===undefined))
    verify()
    const digest=fingerprint([session,mode,runToken,prompt])
    const saved=this.get.get(this.scope,id)
    if(saved){
      check(saved.digest===digest&&saved.session===session)
      return this.lookup(session,id) // A submitted follow-up uses its regular receipt.
    }
    check(!this.inbox.delivery(id))
    this.inbox.checkWritable(session)
    const turn=this.active.get(session)
    const view=this.view(turn)
    if(!view)return {state:'rejected'}
    if(mode==='drop'){
      if(view.queueToken!==runToken)return {state:'rejected'}
      this.db.exec('SAVEPOINT drop_followup')
      try{
        this.insert.run(this.scope,id,session,digest,'done')
        this.update.run('stopped',this.scope,turn.next.id)
        this.db.exec('RELEASE drop_followup')
      }catch(error){
        this.db.exec('ROLLBACK TO drop_followup; RELEASE drop_followup')
        throw error
      }
      turn.next=null
      return {state:'done',queued:false}
    }
    if(view.runToken!==runToken||view.stopping||(message&&turn.next))return {state:'rejected'}
    this.insert.run(this.scope,id,session,digest,message?'queued':'stopping')
    if(message)turn.next={id,token:randomUUID(),submit,verify}
    else turn.stopId=id
    if(mode!=='queue'){
      // Fence the parent in the kernel *before* a child can return its
      // cancellation as a tool result and inadvertently wake the parent.
      for(const id of turn.runs.keys())void turn.cancel(id)
      turn.live.cancel()
      // Also unblock a pending local expert review. Only the work objects
      // pinned to this turn are touched, never a lookup by session alone.
      for(const {work} of turn.runs.values())if(work&&!work.controller.signal.aborted){
        work.stop='cancelled'
        work.controller.abort()
        work.pending?.resolve('cancelled','runtime')
      }
    }
    return {state:'accepted',queued:message}
  }
  async terminal(turn,core,timeout){
    const deadline=Date.now()+timeout
    // An automatic delegation can still be cleaning up after its parent
    // aborted. Wait for the child before enumerating the final run set.
    for(const {work} of turn.runs.values()){
      const pending=work?.delegated?.promise
      if(pending){
        const done=await Promise.race([pending.then(()=>true,()=>false),
          wait(Math.max(1,deadline-Date.now()),false,{ref:false})])
        if(!done)return false
      }
    }
    for(const [runId,{target}] of turn.runs){
      for(;;){
        const remaining=deadline-Date.now()
        if(remaining<=0)return false
        const run=await core.call('run.status',{runId},Math.min(remaining,3000))
        if(run.id!==runId||run.sessionId!==target)return false
        if(['cancelled','completed','failed'].includes(run.status))break
        if(run.status==='interrupted')return false
        await wait(100)
      }
    }
    return true
  }
  async finish(turn,core,success,timeout=15000){
    if(!turn||this.active.get(turn.session)!==turn)return
    const stopping=turn.live.signal.aborted
    const known=stopping?await this.terminal(turn,core,timeout).catch(()=>false):success
    this.active.delete(turn.session)
    if(stopping){
      if(turn.stopId)this.update.run(known?'done':'unknown',this.scope,turn.stopId)
      if(!success){
        const id=turn.delivery.id
        if(known)this.db.prepare("UPDATE chat_delivery SET state='failed' WHERE scope=? AND id=? AND state='accepted'").run(this.scope,id)
        const state=known?'stopped':'unknown'
        if(this.reserved(id))this.update.run(state,this.scope,id)
        else this.insert.run(this.scope,id,turn.session,'',state)
      }
    }
    const next=turn.next
    if(!next)return
    if(!known){
      this.update.run('unknown',this.scope,next.id)
      return
    }
    // The caller still owns the busy lane. Run this closure synchronously
    // once that lane is released, with the successor's own transport actor.
    return ()=>{
      try{
        turn.verify()
        next.verify()
        this.inbox.checkWritable(turn.session)
      }catch{
        this.update.run('failed',this.scope,next.id)
        return
      }
      this.update.run('submitted',this.scope,next.id)
      void next.submit().catch(()=>{
        if(!this.inbox.delivery(next.id))this.update.run('failed',this.scope,next.id)
      })
    }
  }
}
