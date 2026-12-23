// SPDX-License-Identifier: MIT
import {containsFiles,transferredFiles,defaultPrompt} from '../attachments.mjs'
import {setupCard} from './setup.js'
import {ownerPanel} from './owner.js'
import {folderView} from './folders.js'
import { inboxView } from './inbox.js'
import { marketPanel } from './market.js'
import { dispatchPanel } from './dispatch.js'
import { workbench } from './workbench.js'
import {transcript} from './transcript.js'
import { chatTools } from './chat-tools.js'
import { memoryPanel } from './library.js'
import { fleetPanel } from './fleet.js'
import { extensions } from './extensions.js'
import { workPanel } from './work.js'
import { createPanel } from './models.js'
const $ = selector => document.querySelector(selector)
const esc = x => String(x ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c])
const icons = {
  conversation:'M4 4h16v13H9l-5 4zM8 9h8m-8 4h5',
  notes:'M5 3h14v13l-5 5H5zM14 21v-5h5M9 8h6m-6 4h4',
  models:'M12 3a4 4 0 1 0 0 8 4 4 0 1 0 0-8M4 21v-2a5 5 0 0 1 5-5h6a5 5 0 0 1 5 5v2',
  overview: 'M3 3h7v7H3z M14 3h7v7h-7z M3 14h7v7H3z M14 14h7v7h-7z',
  tasks: 'M5 4h14q2 0 2 2v13q0 2-2 2H5q-2 0-2-2V6q0-2 2-2ZM7 2v4m10-4v4M3 9h18m-13 6 2.5 2.5L16 12',
  health: 'M2 12h5l3-9 4 18 3-9h5',
  maintenance: 'M3 4h18v5H3zM5 9v11h14V9m-9 4h4',
  settings: 'M3 6h4m4 0h10M3 12h11m4 0h3M3 18h4m4 0h10M7 4h4v4H7zM14 10h4v4h-4zM7 16h4v4H7z',
  terminal: 'M3 4h18v16H3zM7 9l3 3-3 3m5 0h5',
  logout: 'M10 4H4v16h6m-1-8h12m-4-4 4 4-4 4',
  refresh: 'M20 10a8 8 0 0 0-14-4L3 9m0-6v6h6m-5 5a8 8 0 0 0 14 4l3-3m0 6v-6h-6',
  plus: 'M12 5v14M5 12h14', close: 'm6 6 12 12M18 6 6 18',
  stop: 'M5 5h14v14H5z', pause: 'M8 5v14M16 5v14', play: 'M6 4l13 8-13 8z',
  clock: 'M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0M12 7v5l3 2',
  chip: 'M5 5h14v14H5zM9 9h6v6H9zM9 2v3m6-3v3M9 19v3m6-3v3M2 9h3m-3 6h3m14-6h3m-3 6h3',
  disk: 'M3 14l3-10h12l3 10v6H3zM3 14h18m-4 3h.1M13 17h.1',
  arrow: 'M4 12h16m-6-6 6 6-6 6', menu: 'M3 6h18M3 12h18M3 18h18',
  right: 'm9 5 7 7-7 7', search: 'M17 10a7 7 0 1 1-14 0 7 7 0 0 1 14 0m-2 5 6 6',
  check: 'm4 12 5 5L20 6', edit: 'M4 16 16 4l4 4L8 20H4zM13 7l4 4',
  help: 'M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0M9.5 9a2.5 2.5 0 1 1 4.4 1.6L12 13v.5m0 3h.01',
  shield: 'M12 2 4 5v7c0 5 5 8 8 10 3-2 8-5 8-10V5zM8.5 12l2.5 2.5 5-5',
  bell: 'M4 17h16l-2-3V9a6 6 0 1 0-12 0v5zm6 3q2 2 4 0',
  file: 'M5 3h9l5 5v13H5zM14 3v5h5M9 12h6m-6 4h6',
  layers: 'm12 3 10 5-10 5L2 8zm-10 9 10 5 10-5M2 16l10 5 10-5',
  warn: 'M12 3 2 21h20L12 3zm0 6v5m0 3h.01',
  calendar: 'M4 5h16v16H4zM4 10h16M8 3v4m8-4v4m-7 8h6',
  logs: 'M5 4h14v16H5zm4 5h6m-6 4h6m-6 4h3',
}
function icon(name, size = 18) {
  return `<svg width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round" stroke-linecap="round" aria-hidden="true"><path d="${icons[name]}"/></svg>`
}
icons.security=icons.shield
icons.plugins='M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 17h6m-3-3v6'
icons.market='M4 10v10h16V10M3 10l2-6h14l2 6M3 10a3 3 0 0 0 6 0 3 3 0 0 0 6 0 3 3 0 0 0 6 0M9 10l1-6m5 6-1-6M9 20v-5h6v5'
icons.dispatch=icons.tasks
icons.library=icons.layers
icons.fleet='M3 4h18v11H3zM12 15v5M7 20h10M6 8h5M6 11h8'
icons.workbench='M3 10l9-7 9 7v11h-6v-7H9v7H3z'
icons.mic='M9 5a3 3 0 0 1 6 0v7a3 3 0 0 1-6 0z M5 11a7 7 0 0 0 14 0 M12 18v4 M9 22h6'
icons.speaker='M3 9h4l5-5v16l-5-5H3z M16 8a6 6 0 0 1 0 8 M19 5a10 10 0 0 1 0 14'
icons.paperclip='M21 11 12 20a6 6 0 0 1-8-9l9-9a4 4 0 0 1 6 6L9 18a2 2 0 0 1-3-3l9-9'
const pages = { workbench:'工作台', conversation:'智能对话', library:'记忆中心', notes:'长期记忆', tasks:'任务管理', dispatch:'调度中心', plugins:'插件与渠道', market:'插件市场', fleet:'电脑调度', overview:'运行概览', health:'健康监控', maintenance:'备份与升级', models:'账号与模型', settings:'实例配置', security:'访问与审计' }
const labels = { valid:'有效', revoked:'已撤销', expired:'已过期', success:'成功', denied:'已拒绝', started:'待确认', ready: '运行中', stopped: '已停止', recovering: '恢复中', updating: '升级中', stopping: '停止中',
  healthy: '健康', degraded: '需关注', down: '不可用', active: '已启用', paused: '已暂停', finished: '已结束',
  queued: '排队中', running: '执行中', completed: '执行成功', failed: '失败', skipped: '已跳过', interrupted: '已中断',
  blocked: '配置已变更', cancelled: '已取消', cancelling: '取消中', sent: '已发送', pending: '待发送',
  uncertain: '待确认', off: '仅本地', sending: '发送中', unchanged: '无变化', superseded: '已替代', enqueued: '已入队' }
const reasons = { 'work-stale':'长期任务进度停滞','dispatch-stale':'消息等待过久','plugin-offline':'插件连接或配置异常', 'kernel-unreachable':'内核无响应', 'kernel-slow':'心跳较慢', 'scheduler-error':'调度出错',
  'memory-error':'记忆维护出错', 'task-overdue':'任务逾期', 'telegram-error':'消息通道异常', 'telegram-stale':'消息轮询超时',
  'deliveries-to-review':'有消息待核对', 'queue-backlog':'消息积压', 'low-disk':'磁盘空间不足', 'disk-unavailable':'磁盘不可用',
  'backup-failed':'备份失败', 'update-failed':'升级检查或安装失败', 'history-write-failed':'历史记录写入失败', unreachable:'无法连接实例' }
const label = x => labels[x] ?? reasons[x] ?? x ?? '—'
function badge(x) {
  const color = ['valid','success','healthy','ready','completed','active','sent'].includes(x) ? 'green' :
    ['denied','failed','interrupted','down','blocked'].includes(x) ? 'red' : ['started','degraded','paused','recovering'].includes(x) ? 'orange' :
      ['queued','running','updating'].includes(x) ? 'blue' : 'gray'
  return `<span class="badge ${color}"><i></i>${esc(label(x))}</span>`
}
const pad = n => String(n).padStart(2,'0')
function stamp(value, mode = 'full') {
  if (value == null) return '—'
  const d = new Date(value)
  if (!Number.isFinite(+d)) return '—'
  const t = pad(d.getHours()) + ':' + pad(d.getMinutes())
  if (mode === 'short') return t
  if (mode === 'time') return t + ':' + pad(d.getSeconds())
  return pad(d.getMonth()+1) + '-' + pad(d.getDate()) + ' ' + t
}
const age = n => n == null ? '—' : n < 60 ? n + ' 秒' : n < 3600 ? Math.floor(n/60) + ' 分钟'
  : Math.floor(n/3600) + ' 小时 ' + Math.floor(n%3600/60) + ' 分'
const size = n => n > 1048576 ? (n / 1048576).toFixed(1) + ' MB' : Math.ceil(n/1024) + ' KB'
const btn = (action, title, glyph, cls = '', id = '') =>
  `<button type="button" class="btn ${cls}" data-do="${action}" data-id="${esc(id)}">${glyph ? icon(glyph,16) : ''}${esc(title)}</button>`
const tool = (action, title, glyph, id = '') =>
  `<button type="button" class="tool" title="${esc(title)}" aria-label="${esc(title)}" data-do="${action}" data-id="${esc(id)}">${icon(glyph)}</button>`
const rows = items => `<dl>${items.map(([k,v])=>`<div><dt>${esc(k)}</dt><dd title="${esc(v)}">${esc(v ?? '—')}</dd></div>`).join('')}</dl>`
const blank = (glyph, text, extra = '') => `<div class="blank"><span>${icon(glyph,26)}</span><b>${esc(text)}</b>${extra}</div>`
const dialogs = $('#dialog')

