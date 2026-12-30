import {manualReply} from './channel-history.mjs'
import { createHash, randomBytes } from 'node:crypto'
import { realpath, open } from 'node:fs/promises'
import { isAbsolute, join, relative, resolve, sep } from 'node:path'
import { answer, prepareSession, selectModel } from './core.mjs'
import { routeId } from './profile.mjs'
import { Continuity } from './continuity.mjs'
import { Memories, recall } from './memory.mjs'
import { advance, clock, duration, nextCron, quietAt, quietHours, timestamp } from './time.mjs'

const key = () => randomBytes(16).toString('hex')
const digest = data => createHash('sha256').update(data).digest('hex')
const missedModes = ['once', 'skip']
const notifyModes = ['off', 'always', 'changes']
const live = "('queued','running','cancelling')"
const statusText = { completed: '完成', failed: '失败', interrupted: '中断', cancelled: '已取消', needs_review: '待核对' }
const receiptGrace = 60_000
const reviewMessage = '任务回执待核对。不会自动重试，请先确认原来的执行结果。'

async function fingerprint(root, name) {
  let path
  try { path = await realpath(resolve(root, name)) }
  catch (e) {
    if (e.code === 'ENOENT') return { hash: 'missing', summary: name + ' 不存在' }
    throw e
  }
  const rel = relative(root, path)
  if (!rel || isAbsolute(rel) || rel.split(sep).some(p => p.startsWith('.'))) throw new Error('Invalid watch path.')
  const file = await open(path, 'r')
  try {
    const meta = await file.stat()
    const { size } = meta
    if (!meta.isFile() || size > 8 * 1024 * 1024) throw new Error('Watch a regular file up to 8 MiB.')
    const hash = digest(await file.readFile())
    return { hash, summary: name + ' · ' + size + ' bytes · SHA256 ' + hash }
  } finally { await file.close() }
}

function parse(row) {
  return row && { ...JSON.parse(row.spec), id: row.id, state: row.state, next: row.due,
    lastHash: row.last_hash, revision: digest(JSON.stringify([row.spec, row.due])) }
}

export async function openTasks(home, config, current, channel) {
  const { DatabaseSync } = await import('node:sqlite')
  const tasks = new Tasks(new DatabaseSync(join(home, 'tasks.sqlite')), config, current, channel)
  let timer, running, stopped = false
  function step() {
    if (stopped) return
    running = tasks.tick().then(() => { tasks.error = null }, () => { tasks.error = 'Scheduler tick failed' })
      .finally(() => { if (!stopped) timer = setTimeout(step, 500) })
  }
  tasks.close = async () => {
    stopped = true
    clearTimeout(timer)
    await running
    tasks.db.close()
  }
  tasks.start = step
  tasks.drain = () => running
  return tasks
}

export class Tasks {
  constructor(db, config, current, channel, now = Date.now()) {
    this.db = db
    this.current = current
    this.channel = channel
    this.config = config
    this.profile = digest(JSON.stringify([config.workspace, routeId(config)]))
    this.binding = config.telegram?.id
    this.error = null
    db.exec(`PRAGMA journal_mode=WAL;
      PRAGMA synchronous=FULL;
      PRAGMA foreign_keys=ON;
      CREATE TABLE IF NOT EXISTS tasks(
        id TEXT PRIMARY KEY, spec TEXT NOT NULL, state TEXT NOT NULL,
        due INTEGER, last_hash TEXT, created INTEGER NOT NULL);
      CREATE INDEX IF NOT EXISTS task_due ON tasks(state,due);
      CREATE TABLE IF NOT EXISTS occurrences(
        seq INTEGER PRIMARY KEY, task TEXT NOT NULL REFERENCES tasks(id),
        slot TEXT NOT NULL, dispatch TEXT NOT NULL UNIQUE, due INTEGER NOT NULL,
        trigger TEXT NOT NULL, state TEXT NOT NULL, started INTEGER, finished INTEGER,
        result TEXT, fingerprint TEXT, notice TEXT NOT NULL DEFAULT 'off', sent_day TEXT,
        UNIQUE(task,slot));
      CREATE INDEX IF NOT EXISTS task_runs ON occurrences(task,seq);
      CREATE INDEX IF NOT EXISTS run_queue ON occurrences(state,seq);
      CREATE INDEX IF NOT EXISTS notifications ON occurrences(notice,seq);`)
    this.memory = new Memories(db, config, now)
    this.continuity = new Continuity(this)
  }

