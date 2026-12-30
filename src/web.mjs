// SPDX-License-Identifier: MIT
// Foreground local client. The HTTP process never owns the profile lock for
// the lifetime of the console, so it can manage a stopped or recovering agent.
import { instanceLabel } from './instances.mjs'
import { centerPage,localCenter } from './agent-center.mjs'
import { createServer } from 'node:http'
import { createServer as createSecureServer } from 'node:https'
import { AccessStore, permitted, operation } from './web-access.mjs'
import { remoteOptions, RemoteSessions, restrictOverview } from './web-remote.mjs'
import { randomBytes, timingSafeEqual } from 'node:crypto'
import { once } from 'node:events'
import { isAbsolute, join } from 'node:path'
import { lstat, readFile, realpath } from 'node:fs/promises'
import { Core } from './core.mjs'
import { request, status } from './ipc.mjs'
import { load, initialize, revision, version } from './profile.mjs'
import { start, stopAndWait } from './service.mjs'
import { manage, registration } from './windows.mjs'
import { health, history } from './health.mjs'
import { listBackups, verifyBackup } from './backup.mjs'
import { localZone } from './time.mjs'
import {firstFolder,pickFolder} from './folders.mjs'
import { checkSession } from './workspace.mjs'
import { Models } from './models.mjs'

const assets = new Map([['/', ['index.html', 'text/html']], ['/app.js', ['app.js', 'text/javascript']],
  ['/tool-skills.js',['tool-skills.js','text/javascript']],
  ['/flows.js',['flows.js','text/javascript']],
  ['/projects.js',['projects.js','text/javascript']],
  ['/engines.js',['engines.js','text/javascript']],
  ['/roles.js',['roles.js','text/javascript']],
  ['/capabilities.js',['capabilities.js','text/javascript']],
  ['/workbench.js',['workbench.js','text/javascript']],
  ['/attachments.mjs',['../attachments.mjs','text/javascript']],
  ['/setup.js',['setup.js','text/javascript']],
  ...['reader.js','vendor-marked.js','vendor-highlight.js'].map(name=>['/'+name,[name,'text/javascript']]),
  ['/reader.css',['reader.css','text/css']],
  ['/chat-tools.js',['chat-tools.js','text/javascript']],
  ['/remote-chat.js',['remote-chat.js','text/javascript']],
  ['/market.js',['market.js','text/javascript']],
  ['/dispatch.js', ['dispatch.js','text/javascript']],
  ['/library.js', ['library.js','text/javascript']],
  ['/fleet.js', ['fleet.js','text/javascript']],
  ['/computer.js', ['computer.js', 'text/javascript']],
  ['/extensions.js', ['extensions.js', 'text/javascript']],
  ['/inbox.css', ['inbox.css', 'text/css']],
  ['/owner.js',['owner.js','text/javascript']],
  ['/transcript.js',['transcript.js','text/javascript']],
  ['/folders.js', ['folders.js','text/javascript']],
  ['/channel-center.js', ['channel-center.js', 'text/javascript']],
  ['/inbox.js', ['inbox.js', 'text/javascript']],
  ['/work.js', ['work.js', 'text/javascript']],
  ['/models.js', ['models.js', 'text/javascript']],
  ['/theme.css', ['theme.css', 'text/css']]])
const token = () => randomBytes(32).toString('hex')
const valid = (expected, supplied) => expected && /^Bearer [a-f0-9]{64}$/.test(supplied) &&
  timingSafeEqual(Buffer.from('Bearer ' + expected), Buffer.from(supplied))
const headers = {
  'X-OpenCoT-Console': '1',
  'Content-Security-Policy': "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'; object-src 'none'",
  'Cache-Control': 'no-store', 'Referrer-Policy': 'no-referrer', 'X-Content-Type-Options': 'nosniff',
  'X-Frame-Options': 'DENY', 'Cross-Origin-Resource-Policy': 'same-origin',
  'Cross-Origin-Opener-Policy': 'same-origin', 'Permissions-Policy': 'camera=(), microphone=(), geolocation=()',
}

function requireInput(condition, message = '参数无效，请刷新后重试。', code = 400) {
  if (!condition) throw Object.assign(new Error(message), { httpCode: code })
}
const record = x => !!x && typeof x === 'object' && !Array.isArray(x)
const allow = (obj, keys) => requireInput(record(obj) && Object.keys(obj).every(k => keys.includes(k)))
function text(value, limit, required = false) {
  requireInput(typeof value === 'string' && value.length <= limit && !value.includes('\0') && (!required || value.trim()))
  return value.trim()
}