const roleLabels = {viewer:'只读', operator:'任务操作', owner:'管理'}
const sourceLabels = {cli:'命令行',local:'本机',https:'HTTPS'}
const events = {
  'cloud.wallet':'账户用量','cloud.status':'查看账号','cloud.login':'发起登录','cloud.logout':'退出账号','cloud.cancel':'取消授权','cloud.poll':'授权结果',
  'cloud.bind':'绑定账号设备','cloud.revoke':'撤销账号设备','models.list':'查看模型配置','models.add':'添加模型',
  'models.use':'切换模型','models.fallback':'更改备用模型','models.remove':'移除模型','models.discover':'读取平台模型','models.wallet':'查看用量',
  'conversation.list':'列出会话','conversation.history':'查看对话','conversation.send':'发送消息','conversation.cancel':'停止生成','conversation.progress':'读取生成进度',
  'work.run':'本机执行','work.approve':'批准一次操作','work.deny':'拒绝操作','work.cancel':'停止执行','work.status':'查看执行进度',
  'notes.list':'查看记忆','notes.add':'新增记忆',
  login:'登录',logout:'退出',grant:'签发设备',revoke:'撤销设备',devices:'查看设备',audit:'查看审计',
  'task.add':'新建任务','task.edit':'编辑任务','task.show':'查看任务','task.history':'查看执行记录',
  'task.pause':'暂停任务','task.resume':'恢复任务','task.cancel':'取消任务','task.run':'运行任务',
  'power.start':'启动实例','power.stop':'停止实例',configure:'修改配置',memory:'设置记忆维护',
  verify:'校验备份','backup.create':'创建备份','backup.enable':'开启自动备份','backup.disable':'关闭自动备份',
  'update.check':'检查升级','update.enable':'开启自动升级','update.disable':'关闭自动升级',
  unknown:'未识别的请求',overview:'读取概览',policies:'读取策略',instance:'查询服务',
}
const remote=location.protocol==='https:'
const owner=()=>data.access.role==='owner'
const viewer=()=>data.access.role==='viewer'
let devices=[], audit=[], before, auditStack=[], selectedOutcome=''
const dateTime=value=>value ? new Date(value).toLocaleString('zh-CN',{hour12:false}) : '—'
const visiblePage=key=>key==='fleet'?owner()&&(!remote||data.access.fleet===true):['workbench','plugins','market','models','library','dispatch'].includes(key)?!remote&&owner():workspacePage(key)?!!data.access.workspace:owner()||['overview','tasks','health'].includes(key)
function signIn() {
  $('#main').innerHTML=`<div class="login"><section>
    <div class="login-brand"><span>${icon('shield',26)}</span> OpenCoT Agent</div>
    <h1>登录远程控制台</h1>
    <p>输入在智能体主机上为此设备签发的访问凭据。</p>
    <form id="login" autocomplete="off">
      ${field('设备凭据','credential','','type="password" required placeholder="oca_…" autocomplete="off" maxlength="96" spellcheck="false"')}
      <div id="login-error" class="warning" hidden role="alert"></div>
      <button type="submit" class="btn primary">登录控制台 ${icon('arrow',17)}</button>
    </form>
    <details><summary>如何获得凭据？</summary>
      <p>在主机上运行 <code>opencot-agent web</code>，打开本机链接，进入「访问与审计」，点击「授权设备」。请核对浏览器地址和证书后再粘贴凭据。</p>
    </details>
    </section><small>${icon('shield',14)} HTTPS 安全连接　·　${esc(location.host)}</small></div>`
}
function deviceForm() {
  open('授权设备',`<form id="grant">
    ${field('设备名称','name','','required maxlength="48" placeholder="例如，随身笔记本"')}
    <div class="pair">${select('访问权限','role','viewer',roleLabels)}
      ${field('有效期（天）','days','30','required type="number" min="1" max="90"')}</div>
    <div class="note" id="role-note"></div>
    <small>每台设备单独授权。凭据只显示一次，撤销后已有会话会在下次请求时失效。</small>
    <div class="dialog-actions">${btn('close','返回')+save('签发凭据')}</div>
  </form>`)
  explainRole()
}
function explainRole() {
  $('#role-note').textContent=({
    viewer:'可查看运行指标、计划编号和状态。任务名称、内容、结果和工作区路径均隐藏。',
    operator:'可查看只读信息，并能立即执行、暂停或恢复现有任务。运行任务可能产生费用或发送消息。',
    owner:'可查看完整任务和结果、管理计划、启停实例、管理备份与升级、查看审计。仅向本人信任的设备开放。',
  })[$('#grant').elements.role.value]
}
async function issue(d) {
  const result=await api('grant',{...d,days:Number(d.days)})
  open('设备已授权',`<p>将下方凭据安全地交给「${esc(result.name)}」。关闭后无法再查看。</p>
    <label class="secret">设备凭据<textarea readonly rows="3" spellcheck="false">${esc(result.credential)}</textarea></label>
    <div class="dialog-actions">${btn('copy','复制凭据','file')+btn('close','完成','check','primary')}</div>`)
  await sync(true)
}
async function loadSecurity() {
  const [entries,grants]=await Promise.all([api('audit',{before,limit:51}),remote?null:api('devices')])
  audit=entries.events
  devices=grants?.devices??[]
}
function auditTable() {
  const list=audit.slice(0,50).filter(x=>!selectedOutcome || x.outcome===selectedOutcome)
  if (!list.length) return blank('logs','本页没有符合条件的记录')
  return `<div class="table-wrap"><table><thead><tr><th>时间</th><th>来源</th><th>设备 / 权限</th><th>操作</th><th>对象编号</th><th>结果</th></tr></thead>
    <tbody>${list.map(x=>`<tr><td>${esc(dateTime(x.at))}</td><td>${esc(sourceLabels[x.source])}<small>${esc(x.peer)}</small></td>
    <td>${esc(x.actor==='local'?'本机主人':devices.find(d=>d.id===x.actor)?.name||x.actor||'未认证')}<small>${esc(roleLabels[x.role])} ${esc(x.actor==='local'?'':x.actor)}</small></td>
    <td>${esc(events[x.operation]??x.operation)}</td><td class="mono">${esc(x.target||'—')}</td><td>${badge(x.outcome)} <small>${esc(x.status)}</small></td></tr>`).join('')}</tbody></table></div>`
}
function security() {
  const head=heading(remote?'操作审计':'访问与审计',remote?'查看此实例的本机和远程控制台操作。':'为自己的设备分配权限，查看登录与操作记录。',
    remote||!data.config?'':btn('grant','授权设备','plus','primary'))
  return head+(!remote?`<section class="security"><div class="panel-top inset"><h2>已授权设备</h2>
    <span class="muted">最多 64 台有效设备</span></div>
    ${devices.length?`<div class="table-wrap"><table><thead><tr><th>设备</th><th>权限</th><th>最近登录</th><th>到期时间</th><th>状态</th><th>操作</th></tr></thead>
    <tbody>${devices.map(d=>{
      const active=!d.revoked && d.expires>Date.now()
      return `<tr><td><b>${esc(d.name)}</b><small class="mono">${esc(d.id)}</small></td><td>${esc(roleLabels[d.role])}</td><td>${esc(dateTime(d.used))}</td>
      <td>${esc(dateTime(d.expires))}</td><td>${badge(d.revoked?'revoked':active?'valid':'expired')}</td>
      <td>${active?btn('revoke','撤销',null,'danger',d.id):'—'}</td></tr>`
    }).join('')}</tbody></table></div>`:blank('shield',data.config?'还没有授权设备':'请先完成本机实例配置')}
    <div class="device-help">${icon('terminal',17)} 授权后还需在主机单独启动 HTTPS 监听。${btn('remote-help','查看命令','right','text after')}</div></section>`:'')+
    `<section class="security"><div class="panel-top inset"><h2>操作审计</h2>
      <div class="row"><select class="compact" aria-label="筛选本页审计结果" id="outcome">${Object.entries({'':'本页全部结果',success:'成功',denied:'已拒绝',failed:'失败',started:'待确认'}).map(([k,v])=>`<option value="${k}" ${selectedOutcome===k?'selected':''}>${v}</option>`).join('')}</select>
      ${tool('latest','刷新记录','refresh')}</div></div><div id="audit-table">${auditTable()}</div>
      <div class="panel-top inset"><small>保留最近 10,000 条记录</small><div class="row">
        ${auditStack.length?btn('prev','上一页'):''}${audit.length>50?btn('next','下一页'):''}
      </div></div></section>`
}

let session = remote ? null : sessionStorage.getItem('session')
let data, service, policy, page = 'overview', metric = 'pingMs', windowMin = 15, filter = '', search = '', live = []
let lastSync, pending, locked = false, timer, modal, taskDetail
const ready = () => data.instance.state === 'ready'
const errors = [
  [/Task changed|Configuration changed/, '计划或配置已更改，请刷新后重新编辑。'],
  [/profile changed|cancelled or/, '任务已取消或关联配置已变化。'],
  [/already running|busy|in progress/i, '有操作正在进行，请稍后再试。'],
  [/OPENCOT_AGENT_API_KEY/, '请在终端设置 OPENCOT_AGENT_API_KEY 后启动智能体。'],
  [/TELEGRAM_TOKEN/, '请在终端设置机器人令牌后启动智能体。'],
  [/elevated/, '请通过托盘菜单管理 Windows 服务，或从管理员终端运行控制台。'],
  [/HTTPS/, '远程服务请使用 HTTPS 地址，不可带用户名、密码、参数或片段。'],
  [/future ISO|Invalid time/, '请选择未来的有效时间。'],
  [/cron|schedule.next/i, '请检查 Cron 表达式，需包含分、时、日、月、星期五个字段。'],
  [/--every/, '间隔需在 5 秒到 366 天之间，如 30m。'],
  [/timezone/i, '请使用 IANA 时区，如 Asia/Shanghai。'],
  [/--quiet|HH:mm/, '请检查时间格式，例如 22:00-07:00。'],
  [/workspace file/, '监测路径必须是工作区下的相对路径，且不能包含隐藏目录。'],
  [/expose the profile/, '工作区不能包含智能体数据目录。'],
  [/Release request/, '获取版本或校验失败，当前版本保持不变。'],
  [/Invalid task|Unknown task/, '无法执行此操作，请刷新任务。'],
  [/maintenance unavailable|Unknown action/i, '请先将后台实例升级到 v0.6.0 或更高版本。'],
  [/Bind Telegram/, '请先在终端绑定 Telegram。'],
]
const explain = error => errors.find(([regex]) => regex.test(error.message))?.[1] || error.message

