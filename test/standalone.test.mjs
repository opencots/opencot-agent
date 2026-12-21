import test from 'node:test'
import assert from 'node:assert/strict'
import { readFile, writeFile } from 'node:fs/promises'
import { join, dirname } from 'node:path'
import { setTimeout as wait } from 'node:timers/promises'
import { sandbox } from './fixture.mjs'

test('invalid setup can be retried without exposing the profile as a workspace', async t => {
  const { run, home, init } = await sandbox(t)
  assert.match(await run(['init', '--base-url', 'http://example.invalid/v1'], { fail: true }), /HTTPS/)
  for (const path of [home, dirname(home)]) {
    assert.match(await run([...init, '--workspace', path], { fail: true }), /expose the profile/)
  }
  if (process.platform === 'win32') {
    assert.match(await run([...init, '--key-stdin'], { fail: true }), /Expected one API key/)
  }
  assert.equal((await run(init)).state, 'initialized')
})

test('isolated lifecycle, concurrent callers, read-only tools and kernel restart', { timeout: 100_000 }, async t => {
  const { run, home, calls, init } = await sandbox(t)
  assert.equal((await run(['status'])).state, 'stopped')
  assert.match(await run(['start'], { fail: true }), /init/)
  await run(init)
  assert.match(await run(init, { fail: true }), /Already initialized/)
  await writeFile(join(home, 'workspace', 'note.txt'), 'AGENT_FIXTURE_42')
  const started = await run(['start'])
  assert.equal(started.state, 'ready')
  assert.equal((await run(['start'])).kernelPid, started.kernelPid)
  assert.match(await run([...init, '--force'], { fail: true }), /busy/)
  assert.equal((await run(['doctor'])).protocol, 2)
  assert.match(await run(['chat', '--session', '../bad', 'test'], { fail: true }), /Invalid session/)
  assert.equal(calls.length, 0)
  const [first, second, ping] = await Promise.all([
    run(['chat', '--session', 'one', 'slow-one']),
    run(['chat', '--session', 'two', 'fast-two']),
    run(['doctor']),
  ])
  assert.equal(first.reply, 'alpha')
  assert.equal(second.reply, 'beta')
  assert.notEqual(first.runId, second.runId)
  assert.equal(ping.kernelPid, started.kernelPid)
  assert.ok(calls.every(c => c.url === '/v1/chat/completions'))
  assert.ok(calls.every(c => c.tools.includes('read') &&
    c.tools.every(x => ['read', 'list_dir', 'file_search', 'grep_search', 'read_file'].includes(x))))
  const file = await run(['chat', '--session', 'files', 'Read the fixture'])
  assert.match(file.reply, /AGENT_FIXTURE_42/)
  process.kill(started.kernelPid)
  let live
  for (let n = 0; n < 50; n++) {
    await wait(150)
    live = await run(['status'])
    if (live.state === 'ready' && live.kernelPid !== started.kernelPid) break
  }
  assert.notEqual(live.kernelPid, started.kernelPid)
  assert.equal(live.restarts, 1)
  assert.equal((await run(['chat', '--session', 'one'], { input: '继续' })).reply, '本地回答 ✓')
  const previous = JSON.stringify(calls.at(-1).messages)
  assert.match(previous, /slow-one/)
  assert.doesNotMatch(previous, /fast-two/)
  assert.equal((await run(['stop'])).state, 'stopped')
  assert.equal((await run(['stop'])).state, 'stopped')
  await run(['start'])
  assert.equal((await run(['doctor', '--probe'])).probe, 'answered')
})

test('overlapping turns in the same session and premature stop are refused', { timeout: 30_000 }, async t => {
  const { run, init, blocked, release } = await sandbox(t)
  await run(init)
  await run(['start'])
  const first = run(['chat', 'hold-this-turn'])
  try {
    await Promise.race([blocked.promise, first])
    assert.equal((await run(['status'])).active, 1)
    assert.match(await run(['chat', 'second'], { fail: true }), /already running/)
    assert.match(await run(['stop'], { fail: true }), /turn is running/)
  } finally {
    release.resolve()
    await first
  }
  assert.equal((await run(['status'])).active, 0)
})

test('environment key is required, scoped to the provider and never in the profile', async t => {
  const { run, calls, home, init } = await sandbox(t)
  const key = 'fixture-not-a-real-api-key'
  await run([...init, '--auth', 'env'])
  assert.match(await run(['start'], { fail: true }), /OPENCOT_AGENT_API_KEY/)
  const data = await run(['start'], { key })
  assert.equal(data.auth, 'env')
  await run(['chat', 'hello'])
  assert.equal(calls.at(-1).auth, 'Bearer ' + key)
  for (const name of ['config.json', 'control.json', 'runtime.sqlite']) {
    assert.ok(!(await readFile(join(home, name))).includes(Buffer.from(key)))
  }
})

test('Windows stored credentials survive a full stop and start', { skip: process.platform !== 'win32' }, async t => {
  const { run, calls, init } = await sandbox(t)
  const key = 'windows-only-credential-fixture'
  await run([...init, '--key-stdin'], { input: key + '\n' })
  for (let i = 0; i < 2; i++) {
    await run(['start'])
    await run(['chat', 'check'])
    assert.equal(calls.at(-1).auth, 'Bearer ' + key)
    await run(['stop'])
  }
})