async function profile(home) {
  const exists = await lstat(join(home, 'config.json')).catch(e => { if (e.code !== 'ENOENT') throw e })
  return exists ? load(home) : null
}

async function configure(home, body) {
  allow(body, ['revision', 'baseUrl', 'model', 'workspace', 'auth', 'key'])
  const current = await profile(home)
  requireInput(!current?.telegram, '请先在命令行解除 Telegram 绑定。')
  requireInput((await status(home)).state === 'stopped', '请先停止实例再修改模型配置。', 409)
  requireInput(!current || !(await registration(home)).installed, '请在「账号与模型」管理 Windows 服务的模型，基础工作区不可直接替换。', 409)
  requireInput(body.revision === (current && revision(current)), '配置已变化，请刷新后重试。', 409)
  const auth = body.auth
  requireInput(['env', 'none', 'stored'].includes(auth))
  const key = text(body.key ?? '', 16384)
  requireInput(auth === 'stored' ? process.platform === 'win32' && key && !/[\r\n]/.test(key) : !key,
    '请检查认证方式和密钥。')
  const workspace = text(body.workspace ?? '', 2048)
  if (workspace) {
    requireInput(isAbsolute(workspace) && !/^[\\/]{2}/.test(workspace), '工作区需使用已有的本机绝对路径。')
    await realpath(workspace)
  }
  const baseUrl = text(body.baseUrl, 2048, true)
  requireInput(URL.canParse(baseUrl), '请填写完整的模型服务地址。')
  const flags = { force: !!current, model: text(body.model, 256, true), 'base-url': baseUrl,
    workspace, auth, 'key-stdin': auth === 'stored' }
  await initialize(home, flags, async config => {
    const core = new Core(home, config)
    try { await core.bootstrap(key) } finally { await core.close() }
  }, body.revision)
  return { saved: true }
}

function taskPayload(body) {
  allow(body, ['action', 'id', 'options', 'prompt', 'revision'])
  const { action, id } = body
  requireInput(['show', 'history', 'add', 'edit', 'run', 'cancel', 'pause', 'resume'].includes(action))
  if (action !== 'add') requireInput(typeof id === 'string' && /^[a-f0-9]{12}$/.test(id))
  if (!['add', 'edit'].includes(action)) {
    allow(body, ['action', 'id'])
    return { action, text: id }
  }
  const options = {}
  allow(body.options, ['channel','name', 'message', 'watch', 'every', 'cron', 'at', 'tz', 'missed', 'notify', 'quiet', 'limit'])
  for (const [key, value] of Object.entries(body.options)) {
    const clean = text(value, key === 'message' ? 3500 : key === 'watch' ? 500 : key === 'name' ? 70 : 128, true)
    options[key] = clean
  }
  const prompt = text(body.prompt ?? '', 8000)
  if (action === 'edit') {
    requireInput(typeof body.revision === 'string' && /^[a-f0-9]{64}$/.test(body.revision))
    Object.assign(options, { prompt, revision: body.revision })
  }
  return { action, options, text: action === 'add' ? prompt : id }
}

async function overview(home, local) {
  const [config, instance, samples] = await Promise.all([profile(home), status(home), history(home).catch(() => [])])
  const ready = instance.state === 'ready'
  const [now, tasks] = await Promise.all([
    health(home), ready ? request(home, 'task', { action: 'list' }) : { tasks: [] },
  ])
  const { state, version: runtime, pid, kernelPid, service, scheduler, since } = instance
  return {
    version, platform: process.platform, zone: localZone(), home, defaultWorkspace: join(home, 'workspace'),
    config: config && { model: config.model, baseUrl: config.baseUrl, workspace: config.workspace, auth: config.auth,
      source:config.name, fallback:config.fallback, destinations:instance.destinations, bound: !!config.telegram, revision: revision(config) },
    instance: { state, version: runtime, pid, kernelPid, service: service?.name, since,lastSelection:instance.lastSelection,
      ...(local && {capabilities:instance.capabilities}),
      memory: scheduler?.memory && { clock: scheduler.memory.clock, zone: scheduler.memory.zone, next: scheduler.memory.nextLocal } },
    now, samples, tasks: tasks.tasks,
    ...(local && {publicRemote:instance.publicRemote}),
  }
}