function disconnected() {
  board.clear()
  for(const client of clients.values())client.reset()
  clients.clear();inflight.clear();book.clear()
  modelPanel.reset()
  clearInterval(timer)
  inbox.reset()
  resumeThread=false
  drafts.clear()
  if(!remote)sessionStorage.removeItem('chat-v1')
  modelNotices.clear()
  workspaceEpoch++
  thread='main'
  noteDraft=''
  if (!remote) sessionStorage.removeItem('session')
  data=service=policy=taskDetail=modal=undefined
  page='overview'
  devices=[]; audit=[]; auditStack=[]; live=[]; before=undefined; search=''; filter=''
  document.body.classList.remove('conversations')
  $('#rail').classList.remove('menu')
  $('#footer').replaceChildren()
  $('#nav').replaceChildren()
  $('#bar').replaceChildren()
  session = null
  dialogs.close()
  dialogs.replaceChildren()
  $('#toast').hidden = true
  $('#bar').hidden = $('#rail').hidden = $('#notice').hidden = $('#scrim').hidden = true
  if (remote) return signIn()
  $('#main').innerHTML = `<div class="splash"><span class="round">${icon('shield',28)}</span><h2>需要本机授权</h2><p>请从 OpenCoT Agent 托盘菜单重新打开控制台，或在终端运行 <code>opencot-agent web</code> 获取新链接。</p></div>`
}
async function api(path, body = {}, bearer = session) {
  const response = await fetch('/api/' + path, { method: 'POST', headers: {
    ...(!remote?{Authorization:'Bearer '+bearer}:{}), 'Content-Type': 'application/json' }, body: JSON.stringify(body),
    cache: 'no-store', credentials: remote?'same-origin':'omit', signal: AbortSignal.timeout(['cloud','models'].includes(path)?90000:path==='studio'||path==='computer'||(path==='conversation' && body.action==='send')||(path==='work'&&body.action==='run') ? 365000 : path === 'update' || path === 'backup' ? 180000 : 60000) })
  if (response.status === 401 && path!=='login') disconnected()
  const result = await response.json()
  if (!response.ok) throw new Error(result.error)
  return result
}
let toastTimer,attention=0
function notify(text, bad = false) {
  $('#toast').textContent = text
  $('#toast').className = bad ? 'bad' : ''
  $('#toast').hidden = false
  clearTimeout(toastTimer)
  toastTimer = setTimeout(() => { $('#toast').hidden = true }, 3600)
}
function navigation() {
  $('#rail').hidden = $('#bar').hidden = false
  $('#nav').innerHTML = Object.entries(pages).filter(([key])=>visiblePage(key)).map(([key, title]) =>
    (key === 'overview' ? '<small>系统管理</small>' : key === 'tasks' ? '<small>任务与工具</small>' : '') +
    `<button title="${title}" aria-label="${title}" data-page="${key}" ${page === key ? 'aria-current="page"' : ''}>${icon(key,19)}${title}${key==='tasks' ? '<span id="nav-total"></span>' : ''}</button>`).join('')
  $('#footer').innerHTML = `<div class="foot-info">${icon('shield')}<div>${remote?'远程 · '+roleLabels[data.access.role]:'仅本机访问'}<small>控制台 v${esc(data.version)}</small></div>${tool('logout','退出控制台','logout')}</div>`
  const label=remote?'远程实例':(data.instance.name||'本机实例')
  $('#bar').innerHTML = `<div class="row trail">${tool('menu','打开菜单','menu')}${icon('terminal',17)} <span class="instance-label" title="${esc(label)}">${esc(label)}</span> ${icon('right',14)} <strong>${pages[page]}</strong></div>
    <div class="row sync"><button type="button" class="focus-button" data-do="see-goals" id="focus-button" hidden aria-live="polite">${icon('bell',16)}<span></span></button><span id="updated"></span>${tool('refresh','刷新数据','refresh')}<i></i>${tool('help','使用帮助','help')}</div>`
  document.title = label + ' · ' + pages[page] + ' · OpenCoT Agent'
  bar()
}
function bar() {
  if (!$('#updated')) return
  const bell=$('#focus-button')
  bell.hidden=!ready()||remote||!owner()||!attention
  const count=attention>=40?'40+':String(attention)
  bell.title='查看待处理提醒'
  bell.setAttribute('aria-label','查看待处理提醒，共 '+count+' 项')
  if(bell.lastElementChild.textContent!==count)bell.lastElementChild.textContent=count
  $('#updated').textContent = '更新于 ' + stamp(lastSync,'time')
  $('#nav-total').textContent = ready() ? data.tasks.filter(t=>['active','running','queued','paused'].includes(t.state)).length : ''
}
function heading(title, subtitle, actions = '', pill = '') {
  return `<div class="heading"><div><h1>${title}${pill}</h1><p>${esc(subtitle)}</p></div><div class="row actions">${actions}</div></div>`
}
function power() {
  if (!owner()) return ''
  if (!data.config) return btn('setup','配置实例','settings','primary')
  if (ready() || data.instance.state === 'recovering') return btn('stop','停止实例','stop')
  return data.instance.state === 'stopped' ? btn('start','启动实例','play','primary') : ''
}
function offline() {
  return `<section>${blank('terminal', data.config ? '启动实例后即可管理此项' : '请先配置智能体', power())}</section>`
}
function stats() {
  const n = data.now
  const cards = [
    ['内核延迟','health','green',n.pingMs,'ms', 'pingMs'],
    ['进程内存','chip','blue',n.workerRss && Math.round(n.workerRss/1048576),'MB','workerRss'],
    ['启用任务','tasks','purple', ready() ? data.tasks.filter(t=>t.state==='active').length : null,'个','tasks'],
    ['可用磁盘','disk','orange',n.freeBytes && (n.freeBytes/1073741824).toFixed(1),'GB','freeBytes'],
  ]
  return `<div class="stats">${cards.map(([name,glyph,color,value,unit,field]) =>
    `<section><div class="row"><span class="symbol ${color}">${icon(glyph,19)}</span>${name}</div><div class="reading"><strong>${value ?? '—'}</strong>${value == null ? '' : unit}
      <small>${field === 'tasks' ? '执行中 ' + (n.tasks ?? 0) : spark(field,color)}</small></div></section>`).join('')}</div>`
}
function spark(field,color) {
  const a = live.slice(-24).map(x=>x[field]).filter(Number.isFinite)
  if (a.length<2) return ''
  const top = Math.max(...a), bottom = Math.min(...a)
  const spread = Math.max(top-bottom,top*.012,1)
  const points = a.map((x,i)=>`${i*84/(a.length-1)},${15-((x-(top+bottom)/2)/spread)*22}`).join(' ')
  return `<svg class="spark ${color}" viewBox="0 0 86 30" aria-hidden="true"><polyline points="${points}" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"/></svg>`
}

const metrics = { pingMs:['内核延迟','ms',1], workerRss:['进程内存','MB',1048576] }
function chart() {
  const [name,unit,div] = metrics[metric]
  const end = lastSync, earliest = end-windowMin*60000
  const points = live.filter(s=>Date.parse(s.at)>=earliest && Number.isFinite(s[metric]))
    .map(s => ({ at:Date.parse(s.at), value:Math.round(s[metric]/div*10)/10 }))
  const start = points.length>1 ? Math.min(points[0].at,end-10000) : earliest
  const max = Math.max(1, ...points.map(p=>p.value))
  const step = [1,2,5,10,20,50,100,200,500,1000,2000,5000,10000,50000].find(x=>x*4>max) || Math.ceil(max/4)
  const width = Math.max(280, Math.round($('#plot')?.clientWidth || 600))
  const short = end-start < 360000
  const right = width - (short ? 27 : 18), left = step > 100 ? 48 : 34, base = 168
  const x = n => left + (right - left) * n
  const y = n => base - 145*n
  const grid = Array.from({length:5},(_,i)=>`<text x="${left-10}" y="${y(i/4)+4}" text-anchor="end">${step*i}</text><path class="grid" d="M${left} ${y(i/4)}H${right}"/>`).join('')
  const ticks = width < 400 ? 3 : 5
  const times = Array.from({length:ticks+1},(_,i)=>`<text x="${x(i/ticks)}" y="194" text-anchor="middle">${stamp(start+(end-start)*i/ticks,short?'time':'short')}</text>`).join('')
  let shapes = '', segment = []
  points.forEach((p,i) => {
    const a = x(Math.min(1,(p.at-start)/(end-start))), b = y(p.value/(step*4))
    segment.push([a,b])
    if (!points[i+1] || points[i+1].at - p.at > 75000) {
      const line = 'M'+segment.map(pair=>pair.join(' ')).join(' L')
      shapes += `<path d="${line}V${base}H${segment[0][0]}Z" fill="url(#fade)"/><path d="${line}" class="graph-line"/><circle cx="${a}" cy="${b}" r="6" fill="#12aa8e" opacity=".18"/><circle cx="${a}" cy="${b}" r="3.5" fill="#078771" stroke="white"/>`
      segment = []
    }
    shapes += `<circle class="hit" cx="${a}" cy="${b}" r="5"><title>${stamp(p.at,'time')} · ${p.value} ${unit}</title></circle>`
  })
  return `<section class="panel graph"><div class="panel-top"><h2>性能趋势</h2>
    <select id="range" aria-label="查看时段" class="compact">${[15,30,60,120].map(n=>`<option value="${n}" ${windowMin===n?'selected':''}>近 ${n<60?n+' 分钟':n/60+' 小时'}</option>`).join('')}</select></div>
    <div class="graph-head"><div class="tabs">${Object.entries(metrics).map(([k,[title]])=>`<button data-do="metric" data-id="${k}" aria-pressed="${metric===k}">${title}</button>`).join('')}</div>
    <span class="muted">单位 ${unit}</span></div>
    <div id="plot"><svg role="img" aria-label="${name}趋势" width="100%" height="205" viewBox="0 0 ${width} 205" preserveAspectRatio="none">
    <defs><linearGradient id="fade" x1="0" x2="0" y1="0" y2="1"><stop stop-color="#14ad92" stop-opacity=".23"/><stop offset="100%" stop-color="#14ad92" stop-opacity=".015"/></linearGradient></defs>
    ${grid}${times}${shapes}</svg>${points.length<2?`<span class="waiting">${ready()?'正在积累运行数据':'此时段暂无采样'}</span>`:''}</div></section>`
}
function taskTable(tasks, small=false) {
  if (!tasks.length) return blank('calendar', small?'暂无任务计划':'没有匹配的任务',small && ready() && owner()?btn('new','创建第一个任务','plus','text'):'')
  return `<div class="table-wrap"><table><thead><tr><th>${owner()?'任务名称':'任务编号'}</th><th>状态</th><th>执行计划</th><th>下次执行</th><th>最近结果</th>${viewer()?'':'<th>操作</th>'}</tr></thead>
    <tbody>${tasks.map(t=>{
      const name = t.name, id=esc(t.id)
      const schedule = t.schedule === 'once' ? '单次执行' : /^\d+[smhd]$/.test(t.schedule) ? '每 '+t.schedule : t.schedule
      const playable = ['active','paused','finished'].includes(t.state)
      return `<tr><td><button class="task-title" ${owner()?'data-do="detail"':'disabled'} data-id="${id}" title="${esc(name)}"><span class="symbol ${t.notify==='off'?'blue':'green'}">${icon(t.notify==='off'?'calendar':'bell',16)}</span><b>${esc(name)}</b></button></td>
      <td>${badge(t.state)}</td><td class="mono">${esc(schedule)}</td><td title="${esc(t.zone)}">${t.nextLocal && t.state==='active'?esc(t.nextLocal.slice(5,16)):'—'}</td>
      <td class="${t.last==='failed'?'danger':''}">${esc(label(t.last))}</td>
      ${viewer()?'':`<td><div class="row commands">${playable?tool('run','立即执行','play',id):''}${!small && t.state==='active'?tool('pause','暂停','pause',id):''}${!small && t.state==='paused'?tool('resume','恢复','refresh',id):''}${owner()?tool('detail','查看详情','right',id):''}</div></td>`}</tr>`
    }).join('')}</tbody></table></div>`
}
function overview() {
  const { instance:n, config:c, now } = data
  const mode = n.service || service?.installed ? 'Windows 服务' : '普通后台'
  return heading('运行概览', ready()?'已连续运行 ' + age(now.uptimeSec) + '   ·   内核重启 ' + now.restarts + ' 次':'本机智能体的运行状态与任务计划',
    power() + (ready() && owner()?btn('new','新建任务','plus','primary'):''), badge(n.state)) +
    (now.status!=='healthy'&&n.state!=='stopped'?`<div class="warning">${icon('warn')}${esc(now.reasons.map(label).join(' · '))}${btn('seehealth','查看监控','right','text')}</div>`:'')+
    stats() + `<div class="split">${chart()}<section class="panel info"><div class="panel-top"><h2>实例信息</h2>${owner()?tool('setup','查看配置','settings'):icon('shield')}</div>
    ${rows(owner()?[['运行模式', mode],['当前模型',c?.model],['运行版本',n.version?'v'+n.version:'—'],['进程 PID',n.pid],['内核 PID',n.kernelPid],['工作区',c?.workspace]]:[['设备权限',roleLabels[data.access.role]],['设备编号',data.access.actor],['运行版本',n.version?'v'+n.version:'—'],['主机时区',data.zone],['计划总数',ready()?data.tasks.length:'—'],['本次登录到期',stamp(data.access.expires)]])}
    </section></div>
    <section><div class="panel-top inset"><h2>最近任务</h2>${btn('seeTasks','查看全部','arrow','text after')}</div>
    ${ready()?taskTable(data.tasks.slice(0,5),true):blank('calendar','启动实例后查看任务')}</section>`
}
function filtered() {
  return data.tasks.filter(t=>(!filter||t.state===filter||(filter==='done'&&['cancelled','finished'].includes(t.state))) &&
    (t.name+' '+t.id).toLowerCase().includes(search.toLowerCase()))
}
function taskPage() {
  const head = heading('任务管理',owner()?'安排定时任务、文件监测和提醒，查看每次执行的结果。':viewer()?'当前设备仅可查看计划编号和运行状态。':'可按编号执行、暂停或恢复任务。',ready()&&owner()?btn('new','新建任务','plus','primary'):power())
  if (!ready()) return head+offline()
  return head+`<section><div class="filters"><label class="search">${icon('search',17)}<input id="query" placeholder="${owner()?'搜索任务名称或编号':'搜索任务编号'}" value="${esc(search)}" aria-label="搜索任务"></label>
    <select id="filter" class="compact" aria-label="筛选状态">${Object.entries({'':'全部状态',active:'已启用',paused:'已暂停',running:'执行中',queued:'排队中',done:'已结束',blocked:'配置已变更'}).map(([k,title])=>`<option value="${k}" ${filter===k?'selected':''}>${title}</option>`).join('')}</select>
    <span class="muted" id="count">共 ${filtered().length} 项</span></div><div id="task-list">${taskTable(filtered())}</div></section>`
}
function monitoring() {
  const n=data.now, t=n.telegram
  const issues = n.reasons.map(label).join(' · ')
  const history=data.samples.slice(-40).reverse()
  return heading('健康监控','每 30 秒采样，保留最近 288 条记录。',power(),badge(n.status))+
    (issues ? `<div class="warning">${icon('warn')}${esc(issues)}</div>`:'')+stats()+`<div class="split">${chart()}
    <section class="panel info"><div class="panel-top"><h2>调度与投递</h2>${icon('layers')}</div>
    ${rows([['当前对话',n.chats],['执行中任务',n.tasks],['下次任务',stamp(n.nextTask)],['Telegram',t?'已绑定':'未连接'],
      ['待收 / 待发', t?t.incoming+' / '+t.outgoing:'—'],['待审批 / 待核对', t?t.approvals+' / '+t.review:'—']])}</section></div>
    <section><div class="panel-top inset"><h2>健康记录</h2><span class="muted">最近 ${history.length} 条</span></div>
    <div class="table-wrap"><table><thead><tr><th>采样时间</th><th>状态</th><th>内核延迟</th><th>进程内存</th><th>运行任务</th><th>诊断</th></tr></thead>
    <tbody>${history.map(r=>`<tr><td>${stamp(r.at)}</td><td>${badge(r.status)}</td>
      <td>${esc(r.pingMs ?? '—')} ms</td><td>${size(r.workerRss)}</td><td>${esc(r.tasks??'—')}</td><td>${esc(r.reasons.map(label).join('、')||'—')}</td></tr>`).join('')}</tbody></table></div></section>`
}

