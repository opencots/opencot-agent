import {request} from '../src/ipc.mjs'
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { setTimeout as wait } from 'node:timers/promises'
import { sandbox } from './fixture.mjs'

const entry = process.env.TEST_AGENT_CLI ? pathToFileURL(process.env.TEST_AGENT_CLI) : new URL('../src/cli.mjs', import.meta.url)
const { serve } = await import(new URL('service.mjs', entry))
const token = '77:fixture-telegram-only'
const owner = { id: 42, is_bot: false }

function respond(data, prompt) {
  const current = data.messages.slice(data.messages.findLastIndex(m => m.role === 'user'))
  if(prompt.includes('local-request')&&!current.some(m=>m.role==='tool'))
    return {role:'assistant',tool_calls:[{index:0,id:'file',type:'function',function:{
      name:'work_create',arguments:JSON.stringify({path:prompt.includes('second')?'second.md':'one.md',content:'ok'})}}]}
  const file = prompt.match(/make-(\w+)/)?.[1]
  if (file && !current.some(m => m.role === 'tool')) {
    return { role: 'assistant', tool_calls: [{ index: 0, id: 'provider-reuses-this-id', type: 'function',
      function: { name: 'create_file', arguments: JSON.stringify({ filePath: file + '.txt', content: 'approved ' + file }) } }] }
  }
  return { role: 'assistant', content: file ? 'finished ' + file : prompt.includes('alpha') ? 'reply A' : 'reply B' }
}

async function setup(t, ttl = 30) {
  const { home, run, calls, init } = await sandbox(t, respond)
  await run(init)
  const bind = ['telegram', 'bind', '--owner', '42', '--bot', '77', '--approval-ttl', String(ttl)]
  const result = await run(bind)
  assert.equal(result.owner, 42)
  assert.match(await run(bind, { fail: true }), /Already bound/)
  const updates = [], sent = [], attempts = [], offsets = []
  const bot = { id: 77, is_bot: true, fail: null }
  function add(mid, text, extra = {}) {
    updates.push({ update_id: 100 + updates.length, message: { message_id: mid, text, from: owner,
      chat: { type: 'private', id: 42 }, date: Math.floor(Date.now() / 1000), ...extra } })
  }
  async function transport(url, init) {
    assert.equal(init.redirect, 'error')
    assert.ok(url.startsWith('https://api.telegram.org/bot' + token + '/'))
    const body = JSON.parse(init.body)
    const ok = result => Response.json({ ok: true, result })
    switch (url.split('/').at(-1)) {
      case 'answerCallbackQuery': return ok(true)
      case 'getMe': return ok(bot)
      case 'getUpdates':
        offsets.push(body.offset)
        return ok(updates.filter(x => x.update_id >= (body.offset ?? 0)))
      case 'sendMessage':
        attempts.push(body)
        assert.equal(body.chat_id, 42)
        if (bot.fail) throw Object.assign(new Error('simulated failure'), { cause: { code: bot.fail } })
        sent.push(body)
        return ok({ message_id: 700 + sent.length, chat: { id: 42 } })
      default: throw new Error('unexpected request')
    }
  }
  let service
  async function start() {
    const ready = Promise.withResolvers()
    process.env.OPENCOT_AGENT_TELEGRAM_TOKEN = token
    service = serve(home, ready.resolve, transport)
    await Promise.race([ready.promise, service])
  }
  async function stop() {
    await run(['stop'])
    await service
  }
  async function until(check, seconds = 12) {
    for (let i = 0; i < 20 * seconds; i++) {
      const result = check()
      if (result) return result
      await wait(50)
    }
    assert.fail(JSON.stringify({ status: await run(['status']), tools: calls[0]?.tools, prompts: calls.length,
      sent: sent.map(m => m.text), tries: attempts.length, offset: offsets.at(-1) }))
  }
  const delivered = text => until(() => sent.find(m => m.text.includes(text)))
  return { updates, add, calls, bot, start, stop, until, home, sent, delivered, attempts, run, offsets, init }
}

