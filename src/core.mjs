import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline'
import { join } from 'node:path'
import { once } from 'node:events'
import { setTimeout as wait } from 'node:timers/promises'
import { binary, checkKey, fallbackSource } from './profile.mjs'
import { wallet } from './cloud.mjs'
import { recall } from './memory.mjs'

const workspaceId = 'agent'
const timeout = 20_000
const workspaceTools = new Set(['read', 'read_file', 'list_dir', 'file_search', 'grep_search'])

function environment(home, project, binding, service) {
  const env = {}
  // Do not forward the desktop profile, plugin locations, or model secrets
  // to tools executed by the child.
  for (const name of ['PATH', 'SystemRoot', 'USERPROFILE', 'HOME', 'APPDATA', 'LOCALAPPDATA',
    'TMP', 'TEMP', 'TMPDIR', 'ComSpec', 'PATHEXT', 'LANG', 'LC_ALL', 'TZ', 'SSL_CERT_FILE',
    'HTTP_PROXY', 'HTTPS_PROXY', 'NO_PROXY', 'SHELL', 'ProgramFiles', 'ProgramData']) {
    if (process.env[name]) env[name] = process.env[name]
  }
  if (binding) env.OPENCOT_TELEGRAM_BINDING = JSON.stringify(binding)
  return { ...env, OPENCOT_CLOUD_LOGIN:service?'agent-service':'agent', OPENCOT_HOME: home, OPENCOT_PROJECT_ROOT: project,
    OPENCOT_RUNTIME_DB: join(home, 'runtime.sqlite'), OPENCOT_MEMORY_DB: join(home, 'memory.sqlite') }
}

export class Core {
  #id = 0
  #pending = new Map()
  #closing = false
  #dead = false

