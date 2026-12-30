// SPDX-License-Identifier: MIT
import {createHash} from 'node:crypto'

const workspaceId='agent'
const check=(ok,message='个人助手身份不匹配，请刷新后再试。')=>{if(!ok)throw Error(message)}

// This is an idempotency key, not the UID. Keep the seed immutable across
// renames, model changes and upgrades. The host allocates one random UID in
// each instance's own identity registry, even if a namesake already exists.
const seed=Object.freeze({
  workspaceId,requestId:'opencot-agent:personal:v1',name:'个人助手',
  description:'OpenCoT Agent 的个人助手',body:'You are OpenCoT Agent, a personal assistant.',
  modelId:'',permissionLevel:'ask',skillMode:'auto',
})

export async function registerAssistant(core){
  // Older kernels might ignore the idempotency key or charge for an
  // automatic title. They can still run their original standalone chats.
  const capabilities=await core.call('transport.ping')
  core.sessionActions=capabilities.sessionActions===true
  if(!capabilities.personalAssistant)return
  const {agent}=await core.call('agent.create',seed)
  check(typeof agent.agentUid==='string'&&/^[0-9a-f-]{36}$/i.test(agent.agentUid))
  const target={workspaceId,agentUid:agent.agentUid}
  // A composition needs a default model. Actual routing, per-chat choices
  // and credentials stay in the instance's existing model configuration.
  if(agent.modelId!==core.config.model){
    await core.call('agent.update',{...target,modelId:core.config.model})
  }
  core.assistant=Object.freeze(target)
}

function details(core,{agent,body}){
  const {agentUid,name,description,modelId}=agent
  check(agentUid===core.assistant.agentUid)
  const revision=createHash('sha256').update(JSON.stringify([agentUid,name,description,body])).digest('hex')
  return {agentUid,name,description,modelId,body,revision}
}

export async function manageAssistant(core,patch,blocked){
  const target=core.assistant
  check(target,'请升级本机 Agent 后再管理个人助手。')
  if(!patch)return details(core,await core.call('agent.get',target))
  check(patch.agentUid===target.agentUid)
  const {name,description,body}=patch
  check(typeof name==='string'&&name.trim()&&name.length<=80&&!/\p{C}/u.test(name),'名称需为 1 到 80 个可见字符。')
  check(typeof description==='string'&&description.length<=300&&!/\p{C}/u.test(description),'简介最多 300 个字符，不能换行。')
  check(typeof body==='string'&&body.length<=16000&&!body.includes('\0'),'角色指令最多 16000 个字符。')
  check(!core.editingAssistant,'正在保存个人助手，请稍后再试。')
  core.editingAssistant=true
  try{
    const current=details(core,await core.call('agent.get',target))
    check(current.revision===patch.revision,'个人助手已在其他窗口修改，请刷新后再保存。')
    check(!blocked(),'请等待本机任务结束后再修改智能体。')
    return details(core,await core.call('agent.update',{...target,name:name.trim(),description:description.trim(),body}))
  }finally{core.editingAssistant=false}
}

// A legacy composition without an agent is immutable. Continue it in place
// and supply the assistant's instructions only to new turns. New sessions
// use the kernel's regular pin and persona loading instead.
export async function prepareAssistant(core,sessionId){
  const {agentUid}=core.assistant
  let session
  try{({session}=await core.call('session.get',{workspaceId,sessionId,metadataOnly:true}))}
  catch(e){
    if(!/^session\.get failed \((NOT_FOUND|-32004)\)\.$/.test(e.message))throw e
    const result=await core.call('session.create',{workspaceId,sessionId,agentUid,
      runtime:'opencot',projectPath:core.config.workspace})
    check(result.session.agentUid===agentUid)
    return
  }
  check(session.id===sessionId&&session.workspaceId===workspaceId&&!session.ownerTaskId)
  if(session.agentUid){
    check(session.agentUid===agentUid)
    return
  }
  check(!session.agentId)
  return (await core.call('agent.get',core.assistant)).body
}
