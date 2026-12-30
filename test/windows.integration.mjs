// SPDX-License-Identifier: MIT
// Explicit opt-in only. Creates a temporary SCM service in an elevated Windows
// terminal. The usual npm test suite must never register a system service.
import assert from 'node:assert/strict'
import test from 'node:test'
import { access, readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { setTimeout as wait } from 'node:timers/promises'
import { sandbox } from './fixture.mjs'
import { deploymentName } from '../src/windows.mjs'
import { openConsole } from '../src/web.mjs'
import { candidate, fixture } from './release-fixture.mjs'
import { artifactPath } from '../src/release.mjs'
import { version } from '../src/profile.mjs'

test('stopped SCM model changes preserve registration and separate service and user keys', {
  skip: process.platform !== 'win32' || process.env.OPENCOT_TEST_SCM !== '1',
}, async t => {
  const { home, run, init, calls }=await sandbox(t)
  const service=action=>run(['service',action])
  await run(init)
  const userKey='fixture-model-windows-user'
  const key='fixture-model-windows-service'
  assert.equal((await service('status')).installed,false)
  try {
    const current=await service('install')
    await run(['models','use','default'],{fail:true})
    await service('stop')
    await run(['models','add','other','--base-url',init[2],'--model','service-test','--key-stdin'],{input:userKey})
    await run(['models','use','other'],{key,fail:true})
    assert.equal((await run(['models','list'])).active,'default')
    await run(['models','use','other','--service'],{key})
    const started=await service('start')
    assert.equal(started.name,current.name)
    assert.equal(started.account,current.account)
    assert.equal(started.autoStart,current.autoStart)
    await run(['chat','service model'])
    assert.equal(calls.at(-1).auth,'Bearer '+key)
    assert.equal(calls.at(-1).model,'service-test')
    await service('stop')
    const token='oct_LOCAL_TEST_VALUE_NOT_A_CREDENTIAL'
    await run(['models','add','oct','--kind','token','--model','platform','--auth','env'])
    await run(['models','use','oct','--service'],{key:token})
    await run(['models','fallback','other','--confirm','--service'],{key:token,fallbackKey:key})
    assert.equal((await run(['models','list'])).fallback,'other')
    await run(['models','fallback','off','--service'],{key:token})
    await run(['models','use','other','--service'],{key})
    assert.equal((await service('start')).agent.state,'ready')
    assert.equal((await service('status')).name,deploymentName(home))
    for(const file of [join(home,'config.json'),join(process.env.ProgramFiles,current.name,'credentials.bin')]){
      const bytes=await readFile(file)
      for(const secret of [userKey,key,token])assert.ok(!bytes.includes(Buffer.from(secret)))
    }
  } finally {
    await service('uninstall')
  }
  await run(['start'])
  await run(['chat','user model'])
  assert.equal(calls.at(-1).auth,'Bearer '+userKey)
})

test('Windows service lifecycle, credentials, session 0 recovery and cleanup', {
  skip: process.platform !== 'win32' || process.env.OPENCOT_TEST_SCM !== '1',
}, async t => {
  const { home, run, init, calls } = await sandbox(t)
  const service = (action, options) => run(['service', action], options)
  const name = deploymentName(home)
  const key = 'service-fixture-not-a-secret'
  const userKey = 'interactive-fixture-key'
  const root = join(process.env.ProgramFiles, name)
  const status = () => run(['status'])
  await run([...init, '--key-stdin'], { input: userKey })
  const before = await service('status')
  assert.equal(before.name, name)
  assert.equal(before.installed, false)
  assert.match(await service('install', { fail: true }), /OPENCOT_AGENT_API_KEY/)
  assert.equal((await service('status')).installed, false)
  try {
    const installed = await service('install', { key })
    assert.equal(installed.account, 'NT SERVICE\\' + name)
    assert.equal(installed.autoStart, true)
    assert.equal(installed.agent.service.name, name)
    assert.equal(installed.agent.state, 'ready')
    const web = await openConsole(home)
    try {
      const { origin, hash } = new URL(web.url)
      let token = hash.slice(1)
      const call = async (path, body = {}, code = 200) => {
        const response = await fetch(origin + '/api/' + path, {
          method: 'POST', body: JSON.stringify(body),
          headers: { Origin: origin, Authorization: 'Bearer ' + token, 'Content-Type': 'application/json' },
        })
        const data = await response.json()
        assert.equal(response.status, code, data.error)
        return data
      }
      token = (await call('login')).session
      assert.equal((await call('instance')).installed, true)
      const overview = await call('overview')
      assert.equal(overview.instance.service, name)
      assert.equal(JSON.stringify(overview).includes(key), false)
      await call('power', { action: 'stop' })
      assert.equal((await call('overview')).instance.state, 'stopped')
      await call('configure', { revision: overview.config.revision, model: 'other',
        auth: 'none', baseUrl: init[2] }, 409)
      await call('power', { action: 'start' })
      assert.equal((await call('overview')).instance.service, name)
      t.diagnostic('Web console controlled the existing Windows service without replacing its profile')
    } finally { web.close() }
    assert.equal((await service('disable')).autoStart, false)
    assert.equal((await service('enable')).autoStart, true)
    assert.match(await run(['start', '--foreground'], { fail: true }), /Uninstall/)
    assert.equal((await run(['doctor', '--probe'])).probe, 'answered')
    assert.equal(calls.at(-1).auth, 'Bearer ' + key)
    const task = await run(['task', 'add', '--message', 'service fixture', '--every', '1h'])
    const check = async (target, select) => {
      const old = await status()
      assert.equal(old.service.name, name)
      assert.equal(old.home, home)
      const pid = select(old)
      assert.ok(pid > 0)
      process.kill(pid, 'SIGKILL')
      const deadline = Date.now() + 50000
      while (Date.now() < deadline) {
        await wait(500)
        const state = await status().catch(() => null)
        if (state?.state === 'ready' && state.service?.name === name && select(state) !== pid) {
          if (target === 'kernel') {
            assert.equal(state.pid, old.pid)
            assert.equal(state.restarts, 1)
          } else {
            assert.notEqual(state.service.hostPid, old.service.hostPid)
            assert.notEqual(state.pid, old.pid)
            assert.notEqual(state.kernelPid, old.kernelPid)
          }
          assert.equal((await run(['task', 'show', task.id])).state, 'active')
          assert.equal((await run(['doctor', '--probe'])).probe, 'answered')
          assert.equal(calls.at(-1).auth, 'Bearer ' + key)
          t.diagnostic(target + ' recovered, task and service credential retained')
          return
        }
      }
      assert.fail(target + ' did not recover: ' + JSON.stringify(await service('logs')))
    }
    await check('kernel', x => x.kernelPid)
    await check('worker', x => x.pid)
    await check('host', x => x.service.hostPid)
    assert.equal((await service('restart')).agent.state, 'ready')
    assert.equal((await run(['stop'])).state, 'stopped')
    assert.equal((await service('status')).state, 'stopped')
    const rotated = 'rotated-fixture-key'
    await service('refresh', { key: rotated })
    assert.equal((await run(['start'])).state, 'ready')
    await run(['chat', 'changed key'])
    assert.equal(calls.at(-1).auth, 'Bearer ' + rotated)
    const events = (await service('logs')).events.join('\n')
    assert.match(events, /worker-exit/)
    assert.match(events, /kernel-ready/)
    assert.match(events, /stop-request/)
    for (const file of [join(root, 'credentials.bin'), ...['service.log', 'config.json', 'runtime.sqlite'].map(f => join(home, f))]) {
      const bytes = await readFile(file)
      for (const raw of [key, rotated, userKey]) assert.ok(!bytes.includes(Buffer.from(raw)))
    }
  } finally {
    await service('uninstall')
  }
  assert.equal((await service('status')).installed, false)
  await assert.rejects(access(root), { code: 'ENOENT' })
  await run(['start'])
  await run(['chat', 'personal profile'])
  assert.equal(calls.at(-1).auth, 'Bearer ' + userKey)
})

test('manual stop during SCM backoff prevents the pending retry from launching a worker', {
  skip: process.platform !== 'win32' || process.env.OPENCOT_TEST_SCM !== '1',
}, async t => {
  const { home, run, init } = await sandbox(t)
  await run(init)
  const service = action => run(['service', action])
  assert.equal((await service('status')).installed, false)
  try {
    const { agent } = await service('install')
    assert.equal(agent.service.name, deploymentName(home))
    process.kill(agent.service.hostPid, 'SIGKILL')
    await wait(800)
    assert.equal((await run(['stop'])).state, 'stopped')
    await wait(6500)
    assert.equal((await service('status')).state, 'stopped')
    assert.match((await service('logs')).events.join('\n'), /skipped-queued-restart/)
    assert.equal((await service('start')).agent.state, 'ready')
  } finally {
    await service('uninstall')
  }
})

test('service mode keeps the account and credentials across runtime rollback and manual restore', {
  skip: process.platform !== 'win32' || process.env.OPENCOT_TEST_SCM !== '1',
}, async t => {
  const { home, run, init, calls } = await sandbox(t)
  await run([...init, '--auth', 'env'])
  const service = (action, opts) => run(['service', action], opts)
  const initial = await service('status')
  assert.equal(initial.installed, false)
  assert.equal(initial.name, deploymentName(home))
  const key = 'service-upgrade-fixture'
  try {
    const registration = await service('install', { key })
    assert.equal(registration.name, initial.name)
    await run(['memory', 'add', 'stored before'])
    const copy = await run(['backup', 'create'])
    await run(['memory', 'add', 'stored later'])
    await service('stop')
    await run(['backup', 'restore', copy.id, '--confirm'])
    const cache = join(process.env.ProgramFiles, initial.name, 'updates')
    const simulated = await fixture(false)
    const info = await simulated.latest()
    const active = { version: candidate, digest: info.bundle.digest }
    await writeFile(artifactPath(cache, active), await simulated.fetchRelease(info), { flag: 'wx' })
    await writeFile(join(cache, 'state.json'), JSON.stringify({ active, previous: { version }, auto: false }), { flag: 'wx' })
    const upgraded = await service('start')
    assert.equal(upgraded.agent.version, candidate)
    const result = await run(['update', 'rollback'])
    assert.equal(result.current, version)
    assert.equal((await run(['status'])).service.hostPid, upgraded.agent.service.hostPid)
    const notes = JSON.stringify(await run(['memory', 'list']))
    assert.match(notes, /stored before/)
    assert.doesNotMatch(notes, /stored later/)
    assert.equal((await run(['health'])).status, 'healthy')
    await run(['doctor', '--probe'])
    assert.equal(calls.at(-1).auth, 'Bearer ' + key)
  } finally { await service('uninstall') }
})

test('Windows service: dedicated cloud login receiver, separate stored fallback and account data', {
  skip:process.platform!=='win32'||process.env.OPENCOT_TEST_SCM!=='1',
},async t=>{
  const {home,run,init,calls}=await sandbox(t)
  const {Models}=await import('../src/models.mjs')
  const {Identity}=await import('../src/cloud.mjs')
  const manager=new Models(home,new Identity(home,false,async()=>({
    signedIn:true,accountId:'fixture',accountModels:['test-platform'],
  })))
  await run([...init,'--key-stdin'],{input:'user-test-key'})
  await manager.command({action:'add',kind:'account',name:'cloud',model:'test-platform'})
  await manager.command({action:'use',name:'cloud'})
  await manager.command({action:'fallback',name:'default',confirm:true})
  const service=(action,opts)=>run(['service',action],opts)
  assert.match(await service('install',{fail:true}),/FALLBACK_API_KEY/)
  assert.equal((await service('status')).installed,false)
  try {
    const fallbackKey='virtual-account-fixture'
    await service('install',{fallbackKey})
    assert.equal((await run(['account','status','--service'])).signedIn,false)
    const begin=await manager.account({action:'login',service:true})
    assert.equal(new URL(begin.loginUrl).origin,'https://dev.opencot.ai')
    assert.equal(new URLSearchParams(new URL(begin.loginUrl).hash.slice(1)).get('client_id'),'opencot-agent')
    await manager.account({action:'cancel',id:begin.id,service:true})
    await access(join(home,'runtime.agent-service.sqlite'))
    await assert.rejects(access(join(home,'runtime.agent-id.sqlite')))
    await run(['chat','fallback in service'])
    assert.equal(calls.at(-1).auth,'Bearer '+fallbackKey)
    assert.equal((await run(['status'])).lastSelection.fallback,true)
    await service('restart')
    assert.equal((await run(['account','logout','--service'])).signedIn,false)
    await run(['chat','again'])
    assert.equal(calls.at(-1).auth,'Bearer '+fallbackKey)
  } finally {await service('uninstall')}
  await run(['start'])
  await run(['chat','user fallback'])
  assert.equal(calls.at(-1).auth,'Bearer user-test-key')
})
