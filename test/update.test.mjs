// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import test from 'node:test'
import { createHash } from 'node:crypto'
import { dirname, join } from 'node:path'
import { readFile, writeFile } from 'node:fs/promises'
import { setTimeout as wait } from 'node:timers/promises'
import { releaseInfo, fetchRelease, compare, unpack } from '../src/release.mjs'
import { idle, Maintenance, supervise } from '../src/maintenance.mjs'
import { version } from '../src/profile.mjs'
import { request, status } from '../src/ipc.mjs'
import { sandbox } from './fixture.mjs'

import { archive, candidate, fixture, metadata } from './release-fixture.mjs'

const windows = process.platform === 'win32' && process.arch === 'x64'
const digest = data => createHash('sha256').update(data).digest('hex')

test('only fixed stable releases and matching hashes can reach extraction', async () => {
  assert.ok(compare('1.10.0', '1.9.9') > 0)
  assert.throws(() => compare('1.2.3-beta', '1.2.3'))
  const bytes = Buffer.from('demo')
  const { data, sums } = metadata(bytes)
  const info = releaseInfo(data)
  for (const extra of [{ draft: true }, { prerelease: true }, { tag_name: 'v1.2.3-alpha' },
    { assets: [...data.assets, data.assets[0]] }, { assets: [{ ...data.assets[0], browser_download_url: 'https://example.com' }] }]) {
    assert.throws(() => releaseInfo({ ...data, ...extra }))
  }
  await assert.rejects(fetchRelease(info, undefined, () => Buffer.from('tampered')), /checksums/)
  await assert.rejects(fetchRelease(info, undefined, url => url.endsWith('SHA256SUMS') ? sums : Buffer.from('edit')), /checksum/)
  assert.throws(() => unpack(bytes, { digest: '0'.repeat(64) }), /checksum/)
  const tar = archive({ 'src/../escape': bytes })
  assert.throws(() => unpack(tar, { digest: digest(tar) }), /Incompatible runtime/)
})

test('maintenance defers for local work, scheduled jobs, approvals and queued messages', () => {
  assert.ok(idle({ state: 'ready' }))
  for (const busy of [{ active: 1 }, { state: 'recovering' }, { scheduler: { active: 1 } },
    { telegram: { incoming: 1 } }, { telegram: { waiting: 1 } }, { telegram: { outgoing: 1 } }]) {
    assert.equal(idle({ state: 'ready', ...busy }), false)
  }
})

async function launch(home, options) {
  const report = Promise.withResolvers()
  const finished = supervise(home, report.resolve, undefined, options)
  finished.catch(report.reject)
  const ready = await report.promise
  return { ready, async stop() { await request(home, 'stop'); await finished } }
}

async function switched(home, result) {
  for (let n = 0; n < 140; n++) {
    const update = await request(home, 'update', { action: 'status' }).catch(() => null)
    if (update?.last?.result === result) return update
    await wait(150)
  }
  assert.fail('Did not switch to ' + result)
}

test('automatic upgrade runs the new kernel, survives restart, and supports rollback', { skip: !windows }, async t => {
  const { home, run, init } = await sandbox(t)
  await run(init)
  const options = { source: await fixture(false), cache: join(dirname(home), 'cache') }
  let worker = await launch(home, options)
  try {
    const job = await run(['task', 'add', '--message', 'persist', '--every', '1h'])
    await run(['update', 'enable'])
    const updated = await switched(home, 'installed')
    assert.equal(updated.current, candidate)
    assert.equal((await run(['doctor', '--probe'])).version, candidate)
    assert.equal((await run(['backup', 'verify', updated.last.backup])).verified, updated.last.backup)
    await worker.stop()
    worker = await launch(home, options)
    assert.equal(worker.ready.version, candidate)
    assert.equal((await run(['update', 'rollback'])).current, version)
    assert.equal((await run(['task', 'show', job.id])).state, 'active')
    assert.equal((await run(['update', 'status'])).auto, false)
  } finally { await worker.stop() }
})

test('failed upgrade restores the previous database and configuration and blocks a retry loop', { skip: !windows }, async t => {
  const { home, run, init } = await sandbox(t)
  await run(init)
  const config = await readFile(join(home, 'config.json'))
  const worker = await launch(home, { source: await fixture(true), cache: join(dirname(home), 'failed') })
  try {
    await run(['memory', 'add', 'pre-upgrade note'])
    await request(home, 'update', { action: 'apply' })
    const result = await switched(home, 'restored')
    assert.equal(result.blocked, candidate)
    assert.equal((await status(home)).version, version)
    assert.deepEqual(await readFile(join(home, 'config.json')), config)
    assert.match(JSON.stringify(await run(['memory', 'list'])), /pre-upgrade note/)
    assert.equal((await run(['doctor', '--probe'])).probe, 'answered')
  } finally { await worker.stop() }
})

test('a power interruption before readiness recovers the previous state on next launch', async t => {
  const { home, run, init } = await sandbox(t)
  await run(init)
  const cache = join(dirname(home), 'interrupted')
  const ops = new Maintenance(home, cache)
  await ops.init()
  ops.switchTo = { version: candidate, digest: '0'.repeat(64) }
  await ops.prepare()
  const prior = await readFile(join(home, 'config.json'))
  await writeFile(join(home, 'config.json'), '{}')
  const recovering = new Maintenance(home, cache)
  await recovering.init()
  assert.deepEqual(await readFile(join(home, 'config.json')), prior)
  assert.equal(recovering.summary().last.result, 'restored')
})