async function action(home, route, body, initial, remote, device) {
  if(route==='publicremote'){
    requireInput(!remote,'公网远程开关仅限本机管理。',403)
    if(['project','projects'].includes(body.action)){
      allow(body,['action','options'])
      allow(body.options,body.action==='projects'?['id','epoch']:['id','epoch','project','revision','enabled','contractVersion'])
      return request(home,'public-remote',{action:body.action,options:body.options})
    }
    if(['approve','revoke','reminders'].includes(body.action)){
      allow(body,['action','options'])
      allow(body.options,body.action==='reminders'?['enabled','quiet']:body.action==='approve'?['id','epoch','code']:['id','epoch'])
      return request(home,'public-remote',{action:body.action,options:body.options})
    }
    allow(body,['action'])
    requireInput(['devices','enable','disable','prepare','finish'].includes(body.action))
    return request(home,'public-remote',{action:body.action})
  }
  if(route==='folders'){
    requireInput(!remote,'仅本机主人可使用。',403)
    allow(body,['action','options'])
    if(body.action==='pick')return pickFolder()
    return request(home,'folders',{action:body.action,options:body.options})
  }
  if(route==='work'){
    requireInput(!remote,'执行模式仅限本机。',403)
    const {action,session,id}=body
    checkSession(session)
    if(action==='run'){
      allow(body,['action','session','prompt','requestId','draftId'])
      return request(home,'chat',{session,prompt:text(body.prompt,12000,true),execute:true,requestId:body.requestId,draftId:body.draftId})
    }
    allow(body,action==='policy'?['action','session','nickname','channel','mode','confirm']:['action','session','id','channel','challenge'])
    const {nickname,channel,mode,confirm,challenge}=body
    return request(home,'work',{action,session,id,options:{nickname,channel,mode,confirm,challenge,via:'web'}})
  }
  if(route==='fleet'){
    allow(body,['action','id','options'])
    return request(home,'fleet',{action:body.action,id:body.id,options:body.options,remote:!!remote})
  }
  if(route==='runtime'){
    requireInput(!remote&&['list','scores','enable','disable','remove','review','run','evaluate','pause','route','switch','dialog','turn'].includes(body.action),'运行时登记与解锁仅限本机命令行。',403)
    allow(body,['action','id','options'])
    return request(home,'runtime',{action:body.action,id:body.id,options:body.options})
  }
  if(route==='mcp'){
    requireInput(!remote&&['list','review','call','enable','disable','remove'].includes(body.action),'MCP 登记请使用本机 CLI。',403)
    allow(body,['action','id','options'])
    return request(home,'mcp',{action:body.action,id:body.id,options:body.options})
  }
  if(['dispatch','library','computer','studio','plugin','plan','fact','thread'].includes(route)){
    if(route==='dispatch')requireInput(body.action!=='flow-authorize','独立登录授权仅限本机 CLI。',403)
    if(route==='plugin')requireInput(typeof body.action==='string'&&!['external-bind','external-unbind','external-client-import','external-client-configure','external-client-launch'].includes(body.action),'绑定、解绑、导入、配置和启动本机代码仅限本机 CLI。',403)
    if(route==='computer')requireInput(body.action!=='connect','请通过本机命令行传入凭据。',403)
    requireInput(!remote,'仅本机主人可使用。',403)
    allow(body,['action','id','options','session'])
    const {action,id,options,session}=body
    return request(home,route,{action,id,options,session})
  }
  if (route==='conversation') {
    const {action,session}=body
    if (action==='list') {
      allow(body,['action'])
      return request(home,'conversation',{action,remote})
    }
    checkSession(session)
    if(action==='source'){
      requireInput(!remote,'仅限本机查看项目文件。',403)
      allow(body,['action','session','taskId','location'])
      return request(home,'conversation',{action,session,options:{taskId:body.taskId,location:body.location}})
    }
    if(action==='receipt'){
      allow(body,['action','session','requestId'])
      return request(home,'conversation',{action,session,remote,device,options:{requestId:body.requestId}})
    }
    if(['search','flags'].includes(action)){
      requireInput(!remote,'请使用本机控制台。',403)
      allow(body,['action','session',...(action==='search'?['query']:['pinned','archived','metadataRev','requestId'])])
      return request(home,'conversation',{action,session,options:body})
    }
    if(['seen','rename','pulse'].includes(action)){
      requireInput(!remote,'请使用本机控制台。',403)
      allow(body,['action','session',...(action==='seen'?['rev']:action==='rename'?['title','metadataRev','requestId']:[])])
      return request(home,'conversation',{action,session,options:{rev:body.rev,title:body.title,
        metadataRev:body.metadataRev,requestId:body.requestId}})
    }
    if (action==='history') {
      allow(body,remote?['action','session','requestId']:['action','session','after','before','anchor'])
      for(const id of [body.anchor,body.before])if(id!==undefined)requireInput(typeof id==='string'&&/^[a-f0-9]{28}-0$/.test(id))
      if(body.after!==undefined)requireInput(typeof body.after==='string'&&/^[a-f0-9]{28}-[0-9]{1,3}$/.test(body.after))
      return request(home,'conversation',{action,session,remote,device,options:{after:body.after,anchor:body.anchor,before:body.before,requestId:body.requestId}})
    }
    if(['progress','cancel'].includes(action)){
      requireInput(!remote,'请使用本机控制台。',403)
      allow(body,['action','session','requestId'])
      return request(home,'progress',{session,action,requestId:body.requestId})
    }
    requireInput(action==='send')
    allow(body,remote?['action','session','prompt','requestId']:['action','session','prompt','requestId','attachment','attachmentModel','quote','draftId'])
    return request(home,'chat',{session,prompt:text(body.prompt,12000,true),remote,device,requestId:body.requestId,attachment:body.attachment,attachmentModel:body.attachmentModel,quote:body.quote,draftId:body.draftId})
  }
  if (route==='notes') {
    requireInput(['list','add'].includes(body.action))
    allow(body,body.action==='list'?['action']:['action','text'])
    const result=await request(home,'memory',{action:body.action,options:{},
      text:body.action==='add'?text(body.text,4000,true):''})
    return body.action==='list'?{items:result.items.map(item=>({content:item.content}))}:{saved:true}
  }
  if (route === 'configure') return configure(home, body)
  if(route==='task'&&remote&&body.options?.channel)requireInput(false,'仅限本机配置渠道。',403)
  if (route === 'task') return request(home, 'task', taskPayload(body))
  if (route === 'memory') {
    allow(body, ['clock', 'zone'])
    return request(home, 'memory', { action: 'schedule', text: text(body.clock, 5, true),
      options: { tz: text(body.zone, 100, true) } })
  }
  if (route === 'policies') {
    const [update, backup, backups] = await Promise.all([request(home, 'update', { action: 'status' }),
      request(home, 'backup', { action: 'status' }), listBackups(home)])
    return { update, backup, backups }
  }
  if (route === 'verify') {
    allow(body, ['id'])
    return { verified: (await verifyBackup(home, text(body.id, 36, true))).id }
  }
  if (route === 'update') {
    // Version selection and network checks are local owner operations.
    requireInput(!remote,'运行时管理仅限本机。',403)
    const {action,target}=body
    if (action==='policy'||action==='select') {
      allow(body,['action','target'])
      requireInput(typeof target==='string' && (action==='policy' ?
        ['recommended','stable','manual','pinned'].includes(target) : /^\d{1,8}\.\d{1,8}\.\d{1,8}$/.test(target)))
      return request(home,route,{action:'local-'+action+':'+target})
    }
    allow(body,['action'])
    requireInput(['enable','disable','check','online-enable','online-disable','local-apply','local-rollback'].includes(action))
    return request(home,route,{action:action.startsWith('online-')?'local-'+action:action})
  }
  if (route === 'backup') {
    allow(body, ['action'])
    requireInput(['enable', 'disable', 'create'].includes(body.action))
    return request(home, route, { action: body.action })
  }
  if (route === 'power') {
    allow(body, ['action'])
    requireInput(['start', 'stop'].includes(body.action))
    const live = await status(home)
    if (body.action === 'stop') {
      requireInput(!live.active && !live.scheduler?.active && !live.telegram?.waiting, '有任务、对话或审批进行中，请稍后再停止。', 409)
      if (live.service) await manage(home, 'stop')
      else if (live.state !== 'stopped') {
        await stopAndWait(home)
      }
    } else if (live.state === 'stopped') {
      if ((await registration(home)).installed) await manage(home, 'start')
      else {
        // An endpoint changed from the browser must never receive a key
        // inherited from the terminal for a previous provider.
        const config = await load(home)
        const env = { ...process.env }
        if (config.auth !== 'env' || config.providerId !== initial?.providerId) delete env.OPENCOT_AGENT_API_KEY
        if (!config.telegram || config.telegram.id !== initial?.telegram?.id) delete env.OPENCOT_AGENT_TELEGRAM_TOKEN
        await start(home, env)
      }
    }
    return { ok: true }
  }
  requireInput(false, '未知操作。', 404)
}

