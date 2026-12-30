// SPDX-License-Identifier: MIT
import {createHash} from 'node:crypto'
import {currentActor} from './runtime-authority.mjs'

const check=value=>{if(!value)throw Error('恢复点或项目验证配置已变化，请刷新后核对。')}
const hash=value=>createHash('sha256').update(JSON.stringify(value)).digest('hex')

// Local workbench only. Resolve the session in the daemon; never let a
// renderer select another project's runtime operation or supply its files.
export function projectRecoveryControls(wb,core,handle,o){
  const actor=currentActor()
  check(actor?.kind==='owner')
  actor.verify()
  const {session,op,id}=o
  const {projectChanges:changes,engines}=wb.tasks.plugins
  const {directory}=wb.board.context(core,session)
  check(directory.project===o.projectId&&o.agentUid===core.assistant.agentUid&&
    o.draftScope===wb.draftScope(core,wb.device,session))
  const project=changes.proof.project(core,session)
  const policy=changes.proof.policy(project)
  const suiteOnline=!core.service||changes.proof.suiteOnline()
  const available=!suiteOnline?[]:engines.rows().filter(x=>x.enabled&&x.kind==='docker').map(x=>engines.pin(x.id))
  const points=changes.proof.list(session,changes.reviews.scope(core,session))
  const revision=hash([project,policy,available,points,suiteOnline,changes.proof.executor?.revocations])
  if(op==='show')return {
    revision,projectRevision:projectRevision(changes,project),points,required:policy.required,retain:policy.retain,engine:policy.runner?.id,
    engines:available.map(({id,image,sha256})=>({id,image,sha256})),service:!!core.service,suiteOnline,dependencies:policy.dependencies??[],
  }
  check(revision===o.revision)
  if(op==='configure'){
    check(o.confirm===true&&typeof o.retain==='boolean'&&typeof o.required==='boolean'&&
      (!o.engine||available.some(x=>x.id===o.engine)))
    // Configuration replaces retained points for the whole project. Recheck
    // every session, including those not represented by the current list.
    check(o.projectRevision===projectRevision(changes,project))
    return handle({method:'runtime',action:'change-policy',id:session,
      options:{confirm:true,retain:o.retain,required:o.required,engine:o.engine||undefined,dependencies:o.dependencies}}).then(()=>({ok:true}))
  }
  check(points.some(p=>p.id===id)&&['suspend-change','restore-change','preview-undo','undo-change'].includes(op))
  check(op==='preview-undo'||o.confirm===true)
  return handle({method:'runtime',action:op,id,options:{confirm:o.confirm===true,ticket:o.ticket}})
}
function projectRevision(changes,project){
  return hash(changes.db.prepare('SELECT id,kind,expires FROM change_points WHERE profile=? AND project=? ORDER BY id').all(changes.profile,project))
}