  transaction(fn) {
    this.db.exec('BEGIN IMMEDIATE')
    try { fn(); this.db.exec('COMMIT') }
    catch (e) { this.db.exec('ROLLBACK'); throw e }
  }

  get(id) { return parse(this.db.prepare('SELECT * FROM tasks WHERE id=?').get(id)) }

  valid(task) {
    return task.profile === this.profile && (!task.binding || task.binding === (task.channel?this.plugins?.binding(task.channel):this.binding))
  }

  latest(id) {
    return this.db.prepare('SELECT * FROM occurrences WHERE task=? ORDER BY seq DESC LIMIT 1').get(id)
  }

  runInfo(task, row) {
    if (!row) return null
    const { task: id, dispatch, due, trigger, state, started, finished, result, notice } = row
    const delivery = notice === 'enqueued' && this.valid(task)
      ? (task.channel?this.plugins:this.channel())?.delivery(dispatch) || notice : notice
    return { id, dispatch, runId: started ? 'scheduled-' + dispatch : null,
      scheduledAt: due, trigger, state, started, finished, result, delivery }
  }

  view(task, detail = false) {
    const row = this.latest(task.id)
    const info = this.runInfo(task, row)
    const next = task.next
    const state = task.state === 'finished' && ['queued', 'running', 'needs_review'].includes(info?.state) ? info.state : task.state
    return { id: task.id, name: task.name, state: this.valid(task) ? state : 'blocked',
      schedule: task.cron || task.interval || 'once', zone: task.zone, next,
      nextLocal: next == null ? null : clock(task.zone).display(next), missed: task.missed,
      notify: task.notify, destination: task.channel || (task.binding ? 'telegram' : 'local'),
      last: detail ? info : info?.state, lastAt: info?.finished, delivery: info?.delivery,
      ...(detail ? { prompt: task.prompt, message: task.message, watch: task.watch, remote: task.remote,
        revision: task.revision, every: task.interval, cron: task.cron,
        quiet: task.quiet, limit: task.limit, workspace: task.workspace } : {}) }
  }

  snapshot() {
    const active = this.db.prepare(`SELECT count(*) n FROM occurrences WHERE state IN ` + live).get().n
    const due = this.db.prepare("SELECT min(due) due FROM tasks WHERE state='active'").get().due
    return { active, next: due, error: this.error, ...(this.dispatch?{dispatch:this.dispatch.summary(),work:this.supervision?.summary?.()}:{}), memory: this.memory.timer(this.memory.scopes[0]) }
  }

