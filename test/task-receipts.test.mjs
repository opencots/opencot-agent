// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import { DatabaseSync } from 'node:sqlite'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Tasks } from '../src/tasks.mjs'
import { Dispatch } from '../src/dispatch.mjs'

const now = Date.parse('2026-04-04T09:00:00Z')

function fixture(t, respond) {
  const root = mkdtempSync(join(tmpdir(), 'opencot-task-receipts-'))
  const config = { workspace: root, providerId: 'local', model: 'stub' }
  const calls = []
  const core = { config, async call(method, input) {
    calls.push(method)
    if (method === 'session.create' || method === 'session.settings.update' || method === 'memory.recall') return {}
    if (method === 'tool.catalog') return { groups: [] }
    if (method === 'event.replay') return {
      events: [{ type: 'assistant.completed', runId: input.runId, payload: { text: 'one answer' } }],
    }
    return respond(method, input)
  } }
  const databases = []
  const open = () => {
    const db = new DatabaseSync(join(root, 'tasks.sqlite'))
    databases.push(db)
    const tasks = new Tasks(db, config, () => core, () => null, now)
    tasks.dispatch = new Dispatch(tasks)
    return tasks
  }
  t.after(() => {
    for (const db of databases) db.close()
    rmSync(root, { recursive: true, force: true })
  })
  return { open, calls }
}

function receipt(key, status = 'completed') {
  return { id: 'scheduled-' + key, sessionId: 'task-' + key, status, createdAt: now }
}

test('two executors submit one scheduled turn and never cancel the winner', async t => {
  const gate = Promise.withResolvers()
  let turn
  const { open, calls } = fixture(t, async (method, input) => {
    if (method === 'schedule.start') {
      turn = receipt(input.key)
      await gate.promise
      return turn
    }
    if (method === 'run.status') return turn
    throw Error('Unexpected method ' + method)
  })
  const a = open(), b = open()
  const task = await a.command('add', 'probe', {}, null, now)
  const first = a.tick(now), second = b.tick(now)
  await new Promise(resolve => setImmediate(resolve))
  gate.resolve()
  await Promise.all([first, second])
  await b.tick(now + 1000)
  const { runs } = await a.command('history', task.id)
  assert.equal(runs.length, 1)
  assert.equal(runs[0].state, 'completed')
  assert.equal(runs[0].result, 'one answer')
  assert.equal(calls.filter(m => m === 'schedule.start').length, 1)
  assert.equal(calls.includes('run.cancel'), false)
})

test('lost start and status replies survive a restart and recover the exact answer', async t => {
  let turn, missing = true
  const { open, calls } = fixture(t, async (method, input) => {
    if (method === 'schedule.start') {
      turn = receipt(input.key)
      throw Error('schedule.start timed out.')
    }
    if (method === 'run.status') {
      if (missing) throw Error('Kernel unavailable.')
      return turn
    }
    throw Error('Unexpected method ' + method)
  })
  const a = open()
  const { id } = await a.command('add', 'probe', {}, null, now)
  await a.tick(now)
  assert.equal(a.latest(id).state, 'running')
  const b = open()
  await b.tick(now + 2000)
  assert.equal(b.latest(id).state, 'running')
  missing = false
  await b.tick(now + 4000)
  assert.equal(b.latest(id).state, 'completed')
  assert.equal(b.latest(id).result, 'one answer')
  await b.tick(now + 5000)
  assert.equal(calls.filter(m => m === 'schedule.start').length, 1)
  assert.equal(calls.includes('run.cancel'), false)
})

test('owner cancellation during a lost start response cannot be overwritten by a stale worker', async t => {
  const sent = Promise.withResolvers(), release = Promise.withResolvers()
  let turn
  const { open, calls } = fixture(t, async (method, input) => {
    if (method === 'schedule.start') {
      turn = receipt(input.key, 'running')
      sent.resolve()
      await release.promise
      throw Error('schedule.start timed out.')
    }
    if (method === 'run.status') return turn
    if (method === 'run.cancel') {
      turn.status = 'cancelled'
      return { accepted: true }
    }
    throw Error('Unexpected method ' + method)
  })
  const a = open(), b = open()
  const { id } = await a.command('add', 'probe', {}, null, now)
  const first = a.tick(now)
  await sent.promise
  assert.equal(b.latest(id).state, 'running')
  await b.command('cancel', id, {}, null, now + 5)
  await b.tick(now + 10)
  release.resolve()
  await first
  assert.equal(a.latest(id).state, 'cancelled')
  assert.equal(calls.filter(m => m === 'schedule.start').length, 1)
  assert.equal(calls.filter(m => m === 'run.cancel').length, 1)
})

test('a late matching answer clears the review marker without a second notification', async t => {
  let turn, readable = false
  const { open, calls } = fixture(t, async (method, input) => {
    if (method === 'schedule.start') {
      turn = receipt(input.key)
      return turn
    }
    if (method === 'run.status' && readable) return turn
    throw Error('run.status timed out.')
  })
  const a = open()
  const { id } = await a.command('add', 'probe', {}, null, now)
  await a.tick(now)
  await a.tick(now + 61_000)
  const original = a.latest(id)
  assert.equal(original.state, 'needs_review')
  readable = true
  const b = open()
  await b.tick(now + 122_000)
  const recovered = b.latest(id)
  assert.equal(recovered.state, 'completed')
  assert.equal(recovered.result, 'one answer')
  assert.equal(recovered.notice, original.notice)
  assert.equal(recovered.dispatch, original.dispatch)
  assert.equal(calls.filter(m => m === 'schedule.start').length, 1)
  assert.equal(calls.includes('run.cancel'), false)
})

for (const scenario of ['no receipt', 'wrong session', 'wrong run', 'interrupted']) {
  test('ambiguous scheduled outcome requires review without replay or cancellation: ' + scenario, async t => {
    let turn
    const { open, calls } = fixture(t, async (method, input) => {
      if (method === 'schedule.start') {
        turn = receipt(input.key)
        throw Error('schedule.start failed (-32001).')
      }
      if (method === 'run.status') {
        if (scenario === 'wrong session') return { ...turn, sessionId: 'someone-else' }
        if (scenario === 'wrong run') return { ...turn, id: 'another-run' }
        if (scenario === 'interrupted') return { ...turn, status: 'interrupted' }
        throw Error('run.status timed out.')
      }
      throw Error('Unexpected method ' + method)
    })
    const a = open()
    const { id } = await a.command('add', 'probe', {}, null, now)
    await a.tick(now)
    const b = open()
    await b.tick(now + 61_000)
    await b.tick(now + 62_000)
    assert.equal(b.latest(id).state, 'needs_review')
    assert.match(b.latest(id).result, /待核对/)
    assert.equal(calls.filter(m => m === 'schedule.start').length, 1)
    assert.equal(calls.includes('run.cancel'), false)
    assert.equal(calls.includes('event.replay'), false)
  })
}