test('Telegram owner buttons and quoted replies require the bound sender and the exact delivered message',async t=>{
  const {updates,add,sent,home,start,stop,delivered,until}=await setup(t)
  await start()
  try{
    add(1,'谁是你的主人')
    await delivered('这个实例的主人')
    await request(home,'work',{action:'policy',session:'main',options:{nickname:'',mode:'files',channel:'telegram',confirm:true}})
    const run=prompt=>request(home,'chat',{session:'pet',prompt,execute:true})
    const first=run('local-request')
    first.catch(()=>{})
    const msg=await delivered('one.md')
    const button=msg.reply_markup.inline_keyboard[0][0]
    const parent={message_id:701+sent.indexOf(msg),from:{id:77,is_bot:true},chat:{type:'private',id:42},date:Math.floor(Date.now()/1000)}
    const push=(from,message)=>updates.push({update_id:100+updates.length,callback_query:{id:'button',from,data:button.callback_data,message}})
    push({id:43,is_bot:false},parent)
    push(owner,{...parent,message_id:999})
    add(2,'同意',{reply_to_message:{...parent,message_id:900}})
    await delivered('审批未转交')
    assert.equal((await request(home,'work',{action:'inbox'})).pending.length,1)
    push(owner,parent)
    assert.equal((await first).execution.state,'completed')
    const second=run('local-request second')
    second.catch(()=>{})
    const next=await until(()=>sent.find(s=>s.text.includes('second.md')))
    add(3,'同意',{reply_to_message:{...parent,message_id:701+sent.indexOf(next)},forward_date:1})
    add(4,'拒绝',{reply_to_message:{...parent,message_id:701+sent.indexOf(next)}})
    await delivered('已拒绝本次操作')
    const refusal=await second
    assert.equal(refusal.execution.state,'denied')
    assert.match(refusal.reply,/已拒绝/)
    const log=await request(home,'work',{action:'inbox'})
    assert.equal(log.recent[0].state,'denied')
  }finally{await stop()}
})

test('Telegram project relay verifies the owner and returns only the authorized status without model calls',async t=>{
  const {add,calls,start,stop,delivered,run,sent}=await setup(t)
  await start()
  try{
    const input=x=>({input:JSON.stringify(x)})
    const p=await run(['project','create','--confirm'],input({name:'准备演示',note:'本机记录'}))
    const g=await run(['project','grant',p.id,'--confirm'],input({...p.choices[0],revision:p.revision,excerpt:'指定的交接摘要'}))
    add(1,'/project 准备演示',{from:{id:43,is_bot:false}})
    add(2,'/project 准备演示',{chat:{id:42,type:'group'}})
    add(3,'/project 准备演示')
    const reply=await delivered('指定的交接摘要')
    assert.doesNotMatch(reply.text,/本机记录/)
    assert.equal(sent.length,1)
    await run(['project','revoke',p.id,'--confirm'],input({grant:g.grants[0].id}))
    add(4,'项目进度 准备演示')
    await delivered('没有唯一匹配')
    assert.equal(calls.length,0)
  }finally{await stop()}
})

test('only the bound owner can select the Telegram chat model, in FIFO order',async t=>{
  const {add,calls,start,stop,until,run,init,sent}=await setup(t)
  await run(['models','add','sol','--model','gpt-6.2-sol','--base-url',init[2],'--auth','none'])
  add(1,'切换到 sol',{from:{id:43,is_bot:false}})
  add(2,'alpha')
  add(3,'给我切换一个模型')
  add(4,'beta')
  add(5,'/model current')
  await start()
  try {
    await until(()=>sent.length>=4)
    assert.match(sent[1].text,/已切换到 sol/)
    assert.match(sent[3].text,/gpt-6.2-sol/)
    assert.deepEqual(calls.map(c=>c.model),['test-model','gpt-6.2-sol'])
    await run(['chat','another thread'])
    assert.equal(calls.at(-1).model,'test-model')
  } finally { await stop() }
})

