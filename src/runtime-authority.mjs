// SPDX-License-Identifier: MIT
// Construct this scope only after the transport has authenticated the caller.
// It is never copied from a message, a model response or session metadata.
import {AsyncLocalStorage} from 'node:async_hooks'
import {randomUUID} from 'node:crypto'

const actors = new AsyncLocalStorage()
export function withActor(actor,fn){return actors.run(actor,fn)}
export function currentActor(){return actors.getStore()}
const denied = () => {throw Error('Authorization changed. Reopen this session and try again.')}

// This object travels exclusively on the private stdio link. Derive the
// target again at submission, including child runs started on a tool callback.
export function startScope(method,params,turn){
  if(method==='schedule.start')return {
    kind:'background',sessionId:'task-'+params.key,workspaceId:'agent',tools:[...readTools]
  }
  const input=method==='work.start'?params.input:params
  const {sessionId,metadata}=input
  const actor=turn?.actor??currentActor()
  actor?.verify?.()
  const kind=sessionId.startsWith('helper-')?'background':actor?.kind??'restricted'
  const scope={kind,sessionId,workspaceId:metadata?.workspaceId}
  if(!['owner','paired','guest','restricted','background'].includes(kind))denied()
  if(kind!=='owner'&&metadata?.ownerMemory!=null)denied()
  if(method==='work.start'){
    if(!turn||turn.key!==params.key||turn.sessionId!==sessionId||turn.stop||turn.controller.signal.aborted)denied()
    if(kind==='guest'){
      if(!turn.guest||turn.allowed.size)denied()
      return {...scope,...turn.guest,tools:[]}
    }
    if(kind!=='owner'&&!(kind==='paired'&&turn.directory))denied()
    scope.tools=[...turn.allowed]
    if(!turn.project)scope.tools.push(...readTools)
  }else{
    if(kind==='guest')denied()
    scope.tools=kind==='background'?[]:[...readTools]
  }
  return scope
}
export const readTools=new Set(['read','read_file','list_dir','file_search','grep_search'])

// Each live review owns its own registry. Nothing survives a restart, a
// change of run, expiry of the review, or completion by another terminal.
const uuid=/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i
export class ReviewTerminals {
  #leases=new Map()
  constructor(review){this.review=review}
  heartbeat(terminalId,now=Date.now()){
    if(!uuid.test(terminalId)||now>=this.review.expires)denied()
    for(const [key,lease] of this.#leases)if(lease.until<=now)this.#leases.delete(key)
    const current=this.#leases.get(terminalId)
    if(!current&&this.#leases.size>=32)denied()
    const lease={leaseId:current?.leaseId??randomUUID(),until:Math.min(this.review.expires,now+45000)}
    this.#leases.set(terminalId,lease)
    return {...this.review,leaseId:lease.leaseId,leaseExpires:lease.until}
  }
  verify({terminalId,leaseId,approvalId,session},now=Date.now()){
    const lease=this.#leases.get(terminalId)
    if(!lease||lease.leaseId!==leaseId||lease.until<=now||this.review.id!==approvalId||this.review.session!==session)denied()
  }
}