async function readBody(req,max=65536) {
  const parts = []
  let n = 0
  for await (const chunk of req) {
    n += chunk.length
    requireInput(n <= max, '请求过大。', 413)
    parts.push(chunk)
  }
  let body
  try { body = JSON.parse(Buffer.concat(parts).toString('utf8')) } catch {}
  requireInput(record(body))
  return body
}



async function dispatch(home, route, body, initial, store, identity) {
  if (route==='update') requireInput(identity.role==='owner' && identity.source==='local','运行时管理仅限本机。',403)
  if (route==='overview') {
    allow(body,[])
    const result=restrictOverview(await overview(home,identity.source!=='https'),identity.role)
    if(identity.source!=='https'){
      result.instance.name=instanceLabel(home)
      if(!result.config){try{result.defaultWorkspace=firstFolder(home)}catch{}}
    }
    return { ...result, access:identity }
  }
  if (route==='instance') {
    const scm = await registration(home)
    return { installed:scm.installed, auto:scm.autoStart, state:scm.state }
  }
  if (route==='audit') {
    allow(body,['limit','before'])
    return store.audit(body.limit,body.before)
  }
  if (route==='devices') return store.devices()
  if (route==='grant') {
    allow(body,['name','role','days'])
    requireInput(!!(await profile(home)), '请先初始化实例。')
    return store.grant(body.name,body.role,body.days)
  }
  if (route==='revoke') {
    allow(body,['id'])
    return store.revoke(body.id)
  }
  const remote=identity.source==='https'
  const result=await action(home,route,body,initial,remote,remote?identity.actor:undefined)
  if (route==='task' && identity.role==='operator') return {id:result.id,state:result.state}
  return result
}

