import test from 'node:test'
import assert from 'node:assert/strict'
import { DatabaseSync } from 'node:sqlite'
import { clock, dailyAfter, quietAt, quietHours, duration, timestamp } from '../src/time.mjs'
import { Tasks } from '../src/tasks.mjs'
import { Mailbox } from '../src/mailbox.mjs'

const at = Date.parse
const ms = at('2026-04-01T01:00:00Z')

test('wall times support Beijing, DST gaps, the first repeated minute, midnight and validation', () => {
  assert.equal(clock('Asia/Shanghai').display(ms), '2026-04-01 09:00:00')
  assert.equal(dailyAfter(ms, '09:00', 'Asia/Shanghai'), ms + 86400000)
  assert.equal(dailyAfter(at('2026-03-08T05:00:00Z'), '02:30', 'America/New_York'), at('2026-03-09T06:30:00Z'))
  assert.equal(dailyAfter(at('2026-11-01T04:00:00Z'), '01:30', 'America/New_York'), at('2026-11-01T05:30:00Z'))
  assert.ok(quietAt(quietHours('23:00-07:00'), ms, 'UTC'))
  assert.equal(quietAt(quietHours('23:00-07:00'), ms, 'Asia/Shanghai'), false)
  assert.throws(() => duration('4s'))
  assert.throws(() => clock('MadeUp/Nowhere'))
  assert.throws(() => timestamp('2030-02-30T09:00:00Z', ms))
  assert.throws(() => timestamp('2030-01-01T09:00', ms))
})

function state(t) {
  const db = new DatabaseSync(':memory:')
  const config = { telegram: { id: 'original', ownerId: 21 }, workspace: '/demo', providerId: 'test' }
  const box = new Mailbox(new DatabaseSync(':memory:'), config.telegram)
  const core = {}
  const tasks = new Tasks(db, config, () => core, () => box, ms)
  t.after(() => { box.close(); db.close() })
  return { tasks, box, db, core }
}

test('missed intervals are coalesced or skipped and pause/resume never replays the backlog', async t => {
  const { tasks } = state(t)
  const create = missed => tasks.command('add', '', { every: '1m', message: 'x', missed }, null, ms)
  const a = await create('once')
  const b = await create('skip')
  const late = ms + 601000
  await tasks.tick(late)
  await tasks.tick(late)
  assert.equal(tasks.get(a.id).next, ms + 660000)
  assert.equal(tasks.latest(a.id).trigger, 'missed')
  assert.equal(tasks.latest(a.id).state, 'completed')
  assert.equal(tasks.latest(b.id).state, 'skipped')
  assert.equal((await tasks.command('history', a.id)).runs.length, 1)
  await tasks.command('pause', a.id)
  await tasks.tick(late + 600000)
  assert.equal((await tasks.command('history', a.id)).runs.length, 1)
  const next = await tasks.command('resume', a.id, {}, null, late + 600000)
  assert.equal(next.next, late + 660000)
  await tasks.command('cancel', a.id)
  await assert.rejects(tasks.command('run', a.id))
})

test('quiet delivery, daily quota, duplicate handoff, binding isolation and change-only notices', async t => {
  const { tasks, box } = state(t)
  const make = opts => tasks.command('add', '', {
    notify: 'always', message: 'heartbeat', tz: 'UTC', every: '1m', ...opts,
  }, null, ms)
  const a = await make({ quiet: '22:00-02:00', limit: 1 })
  const b = await make({ notify: 'changes' })
  await tasks.tick(ms + 60000)
  assert.equal(tasks.latest(a.id).notice, 'pending')
  assert.equal(tasks.latest(b.id).notice, 'enqueued')
  const item = box.take()
  assert.ok(item.mid < 0)
  box.delivered(item, 789)
  assert.equal(box.delivery(tasks.latest(b.id).dispatch), 'sent')
  box.push('original', tasks.latest(b.id).dispatch, 'duplicate')
  assert.equal(box.take(), undefined)
  assert.throws(() => box.push('replacement', 'x', 'wrong owner'))
  await tasks.tick(ms + 3600000)
  assert.equal(tasks.latest(b.id).notice, 'unchanged')
  assert.equal(tasks.latest(a.id).notice, 'enqueued')
  await tasks.tick(ms + 3660000)
  assert.equal(tasks.latest(a.id).notice, 'pending')
  tasks.binding = 'new owner'
  await tasks.tick(ms + 3700000)
  assert.equal(tasks.view(tasks.get(a.id)).state, 'blocked')
  assert.equal(box.stats().outgoing, 1)
})

test('editing a local task cancels pending notices and never changes an owner-created remote plan', async t => {
  const { tasks, box } = state(t)
  const opts = { notify: 'always', message: 'old', tz: 'UTC', quiet: '22:00-02:00', every: '1m' }
  const task = await tasks.command('add', '', opts, null, ms)
  await tasks.tick(ms + 60000)
  assert.equal(tasks.latest(task.id).notice, 'pending')
  const edit = id => tasks.command('edit', id, { message: 'new', every: '1d',
    revision: tasks.get(id).revision }, null, ms + 60001)
  await edit(task.id)
  assert.equal(tasks.latest(task.id).notice, 'cancelled')
  tasks.notify(ms + 3600000)
  assert.equal(box.take(), undefined)
  const remote = await tasks.command('add', '', opts, 'original', ms)
  await assert.rejects(edit(remote.id), /Task changed/)
  assert.equal(tasks.get(remote.id).message, 'old')
})

test('daily maintenance catches up once per scope and never schedules a purge', async t => {
  const { tasks, core } = state(t)
  const runs = []
  core.call = async (method, params) => {
    if (method === 'memory.maintenance.runs') return { runs: [] }
    assert.equal(method, 'memory.maintenance.run')
    assert.equal(params.trigger, 'agent-daily')
    runs.push(params.namespace)
    return { report: { failed: 0 } }
  }
  const time = ms + 3 * 86400000
  await tasks.tick(time)
  await tasks.tick(time + 1)
  assert.equal(new Set(runs).size, 2)
  assert.equal(runs.length, 2)
  for (const scope of runs) assert.ok(tasks.memory.timer(scope).due > time)
})

test('a pending delivery respects quiet hours, normal replies and cancellation at actual send time', async t => {
  const { tasks, box } = state(t)
  const task = await tasks.command('add', '', {
    message: 'delayed', notify: 'always', quiet: '02:00-03:00', tz: 'UTC',
  }, null, ms)
  await tasks.tick(ms)
  const due = ms + 3600000
  const policy = id => tasks.pushPolicy(id, due)
  assert.equal(box.take(policy), undefined)
  box.enqueue(100, 'approval request')
  const reply = box.take(policy)
  assert.equal(reply.mid, 100)
  box.delivered(reply, 121)
  await tasks.command('cancel', task.id)
  assert.equal(box.take(policy), undefined)
  assert.equal(box.delivery(tasks.latest(task.id).dispatch), 'cancelled')
})
