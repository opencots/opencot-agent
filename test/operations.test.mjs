// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFile, writeFile, mkdir, rename, appendFile } from 'node:fs/promises'
import { join, dirname } from 'node:path'
import { setTimeout as wait } from 'node:timers/promises'
import { DatabaseSync } from 'node:sqlite'
import { evaluate, health } from '../src/health.mjs'
import { dailyBackup, listBackups } from '../src/backup.mjs'
import { mailbox } from '../src/mailbox.mjs'
import { request } from '../src/ipc.mjs'
import { sandbox } from './fixture.mjs'

test('WAL backup restores sessions, notes and task history without overwriting project files', async t => {
  const { run, home, init, calls } = await sandbox(t)
  await run(init)
  await run(['start'])
  const reviewEnabled = async () => (await request(home, 'library', { action: 'skill-status' })).review.enabled
  assert.equal(await reviewEnabled(), true)
  await run(['chat', 'before-backup'])
  const task = await run(['task', 'add', '--message', 'saved result', '--every', '1h'])
  await run(['task', 'run', task.id])
  await wait(1100)
  await run(['memory', 'add', 'before-note'])
  const live=new DatabaseSync(join(home,'tasks.sqlite'))
  try{
    live.prepare("INSERT INTO change_points VALUES('profile','id','project','pending',?,'local only')").run(Date.now()+60000)
    live.exec("INSERT INTO project_changes(profile,id,state) VALUES('profile','id','verifying')")
  }finally{live.close()}
  const item = await run(['backup', 'create'])
  const copy=new DatabaseSync(join(item.path,'tasks.sqlite'),{readOnly:true})
  try{assert.equal(copy.prepare('SELECT count(*) AS n FROM change_points').get().n,0)}finally{copy.close()}
  assert.ok(item.files.includes('runtime.sqlite'))
  assert.ok(!item.files.includes('control.json'))
  assert.equal((await run(['backup', 'verify', item.id])).verified, item.id)
  assert.match(await run(['backup', 'restore', item.id], { fail: true }), /confirm/)
  assert.match(await run(['backup', 'restore', item.id, '--confirm'], { fail: true }), /busy/)
  await run(['memory', 'add', 'after-note'])
  await run(['chat', 'after-backup'])
  await run(['task', 'cancel', task.id])
  const path = join(home, 'workspace', 'untouched.txt')
  await writeFile(path, 'current document')
  await run(['stop'])
  const result = await run(['backup', 'restore', item.id, '--confirm'])
  const restored=new DatabaseSync(join(home,'tasks.sqlite'),{readOnly:true})
  try{assert.equal(restored.prepare("SELECT state FROM project_changes WHERE id='id'").get().state,'unknown')}finally{restored.close()}
  assert.equal(result.restored, item.id)
  assert.ok((await readFile(join(result.previous, 'config.json'))).length)
  assert.equal(await readFile(path, 'utf8'), 'current document')
  await run(['start'])
  assert.equal(await reviewEnabled(), false)
  const notes = JSON.stringify(await run(['memory', 'list']))
  assert.match(notes, /before-note/)
  assert.doesNotMatch(notes, /after-note/)
  assert.equal((await run(['task', 'show', task.id])).state, 'paused')
  assert.equal((await run(['task', 'history', task.id])).runs[0].result, 'saved result')
  await run(['chat', 'inspect-history'])
  const context = JSON.stringify(calls.at(-1).messages)
  assert.match(context, /before-backup/)
  assert.doesNotMatch(context, /after-backup/)
})

test('corrupt snapshots and path traversal are rejected before profile writes', async t => {
  const { run, home, init } = await sandbox(t)
  await run(init)
  const dest = join(dirname(home), 'external backup')
  assert.match(await run(['backup', 'create', '--dir', join(home, 'workspace')], { fail: true }), /workspace/)
  const args = ['--dir', dest]
  const item = await run(['backup', 'create', ...args])
  assert.equal((await run(['backup', 'list', ...args])).backups[0].id, item.id)
  const config = await readFile(join(home, 'config.json'))
  await appendFile(join(item.path, 'config.json'), ' ')
  assert.match(await run(['backup', 'restore', item.id, '--confirm', ...args], { fail: true }), /checksum/)
  assert.match(await run(['backup', 'verify', '../invalid', ...args], { fail: true }), /Invalid backup ID/)
  assert.deepEqual(await readFile(join(home, 'config.json')), config)
})