const field = (label, name, value, attrs = '', hint = '') =>
  `<label>${label}<input name="${name}" value="${esc(value)}" ${attrs}>${hint?`<small>${esc(hint)}</small>`:''}</label>`
const select = (label,name,value,opts) =>
  `<label>${label}<select name="${name}">${Object.entries(opts).map(([v,k])=>`<option value="${v}" ${v===value?'selected':''}>${k}</option>`).join('')}</select></label>`
const save = title => `<button type="submit" class="btn primary">${icon('check',16)}${title}</button>`
const modelPanel=createPanel({$,api,esc,btn,tool,icon,rows,field,select,save,blank,heading,power,open,
  confirmAction,notify,showError,stamp,refresh:()=>sync(true),active:()=>!!session,dialog:dialogs})
const folderPanel=folderView({api,esc,notify,icon})
function settings() {
  const {config:c,instance:n}=data
  const auth = { none:'无需密钥',env:'环境变量' }
  if (data.platform==='win32') auth.stored='Windows 加密存储'
  if(c?.auth==='account') auth.account='OpenCoT ID'
  const stop = n.state !== 'stopped'
  const reason = remote?'模型、工作区和认证方式仅可在本机控制台修改。':c?.auth==='account'?'请在「账号与模型」中管理账号模型。':c?.bound?'请先在终端解除 Telegram 绑定。': service?.installed?'请先在终端卸载此实例的 Windows 服务，再更改模型配置。':
    stop?'请先停止实例，再更改模型连接。':''
  const memory=n.memory
  return heading(c?'实例配置':'设置第一个实例',c?'管理模型连接、工作区与记忆维护时间。':'填写兼容 OpenAI 的模型服务信息，保存后启动智能体。',c?power():'',c?badge(n.state):'')+
    (c&&!remote?folderPanel.panel(data):'')+
    `<div class="split forms"><section class="panel">
    <div class="panel-top"><h2>模型连接</h2>${!remote?'<button class="btn text" data-page="models">管理账号与模型 →</button>':''}</div>
    ${reason?`<div class="note">${icon('shield')}${reason}</div>`:''}
    <form id="config" data-revision="${esc(c?.revision)}"><fieldset ${reason?'disabled':''}>
      ${field('模型服务地址','baseUrl',c?.baseUrl??'http://127.0.0.1:11434/v1','type="url" required maxlength="2048"','本机服务支持 HTTP，远程地址需要 HTTPS。')}
      <div class="pair">${field('模型名称','model',c?.model??'qwen2.5:7b','required maxlength="256"')}
      ${select('认证方式','auth',c?.auth??'none',auth)}</div>
      <div id="key-field" ${c?.auth==='stored'?'':'hidden'}>${field('API 密钥','key','','type="password" autocomplete="new-password" maxlength="16384"','密钥交给本机内核加密保存，每次保存需重新输入。')}</div>
      <small id="env-note" ${c?.auth==='env'?'':'hidden'}>保存后请在设有 OPENCOT_AGENT_API_KEY 的终端运行 opencot-agent start。</small>
      ${c?'<input type="hidden" name="workspace" value="'+esc(c.workspace)+'">':field('基础工作目录','workspace','',`placeholder="${esc(data.defaultWorkspace)}" maxlength="2048"`,'留空使用安装时选定的目录。')+folderPanel.selector(data.platform==='win32'&&!remote)}
      ${reason?'':`<small>${c?'变更模型、认证方式或工作区后，原计划可能被阻止执行。':''}</small><div>${save('保存配置')}</div>`}
    </fieldset></form></section><div class="stack">
    <section class="panel"><h2>本机环境</h2>${rows([['数据目录',data.home],['系统时区',data.zone],
      ['Windows 服务',service?.installed?(service.auto?'开机自启':'已安装'):service?'未安装':'—'],['Telegram',c?.bound?'已绑定':'未绑定']])}</section>
    <section class="panel"><h2>长期记忆维护</h2>${ready()&&memory?`<form id="memory">
      ${field('每日整理时间','clock',memory.clock,'type="time" required')}
      ${field('时区','zone',memory.zone,'required')}
      <small>下次整理　${esc(memory.next)}</small><div>${save('保存时间')}</div></form>`:'<p>启动实例后可设置每日整理时间。</p>'}</section>
    </div></div>`
}
function maintenance() {
  const head=heading('备份与升级','管理本机数据快照与后台运行时版本。',power())
  if (!ready()) return head+offline()
  if (!policy) return head+`<section>${blank('warn','暂时无法读取维护状态',btn('refresh','重试','refresh'))}</section>`
  const {backup:b,backups,update:u}=policy
  const toggle = (k,p) => btn(k,p.auto?'关闭自动'+(k==='backup'?'备份':'升级'):'开启自动'+(k==='backup'?'备份':'升级'),null,'',p.auto?'disable':'enable')
  return head+`<div class="pair"><section class="panel"><div class="panel-top"><h2>数据备份</h2>${badge(b.auto?'active':'paused')}</div>
    ${rows([['最近备份',stamp(backups[0]?.created)],['每日备份',b.auto?'保留最近 7 份':'已关闭']])}
    <div class="row actions">${toggle('backup',b)}${btn('backup','立即备份','maintenance','primary','create')}</div></section>
    <section class="panel"><div class="panel-top"><h2>运行时升级</h2>${badge(u.auto?'active':'paused')}</div>
    ${rows([['当前版本',u.current],['最新检查',u.latest?u.latest+' · '+stamp(u.checked):'尚未检查']])}
    <div class="row actions">${toggle('update',u)}${btn('update','检查更新','refresh','','check')}</div></section></div>
    <section><div class="panel-top inset"><h2>备份记录</h2><span class="muted">共 ${backups.length} 份</span></div>
    ${backups.length?`<div class="table-wrap"><table><thead><tr><th>备份编号</th><th>创建时间</th><th>类型</th><th>大小</th><th>操作</th></tr></thead>
    <tbody>${backups.map(b=>`<tr><td class="mono">${esc(b.id)}</td><td>${stamp(b.created)}</td><td>${esc(({manual:'手动',daily:'自动','pre-update':'升级前','pre-restore':'恢复前'})[b.kind]??b.kind)}</td>
    <td>${b.invalid?'已损坏':size(b.bytes)}</td><td>${btn('verify','校验','shield','text',b.id)}</td></tr>`).join('')}</tbody></table></div>`:blank('maintenance','暂无本机备份')}
    </section><p>备份不包含工作区文件。恢复数据、手动切换版本或回退请使用命令行。</p>`
}

