import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { spawn } from 'node:child_process'
import { tmpdir } from 'node:os'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'
import { setTimeout as wait } from 'node:timers/promises'

const cli = process.env.TEST_AGENT_CLI || fileURLToPath(new URL('../src/cli.mjs', import.meta.url))

export async function sandbox(t, respond, usage, execPath = process.execPath) {
  const root = await mkdtemp(join(tmpdir(), 'oc-agent-'))
  const home = join(root, 'new profile')
  const calls = []
  if(process.env.OPENCOT_MEASURE_TRIALS==='1')t.after(()=>t.diagnostic('fixture-model-calls '+JSON.stringify([t.name,calls.length])))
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
    const message = respond ? respond(data, prompt) : read
      ? { role: 'assistant', tool_calls: [{ index: 0, id: 'test-read', type: 'function',
        function: { name: 'read', arguments: JSON.stringify({ path: 'note.txt' }) } }] }
      : { role: 'assistant', content: reply }
    if(message?.fixtureRejected){
      res.writeHead(400,{'Content-Type':'application/json'})
      res.end(JSON.stringify({error:{message:'fixture rejected the turn'}}))
      return
    }
    if(message?.fixtureBusy){
      res.writeHead(409,{'Content-Type':'application/json'})
      res.end(JSON.stringify({error:{code:409,message:'busy or inactive'}}))
      return
    }
    res.writeHead(200, { 'Content-Type': 'text/event-stream' })
    function send(delta,finish_reason){
      const frame = { id: 'fixture', object: 'chat.completion.chunk', model: 'test-model',
        created: 1, ...(finish_reason && usage ? { usage } : {}), choices: [{ index: 0, delta, finish_reason }] }
      res.write('data: ' + JSON.stringify(frame) + '\n\n')
    }
    if(message?.[Symbol.asyncIterator])for await(const delta of message)send(delta,null)
    else send(message,null)
    send({},message.tool_calls?'tool_calls':'stop')
    res.end('data: [DONE]\n\n')
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  const url = 'http://127.0.0.1:' + server.address().port + '/v1'
  async function run(args, { fail = false, input = '', key, fallbackKey } = {}) {
    const env = { ...process.env, OPENCOT_AGENT_HOME: home, NO_PROXY: '127.0.0.1' }
    // A signed CLI also publishes to the per-user runtime catalog. Keep
    // fixture releases away from installed instances on this machine.
    if (process.platform === 'win32') {
      env.LOCALAPPDATA = join(root, 'Local')
      env.APPDATA = join(root, 'Roaming')
    }
    delete env.OPENCOT_AGENT_API_KEY
    delete env.OPENCOT_AGENT_FALLBACK_API_KEY
    if (fallbackKey) env.OPENCOT_AGENT_FALLBACK_API_KEY=fallbackKey
    delete env.OPENCOT_AGENT_TELEGRAM_TOKEN
    if (key) env.OPENCOT_AGENT_API_KEY = key
    const child = spawn(execPath, [cli, ...args, '--json'], {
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
    // On Windows, the daemon can briefly hold its cwd after closing IPC.
    if (stopped && dirname(resolve(root)) === resolve(tmpdir())) {
      await rm(root, { recursive: true, force: true, maxRetries: 8, retryDelay: 100 })
    }
    return stopped
  })
  return { run, home, calls, blocked, release, init: ['init', '--base-url', url, '--model', 'test-model'] }
}
