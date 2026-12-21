// SPDX-License-Identifier: MIT
// Foreground local client. The HTTP process never owns the profile lock for
// the lifetime of the console, so it can manage a stopped or recovering agent.
import { createServer } from 'node:http'
import { randomBytes, timingSafeEqual } from 'node:crypto'
import { once } from 'node:events'
import { isAbsolute, join } from 'node:path'
import { lstat, readFile, realpath } from 'node:fs/promises'
import { Core } from './core.mjs'
import { request, status } from './ipc.mjs'
import { load, initialize, revision, version } from './profile.mjs'
import { start, waitForStop } from './service.mjs'
import { manage, registration } from './windows.mjs'
import { health, history } from './health.mjs'
import { listBackups, verifyBackup } from './backup.mjs'
import { localZone } from './time.mjs'

const assets = new Map([['/', ['index.html', 'text/html']], ['/app.js', ['app.js', 'text/javascript']],
  ['/theme.css', ['theme.css', 'text/css']]])
const token = () => randomBytes(32).toString('hex')
const valid = (expected, supplied) => expected && /^Bearer [a-f0-9]{64}$/.test(supplied) &&
  timingSafeEqual(Buffer.from('Bearer ' + expected), Buffer.from(supplied))
const headers = {
  'Content-Security-Policy': "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'; object-src 'none'",
  'Cache-Control': 'no-store', 'Referrer-Policy': 'no-referrer', 'X-Content-Type-Options': 'nosniff',
  'X-Frame-Options': 'DENY', 'Cross-Origin-Resource-Policy': 'same-origin',
  'Cross-Origin-Opener-Policy': 'same-origin', 'Permissions-Policy': 'camera=(), microphone=(), geolocation=()',
}

function requireInput(condition, message = '参数无效，请刷新后重试。', code = 400) {
  if (!condition) throw Object.assign(new Error(message), { httpCode: code })
}
const record = x => !!x && typeof x === 'object' && !Array.isArray(x)
const allow = (obj, keys) => requireInput(record(obj) && Object.keys(obj).every(k => keys.includes(k)))
function text(value, limit, required = false) {
  requireInput(typeof value === 'string' && value.length <= limit && !value.includes('\0') && (!required || value.trim()))
  return value.trim()
}

async function profile(home) {
  const exists = await lstat(join(home, 'config.json')).catch(e => { if (e.code !== 'ENOENT') throw e })
  return exists ? load(home) : null
}

async function configure(home, body) {
  allow(body, ['revision', 'baseUrl', 'model', 'workspace', 'auth', 'key'])
  const current = await profile(home)
  requireInput(!current?.telegram, '请先在命令行解除 Telegram 绑定。')
  requireInput((await status(home)).state === 'stopped', '请先停止实例再修改模型配置。', 409)
  requireInput(!current || !(await registration(home)).installed, '请先在命令行卸载此实例的 Windows 服务。', 409)
  requireInput(body.revision === (current && revision(current)), '配置已变化，请刷新后重试。', 409)
  const auth = body.auth
  requireInput(['env', 'none', 'stored'].includes(auth))
  const key = text(body.key ?? '', 16384)
  requireInput(auth === 'stored' ? process.platform === 'win32' && key && !/[\r\n]/.test(key) : !key,
    '请检查认证方式和密钥。')
  const workspace = text(body.workspace ?? '', 2048)
  if (workspace) {
    requireInput(isAbsolute(workspace) && !/^[\\/]{2}/.test(workspace), '工作区需使用已有的本机绝对路径。')
    await realpath(workspace)
  }
  const baseUrl = text(body.baseUrl, 2048, true)
  requireInput(URL.canParse(baseUrl), '请填写完整的模型服务地址。')
  const flags = { force: !!current, model: text(body.model, 256, true), 'base-url': baseUrl,
    workspace, auth, 'key-stdin': auth === 'stored' }
  await initialize(home, flags, async config => {
    const core = new Core(home, config)
    try { await core.bootstrap(key) } finally { await core.close() }
  }, body.revision)
  return { saved: true }
}

