// SPDX-License-Identifier: MIT
import { createHash, randomUUID } from 'node:crypto'
import { homedir } from 'node:os'
import { lstatSync } from 'node:fs'
import { DatabaseSync } from 'node:sqlite'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { lstat, mkdir, readFile, readdir, realpath, rename, rm, unlink, writeFile } from 'node:fs/promises'
import { lockHome, save, version } from './profile.mjs'
import { createBackup, dailyBackup, restoreBackup } from './backup.mjs'
import { artifactPath, compare, extract, fetchManifest, fetchRelease, fetchSignedRelease, latest, unpack } from './release.mjs'
import { catalog, configureStore, readRelease, stageRelease, storeRelease, verifiedRef } from './runtime-catalog.mjs'
import { installedFeed, mountRelease } from './runtime-repository.mjs'
import { allowed, choose, follows, mergeReleases, settings, strategy } from './runtime-policy.mjs'

const day = 86400000
const read = async (file, fallback) => {
  try { return JSON.parse(await readFile(file, 'utf8')) }
  catch (e) { if (e.code === 'ENOENT') return fallback; throw e }
}

export function idle(state) {
  return state.state === 'ready' && !state.active && !state.scheduler?.active &&
    !state.telegram?.incoming && !state.telegram?.outgoing && !state.telegram?.waiting
}

// 0.9.81 introduced durable handoffs and unconfirmed schedule receipts.
// Check actual pending data, so an idle profile with no new work can still
// roll back. A locked or unreadable database cannot establish compatibility.
function canResume(home, target) {
  const legacy=compare(target.version,'0.9.81')<0
  const projectLegacy=compare(target.version,'0.9.91')<0
  if(!projectLegacy)return true
  for (const [file, queries] of [
    ['runtime.sqlite', legacy?[
      ['session_active_work', 'pending=1'],
      ['job_runs', "finished_at IS NULL AND status IN ('pending','dispatching','needs_review')"],
    ]:[]],
    ['tasks.sqlite', [
      ...(legacy?[['occurrences', "state IN ('running','cancelling','needs_review')"]]:[]),
      // Older readers do not know project execution receipts or version-pinned chats.
      ['project_boards','1'],['board_calls','1'],['project_changes','1'],
      ['cot_bindings_v1','1'],['cot_sessions','1'],
    ]],
  ]) {
    const path = join(home,file)
    let db
    try {
      const stat = lstatSync(path,{throwIfNoEntry:false})
      if (!stat) continue
      if (!stat.isFile() || stat.nlink!==1) return false
      for(const suffix of ['-wal','-shm','-journal']){
        const side=lstatSync(path+suffix,{throwIfNoEntry:false})
        if(side&&(!side.isFile()||side.nlink!==1))return false
      }
      db = new DatabaseSync(path,{readOnly:true})
      db.exec('PRAGMA trusted_schema=OFF')
      const table = db.prepare("SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?")
      for (const [name,condition] of queries) {
        if (table.get(name) && db.prepare('SELECT 1 FROM '+name+' WHERE '+condition+' LIMIT 1').get()) return false
      }
    } catch { return false }
    finally { db?.close() }
  }
  return true
}

export class Maintenance {
  constructor(home, cache, source = { latest, fetchRelease }, feed) {
    this.feed = feed
    this.releases = []
    this.shared = new Set()
    this.conflicts = new Set()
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
    if (this.feed) {
      await this.refresh()
      // Keep the original executable payload available even when a later
      // desktop restart uses a newer launcher, including a pinned downgrade.
      if (!this.state.active) {
        const base = this.eligible.find(x => x.version === version)
        if (base) {
          // A damaged inbox must not prevent booting the installed copy.
          try { await this.persist({active: await this.stage(base)}) }
          catch { this.catalogError = true }
        }
      }
    } else if (this.state.active && compare(this.state.active.version, version) <= 0) {
      await this.persist({ active: null, previous: null })
    } else if (this.state.previous && compare(this.state.previous.version, version) < 0) {
      await this.persist({ previous: { version } })
    }
  }