function open(title,content) {
  dialogs.innerHTML=`<div class="panel-top"><h2 id="dialog-title">${esc(title)}</h2>${tool('close','关闭','close')}</div>
    ${content}<div id="dialog-error" class="warning" role="alert" hidden></div>`
  if (!dialogs.open) dialogs.showModal()
  dialogs.scrollTop=0
}
function confirmAction(title,text,callback,warning=false) {
  modal=callback
  open(title,`<p>${esc(text)}</p><div class="dialog-actions">${btn('close','返回')}${btn('confirm','确认',null,warning?'destructive':'primary')}</div>`)
}
async function detail(id) {
  const [t,h] = await Promise.all(['show','history'].map(action=>api('task',{action,id})))
  taskDetail=t
  const active=t.state==='active', paused=t.state==='paused', editable=(active||paused)&&!t.remote&&t.revision
  const actions = (active||paused||t.state==='finished'?btn('run','立即执行','play','primary',id):'')+
    (editable?btn('edit','编辑','edit','',id):'')+
    (active?btn('pause','暂停','pause','',id):paused?btn('resume','恢复','refresh','',id):'')+
    (t.state!=='cancelled'?btn('cancel','取消任务',null,'danger',id):'')
  open('任务详情',`<div class="detail"><h3>${esc(t.name)} ${badge(t.state)}</h3><small>#${esc(t.id)} · ${t.remote?'Telegram':'本机'}创建</small>
    ${rows([['执行计划',t.schedule==='once'?'单次执行':t.schedule],['下次执行',active?t.nextLocal:'—'],['时区',t.zone],
    ['通知',({off:'仅本地',always:'每次推送',changes:'变化时推送'})[t.notify]],...(t.watch?[['监测文件',t.watch]]:[])])}
    ${t.message||t.prompt?`<pre>${esc(t.message||t.prompt)}</pre>`:''}
    <div class="row actions">${actions}</div>
    <div class="panel-top"><h2>执行记录</h2>${tool('detail','刷新记录','refresh',id)}</div>
    ${h.runs.map((r,i)=>`<details ${i===0?'open':''}><summary>${stamp(r.started??r.scheduledAt)} · ${r.trigger==='manual'?'手动':'定时'}　${badge(r.state)}</summary>
      <small>投递　${esc(label(r.delivery))}　完成时间　${stamp(r.finished)}</small><pre>${esc(r.result ?? '暂无结果')}</pre></details>`).join('')||'<p>暂无执行记录</p>'}</div>`)
}

function taskForm(t={}) {
  const kind = t.message?'message':t.watch?'watch':'prompt'
  const daily = /^(\d{1,2}) (\d{1,2}) \* \* \*$/.exec(t.cron)
  const mode = t.every?'every':daily?'daily':t.cron?'cron':t.id?'at':'daily'
  const next = new Date(t.next || Date.now()+3600000)
  const local = new Date(+next-next.getTimezoneOffset()*60000).toISOString().slice(0,16)
  open(t.id?'编辑任务':'新建任务',`<form id="task" data-id="${esc(t.id)}" data-revision="${esc(t.revision)}">
    ${field('任务名称','name',t.name,'placeholder="例如，每日工作摘要" required maxlength="70"')}
    ${select('任务类型','kind',kind,{prompt:'模型任务',message:'固定提醒（无需模型）',watch:'文件监测'})}
    <div data-kind="watch">${field('工作区相对路径','watch',t.watch,'required placeholder="reports/today.txt" maxlength="500"')}</div>
    <label data-kind="message">提醒内容<textarea name="message" required maxlength="3500" rows="3">${esc(t.message)}</textarea></label>
    <label data-kind="prompt watch"><span id="prompt-title">任务指令</span><textarea name="prompt" maxlength="8000" rows="3">${esc(t.prompt)}</textarea></label>
    <div class="pair">${select('执行方式','mode',mode,{daily:'每天',every:'固定间隔',cron:'Cron 表达式',at:'指定时间',now:'立即执行一次'})}
    <div data-mode="daily">${field('执行时间','daily',daily?pad(daily[2])+':'+pad(daily[1]):'09:00','type="time" required')}</div>
    <div data-mode="every">${field('间隔','every',t.every||'30m','required','支持 s、m、h、d，如 30m。')}</div>
    <div data-mode="cron">${field('分 时 日 月 星期','cron',t.cron||'0 9 * * 1-5','required')}</div>
    <div data-mode="at">${field('执行时间（浏览器本地）','at',local,'type="datetime-local" required')}</div>
    </div>
    <div class="pair">${field('计划时区','tz',t.zone||data.zone,'required')}
    ${select('通知','notify',t.notify||'off',data.config.bound||(!remote&&data.config.destinations?.length)?{off:'仅本地',always:'每次推送',changes:'仅变化时推送'}:{off:'仅本地（未绑定渠道）'})}</div>
    ${!remote&&data.config.destinations?.length?select('推送渠道','channel',t.destination||'',Object.fromEntries([...(data.config.bound?[['telegram','Telegram']]:[]),...data.config.destinations])):''}
    <details><summary>更多选项</summary>
      ${select('错过执行时间时','missed',t.missed||'once',{once:'补跑一次',skip:'跳过'})}
      <div class="pair">${field('免打扰时段','quiet',t.quiet,'placeholder="22:00-07:00"')}
      ${field('每日推送上限','limit',t.limit??20,'type="number" min="1" max="1000"')}</div>
    </details>
    ${t.id?'<small>保存后会重算下次执行时间，重置监测基准，取消尚未入队的旧通知。执行历史和暂停状态保留。</small>':''}
    <div class="dialog-actions">${btn('close','返回') + save(t.id?'保存更改':'创建任务')}</div></form>`)
  taskFields()
}
function taskFields() {
  const {kind,mode,prompt}=$('#task').elements
  for (const el of dialogs.querySelectorAll('[data-kind],[data-mode]')) {
    el.hidden = el.dataset.kind ? !el.dataset.kind.split(' ').includes(kind.value) : el.dataset.mode!==mode.value
    el.querySelector('input,textarea').disabled=el.hidden
  }
  prompt.required=kind.value==='prompt'
  $('#prompt-title').textContent=prompt.required?'任务指令':'变化时的任务指令（可选）'
}
function taskInput(form,d) {
  const {kind,mode,prompt,daily,at,every,cron,...rest}=d
  const options=Object.fromEntries(Object.entries(rest).filter(([,v])=>v.trim()))
  if (mode==='daily') options.cron = daily.split(':').reverse().map(Number).join(' ')+' * * *'
  if (mode==='at') {
    const local = new Date(at)
    if (new Date(+local-local.getTimezoneOffset()*60000).toISOString().slice(0,16)!==at) throw new Error('无效的本地时间。')
    options.at=local.toISOString()
  }
  if (mode==='every') options.every=every
  if (mode==='cron') options.cron=cron
  if (!options.name || (kind==='message' && !options.message) || (kind==='watch' && !options.watch) ||
      (kind==='prompt'&&!prompt?.trim())) throw new Error('任务名称和内容不能为空。')
  const {id,revision}=form.dataset
  return {action:id?'edit':'add',id,revision,options,prompt}
}

const market=marketPanel({api,service:()=>data?.instance?.service,esc,btn,heading,open,confirmAction,notify,render,ready,offline,close:()=>dialogs.close()})
const queue=dispatchPanel({api,esc,btn,heading,open,confirmAction,notify,render,ready,offline,dateTime,labels,close:()=>dialogs.close()})
const library=memoryPanel({api,esc,btn,heading,open,confirmAction,notify,render,ready,offline,dateTime,close:()=>dialogs.close()})
const fleet=fleetPanel({api,esc,btn,heading,open,confirmAction,notify,render,ready,offline,close:()=>dialogs.close()})
const ext=extensions({api,service:()=>data?.instance?.service,esc,btn,heading,open,confirmAction,notify,render,updateCount:n=>{attention=n;bar()},thread:()=>thread,ready,offline,bound:()=>data.config?.bound,close:()=>dialogs.close()})
const workspacePage = key=>['conversation','notes'].includes(key)
let thread='main', noteDraft='', workspaceEpoch=0
const clients=new Map(),inflight=new Map()
const sending=()=>inflight.has(thread)
const drafts=new Map()
const modelNotices=new Map()
const watchOwner=ownerPanel({api,esc,notify,showError,go})
const watchWork=workPanel({api,esc,showError})
const board=workbench({api,esc,icon,btn,label,badge,stamp,power})
function chatUI(){
  const name=thread
  if(!clients.has(name))clients.set(name,chatTools({api,btn,icon,notify,confirmAction,showError,close:()=>dialogs.close(),thread:()=>name,
    active:()=>thread===name&&!remote&&!!session&&page==='conversation'&&ready(),remember:value=>remember(name,value)}))
  return clients.get(name)
}
const book=transcript({api,esc,stamp,notify,remember,remote,openWork:(name,target)=>watchWork($('#work-log'),name,target)})
const inbox=inboxView({api,esc,icon,stamp,notify,drafts,remote,inflight,open(name,anchor,term){
  chatUI().quiet()
  book.handoff({anchor,term})
  thread=name
  persist()
  render()
}})
let resumeThread=false
function persist(){
  if(remote||!session)return
  try{sessionStorage.setItem('chat-v1',JSON.stringify({thread,open:page==='conversation',entries:[...drafts],receipts:[...book.receipts],copies:[...book.copies]}))}
  catch{notify('当前标签页无法保存草稿，请勿刷新。',true)}
}
function remember(name,value){
  const copy=book.copies.get(name)
  if(copy&&copy.draft!==value)book.copies.delete(name)
  if(value)drafts.set(name,value)
  else drafts.delete(name)
  persist()
}
function restoreChat(target,fresh){
  if(remote)return
  const ok=s=>typeof s==='string'&&/^(?!probe-)[a-zA-Z0-9_-]{1,64}$/.test(s)
  if(fresh)sessionStorage.removeItem('chat-v1')
  try{
    const saved=JSON.parse(sessionStorage.getItem('chat-v1'))
    if(ok(saved?.thread)){thread=saved.thread;resumeThread=saved.open===true}
    for(const [id,item] of saved?.receipts||[])if(ok(id)&&item?.requestId)book.receipts.set(id,item)
    for(const [id,item] of saved?.copies||[])if(ok(id)&&item?.draftId)book.copies.set(id,item)
    for(const [id,text] of saved?.entries||[])if(ok(id)&&typeof text==='string'&&text.length<=12000)drafts.set(id,text)
  }catch{}
  if(target&&ok(target.session)){
    resumeThread=true
    thread=target.session
    book.handoff(target)
    remember(thread,target.draft)
  }
}
function workspacePageHtml() {
  const chat=page==='conversation'
  const intro=heading(pages[page],chat?(remote?'与命令行共享会话。选择已有会话或输入新名称。':'直接说“换个模型”或“查看模型”。仅影响当前会话，重启后保留。'):
    '与服务端命令行共享长期记忆。请勿保存密钥或设备凭据。')
  if (!ready()) return intro+offline()
  const picker=remote?'':'<label class="thread-choice" hidden>当前模型<select id="thread-model" aria-label="会话模型" disabled></select></label>'
  const work=chat&&!remote&&!data.instance.service?'<aside class="ib-work" hidden><button type="button" class="ib-status" aria-expanded="false"></button><div id="work-log" hidden aria-live="polite"></div></aside>':''
  const content=`
    <div class="stream" role="log" aria-live="polite">正在读取…</div>
    ${chat&&!remote?'<section id="channel-setup" aria-label="插件与渠道配置" hidden></section>':''}
    ${chat&&!remote?'<button type="button" class="ib-jump" hidden></button><div class="ib-receipt" hidden></div><div class="ib-quote" hidden></div>'+chatUI().preview():''}
    <form id="compose" class="${chat&&!remote?'local-compose':''}">
      ${chat&&!remote&&!data.instance.service?'<label class="work-mode"><input id="work-once" type="checkbox">本次执行任务 <small>可自动选工具，写文件、运行命令和联网逐次审批</small></label>':''}
      <textarea name="text" required rows="${chat?2:3}" maxlength="${chat?12000:4000}" aria-label="${chat?'消息':'新记忆'}" placeholder="${chat?(remote?'发消息…':'发消息、拖入文件，或说“帮我连接微信”…'):'新增一条长期记忆…'}">${esc(chat?drafts.get(thread):noteDraft)}</textarea>
      <div class="panel-top"><small>${chat?'Enter 发送 · Shift + Enter 换行':'展示最近 100 条 · Telegram 私聊记忆单独存储'}</small>
      <button class="btn primary">${icon(chat?'arrow':'plus',16)}${chat?'发送':'保存记忆'}</button></div>
      ${chat&&!remote?chatUI().tools():''}
    </form>`
  const owner=work?'<section id="owner-desk"><div class="od-bar" aria-live="polite"></div><div hidden class="od-panel"></div></section>':''
  return chat?inbox.layout(thread,data,owner+content,picker,work):intro+'<section class="panel workspace">'+content+'</section>'
}

