// SPDX-License-Identifier: MIT
// Device grants live with the phone roster. No paths, card text, capabilities
// or project IDs are serialized to the phone. A reference is display-only.
import {createHash,randomBytes} from 'node:crypto'
import {contracts,verifyVersion} from './project-contracts.mjs'

const hash=parts=>createHash('sha256').update(JSON.stringify(parts)).digest('hex')
const verify=v=>{if(!v)throw Error('项目或设备授权已经变化，请刷新后重试。')}
const bound=(phones,wb)=>phones.remote.config?.enabled&&wb?.board&&
  wb.getOwnerAccount?.()===phones.remote.config.owner
const states=['queued','running','review','accepted','cancelled','failed','interrupted','blocked','other']
function progress(data,time,reference,session){
  const counts=Object.fromEntries(states.map(k=>[k,0]))
  // A Lead assignment is one owner decision. Member and reviewer deliveries
  // stay internal until the Lead submits the final report for acceptance.
  const lead=data.lead
  if(lead){
    const state=['approval','write','confirmation','clarification'].includes(lead.state)?'review':
      ['accepted','cancelled','failed','interrupted'].includes(lead.state)?lead.state:'running'
    counts[state]++
  }
  const cards=lead?data.cards.filter(c=>c.leadId!==lead.id):data.cards
  for(const c of cards){
    let state=c.state
    if(state==='queued'&&c.after?.some(id=>!data.cards.some(p=>p.id===id&&p.state==='accepted')))state='blocked'
    counts[states.includes(state)?state:'other']++
  }
  const trees=data.worktrees??[]
  const conflicts=trees.filter(t=>t.state==='conflict'||t.state==='expired').length
  const pending=trees.filter(t=>t.state==='ready').length
  const issues=conflicts+counts.failed+counts.interrupted
  const state=issues?'check':counts.review+pending?'review':counts.running?'running':
    counts.accepted+counts.cancelled===cards.length+Number(!!lead)?'closed':'pending'
  return {session,reference,state,counts,conflicts,pending,updated:time}
}
const valid=(wb,core,row,session)=>{
  try{
    return wb.inbox.visible(session)&&!wb.inbox.metadata(session).archived&&
      wb.board.context(core,session).scope===row.scope
  }catch{return false}
}
// Bind to the exact workspace registration, owner and round. Reusing a
// session name, registering a replacement directory or archiving ends access.
const projectKey=(wb,row,board)=>hash([wb.instance,row.scope,board.round])
function grants(phones,id,epoch){
  return phones.store.prepare('SELECT * FROM phone_projects WHERE owner=? AND device=? AND epoch=?')
    .all(phones.scope(),id,epoch)
}
export function phoneProjectCommand(phones,wb,core,action,o={}){
  verifyVersion('projectProgress',action==='project'?(o.contractVersion??0):o.contractVersion)
  const {id,epoch,project,enabled,revision}=o
  verify(bound(phones,wb)&&typeof id==='string'&&Number.isSafeInteger(epoch)&&
    phones.view().some(d=>d.id===id&&d.epoch===epoch&&d.state==='approved'))
  const current=grants(phones,id,epoch),options=[]
  for(const row of wb.db.prepare('SELECT scope,session,body FROM project_boards WHERE profile=? ORDER BY updated DESC').all(wb.profile)){
    const board=JSON.parse(row.body)
    if(!board.team||!board.round||!board.cards.length&&!board.lead)continue
    const key=projectKey(wb,row,board)
    const prior=current.find(r=>r.project===key)
    const session=prior?.session??row.session
    if(!valid(wb,core,row,session))continue
    const thread=wb.scope?.(session)
    const title=[thread?.folderName,wb.inbox.metadata(session,thread?.title||board.team.name).title||session]
      .filter(Boolean).join(' · ')
    options.push({key,title:String(title).slice(0,100),session,scope:row.scope,prior})
  }
  // A revoked directory or an archived round can no longer be read. Still
  // let the owner remove its grant without reopening that directory.
  for(const prior of current)if(!options.some(x=>x.key===prior.project))
    options.push({key:prior.project,title:'已停用的项目或旧轮次',session:prior.session,prior})
  const version=item=>hash([phones.scope(),id,epoch,item.key,item.session,item.prior?.reference])
  if(action==='projects')return {contractVersion:contracts.projectProgress,projects:options.map(item=>({
    project:item.key,title:item.title,session:item.session,revision:version(item),enabled:!!item.prior
  }))}
  const item=options.find(x=>x.key===project)
  verify(action==='project'&&item&&typeof enabled==='boolean'&&enabled!==!!item.prior&&version(item)===revision)
  if(enabled){
    verify(current.length<32)
    phones.store.prepare('INSERT INTO phone_projects VALUES(?,?,?,?,?,?,?)')
      .run(phones.scope(),id,epoch,project,item.scope,item.session,randomBytes(16).toString('hex'))
  }else{
    phones.store.prepare('DELETE FROM phone_projects WHERE owner=? AND device=? AND epoch=? AND project=?')
      .run(phones.scope(),id,epoch,project)
    // A stale roster may still be queued on the transport. Invalidate its
    // credential and let the same approved phone negotiate a fresh peer.
    phones.disconnect(id)
  }
  return {ok:true}
}
export function phoneProjectView(phones,wb,core,id,sessions){
  if(!bound(phones,wb))return
  const active=phones.view().find(d=>d.id===id&&d.state==='approved')
  if(!active)return
  const visible=new Set(sessions.filter(s=>!s.shortcut&&!s.archived).map(s=>s.name))
  const items=[]
  for(const link of grants(phones,id,active.epoch)){
    if(!visible.has(link.session))continue
    const row=wb.board.row(link.scope)
    if(!row||row.profile!==wb.profile||!valid(wb,core,row,link.session))continue
    const board=JSON.parse(row.body)
    if(!board.round||projectKey(wb,row,board)!==link.project)continue
    items.push(progress(board,row.updated,link.reference,link.session))
  }
  return {version:contracts.projectProgress,items}
}
