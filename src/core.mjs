import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline'
import { join } from 'node:path'
import { once } from 'node:events'
import { setTimeout as wait } from 'node:timers/promises'
import { binary } from './profile.mjs'
import { recall } from './memory.mjs'

const workspaceId = 'agent'
const timeout = 20_000
const workspaceTools = new Set(['read', 'read_file', 'list_dir', 'file_search', 'grep_search'])

function environment(home, project, binding) {
  const env = {}
  // Do not forward the desktop profile, plugin locations, or model secrets
  // to tools executed by the child.
  for (const name of ['PATH', 'SystemRoot', 'USERPROFILE', 'HOME', 'APPDATA', 'LOCALAPPDATA',
    'TMP', 'TEMP', 'TMPDIR', 'ComSpec', 'PATHEXT', 'LANG', 'LC_ALL', 'TZ', 'SSL_CERT_FILE',
    'HTTP_PROXY', 'HTTPS_PROXY', 'NO_PROXY', 'SHELL', 'ProgramFiles', 'ProgramData']) {
    if (process.env[name]) env[name] = process.env[name]
  }
  if (binding) env.OPENCOT_TELEGRAM_BINDING = JSON.stringify(binding)
  return { ...env, OPENCOT_HOME: home, OPENCOT_PROJECT_ROOT: project,
    OPENCOT_RUNTIME_DB: join(home, 'runtime.sqlite'), OPENCOT_MEMORY_DB: join(home, 'memory.sqlite') }
}

export class Core {
  #id = 0
  #pending = new Map()
  #closing = false
  #dead = false

  constructor(home, config, onExit = () => {}) {
    this.config = config
    const child = this.child = spawn(binary, [], {
      cwd: home, windowsHide: true, stdio: ['pipe', 'pipe', 'ignore'], env: environment(home, config.workspace, config.telegram),
    })
    const fail = (message) => {
      if (this.#dead) return
      this.#dead = true
      for (const entry of this.#pending.values()) entry.reject(new Error(message))
      this.#pending.clear()
      if (!this.#closing) onExit(this, message)
    }
    child.once('error', e => fail('Failed to start host-core (' + e.code + '). Run npm run build or reinstall.'))
    child.once('exit', (code, signal) => fail('host-core exited (' + (signal || code) + ').'))
    child.stdin.on('error', () => { if (!this.#closing) child.kill() })
    const lines = createInterface({ input: child.stdout, crlfDelay: Infinity })
    lines.on('line', line => {
      let frame
      try { frame = JSON.parse(line) } catch { return }
      if (frame?.method) {
        // P0 has no Electron handlers or other reverse RPC clients.
        if (frame.id != null && !this.#closing) child.stdin.write(JSON.stringify({
          jsonrpc: '2.0', id: frame.id, error: { code: -32601, message: 'Not available on this host' },
        }) + '\n')
        return
      }
      const entry = this.#pending.get(frame?.id)
      if (!entry) return
      this.#pending.delete(frame.id)
      if (frame.error) {
        entry.reject(new Error(entry.method + ' failed (' + (frame.error.errorCode || frame.error.code) + ').'))
      } else entry.resolve(frame.result)
    })
  }

  call(method, params = {}, timeoutMs = timeout) {
    if (this.#closing || this.#dead || !this.child.stdin.writable) return Promise.reject(new Error('Kernel unavailable.'))
    const id = ++this.#id
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.#pending.delete(id)
        reject(new Error(method + ' timed out.'))
      }, timeoutMs)
      this.#pending.set(id, {
        method, resolve: result => { clearTimeout(timer); resolve(result) },
        reject: e => { clearTimeout(timer); reject(e) },
      })
      this.child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method, params, id }) + '\n')
    })
  }

  async bootstrap(key) {
    const { providerId: id, model, baseUrl, auth, workspace } = this.config
    const ping = await this.call('transport.ping')
    if (ping?.protocolVersion !== 2) throw new Error('Expected OpenCoT protocol version 2.')
    await this.call('workspace.open', { workspaceId, rootPath: workspace, name: 'OpenCoT Agent' })
    if (auth === 'env' && !key) throw new Error('Set OPENCOT_AGENT_API_KEY before starting the service.')
    if (auth !== 'stored' || key) {
      const result = await this.call('provider.register', {
        id, vendorKey: 'opencot-agent', apiStyle: 'openai-completions', displayName: 'Agent',
        authKind: auth === 'none' ? 'none' : 'api_key_and_base_url',
        baseUrl, enabled: true, models: [{ modelId: model }],
        ...(auth === 'none' ? {} : { apiKey: key, persistCredential: auth === 'stored' }),
      })
      if (auth === 'stored' && !result.credentialProtected) throw new Error('Credential was not saved.')
    }
    const { endpoints } = await this.call('registry.snapshot')
    const entry = endpoints.find(x => x.endpointId === id)
    if (!entry || entry.baseUrl !== baseUrl ||
      (auth !== 'none' && entry.credentialPolicy !== 'configured')) {
      throw new Error('Provider is not configured. Check the profile and reinitialize credentials.')
    }
    return ping.protocolVersion
  }

  async close() {
    if (this.#closing || this.#dead) return
    this.#closing = true
    const exit = once(this.child, 'close').catch(() => {})
    const timer = setTimeout(() => this.child.kill(), 2500)
    this.child.stdin.end()
    await exit
    clearTimeout(timer)
  }
}