test('an interrupted restore refuses startup until old files are put back', async t => {
  const { run, init, home } = await sandbox(t)
  await run(init)
  const id = '1727000000000-1122334455667788'
  const dir = join(home, 'before-' + id)
  await mkdir(dir)
  const path = join(home, 'config.json')
  const original = await readFile(path)
  await rename(path, join(dir, 'config.json'))
  await writeFile(path, '{}')
  await writeFile(join(home, 'restore.pending'), JSON.stringify({ id, originals: ['config.json'] }))
  assert.match(await run(['start'], { fail: true }), /backup recover/)
  assert.equal((await run(['backup', 'recover', '--confirm'])).recovered, true)
  assert.deepEqual(await readFile(path), original)
  assert.equal((await run(['start'])).state, 'ready')
})

test('restore cancels pending deliveries and refuses to reinstate a revoked binding', async t => {
  const { run, init, home } = await sandbox(t)
  await run(init)
  await run(['telegram', 'bind', '--owner', '123', '--bot', '87'])
  const binding = JSON.parse(await readFile(join(home, 'config.json'))).telegram
  const box = await mailbox(home, binding)
  box.enqueue(123, 'test reply')
  box.close()
  const backup = await run(['backup', 'create'])
  await run(['backup', 'restore', backup.id, '--confirm'])
  const db = new DatabaseSync(join(home, 'telegram.sqlite'))
  try { assert.equal(db.prepare('SELECT state FROM outbox').get().state, 'cancelled') }
  finally { db.close() }
  await run(['telegram', 'unbind'])
  assert.match(await run(['backup', 'restore', backup.id, '--confirm'], { fail: true }), /revoked owner/)
})

test('automatic retention preserves manual backups and seven daily snapshots', async t => {
  const { run, home, init } = await sandbox(t)
  await run(init)
  const item = await run(['backup', 'create'])
  for (let i = 0; i < 9; i++) await dailyBackup(home, '0.5.0')
  const list = await listBackups(home)
  assert.equal(list.filter(x => x.kind === 'daily').length, 7)
  assert.ok(list.some(x => x.id === item.id))
})

test('daily backup policy survives restart and records a verified snapshot while idle', async t => {
  const { run, home, init } = await sandbox(t)
  await run(init)
  await run(['start'])
  assert.equal((await run(['backup', 'enable'])).auto, true)
  await run(['stop'])
  await run(['start'])
  for (let i = 0; i < 60 && !(await listBackups(home)).length; i++) await wait(200)
  const policy = await run(['backup', 'status'])
  assert.equal(policy.auto, true)
  assert.ok(policy.last && policy.daily)
  assert.equal((await run(['backup', 'verify', policy.last])).verified, policy.last)
  assert.equal((await run(['backup', 'disable'])).auto, false)
})

test('health returns live kernel status, capped history and offline state without prompts', async t => {
  const { run, home, init } = await sandbox(t)
  await run(init)
  assert.equal((await health(home)).status, 'down')
  await run(['start'])
  const sample = await run(['health'])
  assert.equal(sample.status, 'healthy')
  assert.ok(sample.pingMs >= 0 && sample.freeBytes > 0)
  await run(['chat', 'private-test-text'])
  await run(['stop'])
  const { samples } = await run(['health', 'history'])
  assert.ok(samples.length)
  assert.doesNotMatch(JSON.stringify(samples), /private-test-text|test-model|workspace/)
  assert.equal((await health(home)).status, 'down')
})

test('health distinguishes slow kernels, overdue work, delivery review, low disk and outage', () => {
  const now = Date.now()
  const sample = evaluate({ state: 'ready', scheduler: { next: now - 300000 },
    telegram: { verified: true, incoming: 100, outgoing: 1, lastPoll: now, review: [1], errors: {} } },
  { pingMs: 2500, freeBytes: 100, now })
  assert.equal(sample.status, 'degraded')
  assert.deepEqual(sample.reasons, ['kernel-slow', 'task-overdue', 'deliveries-to-review', 'queue-backlog', 'low-disk'])
  assert.equal(evaluate({ state: 'recovering' }, { freeBytes: 5e9, pingMs: null }).status, 'down')
})