let nextModelRefresh=0
function fillModelPicker(picker,result) {
  const model=result.chatModel
  if (!picker || !model || !picker.isConnected || sending()) return
  if(!remote)chatUI().guide(model)
  const primary=model.primary??model.choices[0]?.model
  const kinds={account:'账户',token:'独立 Token',byok:'BYOK'}
  picker.innerHTML=(model.unavailable?'<option selected disabled>原模型不可用，请重新选择</option>':'')+
    '<option value="" '+(!model.custom&&!model.unavailable?'selected':'')+'>跟随主模型 · '+esc(primary)+'</option>'+
    model.choices.map(s=>'<option value="'+esc(s.name)+'" '+(model.custom&&s.name===model.name?'selected':'')+'>'+
      esc(s.name+' · '+s.model+' · '+kinds[s.kind])+'</option>').join('')
  picker.title=model.problem||'也可以直接问“你有什么模型？”'
  picker.parentElement.hidden=false
  picker.disabled=!!result.busy
  nextModelRefresh=Date.now()+60000
}

async function loadWorkspace(quiet=false,range={}) {
  const stream=$('.stream')
  if (!stream) return
  const chat=page==='conversation'
  const bottom=()=>{ if (chat) stream.scrollTop=stream.scrollHeight }
  const composer=$('#compose')
  const waiting=chat && sending()
  composer.text.disabled=composer.querySelector('.primary').disabled=!!waiting
  if($('#work-once'))$('#work-once').disabled=!!waiting
  if(chat&&!remote&&!quiet)chatUI().mount(waiting)
  try {
    if (chat) {
      const loadId=stream.loadId=(stream.loadId||0)+1
      const [list,result]=await Promise.all([api('conversation',{action:'list'}),
        api('conversation',{action:'history',session:thread,...(range.before||range.anchor?range:book.anchor()&&!remote?{anchor:book.anchor()}:quiet&&!remote?inbox.delta():{})})])
      if (!stream.isConnected||stream.loadId!==loadId||(!waiting&&sending())) return
      if(!remote&&result.hasSetup)setupCard($('#channel-setup'),thread,api,showError)
      const previous=inbox.current()
      if(range.before){
        if(previous?.messages[0]?.id!==range.before)return
        result.messages.push(...previous.messages)
        result.newer=previous.newer
      }else inbox.merge(result)
      if(quiet&&!result.notice&&result.messages.length)modelNotices.delete(thread)
      const offset=stream.scrollTop
      const follow=!range.before&&(!quiet||stream.scrollHeight-stream.clientHeight-offset<70)
      const top=!follow&&Array.from(stream.querySelectorAll('[data-mid]')).find(x=>x.getBoundingClientRect().bottom>stream.getBoundingClientRect().top)
      const position=top&&top.getBoundingClientRect().top
      inbox.loaded(list,result)
      fillModelPicker($('#thread-model'),result)
      if(!waiting){
        composer.querySelector('.primary').disabled=!!result.busy
        if($('#work-once'))$('#work-once').disabled=!!result.busy
        composer.dataset.peer=result.busy?'true':'false'
        if(!remote)chatUI().setBusy(result.busy)
      }
      const cardNotice=result.notice??modelNotices.get(thread)
      const notice=result.hasSetup&&cardNotice?.kind==='plugin'&&cardNotice.text.includes('卡片')?null:cardNotice
      const messages=book.draw(thread,result,chatUI())
      stream.innerHTML=(remote&&result.truncated?'<small>仅展示最近的消息</small>':'')+
        (messages||(notice||result.hasSetup?'':blank('conversation','在这里开始对话')))+
        (cardNotice?.command?'<article class="mine"><small>你 · 插件与渠道</small><p>'+esc(cardNotice.command)+'</p></article>':'')+
        (notice?'<article class="model-notice"><small>'+esc(({folder:'工作目录',owner:'主人身份',computer:'电脑操作',goal:'后台目标',model:'会话模型',plugin:'插件与渠道',tool:'工具结果',thread:'会话管理'})[notice.kind]||'智能体')+'</small><p>'+esc(notice.text)+'</p>'+(!remote&&notice.kind==='folder'?'<button class="btn text" data-page="settings">管理工作目录</button>':!remote&&notice.kind==='goal'?btn('see-goals','查看后台目标'):!remote&&notice.kind==='computer'?btn('see-computer','打开电脑操作'): '')+'</article>':'')+
        (waiting||result.busy?'<small>智能体正在处理消息…</small>':'')+(waiting&&!remote?chatUI().timeline():'')
      if(waiting&&!remote)chatUI().mount(true)
      if(follow)bottom()
      else{
        const node=top&&stream.querySelector('[data-mid="'+top.dataset.mid+'"]')
        stream.scrollTop=node?stream.scrollTop+node.getBoundingClientRect().top-position:offset
      }
      book.mount(thread,result,{stream,tools:chatUI(),seen:inbox.seen,reload:opts=>loadWorkspace(false,opts)})
      if(!waiting&&!remote)reconcile()
    } else {
      const {items}=await api('notes',{action:'list'})
      stream.innerHTML=items.map(item=>`<article><p>${esc(item.content)}</p></article>`).join('') || blank('notes','还没有长期记忆')
    }
  } catch(e) {
    if (stream.isConnected&&!quiet){
      if(range.before||range.anchor||book.anchor()){
        book.forgetAnchor()
        notify('找不到原消息，请确认是否已移除。',true)
        if(!range.before)void loadWorkspace()
      }else stream.textContent=explain(e)
    }
  }
}

function reconcile(){
  const name=thread,box=$('.ib-receipt')
  if(!box||!book.receipts.has(name))return
  void book.check(name,(state,item)=>{
    persist()
    if(!box.isConnected||thread!==name)return
    box.hidden=false
    if(state==='failed'){
      box.textContent='发送失败，草稿已保留。核对后可重新发送。'
      void loadWorkspace(true)
      return
    }
    box.textContent=state==='done'?'已核实送达，请查看会话。':state==='missing'?'服务未收到这条消息，核对草稿后可重新发送。':'结果待核对，请先查看会话和任务回执，勿重复执行。'
    if(state==='done'){
      if(drafts.get(name)===item.value){
        remember(name,'')
        $('#compose textarea').value=''
      }
      void loadWorkspace(true)
    }else if(state==='unknown'){
      const b=document.createElement('button')
      b.textContent='已核对，结束跟踪'
      b.onclick=()=>{book.receipts.delete(name);persist();box.hidden=true}
      box.append(b)
    }
  })
}