  async add(options, text, remoteKey, now, editing) {
    const remote = Boolean(remoteKey)
    const id = editing?.id ?? (remote ? digest(remoteKey).slice(0, 12) : key().slice(0, 12))
    if (remote && this.get(id)) return this.view(this.get(id))
    const { cron, at, every, watch, message, quiet } = options
    const zone = clock(options.tz).zone
    const missed = options.missed || 'once'
    const notify = options.notify || (remote ? 'always' : 'off')
    const limit = Number(options.limit ?? 20)
    const prompt = text.trim()
    if (!missedModes.includes(missed) || !notifyModes.includes(notify)) throw new Error('Use --missed once|skip and --notify always|changes|off.')
    if (!Number.isInteger(limit) || limit < 1 || limit > 1000) throw new Error('Daily limit must be 1–1000.')
    const channel=!remote&&notify!=='off'&&options.channel!=='telegram'?options.channel:undefined
    const binding=channel?this.plugins?.binding(channel):this.binding
    if (notify!=='off' && (!binding||(channel&&!this.plugins?.destination(channel))))throw new Error(channel?'请先绑定渠道并完成一次主人私聊。':'Bind Telegram before enabling notifications.')
    if ([cron, at, every].filter(Boolean).length > 1) throw new Error('Choose one schedule.')
    if ((!prompt && !watch && !message) || (message && (prompt || watch)) ||
        prompt.length > 8000 || message?.length > 3500) throw new Error('Provide a prompt, --watch file, or --message text.')
    if (watch && (watch.length > 500 || isAbsolute(watch) || watch.includes(':') ||
        watch.split(/[\\/]/).some(p => !p || p.startsWith('.')))) throw new Error('Use a relative workspace file.')
    const name = (options.name || watch || message || prompt).replace(/\s+/g, ' ').slice(0, 70)
    const interval = every && duration(every)
    const spec = { name, cron, every: interval, interval: every, prompt, message, watch, zone, missed, notify, limit,
      quiet, hours: quietHours(quiet), remote, channel, binding: notify !== 'off' || remote ? binding : null,
      profile: this.profile, workspace: this.config.workspace }
    const due = cron ? await nextCron(this.current(), cron, zone, now)
      : at ? timestamp(at, now) : now + (interval || 0)
    if (editing) {
      // Calendar queries yield to other local requests and the scheduler.
      // Revalidate before replacing the plan. Keep its ID and run history.
      this.transaction(() => {
        const live = this.get(id)
        if (!live || live.remote || !this.valid(live) || !['active', 'paused'].includes(live.state) ||
            live.revision !== options.revision || live.next !== editing.next || this.busy(id)) {
          throw new Error('Task changed or is busy. Refresh before editing.')
        }
        this.db.prepare('UPDATE tasks SET spec=?, due=?, last_hash=NULL WHERE id=?').run(JSON.stringify(spec), due, id)
        // Don't deliver a result from the previous plan under the new name.
        this.db.prepare("UPDATE occurrences SET notice='cancelled' WHERE task=? AND notice='pending'").run(id)
        this.db.prepare('UPDATE occurrences SET fingerprint=NULL WHERE task=? AND fingerprint IS NOT NULL').run(id)
      })
      return this.view(this.get(id))
    }
    this.db.prepare("INSERT INTO tasks(id,spec,state,due,created) VALUES(?,?,'active',?,?)")
      .run(id, JSON.stringify(spec), due, now)
    return this.view(this.get(id))
  }

  async command(action, text = '', options = {}, remoteKey, now = Date.now()) {
    const visible = task => task && (!remoteKey || (task.remote && this.valid(task)))
    if (action === 'add') return this.add(options, text, remoteKey, now)
    if (action === 'list') {
      return { tasks: this.db.prepare('SELECT * FROM tasks ORDER BY created DESC').all()
        .map(parse).filter(visible).map(task => this.view(task)) }
    }
    const task = this.get(text)
    if (!visible(task)) throw new Error('Unknown task.')
    const { id } = task
    if (action === 'show') return this.view(task, true)
    if (action === 'edit' && !remoteKey) return this.add(options, options.prompt || '', null, now, task)
    if (action === 'history') {
      const rows = this.db.prepare('SELECT * FROM occurrences WHERE task=? ORDER BY seq DESC LIMIT 30').all(id)
      return { runs: rows.map(row => this.runInfo(task, row)) }
    }
    if (action === 'cancel') {
      this.transaction(() => {
        this.db.prepare("UPDATE tasks SET state='cancelled', due=NULL WHERE id=?").run(id)
        this.db.prepare(`UPDATE occurrences SET state='cancelled', finished=? WHERE task=? AND state='queued'`).run(now, id)
        this.db.prepare("UPDATE occurrences SET state='cancelling' WHERE task=? AND state='running'").run(id)
        this.db.prepare("UPDATE occurrences SET notice='cancelled' WHERE task=? AND notice='pending'").run(id)
      })
      return this.view(this.get(id))
    }
    if (!this.valid(task) || task.state === 'cancelled') throw new Error('Task is cancelled or its profile changed.')
    if (action === 'pause' && task.state === 'active') {
      this.db.prepare("UPDATE tasks SET state='paused' WHERE id=?").run(id)
    } else if (action === 'resume' && task.state === 'paused') {
      const due = task.cron ? await nextCron(this.current(), task.cron, task.zone, now)
        : task.every ? now + task.every : task.next
      if (this.get(id)?.revision !== task.revision) throw new Error('Task changed. Refresh before resuming.')
      this.db.prepare("UPDATE tasks SET state='active',due=? WHERE id=? AND state='paused'").run(due, id)
    } else if (action === 'run') {
      this.transaction(() => {
        if (this.busy(id)) throw new Error('A task occurrence is already running.')
        this.insert(id, 'manual:' + (remoteKey || key()), now, 'manual')
      })
    } else throw new Error('Invalid task action or state.')
    return this.view(this.get(id))
  }