function taskPayload(body) {
  allow(body, ['action', 'id', 'options', 'prompt', 'revision'])
  const { action, id } = body
  requireInput(['show', 'history', 'add', 'edit', 'run', 'cancel', 'pause', 'resume'].includes(action))
  if (action !== 'add') requireInput(typeof id === 'string' && /^[a-f0-9]{12}$/.test(id))
  if (!['add', 'edit'].includes(action)) {
    allow(body, ['action', 'id'])
    return { action, text: id }
  }
  const options = {}
  allow(body.options, ['name', 'message', 'watch', 'every', 'cron', 'at', 'tz', 'missed', 'notify', 'quiet', 'limit'])
  for (const [key, value] of Object.entries(body.options)) {
    const clean = text(value, key === 'message' ? 3500 : key === 'watch' ? 500 : key === 'name' ? 70 : 128, true)
    options[key] = clean
  }
  const prompt = text(body.prompt ?? '', 8000)
  if (action === 'edit') {
    requireInput(typeof body.revision === 'string' && /^[a-f0-9]{64}$/.test(body.revision))
    Object.assign(options, { prompt, revision: body.revision })
  }
  return { action, options, text: action === 'add' ? prompt : id }
}

async function overview(home) {
  const [config, instance, samples] = await Promise.all([profile(home), status(home), history(home).catch(() => [])])
  const ready = instance.state === 'ready'
  const [now, tasks] = await Promise.all([
    health(home), ready ? request(home, 'task', { action: 'list' }) : { tasks: [] },
  ])
  const { state, version: runtime, pid, kernelPid, service, scheduler, since } = instance
  return {
    version, platform: process.platform, zone: localZone(), home, defaultWorkspace: join(home, 'workspace'),
    config: config && { model: config.model, baseUrl: config.baseUrl, workspace: config.workspace, auth: config.auth,
      bound: !!config.telegram, revision: revision(config) },
    instance: { state, version: runtime, pid, kernelPid, service: service?.name, since,
      memory: scheduler?.memory && { clock: scheduler.memory.clock, zone: scheduler.memory.zone, next: scheduler.memory.nextLocal } },
    now, samples, tasks: tasks.tasks,
  }
}

async function action(home, route, body, initial) {
  if (route === 'configure') return configure(home, body)
  if (route === 'task') return request(home, 'task', taskPayload(body))
  if (route === 'memory') {
    allow(body, ['clock', 'zone'])
    return request(home, 'memory', { action: 'schedule', text: text(body.clock, 5, true),
      options: { tz: text(body.zone, 100, true) } })
  }
  if (route === 'policies') {
    const [update, backup, backups] = await Promise.all([request(home, 'update', { action: 'status' }),
      request(home, 'backup', { action: 'status' }), listBackups(home)])
    return { update, backup, backups }
  }
  if (route === 'verify') {
    allow(body, ['id'])
    return { verified: (await verifyBackup(home, text(body.id, 36, true))).id }
  }
  if (route === 'backup' || route === 'update') {
    allow(body, ['action'])
    requireInput(['enable', 'disable', route === 'backup' ? 'create' : 'check'].includes(body.action))
    return request(home, route, { action: body.action })
  }
  if (route === 'power') {
    allow(body, ['action'])
    requireInput(['start', 'stop'].includes(body.action))
    const live = await status(home)
    if (body.action === 'stop') {
      requireInput(!live.active && !live.scheduler?.active && !live.telegram?.waiting, '有任务、对话或审批进行中，请稍后再停止。', 409)
      if (live.service) await manage(home, 'stop')
      else if (live.state !== 'stopped') {
        await request(home, 'stop')
        await waitForStop(home)
      }
    } else if (live.state === 'stopped') {
      if ((await registration(home)).installed) await manage(home, 'start')
      else {
        // An endpoint changed from the browser must never receive a key
        // inherited from the terminal for a previous provider.
        const config = await load(home)
        const env = { ...process.env }
        if (config.auth !== 'env' || config.providerId !== initial?.providerId) delete env.OPENCOT_AGENT_API_KEY
        if (!config.telegram || config.telegram.id !== initial?.telegram?.id) delete env.OPENCOT_AGENT_TELEGRAM_TOKEN
        await start(home, env)
      }
    }
    return { ok: true }
  }
  requireInput(false, '未知操作。', 404)
}