export async function answer(core, sessionId, runId) {
  let afterSeq = 0
  let last, final
  do {
    const page = await core.call('event.replay', { sessionId, runId, afterSeq, limit: 200 })
    for (const event of page.events) {
      const data = event.payload
      if (event.runId !== runId || event.type !== 'assistant.completed' || !data?.text?.trim()) continue
      if (data.answerRound === true) final = data.text
      else if (!data.toolCalls?.length) last = data.text
    }
    if (!page.has_more) break
    if (!(page.next_cursor > afterSeq)) throw new Error('Invalid event cursor.')
    afterSeq = page.next_cursor
  } while (true)
  if (!final && !last) throw Object.assign(new Error('No final text for ' + runId + '.'), { code: 'NO_TEXT' })
  return final || last
}

export async function prepareSession(core, sessionId, remote = false) {
  const { workspace } = core.config
  await core.call('session.create', { sessionId, workspaceId, projectPath: workspace, runtime: 'opencot' })
  await core.call('session.settings.update', {
    sessionId, workspaceId, settings: { permissionMode: 'ask', allowedTools: [] },
  })
  // allowedTools is the approval bypass list. Visibility is a separate policy.
  const catalog = await core.call('tool.catalog', { workspaceId, sessionId })
  for (const group of catalog.groups) {
    for (const tool of group.tools) {
      if (!tool.allowed) continue
      if (remote && group.kind === 'native' && tool.name === 'create_file') continue
      if (group.kind === 'native' && tool.capability === 'read' && workspaceTools.has(tool.name)) continue
      await core.call('tool.enablement.set', { sessionId, item: tool.name, enabled: false })
    }
  }
}

export async function chat(core, session, prompt, timeoutMs = 300_000) {
  const sessionId = 'agent-' + session
  const { model, providerId } = core.config
  await prepareSession(core, sessionId)
  const injectedContext = session.startsWith('probe-') ? undefined : await recall(core, prompt)
  const start = await core.call('run.start', { sessionId, model, prompt, metadata: { workspaceId, providerId, injectedContext } })
  const runId = start.id || start.runId
  if (!runId) throw new Error('Kernel did not return a run ID.')
  const deadline = Date.now() + timeoutMs
  let terminal = false
  try {
    while (Date.now() < deadline) {
      const { status } = await core.call('run.status', { runId })
      if (status === 'completed') {
        terminal = true
        return { session, runId, reply: await answer(core, sessionId, runId) }
      }
      if (['failed', 'cancelled', 'interrupted'].includes(status)) {
        terminal = true
        throw new Error('Run ' + runId + ' ' + status + '. Check provider URL, model, credentials and network.')
      }
      if (['waiting_approval', 'waiting_question'].includes(status)) {
        throw new Error('Run ' + runId + ' needs human input (' + status + '). P0 cancels it without approval.')
      }
      await wait(175)
    }
    throw new Error('Run ' + runId + ' timed out.')
  } finally {
    if (!terminal) await core.call('run.cancel', { runId }, 3000).catch(() => {})
  }
}