  busy(id) {
    return this.db.prepare('SELECT 1 FROM occurrences WHERE task=? AND state IN ' + live).get(id)
  }

  insert(id, slot, due, trigger, skip = false, now = null) {
    this.db.prepare(`INSERT INTO occurrences(task,slot,dispatch,due,trigger,state,finished)
      VALUES (?,?,?,?,?,?,?) ON CONFLICT(task,slot) DO NOTHING`)
      .run(id, slot, key(), due, trigger, skip ? 'skipped' : 'queued', skip ? now : null)
  }

  async claim(core, now) {
    const due = this.db.prepare("SELECT * FROM tasks WHERE state='active' AND due<=? ORDER BY due").all(now)
    for (const row of due) {
      const task = parse(row)
      if (!this.valid(task) || this.busy(task.id)) continue
      const { next, late, skip } = await advance(core, task, now)
      this.transaction(() => {
        // Recheck after the asynchronous calendar lookup. A pause or cancel
        // may have arrived while the core was computing the next occurrence.
        if (this.busy(task.id)) return
        const changed = this.db.prepare(`UPDATE tasks SET state=?,due=?
          WHERE id=? AND state='active' AND due=? AND spec=?`).run(next == null ? 'finished' : 'active', next, task.id, task.next, row.spec)
        if (changed.changes) this.insert(task.id, 'scheduled:' + task.next, task.next,
          late ? 'missed' : 'scheduled', skip, now)
      })
    }
  }

  finish(task, row, state, result, now, unchanged = false) {
    const hash = digest(state + '\n' + result.trim())
    const silent = unchanged || (task.notify === 'changes' && task.lastHash === hash)
    const notice = !task.binding || task.notify === 'off' || state === 'cancelled' ? 'off'
      : silent ? 'unchanged' : 'pending'
    this.transaction(() => {
      const changed = this.db.prepare(`UPDATE occurrences SET state=?, result=?, finished=?, notice=?
        WHERE seq=? AND dispatch=? AND state=? AND finished IS NULL`)
        .run(state, result, now, notice, row.seq, row.dispatch, row.state)
      if (!changed.changes) return
      if (!unchanged) this.db.prepare('UPDATE tasks SET last_hash=? WHERE id=?').run(hash, task.id)
      if (notice === 'pending') {
        this.db.prepare("UPDATE occurrences SET notice='superseded' WHERE task=? AND seq<? AND notice='pending'")
          .run(task.id, row.seq)
      }
    })
  }