function errorMessage(e,remote) {
  if (e.httpCode) return e.message
  if (remote) return '操作未完成，请检查实例状态和参数。'
  return e.code === 'ERR_INVALID_URL' ? '请检查模型服务地址。' :
    e.code === 'ENOENT' ? '实例未启动或找不到指定目录。' :
    e.code ? '无法完成操作，请检查实例状态和目录权限。' : e.message
}

// Both entry points use the same validation, owner permissions, audit and
// write serialization. The private desktop pipe never accepts an identity,
// a filesystem path to an instance, an HTTP session or a URL from its caller.
function management(home,initial,store,models,remote,flags){
  let writing=false
  return async (route,body,ctx,trace,transport)=>{
    const op=operation(route,body)
    const {source,role,actor}=ctx
    const privateMemory=['library.support-index','library.support-show','library.support-search'].includes(op)
    if(privateMemory)requireInput(!remote&&role==='owner','仅限本机主人查看监管记忆。',403)
    const target=trace.target=['fleet','task','verify','revoke'].includes(route) ? body.id :
      route==='publicremote'&&typeof body.options?.id==='string'&&/^[a-f0-9]{16}$/.test(body.options.id)?body.options.id:
      route==='dispatch' && typeof body.id==='string' && /^[a-f0-9-]{8,36}$/.test(body.id) ? body.id : null
    if (remote) requireInput(route!=='agent-center'&&permitted(role,op),'当前设备无权执行此操作。',403)
    const fleet=role==='owner'&&(!remote||flags['allow-fleet']===true)
    if(route==='fleet')requireInput(fleet,'未开放电脑调度。',403)
    const workspace=role==='owner' && (!remote || flags['allow-workspace']===true)
    if (['conversation','notes'].includes(route)) requireInput(workspace,'此实例未开放工作区。',403)
    const read=['agent-center.list','agent-center.detail','conversation.source','folders.list','folders.pick','runtime.list','runtime.scores','runtime.review','runtime.route','runtime.dialog','mcp.list','plugin.external-client-health','plugin.external-client-review','plugin.external-queue','studio.learning','studio.workflow','plugin.external-list','plugin.external-catalog','plugin.external-updates','conversation.search','conversation.receipt','conversation.progress','dispatch.list','dispatch.result','dispatch.show','dispatch.flow-show','dispatch.tool-skill-list','dispatch.tool-skill-show','library.list','library.show','library.history','library.version','library.logs','library.search','library.recall','fleet.list','fleet.show','fleet.result','fleet.models','fleet.learn','fleet.history','fleet.export','fleet.material','fleet.frame','fleet.attachment','fleet.group','computer.list','computer.show','computer.view','computer.windows','computer.preview','studio.diagnose','studio.tracks','studio.improve','studio.attention','studio.inbox','studio.files','studio.preview','studio.list','studio.show','studio.models','studio.draft','work.inbox','work.inspect','work.status','overview','instance','policies','verify','devices','audit','task.show','task.history',
      'publicremote.devices','publicremote.projects','cloud.status','cloud.poll','cloud.wallet','models.list','models.wallet','models.discover',
      'plugin.inbox','plugin.history','plugin.setup-state','plugin.list','plan.list','fact.list','thread.status','conversation.list','conversation.history','conversation.pulse','notes.list'].includes(op)
    // The worker serializes turns per session. Don't block logout, revocation
    // or an unrelated task while waiting for a model response.
    const exclusive=!read && !privateMemory && op!=='plugin.setup-act' && op!=='conversation.cancel' && op!=='computer.stop' && op!=='conversation.send' && op!=='work.run'
    requireInput(!exclusive || !writing,'正在处理其他操作，请稍后再试。',409)
    // Polling successes would evict meaningful events within a few hours.
    // Record every denial, failure, sensitive read and mutation, including
    // a durable start marker before dispatching a state change.
    const skipped=(!remote&&['agent-center.list','agent-center.detail','plugin.inbox','plugin.history','plugin.setup-state','dispatch.tool-skill-list','mcp.list','studio.inbox','conversation.list','plugin.external-list','plugin.external-catalog'].includes(op))||['conversation.pulse','conversation.progress','studio.learning','dispatch.list','fleet.list','computer.list','computer.show','studio.attention','studio.list','work.inbox','work.inspect','work.status','overview','instance','policies','plugin.list','plan.list','fact.list','thread.status'].includes(op)
    if (!read&&!privateMemory) {
      trace.seq=store.record(ctx,op,target)
      if (exclusive) writing=true
    }
    let result
    try {
      if (route==='logout') {
        transport.logout()
        result={ok:true}
      } else if(route==='agent-center'){
        requireInput(!remote&&role==='owner','仅限本机管理。',403)
        allow(body,body.action==='console'?['action','profile','page']:
          ['manager','list'].includes(body.action)?['action']:['action','profile'])
        result=await localCenter(home,body)
      } else if (route==='cloud'||route==='models') {
        requireInput(!remote && models,'仅限本机管理。',403)
        result=route==='cloud'?await models.account(body,flags.desktop?undefined:transport.port):await models.command(body)
        if(route==='cloud'&&((body.action==='poll'&&result.signedIn)||body.action==='logout')){
          await request(home,'account.refresh',{}).catch(()=>{})
        }
      } else {
        result=await dispatch(home,route,body,initial,store,{source,role,actor,expires:ctx.expires,...(remote&&fleet?{fleet:true}:{}),...(workspace?{workspace:true}:{})})
        if (remote && workspace && ['conversation','notes'].includes(route)) {
          requireInput(transport.valid(),'设备登录已失效。',401)
        }
      }
    } finally { if (exclusive) writing=false }
    if (trace.seq) store.finish(trace.seq,200,result?.id)
    else if (!skipped && op!=='publicremote.devices' && !(remote&&op==='conversation.receipt')) store.record(ctx,op,target,200)
    return result
  }
}

