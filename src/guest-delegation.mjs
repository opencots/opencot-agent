// SPDX-License-Identifier: MIT
// A support release selects evidence in a work directory. Only the Agent's
// home catalog can supply its reviewer. Neither is chosen by a remote caller.
import {randomUUID} from 'node:crypto'
import {authorizedGuestSnapshot,guestDirectoryIdentity,readSupportExpert} from './guest-knowledge.mjs'

const check=value=>{if(!value)throw Error('请核对 Agent 归属、知识库目录授权及当前工作区的只读客服专家。')}

function catalog(tasks,snapshot){
  const {ownership,experts}=tasks.workbench
  const directory=ownership.home(),source=ownership.directory(snapshot.workspaceId)
  check(directory&&!directory.cotSession&&source&&source.project===snapshot.workspaceId)
  const path=tasks.folders.checkDesktop(source)
  check(guestDirectoryIdentity(source.project,source.registration,path)===snapshot.identity)
  const entries=experts.list(directory)
  const resolve=entry=>{
    check(entry&&!entry.bundled&&!entry.read&&!entry.create&&!entry.edit&&
      entry.runtime.access==='none'&&!entry.runtime.skills.length)
    const doc=experts.document(directory,entry)
    const expert=readSupportExpert(directory.path,entry.id,entry.agentUid,snapshot.sources.map(s=>s.id))
    check(doc.revision===entry.revision&&expert.fingerprint===entry.revision&&
      expert.name===entry.name&&expert.body===doc.body&&doc.body&&doc.body.length<=16000)
    return {entry,directory,expert:{...expert,workspaceId:directory.project}}
  }
  return {entries,resolve}
}

export function eligibleSupportExperts(tasks,binding){
  const {entries,resolve}=catalog(tasks,authorizedGuestSnapshot(tasks,binding))
  const choices=[]
  for(const entry of entries){
    try{
      const {workspaceId,expertUid,name}=resolve(entry).expert
      choices.push({workspaceId,expertUid,name})
    }catch{/* Non-support or outdated entries do not grant access. */}
  }
  return choices
}

export function supportExpert(tasks,snapshot,expertUid=snapshot.expert?.expertUid){
  const {entries,resolve}=catalog(tasks,snapshot)
  return resolve(entries.find(entry=>entry.agentUid===expertUid))
}

export function resolveSupportExpert(tasks,binding){
  const snapshot=authorizedGuestSnapshot(tasks,binding)
  const resolved=supportExpert(tasks,snapshot)
  const {expert}=resolved
  check(snapshot.expert.workspaceId===expert.workspaceId&&snapshot.expert.name===expert.name&&
    snapshot.expert.fingerprint===expert.fingerprint&&snapshot.expert.body===expert.body)
  return resolved
}

export async function delegateSupport(tasks,core,binding,instruction,signal,guard,onStarted){
  const {directory,entry}=resolveSupportExpert(tasks,binding)
  // Use an independent private parent so native task metadata and history
  // never share a session or memory journal with the owner or another guest.
  // Work runs require an agent- prefix. The colon excludes the internal
  // parent and child from namedSessions and checkSession on every channel.
  const session='support-'+randomUUID(),parent='agent-private:'+session,id='expert-'+randomUUID()
  const turnId='turn:'+id,task='Select a verified support passage. Return the requested JSON only.'
  const append=(role,text)=>core.call('message.append',{sessionId:parent,turnId,role,
    id:id+'-'+role,contentJson:JSON.stringify({text})})
  const verify=()=>{signal.throwIfAborted();check(guard())}
  verify()
  await core.call('session.create',{sessionId:parent,workspaceId:'agent',projectPath:core.config.workspace,runtime:'opencot'})
  await append('user',task)
  let result
  try{
    verify()
    result=await tasks.workbench.experts.runChild(core,tasks.ownerWork,{
      session,parent,directory,entry,task,body:instruction,id,turnId,signal,guest:{verify,onStarted}
    })
  }finally{
    await append('assistant',result?.ok?'Completed.':'Unavailable.')
    await core.call('turn.finish',{turnId,status:'completed'})
  }
  verify()
  check(result?.ok)
  return result.reply
}
