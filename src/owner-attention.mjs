// SPDX-License-Identifier: MIT
import {createHash} from 'node:crypto'
import {terminalWaiting} from './project-terminals.mjs'
import {boardEventId,trackDecision} from './board-notices.mjs'
export {boardEventId}

// Local Web keeps its existing inspect / challenge flow for tool actions.
// For project decisions expose just enough to find the original conversation.
// A display reference is not a change token, a revision or an approval lease.
export function consoleInbox(wb,core,desk){
  const data=desk.list()
  const now=Date.now()
  data.pending=data.pending.filter(r=>r.expires>now&&wb.inbox.visible(r.session))
  const requests=data.pending.map(({id,session,title,state,expires})=>
    ({kind:'approval',id,session,title,state,expiresAt:expires}))
  const {items}=ownerAttention(wb,core)
  for(const item of items){
    if(item.kind==='approval')continue
    const {kind,session,state,title,expiresAt,updated,label}=item
    const id=item.eventId??createHash('sha256').update(JSON.stringify([
      wb.instance,kind,session,state,item.token,item.revision
    ])).digest('hex')
    requests.push({id,kind,session,state,title,updated,...(item.delivery?{delivery:item.delivery}:{}),
      ...(label?{label}:{}),...(expiresAt?{expiresAt}:{})})
  }
  data.attention=requests.sort((a,b)=>(a.expiresAt??Infinity)-(b.expiresAt??Infinity)||
    (b.updated??0)-(a.updated??0))
  return data
}

// A read-only index. Never duplicate a decision, create a task, or deliver
// a diff from here. History and control revalidate the original request.
export function ownerAttention(wb,core,phoneSessions,noticeKey){
  const {tasks,profile,db,inbox}=wb
  const {projectChanges,projectReviews}=tasks.plugins
  const phone=phoneSessions!==undefined
  const visible=phone&&new Set(phoneSessions.filter(r=>!r.shortcut).map(r=>r.name))
  const checkedAt=Date.now(),items=[]
  const bindings=new Map()
  function target(session){
    if(bindings.has(session))return bindings.get(session)
    if(!inbox.visible(session)||phone&&!visible.has(session))return
    let binding
    try{
      binding=wb.scope(session)
      if(binding)wb.ownership.validateThread(binding)
    }catch{
      // A retired/missing directory or grant cannot expose an old request.
      return
    }
    const row={session}
    if(!phone){
      row.title=inbox.metadata(session,binding?.title||inbox.row(session)?.title).title||session
      row.folder=binding?.folder??'base'
      row.workspaceId=binding?.workspace??'agent'
      if(binding?.directory)row.projectId=binding.directory.project
      if(binding?.uid)row.agentUid=binding.uid
    }
    bindings.set(session,row)
    return row
  }
  // Filter on the same delivery that the chat would open. Older unacknowledged
  // rows in another owner, workspace, rotation or account cannot win a slot.
  if(core.sessionRecovery){
    const outstanding=db.prepare("SELECT DISTINCT session FROM project_changes WHERE profile=? AND ack IS NULL AND state IN ('outbound','pending','conflict','failed','unknown','rollback-conflict') "+
      "UNION SELECT d.session FROM project_review_delivery d JOIN project_reviews r USING(profile,id,session) WHERE d.profile=? AND d.ack IS NULL AND r.state IN ('failed','unknown')")
    const stamp=db.prepare('SELECT updated FROM project_changes WHERE profile=? AND id=?')
    for(const {session} of outstanding.all(profile,profile)){
      const ref=target(session)
      if(!ref)continue
      const change=projectChanges.delivery(core,session)
      if(change&&!change.ack){
        const {state,token,id,revision}=change
        const job=projectChanges.active.get(id)
        const decision=state==='outbound'||state==='pending'
        if(decision?job?.state===state&&job.expiresAt>checkedAt:
          ['conflict','failed','unknown','rollback-conflict'].includes(state)){
          items.push({...ref,kind:'change',state,token,updated:stamp.get(profile,id).updated,
            ...(decision?{revision,expiresAt:job.expiresAt}:{})})
        }
      }
      const review=projectReviews.delivery(core,session)
      if(review&&!review.ack&&['failed','unknown'].includes(review.state)){
        const {state,token,updated}=review
        items.push({...ref,kind:'review',state,token,updated})
      }
    }
  }
  if(!phone){
    // Only a live expert request appears in workbench.history.approval.
    // Other local tools stay in their original OwnerDesk surface.
    for(const [session,task] of tasks.ownerWork?.live??[]){
      const view=task.expert&&task.pending?.view
      if(!view||!(view.expires>checkedAt))continue
      const row=db.prepare("SELECT updated FROM owner_review WHERE scope=? AND session=? AND id=? AND state='pending' AND expires>?")
        .get(profile,session,view.id,checkedAt)
      const ref=row&&target(session)
      if(ref)items.push({...ref,kind:'approval',state:'pending',token:view.id,expiresAt:view.expires,updated:row.updated})
    }
    const seen=new Set()
    for(const [kind,rows] of [['board',wb.board?.attention?.(core)],['board',terminalWaiting(wb.board,core)],['question',inbox.questions?.()]]){
      for(const item of rows??[]){
        const {session,state,token,updated,revision,label}=item
        const ref=target(session)
        if(!ref)continue
        const eventId=kind==='board'&&boardEventId(wb,item)
        if(eventId&&seen.has(eventId))continue
        if(eventId)seen.add(eventId)
        const delivery=eventId&&trackDecision(wb,item,checkedAt)
        if(delivery?.closed)continue
        items.push({...ref,kind,state,token,updated,revision,...(eventId?{eventId}:{}),...(delivery?{delivery}:{}),...(label?{label}:{})})
      }
    }
    for(const {id,label,state,updated,session} of tasks.externalWaiting?.(core)??[]){
      const ref=session&&target(session)
      if(ref)items.push({...ref,kind:'external',state,token:id,label,updated})
    }
  }
  items.sort((a,b)=>(a.expiresAt??Infinity)-(b.expiresAt??Infinity)||b.updated-a.updated||a.token.localeCompare(b.token))
  // Only the scheduler needs the delivery identities. Compute its key before
  // reducing the projection, without putting it on the wire or in the notice.
  if(phone&&noticeKey&&items.length){
    const entries=items.map(({kind,session,token,state,revision,updated,expiresAt})=>
      JSON.stringify([kind,session,token,state,revision,updated,expiresAt])).sort()
    noticeKey(createHash('sha256').update(JSON.stringify([wb.instance,profile,entries])).digest('hex'))
  }
  if(phone)return {version:1,checkedAt,items:items.map(({kind,session,state,expiresAt,revision})=>
    ({kind,session,state,...(expiresAt?{expiresAt,revision}:{})}))}
  return {instance:wb.instance,version:1,checkedAt,items}
}
