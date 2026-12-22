// SPDX-License-Identifier: MIT
import { createHash } from 'node:crypto'
import { execFile } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { readFile, realpath } from 'node:fs/promises'
import { join } from 'node:path'
import { setTimeout as wait } from 'node:timers/promises'
import { load, lockHome, version, routeId, checkKey, fallbackSource } from './profile.mjs'
import { status } from './ipc.mjs'

const executable = fileURLToPath(new URL('../runtime/opencot-service.exe', import.meta.url))
const hash = input => createHash('sha256').update(input).digest('hex')
const actions = ['install', 'status', 'start', 'stop', 'restart', 'enable', 'disable', 'uninstall', 'refresh', 'logs']

export function profileId(config) {
  return hash(JSON.stringify([routeId(config), config.workspace, config.telegram ?? null]))
}

export function credentials(config, env) {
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

async function events(home) {
  const log = await readFile(join(home, 'service.log'), 'utf8').catch(e => {
    if (e.code === 'ENOENT') return ''
    throw e
  })
  return log.trim().split(/\r?\n/).filter(Boolean).slice(-50)
}

export async function manage(home, action) {
  if (!actions.includes(action)) throw new Error('Unknown service action. See --help.')
  if (process.platform !== 'win32' || process.arch !== 'x64') throw new Error('Service management requires Windows x64.')
  home = await canonical(home)
  if (action === 'logs') return { events: await events(home) }
  if (action === 'install' || action === 'refresh') {
    await load(home)
    const unlock = await lockHome(home)
    try {
      const payload = credentials(await load(home), process.env)
      const registration = await native(home, action, payload)
      if (action === 'refresh') return registration
    } finally { unlock() }
    action = 'start'
  }
  const registration = await native(home, action)
  if (action === 'start' || action === 'restart') {
    for (let n = 0; n < 180; n++) {
      const current = await status(home).catch(() => null)
      if (current?.service?.name === registration.name && current.state === 'ready') {
        return { ...registration, agent: current }
      }
      if (n % 8 === 7 && (await native(home, 'status')).state === 'stopped') break
      await wait(250)
    }
    throw new Error('Service did not become ready. Check service logs. After a profile change, stop and run service refresh.')
  }
  if (action === 'status') {
    const agent = await status(home).catch(() => ({ state: 'unreachable' }))
    return { ...registration, agent, lastEvent: (await events(home)).at(-1) }
  }
  return registration
}
