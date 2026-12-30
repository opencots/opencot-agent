// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import { DatabaseSync } from 'node:sqlite'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Tasks } from '../src/tasks.mjs'
import { Dispatch } from '../src/dispatch.mjs'
import { Memories } from '../src/memory.mjs'
import { clock, dailyAfter } from '../src/time.mjs'

// The real scheduler, dispatch journal, local clock conversion and WAL are under
// test. The model, remote channel and side effects of a kernel are simulated.
test('24 virtual hours cross midnight with competing schedulers, lost receipts, cancellation and cold restarts',
  { timeout: 120000 }, async t => {
    const begin = Date.parse('2024-02-29T17:00:00+08:00')
    const minute = 60_000
    const zone = 'Asia/Shanghai'
    const local = clock(zone)
    t.mock.timers.enable({ apis: ['Date'], now: begin })
    const directory = mkdtempSync(join(tmpdir(), 'opencot-scheduler-day-'))
    const config = { workspace: directory, providerId: 'local', model: 'stub', telegram: { id: 'test-channel' } }
    const started = [], cancelled = [], replays = [], sends = [], maintenance = [], unexpected = []
    const receipts = new Map()
    const channel = { push(_binding, dispatch) { sends.push({ dispatch, day: local.display(Date.now()).slice(0, 10) }) } }
    const core = { config, async call(method, input) {
      switch (method) {
        case 'session.create': case 'session.settings.update': case 'memory.recall': return {}
        case 'tool.catalog': return { groups: [] }
        case 'memory.maintenance.runs': return { runs: maintenance.filter(r => r.scope === input.namespace) }
        case 'memory.maintenance.run': {
          const report = { scope: input.namespace, startedAt: Date.now(), trigger: input.trigger, failed: false }
          maintenance.push(report)
          return { report }
        }
        case 'schedule.start': {
          const run = { id: 'scheduled-' + input.key, sessionId: 'task-' + input.key,
            status: input.prompt === 'cancel' ? 'running' : 'completed', createdAt: Date.now() }
          started.push({ key: input.key, prompt: input.prompt })
          if (input.prompt === 'unknown') throw Error('schedule.start timed out.')
          receipts.set(run.id, run)
          return run
        }
        case 'run.status': {
          const run = receipts.get(input.runId)
          if (!run) throw Error('run.status timed out.')
          return run
        }
        case 'run.cancel': {
          cancelled.push(input.runId)
          receipts.get(input.runId).status = 'cancelled'
          return { accepted: true }
        }
        case 'event.replay':
          replays.push(input.runId)
          return { events: [{ runId: input.runId, type: 'assistant.completed', payload: { text: 'done' } }] }
        default:
          unexpected.push(method)
          throw Error('Unexpected RPC ' + method)
      }
    } }
    const live = new Set()
    const close = () => { for (const db of live) db.close(); live.clear() }
    t.after(() => { close(); rmSync(directory, { recursive: true, force: true }) })
    const open = () => {
      const db = new DatabaseSync(join(directory, 'tasks.sqlite'))
      live.add(db)
      const tasks = new Tasks(db, config, () => core, () => channel)
      tasks.dispatch = new Dispatch(tasks)
      return tasks
    }
    let a = open(), b = open()
    a.db.prepare('UPDATE maintenance SET zone=?,due=?').run(zone, dailyAfter(begin, '03:00', zone))
    const hourly = await a.command('add', 'hourly', { tz: zone, every: '1h', notify: 'always', limit: 2 })
    const unknown = await a.command('add', 'unknown', { tz: zone })
    const stop = await a.command('add', 'cancel', { tz: zone })
    await a.tick()
    assert.equal(a.latest(unknown.id).state, 'running')
    assert.equal(a.latest(stop.id).state, 'running')
    await a.command('cancel', stop.id)
    assert.equal(a.latest(stop.id).state, 'cancelling')
    // Close *all* SQLite connections, including the one owning the old lease.
    // Restart during cancellation, before/after local midnight and after 03:00.
    const restarts = new Set([1, 3, 419, 420, 421, 601, 1440])
    for (let step = 1; step <= 1440; step++) {
      t.mock.timers.setTime(begin + step * minute)
      if (restarts.has(step)) { close(); a = open(); b = open() }
      // Race claims at the same hourly boundary, with a serial follow-up poll.
      // Both schedulers also claim the daily maintenance at 03:00.
      if (step % 60 === 0) {
        await Promise.all([a.tick(), b.tick()])
      } else await a.tick()
      if (step % 60 === 0) await b.tick()
      if (step >= 3) {
        assert.equal(a.latest(unknown.id).state, 'needs_review')
        assert.equal(a.latest(stop.id).state, 'cancelled')
      }
    }
    assert.equal(local.display(Date.now()), '2024-03-01 17:00:00')
    const rows = a.db.prepare('SELECT * FROM occurrences WHERE task=? ORDER BY due').all(hourly.id)
    assert.equal(rows.length, 24)
    assert.deepEqual(rows.map(row => row.due), Array.from({ length: 24 }, (_, i) => begin + (i + 1) * 60 * minute))
    assert.ok(rows.every(row => row.state === 'completed' && row.result === 'done'))
    assert.equal(started.length, 26)
    assert.equal(new Set(started.map(row => row.key)).size, 26)
    assert.equal(started.filter(row => row.prompt === 'unknown').length, 1)
    assert.equal(started.filter(row => row.prompt === 'cancel').length, 1)
    assert.deepEqual(cancelled, ['scheduled-' + a.latest(stop.id).dispatch])
    assert.ok(!replays.includes('scheduled-' + a.latest(unknown.id).dispatch))
    assert.equal(new Set(sends.map(send => send.dispatch)).size, 4)
    assert.deepEqual(sends.map(send => send.day), ['2024-02-29', '2024-02-29', '2024-03-01', '2024-03-01'])
    assert.equal(maintenance.length, a.memory.scopes.length)
    assert.ok(maintenance.every(run => local.display(run.startedAt) === '2024-03-01 03:00:00'))
    assert.deepEqual(unexpected, [])
    t.diagnostic('1440 minutes, 7 cold restarts, 24 unique hourly starts, two notifications per day, one cancellation, one unresolved dispatch, zero resubmissions')
  })

