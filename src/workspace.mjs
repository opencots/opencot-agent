// SPDX-License-Identifier: MIT
import {projectRecovery} from './chat-recovery.mjs'
import {desktopPage} from './workbench-reply.mjs'
// Only expose named CLI conversations. Telegram, scheduled work, probes,
// tool results, internal annotations and reasoning never cross this boundary.
const named = name => typeof name === 'string' && /^(?!probe-)[a-zA-Z0-9_-]{1,64}$/.test(name)
export function checkSession(name) {
  if (!named(name)) throw Object.assign(new Error('会话名支持 1 至 64 个英文字母、数字、下划线或短横线，probe- 为保留前缀。'), {httpCode:400})
}

export async function namedSessions(core){
  // Include the full directory if the kernel supports it: child tasks and
  // unrelated workbench roots otherwise crowd out older named conversations.
  // Never treat the kernel's trash records as published sessions.
  const {sessions}=await core.call('session.list',{workspaceId:'agent',...(core.sessionActions?{limit:5000,includeDeleted:true}:{limit:100})})
  return sessions.filter(s=>!s.deleted&&s.workspaceId==='agent'&&s.id.startsWith('agent-')&&
    named(s.id.slice(6))&&!s.parentSessionId&&!s.ownerTaskId&&core.workbench?.inbox?.visible(s.id.slice(6))!==false)
}

export async function conversations(core, action, name, busy, target, run, shared=false, state,desktop=false,before) {
  if (action === 'list') {
    return { sessions:(await namedSessions(core))
      .map(s => ({ name:s.id.slice(6), updated:s.updatedAt })) }
  }
  if (action !== 'history') throw new Error('Unknown conversation action.')
  checkSession(name)
  const {visible,recovery}=await readSegment(core,name,target,shared&&!run&&core.sessionRecovery)
  const anchor=run?visible.findLastIndex(message=>message.turnId==='turn:'+run):-1
  if(run&&anchor<0)throw Error('找不到对应的会话记录。')
  const messages=anchor<0?visible:visible.slice(0,anchor+1)
  // Bound the serialized reply as well as the number of messages.
  const recent = []
  let budget = 2 * 1024 * 1024
  const segment=shared&&core.sessionActions&&core.workbench?.tasks.continuity.thread('agent-'+name)
  const split=segment&&segment.target==='agent-'+name
  const scope=desktop&&shared&&core.workbench?.draftScope(core,core.workbench.device,name)
  const project=({id,role,text,createdAt,unanswered,turnId,sourceTurnId,branchable})=>{
    const by=role==='assistant'?core.workbench?.experts?.attribution(target,sourceTurnId||turnId,!!sourceTurnId)||'':''
    return {role, text:by+(text.length > 100000 ? text.slice(0,100000) + '…' : text), at:createdAt,...(unanswered?{unanswered}:{}),
      ...(scope&&id?core.workbench.replies.project(scope,target,id,turnId,role):{}),
      ...(split&&role==='assistant'&&branchable===true&&id?{branchId:id}:{})}
  }
  const status={busy:busy.has(name),...(recovery?{recovery:projectRecovery(recovery,{busy:busy.has(name),...state?.(),target})}:{})}
  if(scope){
    const commands=core.workbench.inbox.desktopCommands(name,target,core.workbench.device)
    return {...desktopPage(messages,commands,scope,target,before,project),...status}
  }
  for (const m of messages.reverse()) {
    const item=project(m)
    budget -= Buffer.byteLength(JSON.stringify(item))
    if (budget < 0 || recent.length === 100) break
    recent.push(item)
  }
  return {messages:recent.reverse(),truncated:messages.length > recent.length,...status}
}

export async function readSegment(core,name,target,includeRecovery=false){
  checkSession(name)
  const binding=core.workbench?.scope(name)
  const workspaceId=binding?.workspace??'agent'
  const sessionId = target ?? 'agent-' + name
  let result
  try { result = await core.call('session.get', {workspaceId, sessionId,...(includeRecovery?{includeRecovery:true}:{})}) }
  catch (e) {
    if (/^session\.get failed \((SESSION_NOT_FOUND|NOT_FOUND|-32004)\)\.$/.test(e.message)) return {visible:[]}
    throw e
  }
  const {session, messages} = result
  if ((binding && (session.agentUid??null)!==binding.uid) || session.id !== sessionId || session.workspaceId !== workspaceId || (session.parentSessionId && (!target||target==='agent-'+name||!target.startsWith('agent-'+name+'-rot-'))) || session.ownerTaskId) {
    throw new Error('Conversation unavailable.')
  }
  // Project legacy retries too. Never collapse two completed turns, work runs,
  // or binary attachments whose equal names need not mean equal bytes.
  const visible = messages.filter((m,i) => {
    if(!['user','assistant'].includes(m.role)||typeof m.text!=='string'||!m.text.trim())return false
    const next=messages[i+1]
    return !(m.role==='user'&&m.unanswered&&next?.role==='user'&&
      next.turnId?.startsWith('turn:run-')&&next.turnId!==m.turnId&&next.text===m.text&&
      !/\n\[(图片|视频|文档|音频)附件 /.test(m.text))
  })
  return {visible,parent:session.parentSessionId,...(session.deleted?{deleted:true}:{}),
    ...(session.settings?.privateTopic===true?{privateTopic:true}:{}),...(includeRecovery?{recovery:result.recovery}:{})}
}