  async execute(core, row, now) {
    const task = this.get(row.task)
    const sessionId = 'task-' + row.dispatch
    const runId = 'scheduled-' + row.dispatch
    const finish = (state, result, unchanged) => this.finish(task, row, state, result, now, unchanged)
    if (!this.valid(task)) return finish('cancelled', 'Profile or owner changed.')
    if (row.state === 'queued') {
      if (task.state === 'paused' && row.trigger !== 'manual') return
      if (task.message) return finish('completed', task.message)
      if (task.watch && !row.fingerprint) {
        let file
        try { file = await fingerprint(task.workspace, task.watch) }
        catch { return finish('failed', 'Cannot read the watched workspace file.') }
        const previous = this.db.prepare(`SELECT fingerprint FROM occurrences WHERE task=? AND state='completed'
          AND fingerprint IS NOT NULL ORDER BY seq DESC LIMIT 1`).get(task.id)
        this.db.prepare("UPDATE occurrences SET fingerprint=? WHERE seq=? AND state='queued'").run(file.hash, row.seq)
        if (file.hash === previous?.fingerprint) return finish('completed', '文件内容无变化。', true)
        if (!task.prompt) return finish('completed', file.summary)
      }

      await prepareSession(core, sessionId)
      const injectedContext = await recall(core, task.prompt, task.remote)
      const route = await selectModel(core)
      // This commit is the dispatch boundary. A competing executor must never
      // submit or cancel the winner's run. Only read receipts after this point.
      if (this.current() !== core) return
      const changed = this.db.prepare(`UPDATE occurrences SET state='running', started=?
        WHERE seq=? AND dispatch=? AND state='queued'
        AND EXISTS(SELECT 1 FROM tasks WHERE id=? AND state<>'cancelled' AND (state<>'paused' OR ?='manual'))`)
        .run(now, row.seq, row.dispatch, row.task, row.trigger)
      if (!changed.changes) return
      row = { ...row, state: 'running', started: now }
      const start = await core.call('schedule.start', { key: row.dispatch,
        prompt: task.prompt, ...route, injectedContext }).catch(() => null)
      if (this.current() !== core || (start?.id === runId && start.sessionId === sessionId)) return
      // The start response can be lost even though the run already completed.
    }
    const status = await core.call('run.status', { runId })
    if (status?.id !== runId || status.sessionId !== sessionId) return finish('needs_review', reviewMessage)
    if (row.state === 'cancelling') {
      if (!['completed', 'failed', 'cancelled', 'interrupted'].includes(status.status)) {
        await core.call('run.cancel', { runId })
      }
      return finish('cancelled', 'Cancelled by owner.')
    }
    if (status.status === 'completed') {
      const result = await answer(core, sessionId, runId).catch(e => {
        if (e.code === 'NO_TEXT') return '模型已结束本轮任务，没有返回文本。'
        throw e
      })
      if (this.get(task.id).state === 'cancelled') return finish('cancelled', 'Cancelled by owner.')
      return finish('completed', result)
    }
    if (status.status === 'interrupted') return finish('needs_review', reviewMessage)
    if (['failed','cancelled'].includes(status.status)) return finish(status.status, status.status)
    if (!['accepted', 'running', 'waiting_tool', 'waiting_approval', 'waiting_question'].includes(status.status))
      return finish('needs_review', reviewMessage)
    if (status.status === 'accepted' && now - row.started >= receiptGrace) return finish('needs_review', reviewMessage)
    if (['waiting_approval','waiting_question'].includes(status.status) || now - row.started > 300000) {
      await core.call('run.cancel', { runId })
      return finish('failed', 'Task timed out or required manual input.')
    }
  }

  // Like dispatch.reconcile, search only for a late reply under the original
  // identity. Do not resubmit, cancel, or enqueue a second notification.
  async reconcileReceipts(core, now) {
    if (now < this.receiptsAfter) return
    this.receiptsAfter = now + receiptGrace
    const rows = this.db.prepare(`SELECT seq,task,dispatch FROM occurrences
      WHERE state='needs_review' AND finished>=? AND seq>? ORDER BY seq LIMIT 5`)
      .all(now - 86_400_000, this.receiptCursor ?? 0)
    this.receiptCursor = rows.length === 5 ? rows.at(-1).seq : 0
    for (const row of rows) {
      if (this.current() !== core) return
      const task = this.get(row.task)
      if (!this.valid(task) || task.state === 'cancelled') continue
      const sessionId = 'task-' + row.dispatch, runId = 'scheduled-' + row.dispatch
      try {
        const status = await core.call('run.status', { runId }, 2000)
        if (status?.id !== runId || status.sessionId !== sessionId || status.status !== 'completed') continue
        const result = await answer(core, sessionId, runId)
        if (this.current() !== core) return
        this.transaction(() => {
          const current = this.get(row.task)
          if (!this.valid(current) || current.state === 'cancelled') return
          const changed = this.db.prepare(`UPDATE occurrences SET state='completed',result=?,finished=?
            WHERE seq=? AND dispatch=? AND state='needs_review'`).run(result, now, row.seq, row.dispatch)
          if (changed.changes && this.dispatch) this.dispatch.mark(this.dispatch.note({
            source: 'schedule', key: row.dispatch, lane: row.task, cancellable: false,
          }), 'completed', '已从原运行记录找回结果。')
        })
      } catch { /* Keep the review marker until the exact receipt is available. */ }
    }
  }

