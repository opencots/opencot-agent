import test from 'node:test'
import assert from 'node:assert/strict'
import { join } from 'node:path'
import { writeFile } from 'node:fs/promises'
import { setTimeout as wait } from 'node:timers/promises'
import { DatabaseSync } from 'node:sqlite'
import { sandbox } from './fixture.mjs'

async function finished(run, id, count = 1) {
  let runs
  for (let n = 0; n < 45; n++) {
    runs = (await run(['task', 'history', id])).runs
    if (runs.length >= count && runs[0].finished) return runs[0]
    await wait(150)
  }
  assert.fail('No completed dispatch: ' + JSON.stringify(runs))
}

test('Beijing cron through host-core, background run, history across restart, pause and cancellation', async t => {
  const { init, run, calls } = await sandbox(t)
  await run(init)
  await run(['start'])
  const task = await run(['task', 'add', '--cron', '0 9 * * *', '--tz', 'Asia/Shanghai', 'fast-two'])
  assert.match(task.nextLocal, /09:00:00$/)
  assert.equal(new Date(task.next).getUTCHours(), 1)
  assert.match(await run(['task', 'add', '--cron', 'not cron', 'test'], { fail: true }), /schedule.next/)
  assert.match(await run(['task', 'add', '--notify', 'changes', 'test'], { fail: true }), /Bind Telegram/)
  await run(['task', 'run', task.id])
  const done = await finished(run, task.id)
  assert.equal(done.result, 'beta')
  assert.deepEqual(calls[0].tools.sort(), ['file_search', 'grep_search', 'list_dir', 'read'])
  assert.equal((await run(['task', 'pause', task.id])).state, 'paused')
  await run(['stop'])
  await run(['start'])
  const after = await run(['task', 'show', task.id])
  assert.equal(after.state, 'paused')
  assert.equal(after.last.dispatch, done.dispatch)
  assert.equal((await run(['task', 'resume', task.id])).state, 'active')
  await run(['task', 'cancel', task.id])
  assert.equal((await run(['task', 'show', task.id])).state, 'cancelled')
  assert.equal(calls.length, 1)
})

test('watching unchanged bytes avoids a model call, change runs again and user cancellation stops active work', async t => {
  const { init, run, home, calls, blocked, release } = await sandbox(t)
  await run(init)
  const file = join(home, 'workspace', 'state.txt')
  await writeFile(file, 'v1')
  await run(['start'])
  const task = await run(['task', 'add', '--watch', 'state.txt', 'fast-two'])
  assert.equal((await finished(run, task.id)).result, 'beta')
  await run(['task', 'run', task.id])
  assert.match((await finished(run, task.id, 2)).result, /无变化/)
  assert.equal(calls.length, 1)
  await writeFile(file, 'v2')
  await run(['task', 'run', task.id])
  assert.equal((await finished(run, task.id, 3)).result, 'beta')
  assert.equal(calls.length, 2)
  assert.match(await run(['task', 'add', '--watch', '../config.json'], { fail: true }), /relative/)
  const active = await run(['task', 'add', 'hold-this-turn'])
  await Promise.race([blocked.promise, wait(10000, null, { ref: false })])
  assert.equal(calls.length, 3)
  await run(['task', 'cancel', active.id])
  release.resolve()
  assert.equal((await finished(run, active.id)).state, 'cancelled')
})

test('daily maintenance uses the Rust memory store and notes are recalled after restart', async t => {
  const { init, run, calls, home } = await sandbox(t)
  await run(init)
  await run(['start'])
  const note = await run(['memory', 'add', 'Tangerine project codename is EARLY_BIRD'])
  assert.match(await run(['memory', 'add', 'api_key=not-a-real-credential'], { fail: true }), /SECRET_REJECTED|failed/)
  assert.equal((await run(['memory', 'list'])).items.length, 1)
  assert.equal((await run(['memory', 'preview'])).checked, 1)
  assert.equal((await run(['memory', 'maintain'])).report.purged, 0)
  const timer = await run(['memory', 'schedule', '03:15', '--tz', 'Asia/Shanghai'])
  assert.match(timer.nextLocal, /03:15:00$/)
  await run(['stop'])
  const db = new DatabaseSync(join(home, 'tasks.sqlite'))
  db.exec('UPDATE maintenance SET due=1')
  db.close()
  await run(['start'])
  await run(['chat', '--session', 'after-restart', 'Tangerine'])
  assert.match(JSON.stringify(calls.at(-1).messages), /EARLY_BIRD/)
  let history
  for (let n = 0; n < 15; n++) {
    history = await run(['memory', 'history'])
    if (history.last) break
    await wait(100)
  }
  assert.equal(history.runs.filter(r => r.trigger === 'agent-daily').length, 1)
  assert.ok(history.due > Date.now())
  assert.equal((await run(['memory', 'forget', note.id])).forgotten, true)
  assert.equal((await run(['memory', 'list'])).items.length, 0)
  const result = await run(['memory', 'search', 'Tangerine'])
  assert.equal(result.hits.length, 0)
})

test('an offline one-shot is skipped or caught up once on restart', async t => {
  const { init, run, calls, home } = await sandbox(t)
  await run(init)
  await run(['start'])
  const later = new Date(Date.now() + 600000).toISOString()
  const add = mode => run(['task', 'add', '--at', later, '--missed', mode, '--message', 'reminder'])
  const a = await add('once')
  const b = await add('skip')
  await run(['stop'])
  const db = new DatabaseSync(join(home, 'tasks.sqlite'))
  db.prepare('UPDATE tasks SET due=?').run(Date.now() - 120000)
  db.close()
  await run(['start'])
  assert.equal((await finished(run, a.id)).result, 'reminder')
  assert.equal((await finished(run, b.id)).state, 'skipped')
  await run(['stop'])
  await run(['start'])
  assert.equal((await run(['task', 'history', a.id])).runs.length, 1)
  assert.equal(calls.length, 0)
})
