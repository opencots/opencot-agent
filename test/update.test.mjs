// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import test from 'node:test'
import { createHash, generateKeyPairSync, sign } from 'node:crypto'
import { artifactPath } from '../src/release.mjs'
import { catalog, signedContent, storeRelease, stageRelease } from '../src/runtime-catalog.mjs'
import { dirname, join } from 'node:path'
import { readFile, writeFile } from 'node:fs/promises'
import { setTimeout as wait } from 'node:timers/promises'
import { releaseInfo, fetchManifest, fetchRelease, fetchSignedRelease, compare, unpack } from '../src/release.mjs'
import { allowed, settings } from '../src/runtime-policy.mjs'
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

async function localFeed(home, broken = false) {
  const {publicKey:key, privateKey} = generateKeyPairSync('ed25519')
  const dir = join(dirname(home),'inbox')
  const source = await fixture(broken)
  const bytes = await source.fetchRelease(await source.latest())
  const ref = {version:candidate, digest:digest(bytes), format:2,channel:'stable',protocol:1,schema:1,
    minLauncher:'0.9.58', rollbackFloor:'0.9.56',nodeHash:'1'.repeat(64),hostHash:'2'.repeat(64)}
  ref.signature = sign(null,signedContent(ref),privateKey).toString('base64')
  await storeRelease(dir,ref,bytes,key)
  return {feed:{dir,key}, cache:join(dirname(home),'user-cache'), ref, privateKey, bytes}
}

test('local catalog checks the publisher, version and exact bytes at the receiving instance', async t => {
  const {home} = await sandbox(t)
  const {feed:{dir,key},cache,ref} = await localFeed(home,true)
  assert.deepEqual(await catalog(dir,key),[ref])
  assert.deepEqual(await catalog(dir,generateKeyPairSync('ed25519').publicKey),[])
  await assert.rejects(stageRelease(dir,cache,{...ref,version:'1.2.3'},key))
  await writeFile(artifactPath(dir,ref),'tampered')
  await assert.rejects(stageRelease(dir,cache,ref,key),/checksum/)
  await assert.rejects(readFile(artifactPath(cache,ref)),{code:'ENOENT'})
})

test('local upgrades defer when busy, recheck after staging, and allow cancelling the queue', {skip:!windows}, async t => {
  const {home} = await sandbox(t)
  const {feed,cache} = await localFeed(home,true)
  const m = new Maintenance(home,cache,undefined,feed)
  await m.init()
  let busy = true
  m.begin(()=>!busy,()=>assert.fail('busy instance rotated'))
  try {
    assert.equal((await m.command('update','local-poll')).queued,candidate)
    let calls = 0
    m.canSwitch = () => ++calls === 1
    assert.equal((await m.command('update','local-poll')).queued,candidate)
    assert.equal(calls,2)
    assert.equal((await m.command('update','local-disable')).queued,null)
    await m.command('update','local-poll')
    assert.equal(m.summary().follow,false)
    assert.equal(m.summary().queued,null)
    await assert.rejects(m.command('update','local-select:../../bad'))
  } finally { await m.close() }
})

test('migration retains the local policy and the independent online consent', () => {
  assert.deepEqual(settings({auto:false},true),{policy:'recommended',online:false})
  assert.deepEqual(settings({follow:false,auto:false},true),{policy:'manual',online:false})
  assert.deepEqual(settings({auto:true},true),{policy:'recommended',online:true})
  assert.deepEqual(settings({follow:false,auto:false,last:{result:'rolled-back'}},true),
    {policy:'pinned',online:false})
  assert.ok(allowed({version:'0.9.57'},'0.9.58',{rollbackFloor:'0.9.56'}))
  assert.equal(allowed({version:'0.9.57'},'0.9.58',{rollbackFloor:'0.9.58'}),false)
  assert.equal(allowed({version:'0.9.57'},'0.9.58',{schema:2}),false)
})