export async function desktopManagement(home){
  const initial=await profile(home)
  const store=new AccessStore(home,!!initial)
  const models=new Models(home)
  const execute=management(home,initial,store,models,false,{desktop:true})
  const owner={source:'local',role:'owner',actor:'local'}
  return {
    close(){models.close()},
    async call(route,body){
      const trace={}
      try {
        requireInput(typeof route==='string'&&/^[a-z]{1,24}$/.test(route)&&
          !['node','login','logout','session'].includes(route)&&record(body))
        const size=route==='conversation'?15*1024*1024:route==='plugin'?360000:65536
        requireInput(Buffer.byteLength(JSON.stringify(body))<=size,'请求过大。',413)
        if(route==='power'&&body.action==='stop'){
          const live=await status(home)
          requireInput(!live.publicRemote?.direct&&!live.publicRemote?.relay,'有手机连接，请稍后再停止。',409)
        }
        return await execute(route,body,owner,trace)
      }catch(e){
        let code=e.httpCode??(e.code==='ERR_SQLITE_ERROR'?503:400)
        try {
          if(trace.seq)store.finish(trace.seq,code)
          else store.record(owner,record(body)?operation(route,body):'unknown',trace.target,code)
        }catch{code=503}
        throw Object.assign(Error(code===503?'审计存储不可用。':errorMessage(e,false)),{httpCode:code})
      }
    }
  }
}