  notify(now) {
    const pending = this.db.prepare("SELECT * FROM occurrences WHERE notice='pending' ORDER BY seq").all()
    for (const row of pending) {
      const task = this.get(row.task)
      if (!this.valid(task) || task.state === 'paused') continue
      const channel=task.channel?this.plugins:this.channel()
      if(!channel)continue
      if (quietAt(task.hours, now, task.zone)) continue
      const local = clock(task.zone)
      const day = local.display(now).slice(0, 10)
      const used = this.db.prepare("SELECT count(*) n FROM occurrences WHERE task=? AND sent_day=?").get(task.id, day).n
      if (used >= task.limit) continue
      // The mailbox transaction deduplicates by dispatch. A crash before our
      // UPDATE leaves a retryable intent, not a second Telegram message.
      const pushed=channel.push(task.binding, row.dispatch, [
        '任务 ' + task.name + ' · ' + (statusText[row.state] || row.state),
        local.display(row.due) + ' ' + task.zone + ' · ' + task.id,
        row.result,
      ].join('\n'))
      if(pushed===false)continue
      this.db.prepare("UPDATE occurrences SET notice='enqueued',sent_day=? WHERE seq=?").run(day, row.seq)
    }
  }

  pushPolicy(dispatch, now = Date.now()) {
    if(manualReply(dispatch))return 'send'
    if(dispatch?.startsWith('approval-')||dispatch?.startsWith('owner-alert-'))
      return this.ownerWork?.mayForward(this.binding,dispatch)?'send':'cancel'
    if(dispatch.startsWith('flow-'))return this.workflows?.policy(dispatch,now)??'cancel'
    if(dispatch.startsWith('project-'))return this.dispatch?.projects?.policy(dispatch,now)??'cancel'
    if(dispatch.startsWith('goal-'))return this.goalNotices?.policy(dispatch,now)??'hold'
    if(dispatch.startsWith('phone-'))return this.phoneReminders?.policy(dispatch,now)??'cancel'
    const ref = this.db.prepare('SELECT task FROM occurrences WHERE dispatch=?').get(dispatch)
    const task = ref && this.get(ref.task)
    if (!task || !this.valid(task) || !task.binding || task.state === 'cancelled') return 'cancel'
    return task.state === 'paused' || quietAt(task.hours, now, task.zone) ? 'hold' : 'send'
  }

