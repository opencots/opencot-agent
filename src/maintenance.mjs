// SPDX-License-Identifier: MIT
import { createHash, randomUUID } from 'node:crypto'
import { homedir } from 'node:os'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { lstat, mkdir, readFile, readdir, realpath, rename, rm, unlink, writeFile } from 'node:fs/promises'
import { lockHome, save, version } from './profile.mjs'
import { createBackup, dailyBackup, restoreBackup } from './backup.mjs'
import { artifactPath, compare, extract, fetchRelease, latest, unpack } from './release.mjs'

const day = 86400000
const read = async (file, fallback) => {
  try { return JSON.parse(await readFile(file, 'utf8')) }
  catch (e) { if (e.code === 'ENOENT') return fallback; throw e }
}

export function idle(state) {
  return state.state === 'ready' && !state.active && !state.scheduler?.active &&
    !state.telegram?.incoming && !state.telegram?.outgoing && !state.telegram?.waiting
}

export class Maintenance {
  constructor(home, cache, source = { latest, fetchRelease }) {
    this.home = home
    this.cache = cache
    this.source = source
    this.file = join(cache, 'state.json')
    this.policy = join(home, 'backup-policy.json')
  }

  async init() {
    const info = await lstat(this.cache).catch(e => { if (e.code !== 'ENOENT') throw e })
    if (info && !info.isDirectory()) throw new Error('Invalid update cache.')
    if (info) {
      for (const file of await readdir(this.cache)) {
        if (/^run-[a-z0-9]{6}$/i.test(file) || /^\d+\.\d+\.\d+-[0-9a-f]{64}\.tgz\.[0-9a-f-]{36}\.tmp$/.test(file)) {
          await rm(join(this.cache, file), { recursive: true, force: true }).catch(() => {})
        }
      }
    }
    this.state = await read(this.file, { auto: false })
    this.backups = await read(this.policy, { auto: false })
    if (this.state.trial) await this.revert()
    if (this.state.active && compare(this.state.active.version, version) <= 0) {
      await this.persist({ active: null, previous: null })
    } else if (this.state.previous && compare(this.state.previous.version, version) < 0) {
      await this.persist({ previous: { version } })
    }
  }

  get current() { return this.state.active?.version ?? version }
  get failures() { return { backupFailed: !!this.backups.failed, updateFailed: !!this.state.failed } }
  summary() {
    const s = this.state
    return { launcher: version, current: this.current, auto: s.auto, latest: s.latest, checked: s.checked,
      previous: s.previous?.version, blocked: s.blocked, failed: s.failed, last: s.last, busy: !!this.pending }
  }

  async persist(patch) {
    const next = { ...this.state, ...patch }
    await mkdir(this.cache, { recursive: true, mode: 0o700 })
    if (!(await lstat(this.cache)).isDirectory()) throw new Error('Invalid update cache.')
    await save(this.file, next)
    this.state = next
  }

  async backup(action) {
    if (action === 'status') return this.backups
    let result
    const next = { ...this.backups }
    if (action === 'enable' || action === 'disable') next.auto = action === 'enable'
    else if (action === 'create' || action === 'daily') {
      if (!this.canSwitch()) throw new Error('Agent is busy. Retry the backup when idle.')
      this.copying = true
      try {
        await this.drain()
        if (!this.canSwitch()) throw new Error('Agent is busy. Retry the backup when idle.')
        result = action === 'daily' ? await dailyBackup(this.home, this.current)
          : await createBackup(this.home, 'manual', undefined, this.current)
        next.last = result.id
        if (action === 'daily') next.daily = Date.now()
        next.failed = null
      } catch (e) {
        next.failed = Date.now()
        await save(this.policy, next)
        this.backups = next
        throw e
      } finally { this.copying = false }
    } else throw new Error('Invalid backup action.')
    await save(this.policy, next)
    this.backups = next
    return result ?? next
  }

  async update(action) {
    if (action === 'status') return this.summary()
    if (process.platform !== 'win32' || process.arch !== 'x64') throw new Error('Updates require Windows x64.')
    if (['enable', 'disable'].includes(action)) {
      await this.persist({ auto: action === 'enable', ...(action === 'enable' ? { checked: null } : {}) })
      return this.summary()
    }
    if (!['check', 'apply', 'auto', 'rollback'].includes(action)) throw new Error('Invalid update action.')
    let next
    if (action === 'rollback') {
      next = this.state.previous
      if (!next || compare(next.version, this.current) >= 0) throw new Error('No earlier runtime is available.')
      if (next.digest) unpack(await readFile(artifactPath(this.cache, next)), next)
    } else {
      if (action !== 'check' && !this.canSwitch()) throw new Error('Agent is busy. Retry the update when idle.')
      try {
        const info = await this.source.latest(this.abort.signal)
        const newer = compare(info.version, this.current) > 0
        await this.persist({ latest: info.version, checked: Date.now(), failed: this.state.blocked ? this.state.failed : null })
        if (!newer || action === 'check' || (action === 'auto' && info.version === this.state.blocked)) {
          return { ...this.summary(), available: newer }
        }
        const bytes = await this.source.fetchRelease(info, this.abort.signal)
        next = { version: info.version, digest: info.bundle.digest }
        unpack(bytes, next)
        const dest = artifactPath(this.cache, next)
        const temp = dest + '.' + randomUUID() + '.tmp'
        try {
          await writeFile(temp, bytes, { flag: 'wx', mode: 0o600 })
          await rename(temp, dest)
        } finally { await unlink(temp).catch(() => {}) }
      } catch {
        if (!this.abort.signal.aborted) await this.persist({ failed: 'download-or-validation', checked: Date.now() })
        throw new Error('Release request or verification failed. Current runtime retained.')
      }
    }
    if (this.abort.signal.aborted || !this.canSwitch()) throw new Error('Agent is busy. Update deferred.')
    this.switchTo = next
    this.rotate()
    return { switching: next.version }
  }