test('a missing daily result survives reopening; a late report closes it and the next day is independent', async t => {
  const directory = mkdtempSync(join(tmpdir(), 'opencot-daily-slots-'))
  const due = Date.parse('2026-04-01T03:00:00Z')
  const file = join(directory, 'tasks.sqlite')
  let db = new DatabaseSync(file)
  t.after(() => { db.close(); rmSync(directory, { recursive: true, force: true }) })
  const open = () => new Memories(db, { workspace: directory }, due - 1)
  const before = open()
  const [scope] = before.scopes
  db.prepare("UPDATE maintenance SET zone='UTC',due=?").run(due)
  let starts = 0
  const runs = []
  const core = { async call(method) {
    if (method === 'memory.maintenance.runs') return { runs }
    assert.equal(method, 'memory.maintenance.run')
    if (++starts === 1) throw Error('Lost reply')
    return { report: { failed: 0 } }
  } }
  await before.tick(core, due)
  assert.equal(starts, 1)
  db.close()
  db = new DatabaseSync(file)
  const after = open()
  await after.tick(core, due + 60_000)
  assert.equal(starts, 1)
  assert.match(after.timer(scope).error, /receipt pending/)
  runs.push({ trigger: 'agent-daily', startedAt: due, failed: 0 })
  await after.tick(core, due + 120_000)
  assert.equal(starts, 1)
  assert.equal(after.timer(scope).error, null)
  assert.equal(after.timer(scope).due, due + 86400000)
  await after.tick(core, due + 86400000)
  assert.equal(starts, 2)
})

test('a delayed maintenance poll cannot dispatch after losing its lease or a schedule edit', async t => {
  const db = new DatabaseSync(':memory:')
  t.after(() => db.close())
  const begin = Date.parse('2026-04-01T03:00:00Z')
  const memory = new Memories(db, { workspace: 'test' }, begin - 1)
  db.prepare("UPDATE maintenance SET zone='UTC',due=?").run(begin)
  let delayed = Promise.withResolvers(), starts = 0
  const fast = { async call(method) {
    if (method === 'memory.maintenance.runs') return { runs: [] }
    starts++
    return { report: { failed: 0 } }
  } }
  const slow = { call: method => method === 'memory.maintenance.runs' ? delayed.promise : fast.call(method) }
  const stale = memory.tick(slow, begin)
  await memory.tick(fast, begin + 60_001)
  delayed.resolve({ runs: [] })
  await stale
  assert.equal(starts, 1)
  const next = begin + 86400000
  delayed = Promise.withResolvers()
  const pending = memory.tick(slow, next)
  await memory.command(fast, 'schedule', '04:00', 'UTC', false, next)
  delayed.resolve({ runs: [] })
  await pending
  assert.equal(memory.timer(memory.scopes[0]).due, next + 3600000)
  assert.equal(starts, 1)
})
