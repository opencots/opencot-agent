// SPDX-License-Identifier: MIT
import { statfs, readFile } from 'node:fs/promises'
import { join } from 'node:path'
import { save } from './profile.mjs'
import { request } from './ipc.mjs'

export function evaluate(snapshot, { pingMs, freeBytes, backupFailed, updateFailed, now = Date.now() }) {
  const { telegram, scheduler } = snapshot
  const reasons = []
  if (snapshot.state !== 'ready') reasons.push(snapshot.state)
  else if (pingMs == null) reasons.push('kernel-unreachable')
  const unavailable = reasons.length > 0
  if (pingMs > 2000) reasons.push('kernel-slow')
  if (scheduler?.work?.stale) reasons.push('work-stale')
  if (scheduler?.dispatch?.stale) reasons.push('dispatch-stale')
  if (scheduler?.error) reasons.push('scheduler-error')
  if (scheduler?.memory?.error) reasons.push('memory-error')
  if (scheduler?.next && scheduler.next < now - 120000) reasons.push('task-overdue')
  if (snapshot.plugins?.some(x=>['offline','blocked'].includes(x.state))) reasons.push('plugin-offline')
  if (snapshot.plugins?.some(x=>x.review)) reasons.push('deliveries-to-review')
  if (telegram) {
    if (!telegram.verified || Object.keys(telegram.errors).length) reasons.push('telegram-error')
    if (telegram.verified && now - (telegram.lastPoll ?? Date.parse(snapshot.since)) > 120000) reasons.push('telegram-stale')
    if (telegram.review.length) reasons.push('deliveries-to-review')
    if (telegram.incoming + telegram.outgoing >= 100) reasons.push('queue-backlog')
  }
  if (freeBytes == null || freeBytes < 256 * 1024 * 1024) reasons.push(freeBytes == null ? 'disk-unavailable' : 'low-disk')
  if (backupFailed) reasons.push('backup-failed')
  if (updateFailed) reasons.push('update-failed')
  return {
    at: new Date(now).toISOString(), status: unavailable ? 'down' : reasons.length ? 'degraded' : 'healthy',
    reasons, version: snapshot.version, pingMs, restarts: snapshot.restarts,
    uptimeSec: snapshot.since ? Math.max(0, Math.floor((now - Date.parse(snapshot.since)) / 1000)) : 0,
    workerRss: process.memoryUsage().rss, freeBytes, chats: snapshot.active, tasks: scheduler?.active,
    nextTask: scheduler?.next, telegram: telegram && { incoming: telegram.incoming, outgoing: telegram.outgoing,
      approvals: telegram.waiting, review: telegram.review.length, lastPoll: telegram.lastPoll },
  }
}

export async function history(home) {
  const data = await readFile(join(home, 'health.json'), 'utf8').catch(e => { if (e.code !== 'ENOENT') throw e })
  if (!data) return []
  const list = JSON.parse(data)
  if (!Array.isArray(list)) throw new Error('Invalid health history.')
  return list
}

export function monitor(home, snapshot, core, failures) {
  let timer, pending, closed = false
  async function measure() {
    const started = performance.now()
    let pingMs = null
    try {
      const ping = await core()?.call('transport.ping', {}, 4000)
      if (ping?.protocolVersion === 2) pingMs = Math.round(performance.now() - started)
    } catch {}
    const usage = await statfs(home).catch(() => null)
    const report = evaluate(snapshot(), { ...failures(), pingMs, freeBytes: usage && usage.bavail * usage.bsize })
    if (!closed) {
      const out = await history(home).catch(() => [])
      const prev = out.at(-1)
      if (!prev || prev.status !== report.status || String(prev.reasons) !== String(report.reasons) ||
          prev.restarts !== report.restarts || Date.now() - Date.parse(prev.at) >= 29000) {
        await save(join(home, 'health.json'), [...out.slice(-287), report]).catch(() => {
          report.reasons.push('history-write-failed')
          if (report.status === 'healthy') report.status = 'degraded'
        })
      }
    }
    return report
  }
  function sample() {
    pending ??= measure().finally(() => { pending = null })
    return pending
  }
  const tick = () => { if (!closed) sample().catch(() => {}) }
  timer = setInterval(tick, 30000)
  tick()
  return { sample, tick, async close() { closed = true; clearInterval(timer); await pending?.catch(() => {}) } }
}

export async function health(home) {
  try { return await request(home, 'health') }
  catch (e) {
    return { at: new Date().toISOString(), status: 'down',
      reasons: [['ENOENT', 'ECONNREFUSED'].includes(e.code) ? 'stopped' : 'unreachable'] }
  }
}