async function compose(value,fromPicker=false,confirmed=false) {
  const chat=page==='conversation', name=thread, epoch=workspaceEpoch,ui=chatUI()
  const attachment=chat&&!fromPicker&&!remote?ui.payload():undefined
  if ((!value.trim()&&!attachment) || (chat && (sending()||$('#compose')?.dataset.peer==='true'))) return
  if (!chat) {
    await api('notes',{action:'add',text:value})
    if (epoch!==workspaceEpoch) return
    if (noteDraft===value) noteDraft=''
    render()
    notify('记忆已保存')
    return
  }
  if(book.receipts.has(name)){reconcile();return notify('请先核对上一条消息的结果。',true)}
  if(!remote&&chatUI().pending())return notify('请等待附件就绪或停止听写。',true)
  if(attachment&&$('#work-once')?.checked)return notify('请先关闭任务执行或移除附件。',true)
  const prompt=value.trim()||defaultPrompt
  const attachmentModel=attachment?ui.target():undefined
  if(attachment&&(!attachmentModel||ui.warning()))return notify(ui.warning()?.reason||'请等待模型列表加载后再发送。',true)
  const video=attachment?.some(f=>f.type==='video/mp4')
  if(attachment&&!confirmed)return confirmAction('发送附件',(value.trim()?'':'未填写消息，将使用「'+defaultPrompt+'」')+'将“'+ui.names().join('、')+'”与消息一起发送给 '+($('#thread-model')?.selectedOptions[0]?.textContent||'当前会话模型')+'。'+(video?'开发站会提取视频画面和音轨供模型分析，最多 120 秒、12 帧，可能遗漏细节。':'')+'多张图片会按顺序缩放合并。内容可能留存在对话、备份及模型提供方。请核对文件与模型，避免发送敏感信息。',()=>{
    dialogs.close()
    if(attachmentModel!==ui.target())return notify('模型已变化，请重新确认。',true)
    if(name===thread&&epoch===workspaceEpoch&&attachment===chatUI().payload()&&page==='conversation'&&$('#compose textarea').value===value)void compose(value,false,true)
  })
  const requestId=!remote?crypto.randomUUID():undefined
  const copy=book.copies.get(name)
  const draftId=!fromPicker&&!attachment&&!book.quotes.has(name)&&!$('#work-once')?.checked&&copy?.draft===value?copy.draftId:undefined
  const quote=!fromPicker&&!remote?book.quotes.get(name)?.id:undefined
  if(quote&&$('#work-once')?.checked)return notify('请先取消引用或关闭任务执行。',true)
  inflight.set(name,requestId)
  if(requestId){book.receipts.set(name,{requestId,value});persist()}
  inbox.draw()
  const form=$('#compose')
  if ($('#thread-model')) $('#thread-model').disabled=true
  form.text.disabled=true
  if(!fromPicker)form.text.value=''
  form.querySelector('.primary').disabled=true
  if(!remote)chatUI().setBusy(true)
  $('.stream .blank')?.remove()
  const previous=inbox.current()
  const last=previous?.messages.at(-1)
  if(!previous?.newer&&!fromPicker&&!attachment&&!quote&&!$('#work-once')?.checked&&
    last?.role==='user'&&last.unanswered&&last.text===prompt&&last.id){
    $('.stream [data-mid="'+CSS.escape(last.id)+'"]')?.remove()
  }
  $('.stream').insertAdjacentHTML('beforeend',`<article class="mine"><small>你</small><p>${esc(prompt)}</p></article><small>智能体正在处理消息…</small>`)
  $('.stream').scrollTop=$('.stream').scrollHeight
  try {
    const execute=!fromPicker&&!remote&&Boolean($('#work-once')?.checked)
    if($('#work-once')) { $('#work-once').checked=false; $('#work-once').disabled=true }
    if(execute)watchWork($('#work-log'),name)
    if(requestId&&!execute){
      $('.stream > small:last-child')?.remove()
      $('.stream').insertAdjacentHTML('beforeend',chatUI().timeline())
      chatUI().start(name,requestId)
      $('.stream').scrollTop=$('.stream').scrollHeight
    }
    const result=await api(execute?'work':'conversation',{action:execute?'run':'send',session:name,prompt,requestId,attachment,attachmentModel,quote,draftId})
    if (epoch===workspaceEpoch) {
      book.receipts.delete(name)
      if(quote)book.quotes.delete(name)
      if(draftId)book.copies.delete(name)
      persist()
      if(name===thread&&result.hint&&!remote)notify(result.hint)
      if(attachment&&attachment===ui.payload())ui.discard()
      if (!fromPicker&&(!drafts.has(name)||drafts.get(name)===value)) remember(name,"")
      if (result.control) modelNotices.set(name,{kind:result.control,text:result.reply,draft:result.draft})
      else modelNotices.delete(name)
    }
  } catch(e) {
    if (epoch===workspaceEpoch&&thread===name) showError(e)
  } finally {
    if (epoch===workspaceEpoch) {
      inflight.delete(name)
      ui.finish()
      if (page==='conversation'){
        if(thread===name)render()
        else {inbox.draw();void inbox.syncList().catch(()=>{})}
      }
    }
  }
}

document.addEventListener('change',e=>{
  if (e.target.id!=='thread-model'||sending()||remote) return
  void compose(e.target.value?'/model use '+e.target.value:'/model reset',true)
})

function clearDrop(){
  document.querySelector('.ib-pane.dropping')?.classList.remove('dropping')
}
for(const event of ['dragenter','dragover','drop','paste'])document.addEventListener(event,e=>{
  if(page!=='conversation')return
  const transfer=e.clipboardData||e.dataTransfer
  if(!containsFiles(transfer))return
  const pane=$('.ib-pane')
  if(event==='paste'&&!pane?.contains(e.target)&&e.target!==document.body)return
  e.preventDefault()
  if($('.channel-mode'))return notify('渠道直接回复目前仅支持文字。',true)
  const inPane=pane&&(event==='paste'||pane.contains(e.target))&&!dialogs.open
  if(event==='dragover'||event==='dragenter'){
    e.dataTransfer.dropEffect=inPane&&!remote?'copy':'none'
    pane?.classList.toggle('dropping',!!inPane&&!remote)
    return
  }
  clearDrop()
  if(!inPane)return
  if(remote)return notify('仅本机普通对话支持附件。',true)
  try{void chatUI().choose(transferredFiles(transfer))}catch(error){showError(error)}
})
document.addEventListener('dragleave',e=>{
  if(!$('.ib-pane')?.contains(e.relatedTarget))clearDrop()
})
document.addEventListener('dragend',clearDrop)
window.addEventListener('blur',clearDrop)
document.addEventListener('keydown',e=>{
  if (e.target.matches('#compose textarea') && !e.isComposing && e.keyCode!==229 && e.key==='Enter' && !e.shiftKey && (page==='conversation'||e.ctrlKey||e.metaKey)) {
    e.preventDefault()
    e.target.form.requestSubmit()
  }
})

function render() {
  chatUI().detach()
  document.body.classList.toggle('conversations',page==='conversation'&&ready())
  if (workspacePage(page)) {
    $('#main').innerHTML=workspacePageHtml()
    watchOwner($('#owner-desk'))
    watchWork($('#work-log'),thread,book.task())
    if($('#work-log'))book.releaseTask()
    void loadWorkspace()
    return
  }
  $('#main').innerHTML = ({workbench:()=>board.page(data),overview,market:market.page,dispatch:queue.page,library:library.page,fleet:fleet.page,plugins:ext.page,models:()=>modelPanel.page(data,service), tasks:taskPage,health:monitoring,settings,maintenance,security})[page]()
  if(page==='settings'&&!remote)folderPanel.mount()
  fitChart()
}
function fitChart() {
  if ($('#plot')) $('.graph').outerHTML=chart()
}
function table() {
  if (!$('#task-list')) return
  $('#task-list').innerHTML=taskTable(filtered())
  $('#count').textContent='共 '+filtered().length+' 项'
}
function go(key) {
  page=key
  persist()
  $('#rail').classList.remove('menu')
  $('#scrim').hidden=true
  navigation()
  render()
  window.scrollTo(0,0)
}
async function sync(force=false) {
  if (pending) {
    await pending
    if (!force || !session) return
  }
  pending = (async ()=>{
    const prev=data
    const latest=await api('overview')
    if (force || !prev || latest.instance.state!==prev.instance.state) {
      service=latest.access.role==='owner'&&latest.config?await api('instance').catch(()=>null):null
    }
    if (prev && latest.access.actor!==prev.access.actor) { disconnected(); location.reload(); return }
    if (page==='models' && (force || prev?.instance.state!==latest.instance.state)) await modelPanel.load(latest.instance)
    if(page==='market'&&latest.instance.state==='ready'&&!dialogs.open&&!remote)await market.load()
    if(page==='dispatch'&&latest.instance.state==='ready'&&!dialogs.open&&!remote)await queue.load()
    if(page==='library'&&latest.instance.state==='ready'&&!dialogs.open&&(force||prev?.instance.state!=='ready'))await library.load()
    if(page==='fleet'&&latest.instance.state==='ready'&&!dialogs.open)await fleet.load()
    let updatedInbox=false
    if(!remote&&latest.access.role==='owner'&&latest.config&&(!prev||page==='workbench')&&!dialogs.open){
      const count=await board.load(latest)
      if(count!=null){attention=count;updatedInbox=true}
    }
    if (page==='plugins' && latest.instance.state==='ready' && prev?.instance.state==='ready' && !remote && !dialogs.open) updatedInbox=await ext.load()
    if(remote||latest.access.role!=='owner'||latest.instance.state!=='ready'||latest.instance.service)attention=0
    else if(!updatedInbox){
      const focus=await api('studio',{action:'attention'}).catch(()=>null)
      attention=focus?.count||0
    }
    if (page==='security' && force) await loadSecurity()
    if (page==='maintenance') policy=latest.instance.state==='ready'?await api('policies').catch(()=>null):null
    if (!session) return
    data=latest
    lastSync=Date.now()
    const points = [...live,...data.samples,data.now]
    live=[...new Map(points.map(x=>[x.at,x])).values()].filter(x=>Date.parse(x.at)>=lastSync-7200000)
      .sort((a,b)=>Date.parse(a.at)-Date.parse(b.at)).slice(-1800)
    $('#notice').hidden=true
    if (!prev) return go(data.config?(remote?'overview':resumeThread&&visiblePage('conversation')?'conversation':'workbench'):'settings')
    bar()
    if (force || prev.instance.state!==data.instance.state || !$('#main').children.length) render()
    else if (page==='tasks') table()
      else if (page==='conversation' && !remote && !sending() && Date.now()>=nextModelRefresh) {
        const picker=$('#thread-model')
        if (picker && !picker.parentElement.hidden && document.activeElement!==picker) {
          nextModelRefresh=Date.now()+60000
          void api('conversation',{action:'history',session:thread}).then(result=>{
            if (document.activeElement!==picker) fillModelPicker(picker,result)
          }).catch(()=>{})
        }
      }
    else if (!workspacePage(page) && page!=='models' && page!=='security' && page!=='settings' && !document.activeElement?.matches('#range:focus')) render()
  })().catch(e=>{
    if (!session) return
    $('#notice').hidden=false
    $('#notice').textContent='未能更新数据，将自动重试。'+explain(e)
  }).finally(()=>{pending=null})
  return pending
}
function showError(e) {
  if (!session) return
  const el=$('#dialog-error')
  if (dialogs.open && el) { el.textContent=explain(e); el.hidden=false }
  else notify(explain(e),true)
}
async function run(fn) {
  if (locked) return
  locked=true
  document.body.setAttribute('aria-busy','true')
  if ($('#dialog-error')) $('#dialog-error').hidden=true
  try { await pending; if (session) await fn() }
  catch(e) { showError(e) }
  finally { locked=false; document.body.removeAttribute('aria-busy') }
}
async function change(route,body,done,target) {
  await api(route,body)
  dialogs.close()
  if (target) page=target
  await sync(true)
  if (target&&session) go(target)
  notify(done)
}
document.addEventListener('submit', e=>{
  e.preventDefault()
  const form=e.target, d=Object.fromEntries(new FormData(form))
  if (form.id==='login') return loginRemote(form,d.credential.trim())
  run(async()=>{
    if (form.id==='mk-form'&&page==='market'&&!remote)return market.submit(form,d)
    if (form.id==='dq-form'&&page==='dispatch'&&!remote)return queue.submit(form,d)
    if (form.id==='lib-form'&&page==='library'&&!remote)return library.submit(form,d)
    if (form.id==='fleet-form'&&page==='fleet')return fleet.submit(form,d)
    if (form.id==='ext-form' && !remote && page==='plugins') return ext.submit(form,d)
    if (form.id==='pick')return inbox.pick(d.name)
    if (form.matches('.ib-edit'))return inbox.rename(form)
    if (form.id==='compose') {
      if(form.dataset.peer==='true')return notify('另一窗口正在处理此会话，已保留输入。',true)
      if (page==='conversation') { void compose(d.text); return }
      return compose(d.text)
    }
    if (form.id==='model-add') return modelPanel.submit(d)
    if (form.id==='grant') return issue(d)
    if (form.id==='task') {
      const payload=taskInput(form,d)
      if (payload.action==='add') { search=''; filter='' }
      await change('task',payload,form.dataset.id?'任务已保存':'任务已创建')
    }
    if (form.id==='config') await change('configure',{...d,revision:form.dataset.revision||null},'配置已保存，可启动实例','overview')
    if (form.id==='memory') await change('memory',d,'记忆整理时间已更新')
  })
})
document.addEventListener('input',e=>{
  if (e.target.matches('#compose textarea')) {
    if (page==='conversation') remember(thread,e.target.value)
    else noteDraft=e.target.value
  }
  if (e.target.id==='query') { search=e.target.value; table() }
})
document.addEventListener('change',e=>{
  const el=e.target
  if(el.id==='ct-file'&&!remote&&page==='conversation')void chatUI().choose(el.files)
  if(el.id==='work-once'&&!remote&&page==='conversation')chatUI().setBusy(sending())
  if (['storage','sourceType'].includes(el.name)) modelPanel.fields(el.name==='sourceType')
  if (el.name==='role') explainRole()
  if (el.id==='outcome') { selectedOutcome=el.value; $('#audit-table').innerHTML=auditTable() }
  if (el.id==='filter') { filter=el.value; table() }
  if (el.id==='range') { windowMin=Number(el.value); fitChart() }
  if (el.closest('#task')&&['kind','mode'].includes(el.name)) taskFields()
  if (el.name==='auth') {
    const key=$('[name="key"]')
    key.required=el.value==='stored'
    key.value=''
    $('#key-field').hidden=!key.required
    $('#env-note').hidden=el.value!=='env'
  }
})