test('authenticated private intake, deduplication, ordered replies and durable send retry', async t => {
  const { add, calls, bot, start, stop, home, until, attempts, sent, run, offsets } = await setup(t)
  bot.id = 999
  add(1, 'I am the owner', { from: { id: 33, is_bot: false } })
  add(2, 'group', { chat: { id: 42, type: 'group' } })
  add(3, 'forward', { forward_origin: {} })
  add(4, 'bot', { from: { id: 42, is_bot: true } })
  add(5, 'old', { date: 1 })
  await start()
  await wait(250)
  assert.equal(offsets.length, 0)
  bot.id = 77
  await until(() => offsets.includes(105))
  assert.equal(calls.length, 0)
  assert.equal(sent.length, 0)
  assert.match(await run(['telegram', 'unbind'], { fail: true }), /busy/)
  bot.fail = 'ENOTFOUND'
  add(6, 'alpha')
  add(6, 'alpha')
  add(7, 'beta')
  await until(() => attempts.length && calls.length >= 2)
  await stop()
  bot.fail = null
  await start()
  await until(() => sent.length === 2)
  assert.deepEqual(sent.map(m => [m.reply_parameters.message_id, m.text]), [[6, 'reply A'], [7, 'reply B']])
  assert.equal(calls.length, 2)
  assert.ok(!calls.some(c => JSON.stringify(c).includes('I am the owner')))
  assert.equal((await run(['telegram', 'queue'])).outgoing, 0)
  await stop()
  for (const name of ['config.json', 'telegram.sqlite', 'runtime.sqlite']) {
    assert.ok(!(await readFile(join(home, name))).includes(Buffer.from(token)))
  }
})

test('remote creation needs an exact single-use approval from the owner', async t => {
  const { add, start, home, sent, delivered, until, calls } = await setup(t)
  await start()
  add(1, 'make-proof')
  const first = await delivered('/approve ')
  assert.ok(calls[0].tools.includes('create_file'))
  assert.match(first.text, /proof\.txt/)
  assert.match(first.text, /approved proof/)
  const code = first.text.match(/\/approve (\w+)/)[1]
  const path = join(home, 'workspace', 'proof.txt')
  await assert.rejects(readFile(path), { code: 'ENOENT' })
  add(2, '/approve ' + code, { from: { id: 11, is_bot: false } })
  add(3, '/approve invalid')
  await delivered('编号不匹配')
  add(30, '/pending')
  await until(() => sent.filter(m => m.text.includes('/approve ' + code)).length === 2)
  await assert.rejects(readFile(path), { code: 'ENOENT' })
  add(4, '/approve ' + code)
  await delivered('finished proof')
  assert.equal(await readFile(path, 'utf8'), 'approved proof')
  add(5, '/approve ' + code)
  await until(() => sent.filter(m => m.text.includes('编号不匹配')).length === 2)
  add(6, 'make-refused')
  const refuse = await until(() => sent.find(m => m.text.includes('refused.txt')))
  assert.ok(!refuse.text.includes(code))
  add(7, '/deny ' + refuse.text.match(/\/deny (\w+)/)[1])
  await delivered('已拒绝')
  await assert.rejects(readFile(join(home, 'workspace', 'refused.txt')), { code: 'ENOENT' })
})

test('restarting with a pending approval never grants it and resumes the next queued turn', async t => {
  const { add, start, stop, home, delivered, calls, run } = await setup(t)
  await start()
  add(1, 'make-restart')
  add(2, 'beta')
  const pending = await delivered('/approve ')
  assert.equal((await run(['telegram', 'queue'])).incoming, 2)
  await stop()
  await start()
  add(3, pending.text.match(/\/approve \w+/)[0])
  await delivered('编号不匹配')
  await delivered('interrupted')
  await delivered('reply B')
  assert.equal(calls.length, 2)
  await assert.rejects(readFile(join(home, 'workspace', 'restart.txt')), { code: 'ENOENT' })
})

test('a file that appears while awaiting approval is never overwritten', async t => {
  const { add, start, home, delivered } = await setup(t)
  await start()
  add(1, 'make-protected')
  const prompt = await delivered('/approve ')
  const file = join(home, 'workspace', 'protected.txt')
  await writeFile(file, 'local change')
  add(2, prompt.text.match(/\/approve \w+/)[0])
  await delivered('操作失败')
  assert.equal(await readFile(file, 'utf8'), 'local change')
})