  async tick(now = Date.now()) {
    const core = this.current()
    if (!core) return
    this.supervision?.tick(now)
    this.workflows?.tick(now)
    await this.dispatch?.reconcile(core)
    if(this.current()!==core)return
    await this.reconcileReceipts(core, now)
    if(this.current()!==core)return
    this.tickDispatch?.()
    await this.memory.tick(core, now)
    if(this.library?.next<=now)this.library.safeSync(now)
    if(this.personal?.night.next<=now)void this.personal.night.run(now)
    this.dispatch?.projects?.tick(now)
    await this.continuity.tick(core,now)
    this.tickStudio?.()
    this.tickReview?.(now)
    await this.claim(core, now)
    const rows = this.db.prepare('SELECT * FROM occurrences WHERE state IN ' + live +
      " ORDER BY CASE state WHEN 'cancelling' THEN 0 WHEN 'running' THEN 1 ELSE 2 END,seq").all()
    let capacity = 3 - rows.filter(row => row.state === 'running').length
    for (const row of rows) {
      if (this.current() !== core) return
      if (row.state === 'queued') {
        if (row.trigger !== 'manual' && this.get(row.task).state === 'paused') continue
        if (capacity-- <= 0) continue
      }
      const desc={source:'schedule',lane:row.task,key:row.dispatch,priority:row.state==='cancelling'?0:row.trigger==='manual'?1:3,state:row.state,cancellable:false}
      try {
        if(!this.dispatch)await this.execute(core,row,now)
        else await this.dispatch.run(desc,async ticket=>{
          const fresh=this.db.prepare('SELECT * FROM occurrences WHERE seq=?').get(row.seq)
          if(this.current()===core&&fresh?.state===row.state)await this.execute(core,fresh,now)
          ticket.mark(this.db.prepare('SELECT state FROM occurrences WHERE seq=?').get(row.seq)?.state||'revoked')
        })
      }
      catch (e) {
        if (this.current() !== core) return
        const fresh = this.db.prepare('SELECT * FROM occurrences WHERE seq=? AND dispatch=?').get(row.seq, row.dispatch)
        if (!fresh || fresh.finished != null || fresh.state !== row.state) continue
        // Only preflight is retryable. A missing status/replay reply does not
        // prove failure and is never grounds to cancel another executor's run.
        if (fresh.state === 'queued' && e.message?.endsWith('timed out.')) continue
        const submitted = fresh.state !== 'queued'
        if (submitted && now - fresh.started < receiptGrace) continue
        const state = submitted ? 'needs_review' : 'failed'
        this.finish(this.get(row.task), fresh, state, submitted ? reviewMessage
          : 'Task execution failed. Check the provider and workspace.', now)
        if(this.dispatch)this.dispatch.mark(this.dispatch.note(desc),state,submitted ? reviewMessage : '请核对模型及工作区。')
      }
    }
    this.notify(now)
  }

  async telegram(text, mid) {
    const [cmd, ...args] = text.trim().split(/\s+/)
    const source = this.binding + ':' + mid
    const action = { '/tasks': 'list', '/task': 'show', '/pause': 'pause', '/resume': 'resume',
      '/run': 'run', '/cancel': 'cancel' }[cmd]
    if (action) {
      const result = await this.command(action, args[0], {}, source)
      const summary = task => [task.id, task.name, task.state, task.nextLocal, task.zone, task.last?.state || task.last]
        .filter(Boolean).join(' · ')
      if (action === 'list') return result.tasks.slice(0, 30).map(summary).join('\n') || '暂无私聊任务。'
      return [summary(result), result.last?.result].filter(Boolean).join('\n')
    }
    if (['/daily', '/track', '/remind'].includes(cmd)) {
      const options = {}
      if (cmd === '/daily') {
        const time = args.shift()
        const zone = args.shift()
        if (!zone || !/^([01]\d|2[0-3]):[0-5]\d$/.test(time)) throw new Error('Invalid schedule.')
        options.cron = Number(time.slice(3)) + ' ' + Number(time.slice(0, 2)) + ' * * *'
        options.tz = zone
        options.notify = 'changes'
      }
      if (cmd === '/remind') {
        options.at = args.shift()
        options.message = args.splice(0).join(' ')
      }
      const task = await this.command('add', args.join(' '), options, source)
      return ['已登记 ' + task.id + ' · ' + task.name, task.nextLocal + ' ' + task.zone,
        task.notify === 'changes' ? '结果变化时推送到本私聊。' : '完成后推送到本私聊。'].join('\n')
    }
    if (cmd === '/remember' || cmd === '/recall') {
      const add = cmd === '/remember'
      const result = await this.memory.command(this.current(), add ? 'add' : 'search', args.join(' '), null, true)
      return add ? '已记住 · ' + result.id : result.text || '未找到相关记忆。'
    }
    return null
  }
}