test('recommended, stable, pinned and manual use one durable queue for both local catalogs', {skip:!windows}, async t => {
  const {home} = await sandbox(t)
  const {feed,cache,privateKey,ref,bytes} = await localFeed(home,true)
  feed.shared = join(dirname(home),'shared')
  async function publish(patch) {
    const target = {...ref,...patch}
    target.signature = sign(null,signedContent(target),privateKey).toString('base64')
    await storeRelease(feed.shared,target,bytes,feed.key)
  }
  await publish({version:'98.1.2',channel:'dev'})
  await publish({version:'98.1.3',protocol:2})
  let m = new Maintenance(home,cache,undefined,feed)
  const start = async () => {
    await m.init()
    m.begin(()=>false,()=>assert.fail('rotated while busy'))
  }
  const call = action => m.command('update',action)
  await start()
  try {
    const first = await call('local-poll')
    assert.equal(first.policy,'recommended')
    assert.equal(first.incompatible,'98.1.3')
    assert.deepEqual(first.versions,['98.1.2',candidate])
    assert.equal(first.queued,'98.1.2')
    assert.equal(first.online,false)
    assert.equal(first.auto,true)
    assert.equal((await call('local-policy:stable')).queued,candidate)
    assert.equal((await call('disable')).follow,false)
    assert.equal((await call('local-poll')).queued,null)
    assert.equal((await call('local-apply')).queued,'98.1.2')
    const pin = await call('local-select:'+candidate)
    assert.equal(pin.auto,false)
    assert.equal(pin.pinned,candidate)
    assert.equal(pin.policy,'pinned')
    await m.close()
    m = new Maintenance(home,cache,undefined,feed)
    await start()
    assert.equal((await call('local-poll')).queued,candidate)
    assert.equal((await call('local-policy:manual')).queued,null)
    await assert.rejects(call('local-policy:bogus'))
    await assert.rejects(call('local-select:98.1.3'))
    assert.equal((await call('enable')).auto,true)
    assert.equal(m.summary().online,false)
    await publish({version:candidate,channel:'dev'})
    const conflict = await call('local-check')
    assert.equal(conflict.catalogError,true)
    assert.deepEqual(conflict.versions,['98.1.2'])
    await m.persist({queued:'98.1.2',queueKind:'once',active:{version:'99.0.0'}})
    m.canSwitch = () => true
    assert.equal((await call('local-poll')).queued,null)
    assert.equal(m.summary().failed,undefined)
  } finally {await m.close()}
})

test('packaged online checks import only signed artifacts and cannot bypass a pinned version', {skip:!windows}, async t => {
  const {home} = await sandbox(t)
  const {feed,cache,ref,bytes} = await localFeed(home,true)
  const {data} = metadata(bytes)
  assert.throws(()=>releaseInfo(data,true))
  const asset = (name,b) => ({name,state:'uploaded',digest:'sha256:'+digest(b),size:b.length,
    browser_download_url:'https://github.com/opencots/opencot-agent/releases/download/v'+candidate+'/'+name})
  const manifest = Buffer.from(JSON.stringify(ref))
  data.assets = [asset('agent-release.json',manifest),asset('agent-release.tgz',bytes)]
  const release = releaseInfo(data,true)
  await assert.rejects(fetchManifest(release,undefined,()=>Buffer.from('bad')))
  let valid = false, downloads = 0
  const source = {
    latest: async (_,signed) => {assert.equal(signed,true); return release},
    fetchManifest: async info => valid ? fetchManifest(info,undefined,()=>manifest) : {...ref,signature:'invalid'},
    fetchSignedRelease: async info => {downloads++;return fetchSignedRelease(info,undefined,()=>bytes)},
  }
  const dir = join(dirname(home),'download')
  const m = new Maintenance(home,cache,source,{...feed,dir})
  await m.init()
  m.begin(()=>false,()=>assert.fail('unexpected rotation'))
  const call = action => m.command('update',action)
  try {
    await call('local-policy:pinned')
    await assert.rejects(call('check'))
    assert.equal(m.summary().onlineError,true)
    assert.equal(downloads,0)
    valid = true
    const s = await call('check')
    assert.equal(downloads,1)
    assert.equal(s.onlineError,false)
    assert.equal(s.online,false)
    assert.equal(s.queued,null)
    assert.equal(s.available,true)
    assert.deepEqual(await catalog(dir,feed.key),[ref])
    assert.equal((await call('local-online-enable')).online,true)
    assert.equal((await call('local-poll')).queued,null)
    assert.equal((await call('local-online-disable')).online,false)
    assert.equal((await call('local-policy:recommended')).queued,candidate)
  } finally {await m.close()}
})

test('fresh instances follow a signed local release, rollback pins across restart and follows again on request', {skip:!windows}, async t => {
  const {home,run,init} = await sandbox(t)
  await run(init)
  const options = await localFeed(home)
  let worker = await launch(home,options)
  try {
    const result = await switched(home,'installed')
    assert.equal(result.current,candidate)
    assert.equal(result.previous,version)
    assert.equal(result.follow,true)
    await request(home,'update',{action:'local-rollback'})
    assert.equal((await switched(home,'rolled-back')).current,version)
    await worker.stop()
    worker = await launch(home,options)
    const pinned = await request(home,'update',{action:'local-poll'})
    assert.equal(pinned.current,version)
    assert.equal(pinned.follow,false)
    assert.equal(pinned.policy,'pinned')
    assert.equal(pinned.pinned,version)
    await request(home,'update',{action:'local-enable'})
    assert.equal((await switched(home,'installed')).current,candidate)
  } finally {await worker.stop()}
})

test('failed signed upgrade restores the profile and does not requeue the same release', {skip:!windows}, async t => {
  const {home,run,init} = await sandbox(t)
  await run(init)
  const before = await readFile(join(home,'config.json'))
  const worker = await launch(home,await localFeed(home,true))
  try {
    assert.equal((await switched(home,'restored')).current,version)
    const result = await request(home,'update',{action:'local-poll'})
    assert.equal(result.blocked,candidate)
    assert.equal(result.queued,null)
    assert.deepEqual(await readFile(join(home,'config.json')),before)
  } finally { await worker.stop() }
})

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