async function readBody(req) {
  const parts = []
  let n = 0
  for await (const chunk of req) {
    n += chunk.length
    requireInput(n <= 65536, '请求过大。', 413)
    parts.push(chunk)
  }
  let body
  try { body = JSON.parse(Buffer.concat(parts).toString('utf8')) } catch {}
  requireInput(record(body))
  return body
}

export async function openConsole(home, port = '0') {
  requireInput(/^\d{1,5}$/.test(port) && Number(port) <= 65535, 'Use --port 0 to 65535.')
  const initial = await profile(home).catch(() => null)
  let login = token(), session, expires = Date.now() + 600000, origin, writing = false
  const server = createServer({ requestTimeout: 15000, headersTimeout: 10000 }, async (req, res) => {
    const json = (code, value) => {
      res.writeHead(code, { ...headers, 'Content-Type': 'application/json; charset=utf-8' })
      res.end(JSON.stringify(value))
    }
    try {
      requireInput(req.headers.host === origin.slice(7), 'Invalid host', 403)
      if (req.method === 'GET' && assets.has(req.url)) {
        const [name, type] = assets.get(req.url)
        const file = await readFile(new URL('./web/' + name, import.meta.url))
        res.writeHead(200, { ...headers, 'Content-Type': type + '; charset=utf-8' })
        return res.end(file)
      }
      requireInput(req.method === 'POST' && /^\/api\/[a-z]+$/.test(req.url), 'Not found', 404)
      requireInput(req.headers.origin === origin && (!req.headers['sec-fetch-site'] ||
        req.headers['sec-fetch-site'] === 'same-origin'), 'Invalid origin', 403)
      requireInput(req.headers['content-type'] === 'application/json', 'Expected JSON', 415)
      const route = req.url.slice(5)
      const body = await readBody(req)
      requireInput(Date.now() < expires && valid(route === 'login' ? login : session, req.headers.authorization), '请使用终端生成的新链接。', 401)
      if (route === 'login') {
        login = null
        session = token()
        expires = Date.now() + 8 * 3600000
        return json(200, { session })
      }
      if (route === 'logout') { session = null; return json(200, { ok: true }) }
      if (route === 'overview') return json(200, await overview(home))
      if (route === 'instance') {
        const scm = await registration(home)
        return json(200, { installed: scm.installed, auto: scm.autoStart, state: scm.state })
      }
      const read = ['verify', 'policies'].includes(route) ||
        (route === 'task' && ['show', 'history'].includes(body.action))
      requireInput(read || !writing, '正在处理其他操作，请稍后再试。', 409)
      if (!read) writing = true
      try { json(200, await action(home, route, body, initial)) }
      finally { if (!read) writing = false }
    } catch (e) {
      if (res.destroyed || res.headersSent) return
      const message = e.code === 'ERR_INVALID_URL' ? '请检查模型服务地址。' :
        e.code === 'ENOENT' ? '实例未启动或找不到指定目录。' :
        e.code ? '无法完成操作，请检查实例状态和目录权限。' : e.message
      json(e.httpCode ?? 400, { error: message })
    }
  })
  server.listen(Number(port), '127.0.0.1')
  await once(server, 'listening')
  origin = 'http://127.0.0.1:' + server.address().port
  return { url: origin + '/#' + login, close() { session = login = null; server.close(); server.closeAllConnections() } }
}