async function click(action,id,target) {
  if(action?.startsWith('wb-')&&page==='workbench'&&!remote){
    if(action==='wb-chat'){
      if(!visiblePage('conversation')||!/^(?!probe-)[a-zA-Z0-9_-]{1,64}$/.test(id))return
      thread=id
      return go('conversation')
    }
    if(action==='wb-run'){
      await ext.openStudio()
      if(session){go('plugins');await ext.click('x-openRun',id)}
      return
    }
    if(action==='wb-show'||action==='wb-result'){
      await queue.load()
      if(session){go('dispatch');await queue.click(action.slice(3),id)}
      return
    }
    target=action.slice(3)
  }
  target ||= ({seehealth:'health',seeTasks:'tasks',setup:'settings'})[action]
  if (target) {
    if (!visiblePage(target)) return
    if(target==='workbench')await board.load(data)
    if(target==='market'&&ready())await market.load()
    if(target==='dispatch'&&ready())await queue.load()
    if(target==='library'&&ready())await library.load()
    if (target==='fleet'&&ready())await fleet.load()
    if (target==='plugins' && !remote && ready()) await ext.load()
    if (target==='security') { before=undefined; auditStack=[]; selectedOutcome='' }
    if (['models','maintenance','settings','security'].includes(target)) {
      page=target
      await sync(true)
    }
    if (session) go(target)
    return
  }
  if(action==='see-computer'&&!remote&&visiblePage('plugins')){
    await ext.openComputer(modelNotices.get(thread)?.draft)
    return go('plugins')
  }
  if(action==='see-goals'&&!remote&&visiblePage('plugins')){
    await ext.openStudio()
    if(session)go('plugins')
    return
  }
  if(action?.startsWith('mk-')&&page==='market'&&!remote)return market.click(action.slice(3),id)
  if(action?.startsWith('dq-')&&page==='dispatch'&&!remote)return queue.click(action.slice(3),id)
  if(action?.startsWith('lib-')&&page==='library'&&!remote)return library.click(action.slice(4),id)
  if(action?.startsWith('fleet-')&&page==='fleet')return fleet.click(action.slice(6),id)
  if (action?.startsWith('x-') && !remote && page==='plugins') return ext.click(action,id)
  if (action?.startsWith('m-') && !remote && page==='models') return modelPanel.click(action,id,data)
  if (action==='grant') deviceForm()
  if (action==='copy') {
    await navigator.clipboard.writeText($('.secret textarea').value)
    $('[data-do="copy"]').textContent='已复制'
  }
  if (action==='revoke') confirmAction('撤销设备授权','撤销设备 '+id+' 后，凭据和现有会话将在下一次请求时失效。',()=>change('revoke',{id},'授权已撤销'),true)
  if (['latest','next','prev'].includes(action)) {
    if (action==='next') { auditStack.push(before); before=audit[49].seq }
    if (action==='prev') before=auditStack.pop()
    if (action==='latest') { auditStack=[]; before=undefined }
    await sync(true)
  }
  if (action==='remote-help') open('启动远程控制台',`<p>在主机上准备与访问地址匹配的受信任证书和私钥。替换下面的地址及文件路径，再在终端执行。</p>
    <pre>opencot-agent web --remote --listen 192.168.1.10 --port 8443 --cert chain.pem --key key.pem</pre>
    <p>在授权设备上访问 https://192.168.1.10:8443 并输入设备凭据。使用域名证书时添加 --hostname 和域名。仅向受信任网络开放端口。</p>`)
  if (action==='menu') $('#scrim').hidden=!$('#rail').classList.toggle('menu')
  if (action==='refresh') await sync(true)
  if (action==='close') dialogs.close()
  if (action==='confirm') await modal()
  if (action==='help') open('使用帮助',`<p>${remote?'已通过 HTTPS 连接，当前权限为'+roleLabels[data.access.role]+'。':'当前为本机控制台。'}页面每 5 秒刷新。任务计划使用各自时区，执行记录和监控时间按本机显示。</p>
    <p>关闭浏览器后，后台实例继续运行。${remote?'退出后请使用设备凭据重新登录。':'退出后可从托盘菜单重新打开控制台，或运行 opencot-agent web 获取新链接。'}</p>
    <p>服务安装、主人绑定、数据恢复等操作请使用命令行。运行 <code>opencot-agent --help</code> 查看说明。</p>`)
  if (action==='logout') confirmAction('退出控制台',remote?'结束当前登录，保留设备授权。':'当前链接将失效。后台实例继续运行。',async()=>{
    await api('logout')
    disconnected()
  })
  if (action==='start') await change('power',{action},'启动请求已完成','overview')
  if (action==='stop') confirmAction('停止实例','定时任务和消息收发将暂停，重新启动后恢复。控制台仍可使用。',
    ()=>change('power',{action},'停止请求已完成'),true)
  if (action==='metric') { metric=id; fitChart() }
  if (action==='new') taskForm()
  if (action==='detail') await detail(id)
  if (action==='edit') taskForm(taskDetail)
  if (action==='run') confirmAction('立即执行','将额外执行一次此任务，可能产生模型调用和消息推送。',()=>change('task',{action,id},'已加入执行队列'))
  if (['pause','resume'].includes(action)) await change('task',{action,id},action==='pause'?'任务已暂停':'任务已恢复')
  if (action==='cancel') confirmAction('取消任务','取消后不能恢复该计划，执行记录会保留。已发送的消息无法撤回。',
    ()=>change('task',{action,id},'任务已取消'),true)
  if (action==='verify') await change('verify',{id},'备份校验通过')
  if (action==='backup'||action==='update') {
    const apply=()=>change(action,{action:id},id==='check'?'检查完成':id==='create'?'备份已创建':'维护策略已更新')
    if (id==='enable' && action==='update') confirmAction('开启自动升级','允许实例从 GitHub 获取新版本并在空闲时自动切换后台运行时。控制台与命令行仍需手动更新。',apply)
    else await apply()
  }
}
document.addEventListener('click',e=>{
  const button=e.target.closest('button[data-page], button[data-do]')
  if(button?.dataset.do?.startsWith('ct-')&&page==='conversation'&&!remote){
    if(button.dataset.do==='ct-switch'){
      const target=chatUI().warning()?.target
      if(target&&!sending())void compose('/model use '+target.name,true)
      return
    }
    run(()=>chatUI().click(button.dataset.do.slice(3),button))
    return
  }
  if(button?.dataset.do==='x-pc-stop'&&!remote&&page==='plugins'){
    void ext.click('x-pc-stop','').catch(showError)
    return
  }
  if (button) run(()=>click(button.dataset.do,button.dataset.id,button.dataset.page))
})
dialogs.addEventListener('cancel',e=>{ if (locked) e.preventDefault() })
window.addEventListener('resize',fitChart)
dialogs.addEventListener('close',()=>{
  if (!dialogs.open) { modelPanel.cancel(); dialogs.replaceChildren(); modal=taskDetail=undefined }
})
async function loginRemote(form,credential) {
  const button=form.querySelector('button')
  if (button.disabled) return
  button.disabled=true
  form.reset()
  try {
    await api('login',{credential})
    session=true
    await connect(true)
  } catch(e) {
    const warning=$('#login-error')
    if (warning) { warning.hidden=false; warning.textContent=explain(e) }
    button.disabled=false
  }
}
async function connect(signedIn=false) {
  const ticket=location.hash.slice(1)
  let handoff,reauthorize=false
  const returned=!remote && ticket==='account-return'
  history.replaceState(null,'',location.pathname)
  if (remote) {
    try { session=signedIn || (await api('session')).authenticated }
    catch { return signIn() }
  } else if (ticket && !returned) {
    try {
      const logged=await api('login',{},ticket)
      handoff=logged.chat
      reauthorize=logged.reauthorize===true
      session=logged.session
      sessionStorage.setItem('session',session)
    } catch { return disconnected() }
  }
  if (!session) return disconnected()
  clearInterval(timer)
  restoreChat(handoff,!!ticket&&!returned)
  await sync()
  if(handoff&&page!=='conversation'&&data&&session&&visiblePage('conversation'))go('conversation')
  if ((returned||reauthorize) && session && data) {
    await modelPanel.load(data.instance)
    go('models')
    if(reauthorize)await modelPanel.relogin().catch(showError)
    else modelPanel.resume()
  }
  if (session) timer=setInterval(()=>{ if (!locked&&!pending&&!document.hidden) sync() },5000)
}
setInterval(()=>{
  if(session&&page==='conversation'&&!sending()&&!locked&&!dialogs.open)
    {void inbox.tick(loadWorkspace).catch(()=>{});if(!remote)reconcile()}
},2200)
document.addEventListener('visibilitychange',()=>{
  if(document.hidden)chatUI().quiet()
  if (!document.hidden && remote && session && !locked && !pending) sync()
})
window.addEventListener('pagehide',()=>chatUI().quiet())
connect()