test('expiry cancels the run, releases the FIFO and rejects a late approval', async t => {
  const { add, start, home, delivered } = await setup(t, 5)
  await start()
  add(1, 'make-expired')
  add(2, 'beta')
  const first = await delivered('/approve ')
  await delivered('审批超时')
  await delivered('reply B')
  add(3, first.text.match(/\/approve \w+/)[0])
  await delivered('编号不匹配')
  await assert.rejects(readFile(join(home, 'workspace', 'expired.txt')), { code: 'ENOENT' })
})

test('lost delivery ACK needs explicit local retry without replaying the model', async t => {
  const { add, bot, start, attempts, calls, sent, run, until } = await setup(t)
  bot.fail = 'ECONNRESET'
  await start()
  add(1, 'alpha')
  await until(() => attempts.length)
  const queue = await run(['telegram', 'queue'])
  assert.equal(queue.review[0].state, 'uncertain')
  bot.fail = null
  await wait(1300)
  assert.equal(attempts.length, 1)
  await run(['telegram', 'retry', String(queue.review[0].id)])
  await until(() => sent.length === 1)
  assert.equal(calls.length, 1)
})

test('only the bound owner can schedule. Proactive replies have no reply target and a stable delivery receipt', async t => {
  const { add, start, stop, sent, run, delivered, calls, bot, attempts, until } = await setup(t)
  await start()
  add(1, '/track forged', { from: { id: 9, is_bot: false } })
  add(2, '/daily 09:00 Asia/Shanghai check')
  add(2, '/daily 09:00 Asia/Shanghai check')
  await delivered('09:00:00 Asia/Shanghai')
  const list = (await run(['task', 'list'])).tasks
  assert.equal(list.length, 1)
  const id = list[0].id
  add(3, '/pause ' + id)
  await delivered('paused')
  add(4, '/resume ' + id)
  await delivered('active')
  await run(['task', 'run', id])
  const proactive = await delivered('reply B')
  assert.equal(proactive.reply_parameters, undefined)
  assert.equal(proactive.chat_id, 42)
  assert.equal((await run(['task', 'show', id])).last.delivery, 'sent')
  await run(['task', 'run', id])
  await until(() => calls.length === 2)
  await wait(1200)
  assert.equal(sent.filter(x => x.text.includes('reply B')).length, 1)
  assert.equal((await run(['task', 'show', id])).last.delivery, 'unchanged')
  bot.fail = 'ENOTFOUND'
  const reminder = await run(['task', 'add', '--notify', 'always', '--message', 'local-reminder'])
  await until(() => attempts.some(a => a.text.includes('local-reminder')))
  await stop()
  bot.fail = null
  await start()
  await delivered('local-reminder')
  assert.equal((await run(['task', 'show', reminder.id])).last.delivery, 'sent')
  assert.equal(calls.length, 2)
  await stop()
  await run(['telegram', 'unbind'])
  await run(['telegram', 'bind', '--owner', '42', '--bot', '77'])
  await start()
  assert.equal((await run(['task', 'show', id])).state, 'blocked')
  assert.match(await run(['task', 'run', id], { fail: true }), /profile changed/)
})

test('owner notes stay within the Telegram binding and reach the model as context', async t => {
  const { add, start, delivered, calls, run } = await setup(t)
  await start()
  await run(['memory', 'add', 'Lemon secret label LOCAL_ONLY'])
  add(1, '/remember Lemon secret label REMOTE_ONLY')
  await delivered('已记住')
  add(2, '/recall Lemon')
  await delivered('REMOTE_ONLY')
  assert.equal((await run(['memory', 'list', '--telegram'])).items.length, 1)
  add(3, 'Lemon')
  await delivered('reply B')
  const messages = JSON.stringify(calls.at(-1).messages)
  assert.match(messages, /REMOTE_ONLY/)
  assert.doesNotMatch(messages, /LOCAL_ONLY/)
  assert.doesNotMatch(JSON.stringify(await run(['memory', 'list'])), /REMOTE_ONLY/)
})