  constructor(home, config, onExit = () => {}, service=false) {
    this.config = config
    this.home=home
    this.service=service
    const child = this.child = spawn(binary, [], {
      cwd: home, windowsHide: true, stdio: ['pipe', 'pipe', 'ignore'], env: environment(home, config.workspace, config.telegram,service),
    })
    const fail = (message) => {
      if (this.#dead) return
      this.#dead = true
      this.work?.abort(this)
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
        if(frame.method==='tool.external.cancel'){
          this.work?.abort(this,frame.params?.invocationId)
          return
        }
        if(frame.method==='tool.external.invoke' && frame.id!=null && this.work){
          const p=frame.params
          const respond=output=>{
            if(this.#closing||this.#dead||!child.stdin.writable)return
            const {invocationId,processEpoch,connectionEpoch,runId}=p
            child.stdin.write(JSON.stringify({jsonrpc:'2.0',id:frame.id,result:{
              invocationId,processEpoch,connectionEpoch,runId,status:'completed',output
            }})+'\n')
          }
          void this.work.invoke(this,p).then(respond,()=>respond({ok:false,reason:'Tool not authorized or unavailable.'}))
          return
        }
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

  async bootstrap(key,fallbackKey) {
    const { workspace } = this.config
    const ping = await this.call('transport.ping')
    if (ping?.protocolVersion !== 2) throw new Error('Expected OpenCoT protocol version 2.')
    await this.call('workspace.open', { workspaceId, rootPath: workspace, name: 'OpenCoT Agent' })
    await this.register(this.config,key)
    const backup=fallbackSource(this.config)
    if (backup) await this.register(backupRoute(backup,this.service),fallbackKey)
    this.balance=before=>wallet(this.home,this.config,{service:this.service,key,before})
    return ping.protocolVersion
  }

  async register(source,key) {
    const {providerId:id,model,baseUrl,auth}=source
    if (auth==='account') return
    if (auth === 'env' && !key) throw new Error('Set OPENCOT_AGENT_API_KEY before starting the service.')
    if (key) checkKey(source,key)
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

export async function answer(core, sessionId, runId, onUsage) {
  let afterSeq = 0
  let last, final
  do {
    const page = await core.call('event.replay', { sessionId, runId, afterSeq, limit: 200 })
    for (const event of page.events) {
      const data = event.payload
      if (event.runId !== runId || event.type !== 'assistant.completed') continue
      onUsage?.(data?.usage)
      if (!data?.text?.trim()) continue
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

export async function prepareSession(core, sessionId, remote = false, noTools = false, work) {
  const { workspace } = core.config
  await core.call('session.create', { sessionId, workspaceId, projectPath: workspace, runtime: 'opencot' })
  await core.call('session.settings.update', {
    sessionId, workspaceId, settings: { permissionMode: 'ask', allowedTools: [] },
  })
  // allowedTools is the approval bypass list. Visibility is a separate policy.
  const catalog = await core.call('tool.catalog', { workspaceId, sessionId })
  for (const group of catalog.groups) {
    for (const tool of group.tools) {
      if(!noTools&&!remote&&work?.allowed.has(tool.name)&&group.kind==='native'){
        if(!tool.allowed)await core.call('tool.enablement.set',{sessionId,item:tool.name,enabled:true})
        continue
      }
      if(!noTools&&group.kind==='native'&&tool.capability==='read'&&workspaceTools.has(tool.name)){
        const folders=core.work?.tasks?.folders
        if(!work?.project){
          if(!remote&&folders?.paused(sessionId,tool.name)){
            if(!tool.allowed)await core.call('tool.enablement.set',{sessionId,item:tool.name,enabled:true})
            folders.pause(sessionId,tool.name,false)
          }
          continue
        }
        if(tool.allowed)folders?.pause(sessionId,tool.name,true)
      }
      if (!tool.allowed) continue
      if (!noTools && remote && group.kind === 'native' && tool.name === 'create_file') continue
      await core.call('tool.enablement.set', { sessionId, item: tool.name, enabled: false })
    }
  }
}

function backupRoute(backup,service) {
  return service && backup.auth==='stored'?
    {...backup,auth:'env',providerId:backup.providerId+'-svc'}:backup
}

// A failover decision precedes run.start. Never replay a submitted prompt,
// tool invocation or a billable request after an ambiguous failure.
export async function selectModel(core,override) {
  const primary=core.config
  const backup=!override && fallbackSource(primary)
  let selected=override??primary
  if (backup) {
    const info=await core.balance().catch(()=>null)
    const amount=info?.balance?.balance??info?.usage?.balance
    if (!info || (amount!=null && Number(amount)<=0) || (info.models && !info.models.includes(primary.model))) {
      selected=backupRoute(backup,core.service)
    }
  }
  const providerId=selected.auth==='account'?'opencot-account-'+selected.accountId:selected.providerId
  core.lastSelection={name:selected.name,model:selected.model,fallback:!override&&selected!==primary}
  return {model:selected.model,providerId}
}

export async function chat(core, session, prompt, timeoutMs = 300_000, override, options = {}) {
  const sessionId = options.target ?? 'agent-' + session
  const { model, providerId } = await selectModel(core,override)
  const work=options.work
  await prepareSession(core, sessionId, false, !!options.isolated, work)
  const notes = session.startsWith('probe-') || options.isolated ? undefined : await recall(core, prompt)
  const injectedContext = [work?.context, notes, options.context].filter(Boolean).join('\n') || undefined
  const ownerMemory=typeof options.ownerMemory==='function'?options.ownerMemory():options.ownerMemory
  const input={sessionId,model,prompt,metadata:{workspaceId,providerId,injectedContext,ownerMemory,agentInlineImage:options.image,agentInlineFiles:options.media}}
  options.signal?.throwIfAborted()
  work?.controller.signal.throwIfAborted()
  const start = work ? await core.call('work.start',{input,key:work.key}) : await core.call('run.start',input)
  const runId = start.id || start.runId
  if(work&&work.id!==runId)throw Error('Execution run mismatch.')
  if (!runId) throw new Error('Kernel did not return a run ID.')
  const deadline = Date.now() + timeoutMs
  let terminal = false
  try {
    options.delivery?.started(runId,sessionId)
    options.ticket?.started(runId,sessionId)
    options.live?.started(core,runId,sessionId)
    while (Date.now() < deadline) {
      options.signal?.throwIfAborted()
      work?.controller.signal.throwIfAborted()
      const { status, updatedAt } = await core.call('run.status', { runId })
      options.ticket?.progress(updatedAt)
      if (status === 'completed') {
        terminal = true
        return { session, runId, reply: await answer(core, sessionId, runId, options.onUsage) }
      }
      if (['failed', 'cancelled', 'interrupted'].includes(status)) {
        terminal = true
        const error=new Error('Run ' + runId + ' ' + status + '. Check provider URL, model, credentials and network.')
      if(!work&&status==='failed')error.chatFailed=true
      throw error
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
