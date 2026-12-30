// SPDX-License-Identifier: MIT
import { createHash } from 'node:crypto'
import { execFile } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { readFile, realpath } from 'node:fs/promises'
import { join } from 'node:path'
import { setTimeout as wait } from 'node:timers/promises'
import { load, lockHome, version, routeId, checkKey, fallbackSource } from './profile.mjs'
import { joinOrStart, status, request } from './ipc.mjs'
import { inspectService, guardedRestart } from './service-preflight.mjs'

const executable = fileURLToPath(new URL('../runtime/opencot-service.exe', import.meta.url))
const hash = input => createHash('sha256').update(input).digest('hex')
const actions = ['install', 'status', 'preflight', 'start', 'stop', 'restart', 'enable', 'disable', 'uninstall', 'refresh', 'logs']

export function profileId(config) {
  return hash(JSON.stringify([routeId(config), config.workspace, config.telegram ?? null]))
}

export function credentials(config, env) {
  if (config.desktop) throw Error('Windows 服务不能使用桌面 DEV 登录，请先切换主模型。')
  const backup=fallbackSource(config)
  const fallbackKey=backup?.auth==='stored'?env.OPENCOT_AGENT_FALLBACK_API_KEY?.trim():undefined
  if (backup?.auth==='stored') {
    if (!fallbackKey) throw new Error('Set OPENCOT_AGENT_FALLBACK_API_KEY for the service backup model.')
    checkKey(backup,fallbackKey)
  }
  const needsKey=['stored','env'].includes(config.auth)
  const key = needsKey ? env.OPENCOT_AGENT_API_KEY?.trim() : undefined
  const token = config.telegram ? env.OPENCOT_AGENT_TELEGRAM_TOKEN?.trim() : undefined
  if (needsKey && (!key || /[\r\n]/.test(key) || key.length > 16384)) {
    throw new Error('Set OPENCOT_AGENT_API_KEY for the service account, including for user-stored keys.')
  }
  if (needsKey) checkKey(config,key)
  if (config.telegram && (!/^[1-9][0-9]*:[a-zA-Z0-9_-]+$/.test(token || '') ||
      token.split(':')[0] !== String(config.telegram.botId))) {
    throw new Error('Set OPENCOT_AGENT_TELEGRAM_TOKEN for the bound bot.')
  }
  return { profile: profileId(config), key, token, ...(fallbackKey?{fallbackKey}:{}) }
}

export function deploymentName(home) {
  return 'OpenCoTAgent-' + hash(home.toLowerCase()).slice(0, 20)
}

async function native(home, action, payload) {
  const data = { Name: deploymentName(home), Home: home, Node: process.execPath, Version: version }
  if (payload) data.Payload = Buffer.from(JSON.stringify(payload)).toString('base64')
  const env = { ...process.env }
  delete env.OPENCOT_AGENT_API_KEY
  delete env.OPENCOT_AGENT_FALLBACK_API_KEY
  delete env.OPENCOT_AGENT_TELEGRAM_TOKEN
  return new Promise((resolve, reject) => {
    const child = execFile(executable, [action], { windowsHide: true, timeout: 75000, env }, (err, stdout, stderr) => {
      if (err) return reject(new Error(err.code === 'ENOENT' ? 'Service host missing. Rebuild or reinstall.' :
        stderr.trim() || 'Windows service control failed. Check service status.'))
      try { resolve(JSON.parse(stdout)) } catch { reject(new Error('Invalid Windows service response.')) }
    })
    child.stdin.on('error', () => {}) // execFile reports missing binaries and early exits.
    child.stdin.end(JSON.stringify(data))
  })
}

// Only creates or inspects the fixed "instances" boundary under a user-owned root.
export async function protectInstances(home) {
  if (process.platform !== 'win32') return
  if (process.arch !== 'x64') throw new Error('Named instances require Windows x64.')
  await native(await canonical(home),'profiles')
}

async function canonical(home) {
  return realpath(home).catch(e => { if (e.code === 'ENOENT') return home; throw e })
}

export async function registration(home) {
  if (process.platform !== 'win32' || process.arch !== 'x64') return { installed: false }
  return native(await canonical(home), 'status')
}

// The caller holds lockHome. Never read the interactive user's vault or
// inherit credentials from the console's environment after changing routes.
// The native host validates the deployment, holds the SCM mutex and atomically
// replaces the encrypted service copy only while the service is stopped.
export async function refreshModelCredentials(home, payload) {
  await native(await canonical(home), 'refresh', payload)
}

async function events(home) {
  const log = await readFile(join(home, 'service.log'), 'utf8').catch(e => {
    if (e.code === 'ENOENT') return ''
    throw e
  })
  return log.trim().split(/\r?\n/).filter(Boolean).slice(-50)
}

export async function manage(home, action) {
  if (!actions.includes(action)) throw new Error('Unknown service action. See --help.')
  home = await canonical(home)
  if(action==='preflight'||action==='restart'){
    const name=deploymentName(home)
    const registered=await registration(home)
    const current=await status(home).catch(()=>({state:'unreachable'}))
    let lock='held'
    if(current.state==='stopped'){
      try{
        const release=await lockHome(home)
        release()
        lock='free'
      }catch(e){if(e.message.includes('Interrupted restore'))lock='recovery'}
    }
    const plan=inspectService(name,registered,current,lock)
    if(action==='preflight')return plan
    return guardedRestart(plan,async()=>{
      const result=await request(home,'service-prepare',{id:current.pid,since:current.since,name})
      if(result?.state!=='stopping')throw Error('原实例未确认暂停接收工作。')
    },
      ()=>invoke(home,'restart'))
  }
  if (process.platform !== 'win32' || process.arch !== 'x64') throw new Error('Service management requires Windows x64.')
  if (action === 'logs') return { events: await events(home) }
  if (action === 'install' || action === 'refresh') {
    await load(home)
    const unlock = await lockHome(home)
    try {
      const payload = credentials(await load(home), process.env)
      if (action === 'install') await (await import('./runtime-publish.mjs')).seedService(home)
      const registration = await native(home, action, payload)
      if (action === 'refresh') return registration
    } finally { unlock() }
    action = 'start'
  }
  if (action === 'start') {
    const agent = await joinOrStart(home, async () => {
      const installed = await registration(home)
      if (!installed.installed) throw Error('Windows service not installed.')
      if (installed.state === 'stopped') {
        const {promoteStopped} = await import('./runtime-launcher.mjs')
        await promoteStopped(home, deploymentName(home))
      }
      return (await invoke(home, action)).agent
    })
    const registered = await registration(home)
    if (!registered.installed || agent.service?.name !== registered.name)
      throw Error('The running instance is not the registered Windows service.')
    return {...registered, agent}
  }
  return invoke(home, action)
}

async function invoke(home, action) {
  const registered = await native(home, action)
  if (action === 'start' || action === 'restart') {
    for (let n = 0; n < 180; n++) {
      const current = await status(home).catch(() => null)
      if (current?.service?.name === registered.name && current.state === 'ready') {
        return { ...registered, agent: current }
      }
      if (n % 8 === 7 && (await native(home, 'status')).state === 'stopped') break
      await wait(250)
    }
    throw new Error('Service did not become ready. Check service logs. After a profile change, stop and run service refresh.')
  }
  if (action === 'status') {
    const agent = await status(home).catch(() => ({ state: 'unreachable' }))
    return { ...registered, agent, lastEvent: (await events(home)).at(-1) }
  }
  return registered
}
