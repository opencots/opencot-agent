// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import { setTimeout as wait } from 'node:timers/promises'
import { credentials, deploymentName, manage, profileId } from '../src/windows.mjs'
import { monitorKernel, serve } from '../src/service.mjs'
import { load } from '../src/profile.mjs'
import { sandbox } from './fixture.mjs'

test('Windows registration is per profile, stable across case changes and rejects extra arguments', async t => {
  assert.equal(deploymentName('C:\\Foo'), deploymentName('c:\\foo'))
  assert.notEqual(deploymentName('C:\\Foo'), deploymentName('C:\\Foo2'))
  assert.match(deploymentName('D:\\工作 空间'), /^OpenCoTAgent-[0-9a-f]{20}$/)
  await assert.rejects(manage('bad', 'unknown'), /Unknown service action/)
  const { run } = await sandbox(t)
  assert.match(await run(['service', 'stop', 'extra'], { fail: true }), /one service action/)
  assert.match(await run(['service', 'install', '--force'], { fail: true }), /Unexpected option/)
})

test('service secret selection checks the bot and scopes credentials to the binding, workspace and model', () => {
  const config = { auth: 'none', providerId: 'first', workspace: 'here' }
  const env = { OPENCOT_AGENT_API_KEY: 'model-key', OPENCOT_AGENT_TELEGRAM_TOKEN: '77:test-token' }
  const local = credentials(config, env)
  assert.equal(local.key, undefined)
  assert.equal(local.token, undefined)
  config.telegram = { id: 'binding', botId: 77 }
  config.auth = 'stored'
  assert.throws(() => credentials(config, {}), /OPENCOT_AGENT_API_KEY/)
  assert.throws(() => credentials(config, { ...env, OPENCOT_AGENT_TELEGRAM_TOKEN: '88:test' }), /TELEGRAM_TOKEN/)
  const { key, token, profile } = credentials(config, env)
  assert.equal(key, env.OPENCOT_AGENT_API_KEY)
  assert.equal(token, env.OPENCOT_AGENT_TELEGRAM_TOKEN)
  for (const change of [{ telegram: { ...config.telegram, id: 'new' } }, { workspace: 'there' }, { providerId: 'second' }]) {
    assert.notEqual(profileId({ ...config, ...change }), profile)
  }
})

test('stale service credentials cannot launch a changed profile and the profile lock is released', async t => {
  const { home, init, run } = await sandbox(t)
  await run(init)
  const events = []
  const saved = credentials(await load(home), {})
  await run([...init.slice(0, -1), 'other-model', '--force'])
  await assert.rejects(serve(home, () => assert.fail(), undefined, {
    credentials: saved, event: text => events.push(text),
  }), /Refresh service credentials/)
  assert.deepEqual(events, ['profile-changed'])
  assert.equal((await run(['start'])).state, 'ready')
})

test('watchdog requires three consecutive missed pings on the same live kernel', async t => {
  let probes = 0, kills = 0, active
  const messages = []
  const done = Promise.withResolvers()
  const child = {
    async call(method) {
      assert.equal(method, 'transport.ping')
      if (++probes === 3) return {}
      throw new Error('timeout')
    },
    child: { kill() { kills++; active = null; done.resolve() } },
  }
  active = child
  const timer = monitorKernel(() => active, message => messages.push(message), 5, 1)
  t.after(() => clearInterval(timer))
  await Promise.race([done.promise, wait(3000, undefined, { ref: false })])
  assert.equal(probes, 6)
  assert.equal(kills, 1)
  assert.deepEqual(messages, ['kernel-timeout'])
})

test('late watchdog failure cannot kill a replacement process', async t => {
  let active, kills = 0, pings = 0
  const poisoned = { kill() { kills++ } }
  const newer = { child: poisoned, async call() { active = null; return {} } }
  active = { child: poisoned, async call() {
    if (++pings === 3) active = newer
    throw new Error('timeout')
  } }
  const timer = monitorKernel(() => active, undefined, 4, 1)
  t.after(() => clearInterval(timer))
  for (let i = 0; active && i < 50; i++) await wait(10)
  assert.equal(pings, 3)
  assert.equal(kills, 0)
})