  get current() { return this.state.active?.version ?? version }
  get failures() { return { backupFailed: !!this.backups.failed, updateFailed: !!this.state.failed } }
  get settings() { return settings(this.state, !!this.feed) }
  get eligible() { return this.releases.filter(ref => allowed(ref,this.current,this.state.active)&&this.canReadSessions(ref)) }
  canReadSessions(ref) {
    return (compare(ref.version,'0.9.65')>=0||!this.needsSessionActions?.()) &&
      (compare(ref.version,this.current)>=0 || canResume(this.home,ref))
  }
  get previous() {
    const ref = this.state.previous
    if(ref&&!this.canReadSessions(ref))return
    if (!ref || compare(ref.version,this.current) >= 0 || (!ref.digest && ref.version !== version)) return
    if (!allowed(ref,this.current,this.state.active,true))return
    if (this.feed && (this.conflicts.has(ref.version) || !allowed(ref,this.current,this.state.active,!ref.digest) ||
        ref.digest && !ref.signature)) return
    return ref
  }
  summary() {
    const s = this.state
    const {policy,online} = this.settings
    const auto = follows(policy)
    const eligible = this.eligible
    const latest = this.feed ? choose(eligible,policy)?.version : s.latest
    const available = !!latest && compare(latest,this.current) > 0
    const incompatible = this.releases.find(x => !eligible.includes(x))?.version ?? s.onlineIncompatible
    const switching = this.switchTo?.version ?? s.trial?.candidate?.version
    const resolution = switching ? 'switching' : s.queued ? 'queued' : s.failed ? 'blocked' :
      policy === 'pinned' ? 'pinned' : policy === 'manual' ? 'manual' :
      available ? 'available' : incompatible && compare(incompatible,this.current)>0 ? 'incompatible' : 'current'
    const previous=this.previous?.version
    const rollback={target:s.previous?.version??null,compatible:!!previous,
      reason:previous?null:!s.previous?'no-previous':!this.canReadSessions(s.previous)?'unreadable-data':'release-incompatible',
      data:'keep-current',projectFiles:'untouched'}
    return { launcher: version, current: this.current, policy, auto, follow:auto, online,rollback,
      health:this.runtimeHealth?.() ?? {status:'unverified'}, repository:this.repository ?? 'isolated',
      pinned:policy === 'pinned' ? s.queued ?? this.current : undefined,
      latest, available, checked:s.checked, onlineError:!!s.onlineError, resolution,
      ...(this.feed && {localLatest:latest, versions:eligible.map(x=>x.version), incompatible,
        queued:s.queued, switching, catalogError:this.catalogError}),
      previous, blocked:s.blocked, failed:s.failed, last:s.last, busy:!!this.pending }
  }

  async refresh() {
    const {dir,shared,key} = this.feed
    let failed = false
    const list = path => catalog(path,key).catch(() => { failed = true; return [] })
    const [primary,local] = await Promise.all([shared ? list(shared) : [],list(dir)])
    const {releases,conflicts} = mergeReleases(primary,local)
    this.shared = new Set(primary.map(x => x.digest))
    this.releases = releases
    this.conflicts = conflicts
    this.catalogError = failed || conflicts.size > 0
  }

  async stage(ref) {
    const dir = this.shared.has(ref.digest) ? this.feed.shared : this.feed.dir
    return stageRelease(dir, this.cache, ref, this.feed.key)
  }

  // A signed online release enters the same catalog as an installer.
  // The resolver below is the only code that schedules or switches it.
  async checkOnline() {
    const signal = this.abort.signal
    try {
      const info = await this.source.latest(signal,true)
      const manifest = await (this.source.fetchManifest ?? fetchManifest)(info,signal)
      const ref = verifiedRef(manifest,this.feed.key)
      if (ref.version !== info.version || ref.digest !== info.bundle.digest || this.conflicts.has(ref.version)) {
        throw Error('Invalid online release.')
      }
      const known = this.releases.find(x=>x.version === ref.version)
      if (known && (known.digest !== ref.digest || known.signature !== ref.signature)) throw Error('Version collision.')
      if (!known && compare(ref.version,this.current) > 0 && allowed(ref,this.current,this.state.active)) {
        const bytes = await (this.source.fetchSignedRelease ?? fetchSignedRelease)(info,signal)
        unpack(bytes,ref)
        await storeRelease(this.feed.dir,ref,bytes,this.feed.key)
        await this.refresh()
      }
      await this.persist({checked:Date.now(), onlineError:false,
        onlineIncompatible:allowed(ref,this.current,this.state.active) ? null : ref.version})
    } catch {
      if (!signal.aborted) await this.persist({checked:Date.now(), onlineError:true})
      throw Error('在线检查或签名验证失败，仍可使用本机版本。')
    }
  }

