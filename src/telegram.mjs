import {ownerReply} from './owner-reply.mjs'
import { setTimeout as wait } from 'node:timers/promises'
import { answer, prepareSession, selectModel } from './core.mjs'
import { mailbox } from './mailbox.mjs'
import { botApi, DeliveryError } from './bot-api.mjs'
import { recall } from './memory.mjs'

function approvalText(a) {
  const args = JSON.stringify(a.arguments).replace(/[\u202a-\u202e\u2066-\u2069]/g,
    c => '\\u' + c.charCodeAt(0).toString(16))
  return ['请求一次性审批 · ' + a.tool, '以下是待执行的参数，请核对路径和完整内容。', args,
    '截止 ' + new Date(a.expires).toISOString(), '/approve ' + a.code, '/deny ' + a.code].join('\n')
}

export async function openTelegram(home, binding, token, current, transport, tasks, chatModels) {
  const api = botApi(token, transport)
  const box = await mailbox(home, binding)
  const controller = new AbortController()
  const { signal } = controller
  let verified = false
  let lastPoll = null
  const errors = {}
  const source = row => ({ botId: binding.botId, message: JSON.parse(row.message) })

  async function poll() {
    if (!verified) {
      const me = await api('getMe', {}, signal)
      if (!me?.is_bot || me.id !== binding.botId) throw new DeliveryError('Telegram bot ID mismatch.')
      verified = true
    }
    if (!current()) return
    const updates = await api('getUpdates', {
      offset: box.offset(), limit: 50, timeout: 25, allowed_updates: ['message','callback_query'],
    }, signal)
    if (!Array.isArray(updates)) throw new DeliveryError('Invalid Telegram update list.')
    for (const update of updates) {
      const core = current()
      if (signal.aborted || !core) return
      const { update_id: id, message } = update
      if (!Number.isSafeInteger(id) || id < 0) throw new DeliveryError('Invalid Telegram update ID.')
      if(update.callback_query){
        const {from,data,message:parent,id:callbackId}=update.callback_query
        let result
        // Callback data is untrusted. Validate the clicker through the same
        // binding as a DM, then require the original bot message receipt.
        if(parent?.from?.id===binding.botId&&parent.from.is_bot===true&&ownerReply(data)?.code){
          const click={...parent,text:data,from}
          const check=await core.call('telegram.inspect',{botId:binding.botId,message:click})
          if(current()!==core||signal.aborted)return
          if(check.authorized)result=tasks?.ownerWork?.answer(binding.id,'telegram',data,parent.message_id)
        }
        box.receive(id,null,null)
        if(result)await api('answerCallbackQuery',{callback_query_id:callbackId,text:result},signal).catch(()=>{})
        continue
      }
      let identity
      if (typeof message?.text === 'string') {
        identity = await core.call('telegram.inspect', { botId: binding.botId, message })
        if (current() !== core || signal.aborted) return
      }
      // Include rejected updates in the offset, never store their contents.
      // Retain only the fields needed for re-authorization, not names/profile data.
      const envelope = identity?.authorized ? {
        ...(message.reply_to_message?{quoted:message.reply_to_message.from?.id===binding.botId&&Number.isSafeInteger(message.reply_to_message.message_id)
          ?message.reply_to_message.message_id:'unrelated'}:{}),
        date: message.date, message_id: message.message_id, text: message.text,
        from: { id: message.from.id, is_bot: message.from.is_bot },
        chat: { id: message.chat.id, type: message.chat.type },
      } : null
      box.receive(id, envelope, identity)
    }
    lastPoll = Date.now()
  }

  async function send() {
    if (!verified || !current()) return
    const row = box.take(dispatch => tasks?.pushPolicy(dispatch) ?? 'cancel')
    if (!row) return
    if(!tasks?.dispatch)return deliver(row)
    const desc={source:'telegram-out',channel:'telegram-out',lane:binding.id,
      key:[binding.id,row.id],priority:row.code?0:row.mid>0?1:3,state:'sending',cancellable:false}
    await tasks.dispatch.run(desc,async ticket=>{
      try{
        // A queued approval or timed push can expire while waiting for a slot.
        const live=box.get('SELECT state,expires FROM outbox WHERE binding=? AND id=?',row.id)
        if(live?.state!=='sending')return
        if((live.expires&&live.expires<=Date.now())||
          (row.code&&!box.get("SELECT 1 FROM inbox WHERE binding=? AND code=? AND state='waiting'",row.code)))return box.failed(row,'expired')
        if(signal.aborted||!current()||(row.dispatch&&tasks.pushPolicy(row.dispatch)!=='send')){
          return box.failed(row,'queued')
        }
        ticket.mark('sending')
        await deliver(row)
      } finally {
        ticket.mark(box.get('SELECT state FROM outbox WHERE binding=? AND id=?',row.id).state)
      }
    })
  }

  async function deliver(row) {
    try {
      const code=row.dispatch?.startsWith('approval-')&&row.body.match(/\n\/approve ([0-9a-f-]{36})\n拒绝请回复\n\/deny \1$/)?.[1]
      const reply = await api('sendMessage', {
        ...(code?{reply_markup:{inline_keyboard:[[{text:'仅本次允许',callback_data:'/approve '+code},{text:'拒绝',callback_data:'/deny '+code}]]}}:{}),
        chat_id: row.destination, text: row.body, link_preview_options: { is_disabled: true },
        ...(row.mid > 0 ? { reply_parameters: { message_id: row.mid, allow_sending_without_reply: true } } : {}),
      }, signal)
      if (!Number.isSafeInteger(reply?.message_id) || reply.message_id <= 0 ||
        reply.chat?.id !== row.destination) throw new DeliveryError('Missing delivery confirmation.')
      box.delivered(row, reply.message_id)
    } catch (e) {
      box.failed(row, e.state || 'uncertain', e.retryMs)
      throw e
    }
  }

  async function control(core, cmd) {
    const decision = JSON.parse(cmd.message)
    const command = decision.text.trim()
    if(ownerReply(command,decision.quoted)){
      const owner=await core.call('telegram.inspect',source(cmd))
      if(!owner.authorized||owner.sessionId!==cmd.session||owner.runId!==cmd.run||current()!==core)
        return box.run("UPDATE inbox SET state='done' WHERE binding=? AND id=?",cmd.id)
      return box.finish(cmd,tasks?.ownerWork?.answer(binding.id,'telegram',command,decision.quoted)||'没有匹配的审批。')
    }
    const active = box.next()
    const waiting = active?.state === 'waiting' && active.expires > Date.now()
    if (command === '/pending') {
      if (!waiting) return box.finish(cmd, '当前没有待审批操作。')
      const pending = await core.call('telegram.pending', source(active))
      if (pending.approval?.code === active.code) {
        return box.transaction(() => {
          box.enqueue(cmd.mid, approvalText(pending.approval), pending.approval)
          box.run("UPDATE inbox SET state='done' WHERE binding=? AND id=?", cmd.id)
        })
      }
      return box.finish(cmd, '当前没有待审批操作。')
    }
    if (!/^\/(approve|deny)\b/.test(command)) {
      let reply
      try {
        reply = await tasks?.telegram(command, cmd.mid)
      } catch {
        reply = '指令未成功，请检查任务编号、时间、时区或记忆内容。用 /help 查看格式。'
      }
      return box.finish(cmd, reply || [
        '直接发文本开始对话。审批用 /pending、/approve 编号、/deny 编号。',
        '/track 任务描述',
        '/daily 09:00 Asia/Shanghai 每日任务描述',
        '/remind 2030-01-01T09:00:00+08:00 提醒内容',
        '/tasks 列表，/task 编号 查看结果',
        '/pause、/resume、/run、/cancel 后接任务编号',
        '/remember 内容，/recall 关键词',
      ].join('\n'))
    }
    if (!waiting || !['/approve ' + active.code, '/deny ' + active.code].includes(command)) {
      return box.finish(cmd, '审批编号不匹配、已处理或已过期。未执行本次指令。')
    }
    // A decision is never replayed after an ambiguous transport failure.
    box.run("UPDATE inbox SET state='deciding' WHERE binding=? AND id=?", cmd.id)
    let result
    try {
      result = await core.call('telegram.decide', { ...source(active), decision })
    } catch {
      return box.finish(cmd, '审批结果未确认，请检查任务和工作区。不会自动重复批准。')
    }
    if (result.status === 'failed') {
      box.finish(active, '操作失败，已停止任务，请核对工作区。')
      return box.finish(cmd, '未完成审批操作，不会自动重试。')
    }
    if (result.status === 'denied' || result.status === 'expired') {
      box.finish(active, result.status === 'denied' ? '已拒绝并取消任务。' : '审批超时，任务已取消。')
    } else if (result.status === 'approved') {
      box.transaction(() => {
        box.retire(active.code)
        box.run("UPDATE inbox SET state='running',code=NULL,expires=NULL WHERE binding=? AND id=?", active.id)
      })
    }
    box.finish(cmd, result.status === 'approved' ? '已批准本次操作。' :
      result.status === 'denied' ? '拒绝已生效。' : '审批编号不匹配、已处理或已过期。未执行本次指令。')
  }

  async function work() {
    const core = current()
    if (!core) return
    // Process control traffic even while the normal FIFO is waiting on approval.
    const cmd = box.next(true)
    const dispatch=tasks?.dispatch
    if (cmd) {
      if(!dispatch)await control(core,cmd)
      else await dispatch.run({source:'telegram',lane:'control-'+cmd.session,key:cmd.run,priority:0,cancellable:false},async ticket=>{
        if(current()!==core||signal.aborted)return
        const previous=box.next()
        await control(core,cmd)
        ticket.mark('done')
        if(previous?.state==='waiting'){
          const after=box.get('SELECT state FROM inbox WHERE binding=? AND id=?',previous.id)
          dispatch.mark(dispatch.note({source:'telegram',lane:previous.session,key:previous.run,cancellable:false}),after.state)
        }
      })
    }
    const row = box.next()
    if (!row || signal.aborted) return
    if(!dispatch)return processTurn(core,row)
    await dispatch.run({source:'telegram',lane:row.session,key:row.run,priority:2,state:row.state,cancellable:false},async ticket=>{
      if(current()!==core||signal.aborted)return
      await processTurn(core,row)
      ticket.mark(box.get('SELECT state FROM inbox WHERE binding=? AND id=?',row.id).state)
    })
  }
  async function processTurn(core,row) {
    if (row.state === 'queued') {
      if (!verified) return
      // Recheck the original owner envelope even for locally handled messages.
      // Keep these on the conversation FIFO so a switch never jumps a turn.
      const incoming=source(row)
      const owner=await core.call('telegram.inspect',incoming)
      if (!owner.authorized || owner.runId!==row.run || owner.sessionId!==row.session) {
        box.run("UPDATE inbox SET state='done' WHERE binding=? AND id=?",row.id)
        return
      }
      const folder=tasks?.folders?.prompt('telegram',row.session,incoming.message.text)
      if(folder)return box.finish(row,folder)
      if(!incoming.message.quoted&&!incoming.message.reply_to_message)tasks?.personal?.channelEvent(row.run,'telegram',incoming.message.text)
      const intro=tasks?.ownerWork?.desk.who(incoming.message.text)||(!incoming.message.quoted&&!incoming.message.reply_to_message&&tasks?.personal?.handle(incoming.message.text,row.session,'telegram'))
      if(intro)return box.finish(row,intro)
      const project=tasks?.dispatch?.projects?.inbound('telegram',binding.id,row.session,incoming.message.text,row.run)
      if(project){
        if(!project.dispatch)return box.finish(row,project.body)
        box.push(binding.id,project.dispatch,project.body)
        return box.finish(row,'')
      }
      const catalog=tasks?.plugins?.query(incoming.message.text)
      if(catalog)return box.finish(row,catalog)
      const response=await chatModels?.handle(core,row.session,incoming.message.text,row.run)
      if (response) return box.finish(row,response)
      let selected
      try { selected=await chatModels?.route(core,row.session) }
      catch { return box.finish(row,'会话模型不可用，请重新选择模型或发送“恢复默认模型”。') }
      await prepareSession(core, row.session, true)
      const { model, providerId } = await selectModel(core,selected)
      const injectedContext = [tasks?.dispatch?.handoff('telegram:'+binding.id),await recall(core, incoming.message.text, true),tasks?.continuity?.context('telegram:'+binding.id)].filter(Boolean).join('\n')||undefined
      const start = await core.call('telegram.start', { ...source(row), model, providerId, injectedContext })
      if (start.id !== row.run || start.sessionId !== row.session) throw new Error('Run mismatch.')
      box.db.prepare("UPDATE inbox SET state='running',started=? WHERE binding=? AND id=?")
        .run(start.createdAt || Date.now(), binding.id, row.id)
      return
    }
    const { status, sessionId } = await core.call('run.status', { runId: row.run })
    if (sessionId !== row.session) throw new Error('Session mismatch.')
    if (status === 'completed') {
      const reply = await answer(core, row.session, row.run).catch(e => {
        if (e.code === 'NO_TEXT') return '模型已结束本轮任务，没有返回文本。'
        throw e
      })
      tasks?.continuity?.capture('telegram:'+binding.id,source(row).message.text)
      return box.finish(row, reply)
    }
    if (['cancelled', 'interrupted', 'failed'].includes(status)) {
      return box.finish(row, '任务未完成（' + status + '）。如有需要请重新发送。')
    }
    const cancel = async reason => {
      await core.call('run.cancel', { runId: row.run })
      box.finish(row, reason)
    }
    if (Date.now() - row.started > 900000 || status === 'waiting_question') {
      return cancel('任务超时或需要额外输入，已取消。')
    }
    if (status !== 'waiting_approval') return
    const pending = await core.call('telegram.pending', source(row))
    if (pending.status === 'expired') return box.finish(row, '审批超时，任务已取消。')
    if (pending.status !== 'pending') return
    const text = approvalText(pending.approval)
    if (text.length > 3900) return cancel('审批内容过长，无法完整展示，已取消。')
    box.waitForApproval(row, pending.approval, text)
  }

  async function loop(name, action, interval) {
    let failures = 0
    while (!signal.aborted) {
      let delay = interval
      try {
        await action()
        failures = 0
        delete errors[name]
      } catch (e) {
        if (signal.aborted) return
        errors[name] = e instanceof DeliveryError ? e.message : 'Channel processing error'
        delay = Math.max(e.retryMs || 0, Math.min(30000, 500 * 2 ** Math.min(failures++, 6)))
      }
      await wait(delay, undefined, { signal }).catch(() => {})
    }
  }

  const loops = [loop('poll', poll, 100), loop('work', work, 200), loop('send', send, 250)]
  return {
    mailbox:box,
    snapshot: () => ({ bot: binding.botId, owner: binding.ownerId, verified, lastPoll,
      errors: { ...errors }, ...box.stats() }),
    retry: id => box.retry(id),
    push: (binding, dispatch, text) => box.push(binding, dispatch, text),
    receipt: dispatch => box.receipt(dispatch),
    delivery: dispatch => box.delivery(dispatch),
    async close() {
      controller.abort()
      await Promise.allSettled(loops)
      box.close()
    },
  }
}
