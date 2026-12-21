import test from 'node:test'
import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { once } from 'node:events'
import { mkdtemp, readFile, writeFile, rm } from 'node:fs/promises'
import { spawn } from 'node:child_process'
import { tmpdir } from 'node:os'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'
import { setTimeout as wait } from 'node:timers/promises'

const cli = process.env.TEST_AGENT_CLI || fileURLToPath(new URL('../src/cli.mjs', import.meta.url))

async function sandbox(t) {
  const root = await mkdtemp(join(tmpdir(), 'oc-agent-'))
  const home = join(root, 'new profile')
  const calls = []
  const blocked = Promise.withResolvers()
  const release = Promise.withResolvers()
  const server = createServer(async (req, res) => {
    let body = ''
    req.setEncoding('utf8')
    for await (const chunk of req) body += chunk
    const data = JSON.parse(body)
    const tools = data.tools?.map(x => x.function.name) ?? []
    calls.push({ ...data, tools, auth: req.headers.authorization, url: req.url })
    const user = data.messages.filter(m => m.role === 'user').at(-1)
    const prompt = JSON.stringify(user?.content || '')
    if (prompt.includes('hold-this-turn')) {
      blocked.resolve()
      await release.promise
    }
    if (prompt.includes('slow-one')) await wait(550)
    const toolOutput = data.messages.filter(m => m.role === 'tool').at(-1)
    const read = prompt.includes('Read the fixture') && !toolOutput
    const reply = toolOutput ? 'file=' + JSON.stringify(toolOutput.content)
      : prompt.includes('slow-one') ? 'alpha' : prompt.includes('fast-two') ? 'beta' : '本地回答 ✓'
    const message = read
      ? { role: 'assistant', tool_calls: [{ index: 0, id: 'test-read', type: 'function',
        function: { name: 'read', arguments: JSON.stringify({ path: 'note.txt' }) } }] }
      : { role: 'assistant', content: reply }
    res.writeHead(200, { 'Content-Type': 'text/event-stream' })
    for (const [delta, finish_reason] of [[message, null], [{}, read ? 'tool_calls' : 'stop']]) {
      const frame = { id: 'fixture', object: 'chat.completion.chunk', model: 'test-model',
        created: 1, choices: [{ index: 0, delta, finish_reason }] }
      res.write('data: ' + JSON.stringify(frame) + '\n\n')
    }
    res.end('data: [DONE]\n\n')
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  const url = 'http://127.0.0.1:' + server.address().port + '/v1'
  async function run(args, { fail = false, input = '', key } = {}) {
    const env = { ...process.env, OPENCOT_AGENT_HOME: home, NO_PROXY: '127.0.0.1' }
    delete env.OPENCOT_AGENT_API_KEY
    if (key) env.OPENCOT_AGENT_API_KEY = key
    const child = spawn(process.execPath, [cli, ...args, '--json'], {
      env, cwd: root, windowsHide: true, timeout: 40_000,
    })
    let stdout = '', stderr = ''
    child.stdout.setEncoding('utf8').on('data', s => { stdout += s })
    child.stderr.setEncoding('utf8').on('data', s => { stderr += s })
    child.stdin.end(input)
    const [code] = await once(child, 'close')
    if (fail) {
      assert.ok(code > 0, stdout || stderr)
      return stderr
    }
    assert.equal(code, 0, stderr)
    return JSON.parse(stdout)
  }
  t.after(async () => {
    release.resolve()
    const stopped = await run(['stop']).catch(() => null)
    server.closeAllConnections()
    server.close()
    if (stopped && dirname(resolve(root)) === resolve(tmpdir())) await rm(root, { recursive: true, force: true })
  })
  return { run, home, calls, blocked, release, init: ['init', '--base-url', url, '--model', 'test-model'] }
}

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