  async local(action) {
    if (!this.feed) throw Error('此启动器不支持随安装包更新。')
    const {policy,online} = this.settings
    if (action === 'local-online-disable' || action === 'local-online-enable') {
      const enabled = action === 'local-online-enable'
      await this.persist({...strategy(policy,enabled),checked:null,onlineError:false,onlineIncompatible:null})
      return this.summary()
    }
    await this.refresh()
    if (action === 'check' || action === 'auto') {
      await this.checkOnline()
      if (action === 'check') return this.summary()
    } else if (action === 'local-check') return this.summary()
    else if (action.startsWith('local-policy:') || ['enable','disable','local-enable','local-disable'].includes(action)) {
      const mode = action.startsWith('local-policy:') ? action.slice('local-policy:'.length) :
        action.endsWith('enable') ? 'recommended' : 'manual'
      await this.persist({...strategy(mode,online),queued:null,queuedDigest:null,queueKind:null,
        ...(follows(mode) && this.state.last?.result === 'rolled-back' && !this.state.failed && {blocked:null})})
    } else if (action === 'local-apply' || action === 'apply') {
      const latest = choose(this.eligible,policy)
      if (!latest || compare(latest.version,this.current) <= 0) throw Error('暂无更高的兼容版本。')
      await this.queue(latest,'once')
    } else if (action === 'local-rollback' || action === 'rollback' || action.startsWith('local-select:')) {
      const rollback = !action.startsWith('local-select:')
      const target = rollback ? this.previous :
        this.eligible.find(x => x.version === action.slice('local-select:'.length))
      if (!target) throw Error('该版本不可用或与当前数据不兼容。')
      await this.queue(target,rollback ? 'rollback' : 'pin',strategy('pinned',online))
    } else if (action !== 'local-poll') throw Error('Invalid update action.')

    const mode = this.settings.policy
    const latest = choose(this.eligible,mode)
    if (follows(mode) && (!this.state.queued || this.state.queueKind === 'follow') && latest &&
        compare(latest.version,this.state.queued ?? this.current) > 0 && latest.version !== this.state.blocked) {
      await this.queue(latest,'follow')
    }
    return this.tryQueued()
  }

  async queue(ref,kind,patch={}) {
    const same = ref.version === this.current
    await this.persist({...patch, queued:same ? null : ref.version, queueKind:same ? null : kind,
      queuedDigest:same ? null : ref.digest ?? null})
  }

  async tryQueued() {
    const {queued:target,queueKind,queuedDigest} = this.state
    if (!target || this.abort.signal.aborted || !this.canSwitch()) return this.summary()
    // A newer launcher can be installed while the instance is stopped.
    // Discard satisfied requests; only an explicit pin/rollback may go back.
    const direction = compare(target,this.current)
    const explicit = queueKind === 'pin' || queueKind === 'rollback' ||
      (!queueKind && this.state.follow === false && this.previous?.version === target)
    if (!direction || direction < 0 && !explicit) {
      await this.persist({queued:null,queuedDigest:null,queueKind:null})
      return this.summary()
    }
    const fromHistory = queueKind === 'rollback' || (!queueKind && this.previous?.version === target)
    const ref = fromHistory ? this.previous : this.releases.find(x => x.version === target)
    const {policy} = this.settings
    const automatic = queueKind === 'follow'
    if (ref && (!this.canReadSessions(ref)||!allowed(ref,this.current,this.state.active,fromHistory && !ref.digest) ||
        automatic && (!follows(policy) ||
          policy === 'stable' && ref.channel === 'dev'))) {
      await this.persist({failed:'incompatible', blocked:target, queued:null, queuedDigest:null, queueKind:null})
      throw Error('当前启动器或数据版本与目标运行时不兼容。')
    }
    let next
    try {
      if (!ref || ref.version !== target || queuedDigest && queuedDigest !== ref.digest) throw Error('Missing runtime.')
      if (fromHistory) {
        if (ref.digest) {
          verifiedRef(ref,this.feed.key)
          unpack(await readRelease(this.cache,ref),ref)
        }
        next = ref
      } else next = await this.stage(ref)
    } catch {
      await this.persist({failed:'local-validation', blocked:target, queued:null, queuedDigest:null, queueKind:null})
      throw Error('运行时包校验失败，已保留当前版本。')
    }
    return this.rotateWhenIdle(next)
  }