  command(method, action) {
    if (action === 'status') return method === 'update' ? this.summary() : this.backups
    if (method === 'update' && action === 'auto') throw new Error('Use update apply.')
    if (this.pending || this.switchTo) throw new Error('Maintenance already in progress.')
    if (method === 'backup' && action === 'daily' && !this.backups.auto) throw new Error('Daily backup disabled.')
    this.pending = (method === 'update' ? this.update(action) : this.backup(action))
      .finally(() => { this.pending = null })
    return this.pending
  }

  begin(canSwitch, rotate, drain) {
    this.canSwitch = canSwitch
    this.rotate = rotate
    this.drain = drain
    this.abort = new AbortController()
    const tick = async () => {
      if (this.pending || this.switchTo || !canSwitch()) return
      if (this.backups.auto && Date.now() - (this.backups.daily || 0) >= day &&
          Date.now() - (this.backups.failed || 0) > 3600000) {
        await this.command('backup', 'daily').catch(() => {})
      }
      if (this.state.auto && !this.abort.signal.aborted && canSwitch() &&
          Date.now() - (this.state.checked || 0) >= (this.state.failed ? 3600000 : day)) {
        this.pending = this.update('auto').finally(() => { this.pending = null })
        await this.pending.catch(() => {})
      }
    }
    this.timer = setInterval(tick, 60000)
    this.first = setTimeout(tick, 3000)
  }

  async close() {
    clearTimeout(this.first)
    clearInterval(this.timer)
    this.abort?.abort()
    await this.pending?.catch(() => {})
  }

  // Only switch after all handles and queues are closed. A crash before
  // ready leaves a trial record so the next process restores the old data.
  async prepare() {
    const candidate = this.switchTo
    this.switchTo = undefined
    try {
      const snapshot = await createBackup(this.home, 'upgrade', undefined, this.current)
      await this.persist({ trial: { candidate, snapshot: snapshot.id } })
    } catch {
      await this.persist({ failed: 'preflight-backup', blocked: candidate.version })
    }
  }

  async commit() {
    const trial = this.state.trial
    if (!trial) return
    const prev = this.state.active ?? { version }
    const rollback = compare(trial.candidate.version, prev.version) < 0
    await this.persist({ active: trial.candidate.digest ? trial.candidate : null,
      previous: rollback ? null : prev, trial: null, failed: null, blocked: rollback ? prev.version : null,
      auto: rollback ? false : this.state.auto, last: { at: Date.now(), from: prev.version,
        to: trial.candidate.version, result: rollback ? 'rolled-back' : 'installed', backup: trial.snapshot } })
    const keep = new Set([this.state.active, this.state.previous].filter(x => x?.digest)
      .map(x => artifactPath(this.cache, x)))
    for (const file of await readdir(this.cache).catch(() => [])) {
      if (/^\d+\.\d+\.\d+-[a-f0-9]{64}\.tgz$/.test(file) && !keep.has(join(this.cache, file))) {
        await unlink(join(this.cache, file)).catch(() => {})
      }
    }
  }

  async revert() {
    const { candidate, snapshot } = this.state.trial
    await restoreBackup(this.home, snapshot, { trial: true })
    await this.persist({ trial: null, blocked: candidate.version, failed: 'startup-rolled-back',
      last: { at: Date.now(), from: candidate.version, to: this.current, result: 'restored', backup: snapshot } })
  }
}

// A fixed launcher owns credentials, the lock and the update policy throughout
// a switch. Neither the globally installed CLI nor the SCM executable is replaced.
export async function supervise(home, report, host, options = {}) {
  const canonical = await realpath(home).catch(e => {
    if (e.code === 'ENOENT') throw new Error('No profile here. Run opencot-agent init first.')
    throw e
  })
  const root = options.cache ?? (host ? join(process.cwd(), 'updates') :
    join(process.env.LOCALAPPDATA || homedir(), 'OpenCoTAgent', createHash('sha256').update(canonical).digest('hex')))
  const unlock = await lockHome(home)
  const ops = new Maintenance(home, root, options.source)
  const secrets = { key: process.env.OPENCOT_AGENT_API_KEY?.trim(), token: process.env.OPENCOT_AGENT_TELEGRAM_TOKEN?.trim() }
  delete process.env.OPENCOT_AGENT_API_KEY
  delete process.env.OPENCOT_AGENT_TELEGRAM_TOKEN
  let reported = false
  try {
    await ops.init()
    while (!host?.signal.aborted) {
      let path
      try {
        const ref = ops.state.trial?.candidate ?? ops.state.active
        if (ref?.digest) path = await extract(root, ref)
        const runtime = path ? await import(pathToFileURL(join(path, 'src', 'service.mjs'))) : await import('./service.mjs')
        await runtime.serve(home, async ready => {
          if (ready.version !== (ref?.version ?? version)) throw new Error('Runtime version mismatch.')
          await ops.commit()
          if (!reported) { reported = true; report(ready) }
        }, undefined, host, { ops, secrets })
        if (!ops.switchTo || host?.signal.aborted) break
        await ops.prepare()
      } catch (e) {
        if (!ops.state.trial) throw e
        await ops.revert()
      } finally {
        if (path) await rm(path, { recursive: true, force: true }).catch(() => {})
      }
    }
  } finally { unlock() }
}
