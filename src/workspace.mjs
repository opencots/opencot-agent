// SPDX-License-Identifier: MIT
// Only expose named CLI conversations. Telegram, scheduled work, probes,
// tool results, internal annotations and reasoning never cross this boundary.
const named = name => typeof name === 'string' && /^(?!probe-)[a-zA-Z0-9_-]{1,64}$/.test(name)
export function checkSession(name) {
  if (!named(name)) throw Object.assign(new Error('会话名支持 1 至 64 个英文字母、数字、下划线或短横线，probe- 为保留前缀。'), {httpCode:400})
}

export async function conversations(core, action, name, busy, target) {
  const workspaceId = 'agent'
  if (action === 'list') {
    const { sessions } = await core.call('session.list', { workspaceId, limit:100 })
    return { sessions:sessions.filter(s => s.workspaceId === workspaceId &&
      s.id.startsWith('agent-') && named(s.id.slice(6)) && !s.parentSessionId && !s.ownerTaskId)
      .map(s => ({ name:s.id.slice(6), updated:s.updatedAt })) }
  }
  if (action !== 'history') throw new Error('Unknown conversation action.')
  checkSession(name)
  const {visible}=await readSegment(core,name,target)
  // Bound the serialized reply as well as the number of messages.
  const recent = []
  let budget = 2 * 1024 * 1024
  for (const {role,text,createdAt,unanswered} of visible.reverse()) {
    const item = {role, text:text.length > 100000 ? text.slice(0,100000) + '…' : text, at:createdAt,...(unanswered?{unanswered}:{})}
    budget -= Buffer.byteLength(JSON.stringify(item))
    if (budget < 0 || recent.length === 100) break
    recent.push(item)
  }
  return {messages:recent.reverse(), busy:busy.has(name), truncated:visible.length > recent.length}
}

export async function readSegment(core,name,target){
  checkSession(name)
  const workspaceId='agent'
  const sessionId = target ?? 'agent-' + name
  let result
  try { result = await core.call('session.get', {workspaceId, sessionId}) }
  catch (e) {
    if (/^session\.get failed \((NOT_FOUND|-32004)\)\.$/.test(e.message)) return {visible:[]}
    throw e
  }
  const {session, messages} = result
  if (session.id !== sessionId || session.workspaceId !== workspaceId || (session.parentSessionId && (!target||target==='agent-'+name||!target.startsWith('agent-'+name+'-rot-'))) || session.ownerTaskId) {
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
  return {visible,parent:session.parentSessionId}
}
