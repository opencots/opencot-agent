import { fork } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { setTimeout as wait } from 'node:timers/promises'
import { Core, chat } from './core.mjs'
import { lockHome, load, version } from './profile.mjs'
import { listen, status } from './ipc.mjs'
import { openTelegram } from './telegram.mjs'
import { openTasks } from './tasks.mjs'
import { profileId } from './windows.mjs'

export async function serve(home, report, transport, host) {
  let config = await load(home)
  const unlock = await lockHome(home)
  try { config = await load(home) }
  catch (e) { unlock(); throw e }
  if (host && host.credentials.profile !== profileId(config)) {
    unlock()
    host.event('profile-changed')
    throw new Error('Refresh service credentials for the changed profile.')
  }
  // User-scoped DPAPI credentials stay untouched. The virtual account
  // registers its own transient endpoint using the protected service copy.
  if (host && config.auth === 'stored') config = { ...config, auth: 'env', providerId: config.providerId + '-svc' }
  const key = host ? host.credentials.key : config.auth === 'env' ? process.env.OPENCOT_AGENT_API_KEY?.trim() : undefined
  const token = host ? host.credentials.token : process.env.OPENCOT_AGENT_TELEGRAM_TOKEN?.trim()
  delete process.env.OPENCOT_AGENT_TELEGRAM_TOKEN
  delete process.env.OPENCOT_AGENT_API_KEY
  let core, timer, watchdog, closeIpc, telegram, tasks, shuttingDown = false
  let state = 'starting', lastError, restarts = 0, failures = 0, since
  const busy = new Set()
  const snapshot = () => ({
    state, home, version, pid: process.pid, kernelPid: core?.child.pid ?? null,
    service: host?.info,
    restarts, since, lastError, active: busy.size,
    workspace: config.workspace, model: config.model, auth: config.auth,
    telegram: telegram?.snapshot(),
    scheduler: tasks?.snapshot(),
  })

  function crashed(instance, reason) {
    if (shuttingDown || core !== instance) return
    if (since && Date.now() - Date.parse(since) > 60_000) failures = 0
    since = undefined
    core = undefined
    state = 'recovering'
    host?.event('kernel-recovering')
    lastError = reason
    timer = setTimeout(async () => {
      restarts++
      try { await launch() }
      catch (e) { if (core) crashed(core, e.message) }
    }, Math.min(30_000, 500 * 2 ** Math.min(failures++, 6)))
  }

  async function launch() {
    const child = core = new Core(home, config, crashed)
    try {
      await child.bootstrap(key)
      if (shuttingDown || core !== child) throw new Error('Service stopped during startup.')
      state = 'ready'
      if (restarts) host?.event('kernel-ready')
      lastError = undefined
      since = new Date().toISOString()
    } catch (e) {
      await child.close()
      throw e
    }
  }

  let finish
  const stopped = new Promise(resolve => { finish = resolve })
  async function shutdown() {
    if (shuttingDown) return
    shuttingDown = true
    state = 'stopping'
    clearTimeout(timer)
    clearInterval(watchdog)
    host?.signal.removeEventListener('abort', shutdown)
    process.off('SIGTERM', shutdown)
    process.off('SIGINT', shutdown)
    try {
      await telegram?.close()
      telegram = undefined
      await tasks?.close()
      tasks = undefined
      await core?.close()
      await closeIpc?.()
    } finally {
      unlock()
      finish()
    }
  }

  const handle = async ({ method, session, prompt, id, action, text, options }) => {
    if (method === 'status') return snapshot()
    if (method === 'stop') {
      if (host) throw new Error('Use opencot-agent service stop for a Windows service.')
      if (busy.size) throw new Error('A turn is running. Wait for it to finish before stopping.')
      state = 'stopping'
      setTimeout(shutdown, 50)
      return { state }
    }
    if (state !== 'ready' || !core) throw new Error('Service is ' + state + '.')
    if (method === 'telegram.retry' && telegram) return telegram.retry(id)
    if (method === 'task') return tasks.command(action, text, options)
    if (method === 'memory') {
      if (options.telegram && !config.telegram) throw new Error('No Telegram binding.')
      return tasks.memory.command(core, action, text, options.tz, Boolean(options.telegram))
    }
    if (method === 'doctor') {
      const ping = await core.call('transport.ping', {}, 5000)
      return { ...snapshot(), protocol: ping.protocolVersion, provider: 'registered' }
    }
    if (method !== 'chat') throw new Error('Unknown action.')
    if (typeof session !== 'string' || !/^[a-zA-Z0-9_-]{1,64}$/.test(session)) throw new Error('Invalid session name.')
    if (typeof prompt !== 'string' || !prompt.trim() || Buffer.byteLength(prompt) > 100_000) {
      throw new Error('Provide a nonempty prompt of at most 100000 bytes.')
    }
    if (busy.has(session)) throw new Error('This session is already running. Wait or choose another --session.')
    busy.add(session)
    try { return await chat(core, session, prompt) }
    finally { busy.delete(session) }
  }
  try {
    await launch()
    const current = () => state === 'ready' && closeIpc ? core : null
    tasks = await openTasks(home, config, current, () => telegram)
    if (config.telegram) {
      // Fail before contacting Telegram if an older P0 runtime is installed.
      const check = await core.call('telegram.inspect', {})
      if (check.authorized !== false) throw new Error('Telegram owner verification unavailable.')
      telegram = await openTelegram(home, config.telegram, token, current, transport, tasks)
    }
    closeIpc = await listen(home, handle, host?.listening)
    if (host?.signal.aborted) return
    host?.signal.addEventListener('abort', shutdown, { once: true })
    watchdog = monitorKernel(current, host?.event)
    tasks.start()
    process.once('SIGTERM', shutdown)
    process.once('SIGINT', shutdown)
    report(snapshot())
    await stopped
  } finally {
    await shutdown()
  }
}

export function monitorKernel(current, event, interval = 10000, timeout = 5000) {
  let previous, pending = false, misses = 0
  return setInterval(async () => {
    const child = current()
    if (!child || pending) return
    if (previous !== child) { previous = child; misses = 0 }
    pending = true
    try {
      await child.call('transport.ping', {}, timeout)
      misses = 0
    } catch {
      if (++misses >= 3 && current() === child) {
        event?.('kernel-timeout')
        child.child.kill()
        misses = 0
      }
    } finally { pending = false }
  }, interval)
}

export async function start(home) {
  const existing = await status(home)
  if (existing.state !== 'stopped') return existing
  return new Promise((resolve, reject) => {
    const child = fork(fileURLToPath(new URL('./daemon.mjs', import.meta.url)), [home], {
      detached: true, windowsHide: true, stdio: ['ignore', 'ignore', 'ignore', 'ipc'],
      execArgv: [], env: process.env,
    })
    const timer = setTimeout(() => {
      child.kill()
      reject(new Error('Service startup timed out. Try start --foreground.'))
    }, 45_000)
    child.once('error', e => { clearTimeout(timer); reject(e) })
    child.once('exit', () => {
      clearTimeout(timer)
      reject(new Error('Service exited before becoming ready. Try start --foreground.'))
    })
    child.once('message', packet => {
      clearTimeout(timer)
      child.unref()
      if (child.connected) child.disconnect()
      if (packet.error) reject(new Error(packet.error))
      else resolve(packet.ready)
    })
  })
}

export async function waitForStop(home) {
  for (let n = 0; n < 100; n++) {
    await wait(100)
    if ((await status(home)).state === 'stopped') return { state: 'stopped', home }
  }
  throw new Error('Service did not stop in time.')
}