  async rotateWhenIdle(next) {
    // Drain accepted mutations with intake suspended. Check again after
    // staging and draining, then mark updating without an intervening await.
    this.copying = true
    try {
      await this.drain?.()
      if (this.abort.signal.aborted || !this.canSwitch()) return this.summary()
      if(!this.canReadSessions(next))throw Error('目标版本无法识别会话或待处理的任务回执，已保留当前运行时。')
      this.switchTo = next
      try { this.rotate() }
      catch (error) { this.switchTo = undefined; throw error }
      return {switching:next.version}
    } finally { this.copying = false }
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
    if (typeof action !== 'string') throw Error('Invalid update action.')
    if (this.feed || action.startsWith('local-')) return this.local(action)
    if (['enable', 'disable'].includes(action)) {
      await this.persist({ ...strategy(action === 'enable' ? 'recommended' : 'manual',action === 'enable'),
        ...(action === 'enable' ? { checked: null } : {}) })
      return this.summary()
    }
    if (!['check', 'apply', 'auto', 'rollback'].includes(action)) throw new Error('Invalid update action.')
    let next
    if (action === 'rollback') {
      next = this.previous
      if (!next || compare(next.version, this.current) >= 0 || (!next.digest && next.version !== version)) throw new Error('No earlier runtime is available.')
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
    return this.rotateWhenIdle(next)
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
      if (this.pending || this.switchTo || this.abort.signal.aborted) return
      if (this.feed) {
        await this.command('update','local-poll').catch(() => {})
        if (this.switchTo || this.pending || this.abort.signal.aborted) return
      }
      if (!canSwitch()) return
      if (this.backups.auto && Date.now() - (this.backups.daily || 0) >= day &&
          Date.now() - (this.backups.failed || 0) > 3600000) {
        await this.command('backup', 'daily').catch(() => {})
      }
      if (this.settings.online && !this.state.queued && !this.switchTo && !this.pending && !this.abort.signal.aborted && canSwitch() &&
          Date.now() - (this.state.checked || 0) >= (this.state.failed || this.state.onlineError ? 3600000 : day)) {
        this.pending = this.update('auto').finally(() => { this.pending = null })
        await this.pending.catch(() => {})
      }
    }
    this.timer = setInterval(tick, this.feed ? 20000 : 60000)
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
    // Late tool receipts may arrive while the old child exits. Recheck with
    // every writer closed before committing a downgrade to the trial record.
    if (compare(candidate.version,this.current)<0 &&
        (!allowed(candidate,this.current,this.state.active,true)||!canResume(this.home,candidate))) {
      await this.persist({queued:null, queueKind:null, queuedDigest:null, failed:'incompatible', blocked:candidate.version})
      return
    }
    try {
      const snapshot = await createBackup(this.home, 'upgrade', undefined, this.current)
      await this.persist({ queued:null, queueKind:null, queuedDigest:null, trial: { candidate, snapshot: snapshot.id } })
    } catch {
      await this.persist({ queued:null, queueKind:null, queuedDigest:null, failed:'preflight-backup', blocked:candidate.version })
    }
  }

  async commit() {
    const trial = this.state.trial
    if (!trial) return
    const prev = this.state.active ?? { version }
    const rollback = compare(trial.candidate.version, prev.version) < 0
    await this.persist({ active: trial.candidate.digest ? trial.candidate : null,
      previous: rollback ? null : prev, trial: null, failed: null, blocked: rollback ? prev.version : null,
      ...(rollback && strategy('pinned',this.feed ? this.settings.online : false)),
      last: { at: Date.now(), from: prev.version,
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
  const feed = options.feed ?? installedFeed(canonical,!!host)
  const disconnect = configureStore(root,feed)
  let ops = new Maintenance(home, root, options.source, feed)
  const secrets = { key: process.env.OPENCOT_AGENT_API_KEY?.trim(), token: process.env.OPENCOT_AGENT_TELEGRAM_TOKEN?.trim() }
  delete process.env.OPENCOT_AGENT_API_KEY
  delete process.env.OPENCOT_AGENT_TELEGRAM_TOKEN
  let reported = false
  try {
    await ops.init()
    while (!host?.signal.aborted) {
      let path, temporary = false, detach
      try {
        const ref = ops.state.trial?.candidate ?? ops.state.active
        if (ref?.signature) verifiedRef(ref,feed?.key)
        let Controller = Maintenance
        let repository = 'isolated'
        if (ref?.signature && feed?.production) {
          if (!allowed(ref,ops.current,ops.state.active)) throw Error('运行时与启动器或数据版本不兼容。')
          const mounted = await mountRelease(root,feed,ref)
          path = mounted.path
          repository = mounted.repository
          // The small trusted bootstrap retains the lock and native credentials.
          // Upgrade the JS supervisor with the signed runtime, including when
          // switching without a Windows Service restart. Old workers use the
          // bootstrap's controller and therefore retain the new policy.
          if (ref.format===2 && compare(ref.version,version)>0) {
            const module = name => import(pathToFileURL(join(path,'src',name+'.mjs')))
            Controller = (await module('maintenance')).Maintenance
            detach = (await module('runtime-catalog')).configureStore(root,feed)
          }
        } else if (ref?.digest) {
          path = await extract(root, ref)
          temporary = true
        }
        if (ops.constructor !== Controller) {
          const next = new Controller(home,root,options.source,feed)
          next.state = ops.state
          next.backups = ops.backups
          await next.refresh()
          ops = next
        }
        ops.repository = repository
        ops.runtimeHealth = undefined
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
        detach?.()
        if (temporary && path) await rm(path, { recursive: true, force: true }).catch(() => {})
      }
    }
  } finally { disconnect(); unlock() }
}