export async function openConsole(home, port, flags = {}) {
  port ??= flags.remote ? '8443' : '0'
  requireInput(/^\d{1,5}$/.test(port) && Number(port) <= 65535, 'Use --port 0 to 65535.')
  const initial = await profile(home)
  const remote = await remoteOptions(flags, initial)
  const store = new AccessStore(home,!!initial)
  const models = remote?null:new Models(home)
  const execute=management(home,initial,store,models,remote,flags)
  const pageHeaders=remote?headers:{...headers,
    'Content-Security-Policy':headers['Content-Security-Policy'].replace("img-src 'self' data:","img-src 'self' data: blob:; media-src blob:"),
    'Permissions-Policy':headers['Permissions-Policy'].replace('microphone=()','microphone=(self)')}
  const options = { requestTimeout:15000, headersTimeout:10000, maxHeaderSize:16384 }
  const server = remote ? createSecureServer({...options,...remote.tls}) : createServer(options)
  server.maxConnections=128
  server.maxRequestsPerSocket=200
  let login=remote ? null : token(), loginUntil=Date.now()+600000, session, expires, origin, sessions
  const previous=new Map()
  let pendingChat,pendingPage,discardChat,pendingLogin=false
  let changed=false
  const identity = {source:'local',role:'owner',actor:'local'}
  server.on('request', async (req,res)=>{
    const peer=req.socket.remoteAddress
    const ctx={source:remote?'https':'local',peer}
    let op='unknown'
    const trace={}
    const json = (code,value)=>{
      if (res.destroyed || res.headersSent) return
      res.writeHead(code,{...headers,'Content-Type':'application/json; charset=utf-8'})
      res.end(JSON.stringify(value))
    }
    try {
      requireInput(req.headers.host===origin.host,'Invalid host',403)
      if (req.method==='GET' && assets.has(req.url)) {
        const [name,type]=assets.get(req.url)
        const file=await readFile(new URL('./web/'+name,import.meta.url))
        res.writeHead(200,{...pageHeaders,'Content-Type':type+'; charset=utf-8'})
        return res.end(file)
      }
      requireInput(req.method==='POST' && /^\/api\/(?:[a-z]+|agent-center)$/.test(req.url),'Not found',404)
      const route=req.url.slice(5)
      op=operation(route,{})
      requireInput(req.headers.origin===origin.origin && (!req.headers['sec-fetch-site'] ||
        req.headers['sec-fetch-site']==='same-origin'),'Invalid origin',403)
      requireInput(req.headers['content-type']==='application/json','Expected JSON',415)
      if (remote && route==='login' && !sessions.rate(peer)) {
        res.setHeader('Retry-After','60')
        requireInput(false,'登录尝试过多，请一分钟后重试。',429)
      }
      if(route==='node'){
        requireInput(remote&&flags['allow-fleet']===true,'节点入口未启用。',403)
        const auth=req.headers.authorization||''
        requireInput(/^Bearer [0-9a-f]{16}\.[0-9a-f]{64}$/.test(auth),'节点未授权。',401)
        requireInput(!changed&&revision(await load(home))===remote.scope,'配置已变化。',403)
        const packet=await readBody(req,6*1024*1024)
        const reply=await request(home,'node',{options:{credential:auth.slice(7),packet}}).catch(()=>null)
        requireInput(reply,'节点或任务授权已失效。',403)
        return json(200,reply)
      }
      const body=await readBody(req,!remote&&route==='conversation'?15*1024*1024:!remote&&route==='plugin'?360000:65536)
      op=operation(route,body)
      if (remote && (changed || revision(await load(home))!==remote.scope)) {
        changed=true
        sessions.sessions.clear()
        sessions.setCookie(res,'',0)
        requireInput(false,'配置已变化，请在本机重启远程控制台。',401)
      }
      if (route==='login') {
        allow(body,remote?['credential']:[])
        if (remote) {
          const device=sessions.login(body.credential,peer,res)
          requireInput(device,'设备凭据无效、已过期或已被撤销。',401)
          Object.assign(ctx,device)
        } else {
          requireInput(Date.now()<loginUntil && valid(login,req.headers.authorization),'请从托盘或终端重新打开控制台。',401)
          login=null
          if((pendingChat||pendingLogin||pendingPage)&&session&&expires>Date.now()){
            previous.set(session,expires)
            if(previous.size>7)previous.delete(previous.keys().next().value)
          }else previous.clear()
          session=token()
          expires=Date.now()+8*3600000
          Object.assign(ctx,identity,{expires})
        }
        store.record(ctx,op,null,200)
        const chat=pendingChat,reauthorize=pendingLogin,page=pendingPage
        pendingPage=undefined
        pendingLogin=false
        pendingChat=undefined
        clearTimeout(discardChat)
        return json(200,remote ? {authenticated:true} : {session,chat,...(page?{page}:{}),...(reauthorize?{reauthorize:true}:{})})
      }
      if (remote) {
        const device=sessions.lookup(req)
        if (route==='session') return json(200,{authenticated:!!device})
        requireInput(device,'请使用有效设备凭据登录。',401)
        Object.assign(ctx,device)
      } else {
        const until=valid(session,req.headers.authorization)?expires:
          [...previous].find(([key])=>valid(key,req.headers.authorization))?.[1]
        requireInput(Date.now()<until,'请从托盘或终端重新打开控制台。',401)
        Object.assign(ctx,identity,{expires:until})
      }
      const result=await execute(route,body,ctx,trace,{
        port:actual,valid:()=>sessions.lookup(req),logout(){
          if (remote) {
            sessions.lookup(req,true)
            sessions.setCookie(res,'',0)
          } else {session=login=null; previous.clear();pendingChat=pendingPage=undefined; pendingLogin=false; models.close()}
        }
      })
      json(200,result)
    } catch(e) {
      let code=e.httpCode ?? (e.code==='ERR_SQLITE_ERROR'?503:400)
      if (op==='login' && !res.headersSent) res.removeHeader('Set-Cookie')
      try {
        if (trace.seq) store.finish(trace.seq,code)
        else store.record(ctx,op,trace.target,code)
      } catch { code=503 }
      json(code,{error:code===503?'审计存储不可用，请检查本机数据目录。':errorMessage(e,remote)})
    }
  })
  server.listen({port:Number(port),host:remote ? flags.listen : '127.0.0.1',ipv6Only:remote && flags.listen.includes(':') || false})
  await once(server,'listening')
  const actual=server.address().port
  origin=new URL((remote?'https://'+remote.host:'http://127.0.0.1')+':'+actual)
  if (remote) sessions=new RemoteSessions(store,actual)
  return { url:origin.href+(remote?'':'#'+login),
    // Only the private parent pipe can request another local login link.
    renew(chat,reauthorize=false,page) {
      requireInput(!remote && server.listening, 'Local console required.')
      requireInput(page===undefined||(!chat&&!reauthorize&&centerPage(page)))
      if(chat){
        checkSession(chat.session)
        requireInput(typeof chat.draft==='string'&&chat.draft.length<=12000&&!chat.draft.includes('\0'))
      }
      clearTimeout(discardChat)
      pendingLogin=reauthorize===true
      pendingPage=page
      pendingChat=chat?{session:chat.session,draft:chat.draft,review:chat.review===true,...Object.fromEntries(['draftId','anchor','taskId','approvalId'].filter(k=>typeof chat[k]==='string'&&/^[a-z0-9-]{20,48}$/.test(chat[k])).map(k=>[k,chat[k]]))}:undefined
      if(chat||pendingLogin||page)discardChat=setTimeout(()=>{pendingChat=pendingPage=undefined;pendingLogin=false},90000).unref()
      login=token()
      loginUntil=Date.now()+(chat||pendingLogin||page?90000:600000)
      return origin.href+'#'+login
    }, close() {
    clearTimeout(discardChat)
    previous.clear()
    pendingLogin=false
    pendingChat=undefined
    session=login=null
    models?.close()
    sessions?.sessions.clear()
    server.close()
    server.closeAllConnections()
  } }
}
