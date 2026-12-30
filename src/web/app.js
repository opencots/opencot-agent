// SPDX-License-Identifier: MIT
import {containsFiles,transferredFiles,defaultPrompt} from '../attachments.mjs'
import {available} from './capabilities.js'
import {setupCard} from './setup.js'
import {ownerPanel} from './owner.js'
import {folderView} from './folders.js'
import { inboxView } from './inbox.js'
import { marketPanel } from './market.js'
import { dispatchPanel } from './dispatch.js'
import { workbench } from './workbench.js'
import {transcript} from './transcript.js'
import { chatTools } from './chat-tools.js'
import { remoteChat } from './remote-chat.js'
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
icons.agents='M12 7V3H9M4 7h16v13H4zM2 12v3m20-3v3M9 12v3m6-3v3'
icons.mic='M9 5a3 3 0 0 1 6 0v7a3 3 0 0 1-6 0z M5 11a7 7 0 0 0 14 0 M12 18v4 M9 22h6'
icons.speaker='M3 9h4l5-5v16l-5-5H3z M16 8a6 6 0 0 1 0 8 M19 5a10 10 0 0 1 0 14'
icons.paperclip='M21 11 12 20a6 6 0 0 1-8-9l9-9a4 4 0 0 1 6 6L9 18a2 2 0 0 1-3-3l9-9'
const pages = { workbench:'工作台', agents:'智能体管理中心', conversation:'智能对话', library:'记忆中心', notes:'长期记忆', tasks:'任务管理', dispatch:'调度中心', plugins:'插件与渠道', market:'插件市场', fleet:'电脑调度', overview:'运行概览', health:'健康监控', maintenance:'备份与升级', models:'账号与模型', settings:'实例配置', security:'访问与审计' }
const labels = { valid:'有效', revoked:'已撤销', expired:'已过期', success:'成功', denied:'已拒绝', started:'待确认', ready: '运行中', stopped: '已停止', recovering: '恢复中', updating: '升级中', stopping: '停止中',
  healthy: '健康', degraded: '需关注', down: '不可用', active: '已启用', paused: '已暂停', finished: '已结束',
  setup:'待配置', unknown:'无法连接', unverified:'尚未验证', starting:'启动中',
  queued: '排队中', running: '执行中', completed: '执行成功', failed: '失败', skipped: '已跳过', interrupted: '已中断', needs_review:'待核对',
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
  'agent-center.list':'查看本机智能体','agent-center.detail':'查看智能体详情','agent-center.manager':'打开实例管理器',
  'agent-center.start':'启动智能体','agent-center.stop':'停止智能体','agent-center.console':'打开智能体控制台',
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
  'publicremote.enable':'开启公网远程会话','publicremote.disable':'关闭公网远程会话',
  'publicremote.prepare':'申请手机入口','publicremote.finish':'完成手机入口绑定',
  'publicremote.devices':'查看公网手机','publicremote.approve':'授权公网手机',
  'publicremote.projects':'查看手机项目授权','publicremote.project':'变更手机项目授权',
  'publicremote.revoke':'撤销公网手机','publicremote.reminders':'设置主人私聊提醒',
  verify:'校验备份','backup.create':'创建备份','backup.enable':'开启自动备份','backup.disable':'关闭自动备份',
  'update.check':'检查升级','update.enable':'开启自动升级','update.disable':'关闭自动升级',
  'update.policy':'调整运行时策略','update.select':'指定运行时版本','update.local-apply':'升级运行时',
  'update.local-rollback':'回滚运行时','update.online-enable':'开启联网检查','update.online-disable':'关闭联网检查',
  unknown:'未识别的请求',overview:'读取概览',policies:'读取策略',instance:'查询服务',
}
// The desktop bundles this module as a scoped component. It never consumes
// URL tickets, opens an HTTP console or inherits a browser login.
const desktopPanel=typeof __OPENCOT_PANEL__==='undefined'?null:__OPENCOT_PANEL__
const remote=!desktopPanel&&location.protocol==='https:'
const owner=()=>data.access.role==='owner'
const viewer=()=>data.access.role==='viewer'
let devices=[], audit=[], before, auditStack=[], selectedOutcome=''
const dateTime=value=>value ? new Date(value).toLocaleString('zh-CN',{hour12:false}) : '—'
const visiblePage=key=>key==='fleet'?owner()&&(!remote||data.access.fleet===true):['workbench','agents','plugins','market','models','library','dispatch'].includes(key)?!remote&&owner():workspacePage(key)?!!data.access.workspace:owner()||['overview','tasks','health'].includes(key)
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
let phoneRoster,phoneProjects
function phoneTable(){
  if(!phoneRoster)return '<p>暂时无法获取手机登记，请刷新重试。</p>'
  const {devices,reminders}=phoneRoster
  const labels={pending:'待核对',approved:'已授权',revoked:'已撤销'}
  const deliveries={queued:'已排队，未确认送达',sending:'发送中',sent:'通道已确认发送，未确认已读',uncertain:'投递结果未知',failed:'发送失败',cancelled:'发送已取消'}
  const status=!reminders.enabled?'未开启':!reminders.linked?'原私聊不可用，请重新绑定':
    reminders.channel+' · '+(reminders.quiet?'静默 '+reminders.quiet+' '+reminders.zone:'全天')+
    (reminders.last?' · 手机事项 '+dateTime(reminders.last)+' · '+(deliveries[reminders.delivery]??'投递结果未知'):'')+
    (reminders.teamLast?' · 团队待办 '+dateTime(reminders.teamLast)+' · '+(deliveries[reminders.teamDelivery]??'投递结果未知'):'')
  return `<h3>公网手机登记</h3><p>请先用自己的账号在手机上打开链接。只批准自己屏幕上的登记码，登记码 10 分钟内有效。清除浏览器数据后需重新登记。</p>
    ${devices.length?`<div class="table-wrap"><table><thead><tr><th>设备编号</th><th>授权代次</th><th>最近活动</th><th>状态</th><th>操作</th></tr></thead><tbody>
    ${devices.map(d=>`<tr><td><b class="mono">${esc(d.id)}</b>${d.code?'<small>登记码 '+esc(d.code)+'</small>':''}</td>
      <td>${esc(d.epoch)}</td><td>${esc(dateTime(d.seen))}</td><td>${labels[d.state]}</td><td>
      ${d.state==='pending'?btn('phone-approve','核对授权',null,'primary',d.id):''}
      ${d.state==='approved'?btn('phone-projects','项目进度',null,'',d.id):''}
      ${d.state!=='revoked'?btn('phone-revoke',d.state==='pending'?'拒绝':'撤销',null,'danger',d.id):''}</td></tr>`).join('')}
      </tbody></table></div>`:'<p>暂无登记设备</p>'}
    <div class="row"><span>主人私聊提醒 · ${esc(status)}</span>${btn('phone-reminders','设置提醒')}
    ${reminders.enabled?btn('phone-mute','关闭提醒'):''}</div>`
}
function publicRemotePanel(){
  const view=data.publicRemote
  const states={unconfigured:'此实例尚未绑定公网远程入口。',invalid:'公网远程配置无效。',off:'已关闭',starting:'正在启动远程会话…',waiting:'已开启，等待手机连接',reconnecting:'正在连接云端信令…',owner:'请在「账号与模型」登录绑定的 OpenCoT ID。',helper:'缺少公网远程组件。'}
  const paths=[view?.direct ? '已直连'+(view.direct>1?'（'+view.direct+' 条）':'') : '',
    view?.relay ? 'TURN 中继'+(view.relay>1?'（'+view.relay+' 条）':'') : ''].filter(Boolean).join(' · ')
  const message=paths||states[view?.state]||(ready()?'公网远程组件暂不可用。':'启动实例后可管理公网远程会话。')
  const toggle=ready()&&['unconfigured','pending'].includes(view?.state)?
    btn('public-remote-prepare',view.state==='pending'?'再次获取确认链接':'开通手机入口')+
    (view.state==='pending'?btn('public-remote-finish','完成开通',null,'primary'):''):
    view?.url&&(ready()||view.enabled)?btn(view.enabled?'public-remote-disable':'public-remote-enable',view.enabled?'关闭':'开启',null,view.enabled?'':'primary'):''
  return `<section id="public-remote-panel" class="security public-remote"><div class="panel-top inset"><h2>公网远程会话</h2>${toggle}</div>
    <div class="public-remote-body"><p role="status">${esc(view?.state==='pending'?'在开发站确认入口编号 '+view.code+' 后，点击「完成开通」。':message)}</p>${view?.url?`<div class="row">
      <input id="public-remote-link" aria-label="手机访问链接" readonly spellcheck="false" value="${esc(view.url)}">
      ${btn('public-remote-copy','复制手机链接')}</div>${ready()?phoneTable():''}`:''}</div></section>`
}
function security() {
  const head=heading(remote?'操作审计':'访问与审计',remote?'查看此实例的本机和远程控制台操作。':'为自己的设备分配权限，查看登录与操作记录。',
    remote||!data.config?'':btn('grant','授权设备','plus','primary'))
  return head+(!remote?publicRemotePanel()+`<section class="security"><div class="panel-top inset"><h2>已授权设备</h2>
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
  center.reset()
  board.clear()
  for(const client of clients.values())client.reset()
  clients.clear();inflight.clear();book.clear()
  remoteTurns?.reset()
  modelPanel.reset()
  clearInterval(timer)
  inbox.reset()
  resumeThread=false
  drafts.clear()
  if(!remote)sessionStorage.removeItem('chat-v1')
  computerDrafts.clear()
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
  if(desktopPanel)return desktopPanel.api(path,body)
  const response = await fetch('/api/' + path, { method: 'POST', headers: {
    ...(!remote?{Authorization:'Bearer '+bearer}:{}), 'Content-Type': 'application/json' }, body: JSON.stringify(body),
    cache: 'no-store', credentials: remote?'same-origin':'omit', signal: AbortSignal.timeout(
      remote&&path==='conversation'&&['send','receipt'].includes(body.action)?12000:
        ['cloud','models'].includes(path)?90000:path==='studio'||path==='computer'||(path==='conversation' && body.action==='send')||(path==='work'&&body.action==='run') ? 365000 : path === 'update' || path === 'backup' ? 180000 : 60000) })
  if (response.status === 401 && path!=='login') disconnected()
  const result = await response.json()
  if (!response.ok) throw Object.assign(new Error(result.error),{status:response.status})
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
  const reason = remote?'模型、工作区和认证方式仅可在本机控制台修改。':c?.auth==='account'?'请在「账号与模型」中管理账号模型。':c?.bound?'请先在终端解除 Telegram 绑定。': service?.installed?'请在「账号与模型」管理 Windows 服务的模型，基础工作区不可直接替换。':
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
const runtimePolicies={recommended:'自动跟随推荐版本',stable:'仅自动升级稳定版',manual:'手动升级',pinned:'固定当前版本'}
// Selecting an Agent previews it here. Only a new, locally authorized console can
// change another instance's settings. Never rebind the current session or chat.
const center=(()=>{
  const tabs={overview:'概览',models:'模型',memory:'记忆',experts:'专家',permissions:'权限',runtime:'运行时'}
  const destinations=['workbench','conversation','models','library','memory','security','maintenance','settings']
  const aliases={memory:'notes',experts:'agents'}
  const phoneStates={unconfigured:'未开通',off:'已关闭',disabled:'已关闭',invalid:'配置无效',starting:'启动中',
    waiting:'等待手机连接',pending:'等待确认',reconnecting:'正在重连',connected:'已连接',offline:'离线',owner:'等待登录',helper:'组件缺失'}
  const auth={account:'OpenCoT ID','login-required':'需要登录',offline:'离线',local:'本地配置'}
  let profiles=[], selected, detail, error='', tab='overview', epoch=0, rendered=''
  const current=()=>profiles.find(p=>p.profile===selected)
  const name=p=>p.name||p.label||p.displayName||p.profile
  const identity=p=>p.agentUid?.slice(0,8)||p.profile.slice(0,8)
  const link=(id,text,glyph,cls)=>btn('ac-open',text,glyph,cls,id)
  const request=(action,profile)=>api('agent-center',{action,profile})
  function reset(){
    ++epoch
    profiles=[]
    selected=detail=undefined
    error=rendered=''
    tab='overview'
  }
  async function load(preferred=selected){
    const round=++epoch
    let list=[],pick,result,problem=''
    try{
      list=(await api('agent-center',{action:'list'})).profiles
      if(round!==epoch)return
      pick=list.find(p=>p.profile===preferred)||list.find(p=>p.selected)||list[0]
      if(pick)result=await request('detail',pick.profile)
    }catch(e){problem=explain(e)}
    if(round!==epoch)return
    profiles=list
    selected=pick?.profile
    detail=result
    error=problem
  }
  function phone(p){
    const r=p.remote||{state:p.remoteState,direct:p.direct,relay:p.relay}
    const paths=[r.direct>0&&'直连 '+r.direct,r.relay>0&&'TURN 中继 '+r.relay].filter(Boolean)
    return paths.join(' · ')||phoneStates[r.state]||(p.state==='stopped'?'离线':p.state==='setup'?'待配置':'暂不可用')
  }
  function phonePanel(p){
    const url=p.remote?.url
    const canCopy=typeof url==='string'&&/^https:\/\/agent\.dev\.opencot\.ai\/[a-z2-7]{25}[aeimquy4]$/.test(url)
    return `<div class="ac-phone">
      <div class="panel-top"><h3>手机入口</h3><strong>${esc(phone(p))}</strong></div>
      ${canCopy?`<div class="row"><input id="ac-url" aria-label="手机访问链接" readonly spellcheck="false" value="${esc(url)}">
        ${btn('ac-copy','复制手机链接','file')}</div>`:''}
      ${link('security','管理手机入口与设备','arrow','text')}
    </div>`
  }
  function content(p){
    const r=p.runtime||{}, m=p.memory
    switch(tab){
      case 'models':
        return `<h3>账号与模型</h3>`+rows([['默认模型',p.model],['认证方式',auth[p.auth]||p.auth],['可选模型',p.modelCount]])+
          link('models','管理账号与模型','models')
      case 'memory':
        return `<h3>独立记忆</h3>`+(m?rows([['记忆条目',m.items],['长期记忆页数',m.pages],['自动复盘',m.review==null?'—':m.review?'已开启':'已关闭']]):
          '<p>暂时无法读取记忆。请确认实例正在运行。</p>')+
          `<div class="row actions">${link('library','打开记忆中心','library')}${link('memory','管理长期记忆','notes')}</div>`
      case 'experts':
        return `<h3>工作区专家</h3>`+(!p.experts?'<p>暂时无法读取专家。请确认实例正在运行。</p>':
          p.experts.length?`<p>在对应项目或已绑定 COT 包的会话中输入 @ 和专家名，即可邀请已启用的专家。</p>
            ${p.experts.map(e=>`<div class="ac-expert"><div><b>${esc(e.name)}</b>
              <small>${esc([e.model,e.enabled&&e.automatic!=null&&(e.automatic?'可自动调用':'手动调用')].filter(Boolean).join(' · '))}</small>
              <small class="mono">${esc(e.uid)}</small></div>
            ${e.enabled?badge('active'):'<span class="badge orange"><i></i>模型不可用</span>'}</div>`).join('')}`:'<p>此实例尚未关联专家。</p>')+
          (p.state==='ready'?link('conversation','前往对话','conversation'):'')
      case 'permissions':
        return `<h3>访问与审计</h3>`+rows([['已授权设备',p.devices]])+phonePanel(p)
      case 'runtime':
        return `<h3>Agent Runtime</h3>`+rows([['当前版本',r.current||p.current],['启动器',r.launcher],
          ['升级策略',runtimePolicies[r.policy||p.policy]],['版本仓库',({shared:'共享仓库',isolated:'独立仓库'})[r.repository]||r.repository],
          ['健康检查',label(r.health?.status||r.health||p.health?.status||p.health)],['上一个版本',r.previous?.version||r.previous]])+
          link('maintenance','管理版本与回滚','maintenance')
      default:
        return `<h3>实例信息</h3>`+rows([['全局 ID',p.agentUid],['角色名称',p.displayName],['默认模型',p.model],['运行时版本',r.current||p.current],
          ['运行方式',p.state==='stopped'||p.service==null?'—':p.service?'Windows 服务':'独立进程'],['进程 ID',p.pid||'—'],['运行中任务',p.active],...(p.capabilities?[
            ['个人记忆',p.capabilities.personalMemory?'可用':'不可用'],['技能与调度',p.capabilities.studio&&p.capabilities.dispatch?'可用':'不可用'],
            ['MCP 工具',p.capabilities.mcp?'可用':'不可用'],['本机任务执行',p.capabilities.work?'按授权执行':'不可用']]:[])])+
          link('settings','实例配置','settings','text')+phonePanel(p)
    }
  }
  function panel(item){
    if(error)return blank('warn','无法读取智能体信息',`<p>${esc(error)}</p>${btn('refresh','重试','refresh')}`)
    if(!item)return blank('agents','还没有智能体')
    const p={...item,...detail}
    const blocked=p.state==='ready'&&(p.active>0||p.remote?.direct>0||p.remote?.relay>0)
    const powerButton=p.state==='stopped'?btn('ac-start','启动','play','primary'):
      p.state==='ready'&&!blocked?btn('ac-stop','停止','stop'):
      p.state==='setup'?link('settings','配置实例','settings','primary'):''
    return `<div class="ac-head"><div>
        <div class="row actions"><h2>${esc(name(p))}</h2>${badge(p.state)}</div>
        <small>${esc(item.label||item.profile)} · ${item.selected?'当前控制台':'管理时将新开控制台'}</small>
        ${blocked?'<small>任务结束且手机断开后可停止。</small>':''}
      </div><div class="row actions">
        ${powerButton}${link('workbench',item.selected?'工作台':'打开控制台','terminal')}
        ${p.state==='ready'?link('conversation','对话','conversation','primary'):''}
      </div></div>
      <div class="ac-tabs" role="group" aria-label="管理项目">${Object.entries(tabs).map(([id,title])=>
        `<button type="button" data-do="ac-tab" data-id="${id}" aria-pressed="${tab===id}">${title}</button>`).join('')}</div>
      <div class="ac-content">${content(p)}</div>`
  }
  function body(){
    return `<section class="ac-directory"><div class="panel-top"><h2>本机智能体</h2><small>${profiles.length} 个</small></div>
      <input id="ac-search" type="search" aria-label="搜索智能体" placeholder="搜索名称或 ID" autocomplete="off">
      <p id="ac-empty" role="status" hidden>未找到匹配的智能体。</p>
      <div class="ac-list" role="group" aria-label="选择智能体">${profiles.map(p=>`<button type="button" data-do="ac-pick"
        data-id="${esc(p.profile)}" data-host="${!!p.selected}" aria-pressed="${selected===p.profile}">
        <span class="panel-top"><b>${esc(name(p))}</b>${badge(p.state)}</span>
        <small>${esc(identity(p))}${p.selected?' · 当前控制台':''}</small>
      </button>`).join('')}</div></section>
      <section id="ac-detail">${panel(current())}</section>`
  }
  function filterList(query){
    const q=query.trim().toLowerCase()
    const buttons=$('.ac-list').children
    profiles.forEach((p,i)=>{
      buttons[i].hidden=![p.name,p.label,p.agentUid,p.profile].some(v=>v?.toLowerCase().includes(q))
    })
    $('#ac-empty').hidden=!q||!!$('.ac-list button:not([hidden])')
  }
  function show(){
    rendered=body()
    return heading('智能体管理中心','选择本机智能体，查看状态或进入它的控制台。',btn('ac-manager','新建智能体','plus','primary'))+
      `<div id="agent-center">${rendered}</div>`
  }
  function update(){
    const root=$('#agent-center')
    if(!root)return
    const next=body()
    if(next===rendered)return
    const focus=root.contains(document.activeElement)?document.activeElement:null
    const search=$('#ac-search')
    const scroll=$('.ac-list').scrollTop
    root.innerHTML=rendered=next
    $('#ac-search').value=search.value
    filterList(search.value)
    $('.ac-list').scrollTop=scroll
    if(focus?.id){
      const field=root.querySelector('#'+focus.id)
      field?.focus({preventScroll:true})
      field?.setSelectionRange(focus.selectionStart,focus.selectionEnd)
    }else if(focus)Array.from(root.querySelectorAll('button')).find(b=>b.dataset.do===focus.dataset.do&&b.dataset.id===focus.dataset.id)?.focus({preventScroll:true})
  }
  async function route(key){
    if(key!=='agents'&&key!=='experts'&&!destinations.includes(key))return
    const target=aliases[key]||key
    if(!visiblePage(target))return notify('请先配置并启动此实例。',true)
    if(key==='experts')tab='experts'
    await click(undefined,undefined,target)
  }
  async function action(op,id){
    if(op==='ac-manager'){
      await api('agent-center',{action:'manager'})
      return notify('请在实例管理器中新建智能体。')
    }
    if(op==='ac-pick'&&profiles.some(p=>p.profile===id)){
      await load(id)
      return update()
    }
    if(op==='ac-tab'&&Object.hasOwn(tabs,id)){
      tab=id
      return update()
    }
    const item=current()
    if(!item||!detail)return
    const profile=item.profile
    if(op==='ac-open'&&destinations.includes(id)){
      if(item.selected)return route(id)
      await api('agent-center',{action:'console',profile,page:id})
      return notify('正在打开「'+name(item)+'」的控制台。')
    }
    if(op==='ac-copy'&&$('#ac-url')){
      const field=$('#ac-url')
      try{await navigator.clipboard.writeText(field.value);notify('手机访问链接已复制')}
      catch{field.select();notify('请手动复制已选中的链接。',true)}
      return
    }
    const power=async action=>{
      await request(action,profile)
      dialogs.close()
      notify(action==='start'?'已请求启动实例。':'已请求停止实例。')
      await sync(true)
    }
    if(op==='ac-start')return power('start')
    if(op==='ac-stop')confirmAction('停止智能体','停止「'+name(item)+'」后，对话、手机连接和定时任务将暂停。',()=>power('stop'),true)
  }
  return {page:show,action,route,load,reset,update,filterList}
})()
function runtimePanel(u){
  const manage=owner()&&!remote
  const header=`<section class="panel"><div class="panel-top"><h2>运行时升级</h2>${badge((u.follow??u.auto)?'active':'paused')}</div>`
  if(!u.policy||!Array.isArray(u.versions)){
    const local=typeof u.follow==='boolean'&&Array.isArray(u.versions)
    const enabled=local?u.follow:u.auto
    return header+rows([['当前版本',u.current],['启动器',u.launcher],['最新版本',u.localLatest||u.latest]])+
      (manage&&!local?`<div class="row actions">${btn('update',enabled?'关闭自动升级':'开启自动升级',null,'',enabled?'disable':'enable')}${btn('update','检查更新','refresh','','check')}</div>`:
        '<p>请在本机使用新版启动器管理运行时。</p>')+'</section>'
  }
  const queue=u.switching||u.queued
  const error={
    'local-validation':'运行时校验失败，保留原版本。','startup-rolled-back':'启动或健康检查失败，已恢复原版本和数据。',
    'preflight-backup':'升级前备份失败，未切换版本。','incompatible':'版本不兼容，已取消切换。',
    'download-or-validation':'下载或校验失败，保留原版本。',
  }
  const recent={installed:'已升级','rolled-back':'已回滚',restored:'已恢复原版本'}
  const health={healthy:'正常',degraded:'部分功能异常',unverified:'尚未验证'}
  const phone={waiting:'等待手机连接',connected:'手机已连接',disabled:'手机入口已关闭',starting:'手机入口启动中',offline:'手机入口离线',reconnecting:'手机入口重连中'}
  const details=[['当前版本',u.current],['启动器',u.launcher],['最新兼容版本',u.localLatest],
    ['版本仓库',u.repository==='shared'?'共享仓库':u.repository==='isolated'?'独立仓库':undefined],
    ['健康检查',[health[u.health?.status],phone[u.health?.remote]].filter(Boolean).join(' · ')||'尚未验证'],
    ['自动联网检查',u.online?'开启':'关闭']]
  if(u.checked)details.push(['最近在线检查',stamp(u.checked)])
  if(u.last)details.push(['上次切换',[recent[u.last.result],stamp(u.last.at),u.last.backup&&'已创建备份'].filter(Boolean).join(' · ')])
  if(u.incompatible)details.push(['已跳过不兼容版本',u.incompatible])
  if(!manage||queue)details.push(['升级策略',runtimePolicies[u.policy]])
  const notices=[u.catalogError&&'暂时无法读取本机仓库。',u.onlineError&&'在线来源不可用，仍可使用本机版本。',
    u.failed&&(error[u.failed]||'更新未完成，请检查运行日志。')].filter(Boolean)
  const info=header+rows(details)+notices.map(msg=>`<p class="warning" role="alert">${esc(msg)}</p>`).join('')
  if(!manage)return info+'<p>请在本机控制台管理运行时。</p></section>'
  if(queue)return info+`<p>等待空闲或切换到 v${esc(queue)}，手机会短暂重连。</p>
    ${u.switching?'':btn('update','取消排队并暂停',null,'','disable')}</section>`
  const current=u.current.split('.').map(Number)
  const newer=u.localLatest&&u.localLatest.split('.').map((part,i)=>Number(part)-current[i]).find(n=>n!==0)>0
  return info+`<div class="runtime-options">
    <label>升级策略<select id="runtime-policy">${Object.entries(runtimePolicies).map(([key,name])=>
      `<option value="${key}" ${u.policy===key?'selected':''}>${esc(name)}</option>`).join('')}</select></label>
    ${u.versions?.length?`<label>指定版本<select id="runtime-select"><option value="" disabled selected>选择后固定版本</option>
      ${u.versions.map(v=>`<option value="${esc(v)}">v${esc(v)}${v===u.current?'（当前版本）':''}</option>`).join('')}</select></label>`:''}
    </div><div class="row actions">
    ${newer?btn('update','升级至 v'+u.localLatest,null,'primary','local-apply'):''}
    ${u.previous?btn('update','回滚到 v'+u.previous,null,'','local-rollback'):''}
    ${btn('update',u.online?'关闭自动联网检查':'开启自动联网检查',null,'',u.online?'online-disable':'online-enable')}
    ${btn('update','立即在线检查','refresh','','check')}</div>
    <p>实例空闲后切换，切换前自动备份。指定版本或回滚会暂停自动跟随。</p></section>`
}
function maintenance() {
  const head=heading('备份与升级','管理本机数据快照与后台运行时版本。',power())
  if (!ready()) return head+offline()
  if (!policy) return head+`<section>${blank('warn','暂时无法读取维护状态',btn('refresh','重试','refresh'))}</section>`
  const {backup:b,backups,update:u}=policy
  return head+`<div class="pair runtime-maintenance"><section class="panel"><div class="panel-top"><h2>数据备份</h2>${badge(b.auto?'active':'paused')}</div>
    ${rows([['最近备份',stamp(backups[0]?.created)],['每日备份',b.auto?'保留最近 7 份':'已关闭']])}
    <div class="row actions">${btn('backup',b.auto?'关闭自动备份':'开启自动备份',null,'',b.auto?'disable':'enable')}${btn('backup','立即备份','maintenance','primary','create')}</div></section>
    ${runtimePanel(u)}</div>
    <section><div class="panel-top inset"><h2>备份记录</h2><span class="muted">共 ${backups.length} 份</span></div>
    ${backups.length?`<div class="table-wrap"><table><thead><tr><th>备份编号</th><th>创建时间</th><th>类型</th><th>大小</th><th>操作</th></tr></thead>
    <tbody>${backups.map(b=>`<tr><td class="mono">${esc(b.id)}</td><td>${stamp(b.created)}</td><td>${esc(({manual:'手动',daily:'自动',upgrade:'升级前','pre-update':'升级前','pre-restore':'恢复前'})[b.kind]??b.kind)}</td>
    <td>${b.invalid?'已损坏':size(b.bytes)}</td><td>${btn('verify','校验','shield','text',b.id)}</td></tr>`).join('')}</tbody></table></div>`:blank('maintenance','暂无本机备份')}
    </section><p>备份不包含工作区文件。恢复数据请使用命令行。</p>`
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

const market=marketPanel({api,service:()=>data?.instance?.service,supports:name=>available(data?.instance,name),esc,btn,heading,open,confirmAction,notify,render,ready,offline,close:()=>dialogs.close()})
const queue=dispatchPanel({api,esc,btn,heading,open,confirmAction,notify,render,ready,offline,dateTime,labels,close:()=>dialogs.close()})
const library=memoryPanel({api,esc,btn,heading,open,confirmAction,notify,render,ready,offline,dateTime,visitor:desktopPanel?.visitor,close:()=>dialogs.close()})
const fleet=fleetPanel({api,esc,btn,heading,open,confirmAction,notify,render,ready,offline,close:()=>dialogs.close()})
const ext=extensions({api,service:()=>data?.instance?.service,supports:name=>available(data?.instance,name),esc,btn,heading,open,confirmAction,notify,render,updateCount:n=>{attention=n;bar()},thread:()=>thread,ready,offline,bound:()=>data.config?.bound,close:()=>dialogs.close()})
const workspacePage = key=>['conversation','notes'].includes(key)
let thread='main', noteDraft='', workspaceEpoch=0
const clients=new Map(),inflight=new Map()
const remoteTurns=remote?remoteChat(api,sessionStorage):null
const pendingChats={has:name=>inflight.has(name)||!!remoteTurns?.get(name)}
const sending=()=>pendingChats.has(thread)
const drafts=new Map()
const computerDrafts=new Map()
const watchOwner=ownerPanel({api,esc,notify,showError,go,open:openOwnerRequest})
let ownerRequest
function openOwnerRequest(item){
  if(remote||!owner()||!visiblePage('conversation'))return
  const name=item?.session??'main'
  if(!/^(?!probe-)[a-zA-Z0-9_-]{1,64}$/.test(name))return
  chatUI().quiet()
  book.handoff({})
  thread=name
  ownerRequest=item?.id??'list'
  go('conversation')
  ownerRequest=undefined
}
const watchWork=workPanel({api,esc,showError})
const board=workbench({api,esc,icon,btn,label,badge,stamp,power})
function chatUI(){
  const name=thread
  if(!clients.has(name))clients.set(name,chatTools({api,btn,icon,notify,confirmAction,showError,close:()=>dialogs.close(),thread:()=>name,
    active:()=>thread===name&&!remote&&!!session&&page==='conversation'&&ready(),remember:value=>remember(name,value)}))
  return clients.get(name)
}
const book=transcript({api,esc,stamp,notify,remember,remote,openWork:(name,target)=>watchWork($('#work-log'),name,target)})
const inbox=inboxView({api,esc,icon,stamp,notify,drafts,remote,inflight:pendingChats,open(name,anchor,term){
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
const remoteTimeline='<article id="ct-live"><div class="panel-top"><strong>正在核对提交…</strong></div><ol></ol><div class="ct-partial"></div></article>'

function paintRemoteTurn(turn){
  const panel=$('#ct-live'),stream=$('.stream')
  if(!panel||!turn)return
  const follow=stream.scrollHeight-stream.scrollTop-stream.clientHeight<90
  const labels={queued:turn.accepted?'已送达，等待智能体':'正在核对提交…',running:'智能体正在处理',streaming:'正在生成',done:'正在读取完整回复'}
  const label=turn.disconnected?'连接中断，恢复后继续跟踪':labels[turn.status]||'智能体正在处理'
  const status=panel.querySelector('strong'),partial=panel.querySelector('.ct-partial'),events=panel.querySelector('ol')
  if(status.textContent!==label)status.textContent=label
  const text=turn.progress?.text||''
  if(partial.textContent!==text)partial.textContent=text
  const steps=(turn.progress?.events||[]).slice(-8).map(event=>'<li>'+esc(event.label)+'</li>').join('')
  if(events.innerHTML!==steps)events.innerHTML=steps
  if(follow)stream.scrollTop=stream.scrollHeight
}

async function refreshRemoteTurn(){
  if(!remote||!session||page!=='conversation'||!data||!ready()||document.hidden)return
  const name=thread
  const turn=await remoteTurns.refresh(name)
  if(!turn||page!=='conversation'||thread!==name||remoteTurns.get(name)!==turn)return
  if(turn.status==='failed'||turn.status==='unknown'){
    remoteTurns.remove(name,turn)
    if(turn.status==='failed'&&!drafts.has(name))remember(name,turn.prompt)
    render()
    notify(turn.status==='failed'?'发送未完成，草稿已保留。':'请核对会话历史，确认上一条任务的结果。',true)
    return
  }
  paintRemoteTurn(turn)
  if(turn.status==='done'&&!turn.reading){
    turn.reading=true
    try{await loadWorkspace(true)}finally{turn.reading=false}
  }
}

function composeRemote(name,prompt){
  const turn=remoteTurns.begin(name,prompt)
  remember(name,'')
  const form=$('#compose'),stream=$('.stream')
  form.text.value=''
  form.text.disabled=form.querySelector('.primary').disabled=true
  stream.querySelector('.blank')?.remove()
  stream.insertAdjacentHTML('beforeend',remoteTimeline)
  paintRemoteTurn(turn)
  stream.scrollTop=stream.scrollHeight
  inbox.draw()
  void refreshRemoteTurn()
}

function workspacePageHtml() {
  const chat=page==='conversation'
  const intro=heading(pages[page],chat?(remote?'与命令行共享会话。选择已有会话或输入新名称。':'直接说“换个模型”或“查看模型”。仅影响当前会话，重启后保留。'):
    '与服务端命令行共享长期记忆。请勿保存密钥或设备凭据。')
  if (!ready()) return intro+offline()
  const picker=remote?'':'<label class="thread-choice" hidden>当前模型<select id="thread-model" aria-label="会话模型" disabled></select></label>'
  const work=chat&&!remote&&available(data.instance,'work')?'<aside class="ib-work" hidden><button type="button" class="ib-status" aria-expanded="false"></button><div id="work-log" hidden aria-live="polite"></div></aside>':''
  const content=`
    <div class="stream" role="log" aria-live="polite">正在读取…${chat&&remoteTurns?.get(thread)?remoteTimeline:''}</div>
    ${chat&&!remote?'<section id="channel-setup" aria-label="插件与渠道配置" hidden></section>':''}
    ${chat&&!remote?'<button type="button" class="ib-jump" hidden></button><div class="ib-receipt" hidden></div><div class="ib-quote" hidden></div>'+chatUI().preview():''}
    <form id="compose" class="${chat&&!remote?'local-compose':''}">
      ${chat&&!remote&&available(data.instance,'work')?'<label class="work-mode"><input id="work-once" type="checkbox">本次执行任务 <small>可自动选工具，写文件、运行命令和联网逐次审批</small></label>':''}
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
  const kinds={account:'账户',desktop:'桌面 DEV 账号',token:'独立 Token',byok:'BYOK'}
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
  let waiting=chat && sending()
  const remoteTurn=chat&&remoteTurns?.get(thread)
  if(remoteTurn)paintRemoteTurn(remoteTurn)
  const completed=remoteTurn?.status==='done'
  composer.text.disabled=composer.querySelector('.primary').disabled=!!waiting
  if($('#work-once'))$('#work-once').disabled=!!waiting
  if(chat&&!remote&&!quiet)chatUI().mount(waiting)
  try {
    if (chat) {
      const loadId=stream.loadId=(stream.loadId||0)+1
      const historyRange=remote?(completed?{requestId:remoteTurn.requestId}:{}):
        range.before||range.anchor?range:book.anchor()?{anchor:book.anchor()}:quiet?inbox.delta():{}
      const [list,result]=await Promise.all([range.observed||api('conversation',{action:'list'}),
        api('conversation',{action:'history',session:thread,...historyRange})])
      if (!stream.isConnected||stream.loadId!==loadId||(!waiting&&sending())) return
      if(completed&&remoteTurns.get(thread)===remoteTurn){
        result.anchored=true
        remoteTurns.remove(thread,remoteTurn)
        waiting=false
        composer.text.disabled=false
      }
      if(!remote&&result.hasSetup)setupCard($('#channel-setup'),thread,api,showError)
      const previous=inbox.current()
      if(range.before){
        if(previous?.messages[0]?.id!==range.before)return
        result.messages.push(...previous.messages)
        result.newer=previous.newer
      }else inbox.merge(result)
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
      const messages=book.draw(thread,result,chatUI())
      stream.innerHTML=(remote&&result.truncated?'<small>仅展示最近的消息</small>':'')+
        (messages||(result.hasSetup||remote&&waiting?'':blank('conversation','在这里开始对话')))+
        (remote&&waiting?remoteTimeline:(waiting||result.busy?'<small>智能体正在处理消息…</small>':'')+(waiting?chatUI().timeline():''))
      if(remote&&waiting)paintRemoteTurn(remoteTurns.get(thread))
      if(!waiting&&result.progress?.text){
        stream.insertAdjacentHTML('beforeend',remoteTimeline)
        paintRemoteTurn({status:result.progress.status,progress:result.progress})
      }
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
      }else if(!remoteTurn)stream.textContent=explain(e)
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
  if(chat&&inbox.archivedNow())return notify('此会话已归档，恢复后可继续聊天。',true)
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
  if(remote)return composeRemote(name,value.trim())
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
      if(result.control==='computer'&&result.draft)computerDrafts.set(name,result.draft)
      else computerDrafts.delete(name)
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
  const inPane=pane&&(event==='paste'||pane.contains(e.target))&&!dialogs.open&&!inbox.archivedNow()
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
    watchOwner($('#owner-desk'),ownerRequest)
    watchWork($('#work-log'),thread,book.task())
    if($('#work-log'))book.releaseTask()
    void loadWorkspace()
    return
  }
  $('#main').innerHTML = ({workbench:()=>board.page(data),agents:center.page,overview,market:market.page,dispatch:queue.page,library:library.page,fleet:fleet.page,plugins:ext.page,models:()=>modelPanel.page(data,service), tasks:taskPage,health:monitoring,settings,maintenance,security})[page]()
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
  if(desktopPanel?.navigate(key))return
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
    if (prev && latest.access.actor!==prev.access.actor) { disconnected(); if(!desktopPanel)location.reload(); return }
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
    if(remote||latest.access.role!=='owner'||latest.instance.state!=='ready'||!available(latest.instance,'studio'))attention=0
    else if(!updatedInbox){
      const focus=await api('studio',{action:'attention'}).catch(()=>null)
      attention=focus?.count||0
    }
    if (page==='security' && force) await loadSecurity()
    const previousPhones=phoneRoster
    if(page==='security'&&!remote&&!dialogs.open)
      phoneRoster=latest.publicRemote?.url&&latest.instance.state==='ready'?
        await api('publicremote',{action:'devices'}).catch(()=>null):null
    if (page==='agents' && !remote && latest.access.role==='owner' && !dialogs.open) await center.load()
    if (page==='maintenance') policy=latest.instance.state==='ready'?await api('policies').catch(()=>null):null
    if (!session) return
    data=latest
    lastSync=Date.now()
    const points = [...live,...data.samples,data.now]
    live=[...new Map(points.map(x=>[x.at,x])).values()].filter(x=>Date.parse(x.at)>=lastSync-7200000)
      .sort((a,b)=>Date.parse(a.at)-Date.parse(b.at)).slice(-1800)
    $('#notice').hidden=true
    if(!prev){
      if(desktopPanel)return
      const restored=remote&&data.access.workspace&&remoteTurns.load(data.access.actor)
      if(restored)thread=restored
      return go(data.config?(restored||resumeThread&&visiblePage('conversation')?'conversation':remote?'overview':'workbench'):'settings')
    }
    bar()
    if (page==='agents' && $('#agent-center')) center.update()
    else if (force || prev.instance.state!==data.instance.state || !$('#main').children.length) render()
    else if(page==='security'&&!remote&&(JSON.stringify(previousPhones)!==JSON.stringify(phoneRoster)||
      JSON.stringify(prev.publicRemote)!==JSON.stringify(data.publicRemote))){
      $('#public-remote-panel').outerHTML=publicRemotePanel()
    }
    else if (page==='maintenance' && (dialogs.open || document.activeElement?.matches('#runtime-policy,#runtime-select'))) return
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
    if (form.id==='phone-notices'&&!remote)return change('publicremote',
      {action:'reminders',options:{enabled:true,quiet:d.quiet.trim()}},'主人私聊提醒已开启')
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
  if (e.target.id==='ac-search'&&page==='agents') center.filterList(e.target.value)
  if (e.target.matches('#compose textarea')) {
    if (page==='conversation') remember(thread,e.target.value)
    else noteDraft=e.target.value
  }
  if (e.target.id==='query') { search=e.target.value; table() }
})
document.addEventListener('change',e=>{
  const el=e.target
  if(page==='maintenance'&&owner()&&!remote&&(el.id==='runtime-policy'||el.id==='runtime-select')){
    const action=el.id==='runtime-policy'?'policy':'select', target=el.value
    el.value=action==='policy'?policy.update.policy:''
    return run(async()=>{
      const apply=()=>change('update',{action,target},action==='policy'?'升级策略已更新':'已提交版本选择')
      if(action==='select'&&target!==policy.update.current){
        confirmAction('指定运行时版本','空闲后切换至 v'+target+' 并固定版本。手机会短暂重连。',apply)
      }else await apply()
    })
  }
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
  if(action?.startsWith('ac-')&&page==='agents'&&!remote&&owner())return center.action(action,id)
  if(action?.startsWith('wb-')&&page==='workbench'&&!remote){
    if(action==='wb-owner')return openOwnerRequest(board.request(id))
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
    if(desktopPanel?.navigate(target))return
    if(target==='workbench')await board.load(data)
    if(target==='agents')await center.load()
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
    await ext.openComputer(computerDrafts.get(thread))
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
  if(action==='phone-projects'&&!remote){
    const phone=phoneRoster?.devices.find(p=>p.id===id&&p.state==='approved')
    if(!phone)throw Error('手机登记已变化，请刷新。')
    const options={id,epoch:phone.epoch}
    const {projects,contractVersion}=await api('publicremote',{action:'projects',options})
    if(contractVersion!==1)throw Error('客户端与服务版本不兼容，请更新后重试。历史记录仍可查看。')
    phoneProjects={options:{...options,contractVersion},projects}
    return open('只读项目进度',`<p>设备 ${esc(id)} · 每个项目单独授权，仅限当前轮次。只显示状态、计数、更新时间和关联会话，不共享任务正文、路径或终端内容。已有的会话权限保持不变。</p>
      ${projects.length?projects.map((item,i)=>`<p><b>${esc(item.title)}</b><br><small>${esc(item.session)}</small>
        ${btn('phone-project',item.enabled?'停止共享':'共享进度',null,item.enabled?'danger':'primary',String(i))}</p>`).join(''):'<p>当前没有可共享的项目。请先在项目看板创建任务。</p>'}
      <div class="dialog-actions">${btn('close','返回')}</div>`)
  }
  if(action==='phone-project'&&!remote){
    const item=phoneProjects?.projects[Number(id)]
    if(!item)throw Error('请重新选择项目。')
    const options={...phoneProjects.options,project:item.project,revision:item.revision,enabled:!item.enabled}
    return confirmAction(item.enabled?'停止共享项目进度':'共享只读进度',
      (item.enabled?'停止向此设备共享进度，并断开旧连接。':'仅向此设备共享本轮进度。')+'设备 '+options.id+' · '+item.title+' · '+item.session,
      ()=>change('publicremote',{action:'project',options},item.enabled?'已停止共享':'已共享本轮进度'),item.enabled)
  }
  if((action==='phone-approve'||action==='phone-revoke')&&!remote){
    const phone=phoneRoster?.devices.find(p=>p.id===id)
    if(!phone)throw Error('手机登记已变化，请刷新。')
    const approve=action==='phone-approve'
    const options={id,epoch:phone.epoch,...(approve?{code:phone.code}:{})}
    return confirmAction(approve?'核对手机登记码':'撤销手机授权',approve?
      '请确认自己手机上的登记码为 '+phone.code+'。授权后可读取本实例的会话、发送消息及处理已开放的审批。':
      '撤销设备 '+id+' 并断开已建立的连接，同时停止它已领取的电脑操作授权。已受理的任务保留原回执。',
      ()=>change('publicremote',{action:approve?'approve':'revoke',options},approve?'请在手机上点击重新连接':'手机授权已撤销'),!approve)
  }
  if(action==='phone-mute'&&!remote)return change('publicremote',{action:'reminders',options:{enabled:false}},'私聊提醒已关闭')
  if(action==='phone-reminders'&&!remote){
    const p=phoneRoster.reminders
    return open('主人私聊提醒',`<p>请先在主人设置绑定私聊并授权手机。手机可处理的事项附入口链接，打开后仍需验证身份和设备。团队待澄清、待验收或异常时，仅提示回电脑核对，不发送项目名、任务内容或审批凭据。</p>
      <form id="phone-notices"><p>当前私聊 · ${esc(p.channel||'未绑定')}</p>
      <label>静默时段（${esc(p.zone)}，留空为全天提醒）<input name="quiet" maxlength="11" placeholder="22:00-08:00" value="${esc(p.quiet)}"></label>
      <div class="dialog-actions">${btn('close','返回')}<button class="btn primary" type="submit">保存并开启</button></div></form>`)
  }
  if(action==='public-remote-prepare'){
    const {approvalUrl}=await api('publicremote',{action:'prepare'})
    await sync(true)
    if(!/^https:\/\/dev\.opencot\.ai\/remote\/link#[a-z2-7]{26}\.[a-f0-9]{64}\.[a-f0-9]{64}$/.test(approvalUrl))throw Error('确认链接无效。')
    const a=document.createElement('a')
    a.href=approvalUrl;a.target='_blank';a.rel='noopener noreferrer';a.textContent='打开开发站确认绑定'
    $('#public-remote-panel .public-remote-body').append(a)
    return
  }
  if(action==='public-remote-finish')return change('publicremote',{action:'finish'},'本实例已开通手机访问')
  if(action==='public-remote-enable'||action==='public-remote-disable'){
    const enable=action==='public-remote-enable'
    return change('publicremote',{action:enable?'enable':'disable'},enable?'开启请求已保存':'公网远程会话已关闭')
  }
  if(action==='public-remote-copy'){
    const field=$('#public-remote-link')
    if(!field)return
    try{await navigator.clipboard.writeText(field.value);notify('手机访问链接已复制')}
    catch{field.select();notify('请按 Ctrl+C 复制手机访问链接')}
    return
  }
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
    remoteTurns?.reset(true)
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
    if(action==='update'&&(remote||!owner()))return
    const switching=id==='local-rollback'||id==='local-apply'
    const apply=()=>change(action,{action:id},switching?'已提交切换请求':id==='check'?'检查完成':id==='create'?'备份已创建':'维护策略已更新')
    if (switching) confirmAction(id==='local-rollback'?'回滚运行时':'升级运行时',
      '空闲后自动备份并切换，手机会短暂重连。'+(id==='local-rollback'?'回滚后固定版本。':''),apply)
    else if (id==='enable' && action==='update') confirmAction('开启自动升级','允许实例从 GitHub 获取新版本并在空闲时自动切换后台运行时。控制台与命令行仍需手动更新。',apply)
    else if (id==='check'&&policy?.update?.policy) confirmAction('立即在线检查','联网检查并缓存可用的签名更新包。自动跟随的实例会在空闲后升级。',apply)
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
  if(desktopPanel){
    session=true
    restoreChat(undefined,false)
    const loadPanel=async()=>{
      await sync()
      if(session&&data&&desktopPanel.active()){
        if(desktopPanel.page==='computer')return click('see-computer')
        await click(undefined,undefined,desktopPanel.page)
      }
    }
    timer=setInterval(()=>{
      if(!locked&&!pending&&!document.hidden)void (data?sync():loadPanel()).catch(showError)
    },5000)
    return loadPanel().catch(showError)
  }
  const ticket=location.hash.slice(1)
  let handoff,requestedPage,reauthorize=false
  const returned=!remote && ticket==='account-return'
  history.replaceState(null,'',location.pathname)
  if (remote) {
    try { session=signedIn || (await api('session')).authenticated }
    catch { return signIn() }
  } else if (ticket && !returned) {
    try {
      const logged=await api('login',{},ticket)
      handoff=logged.chat
      requestedPage=logged.page
      reauthorize=logged.reauthorize===true
      session=logged.session
      sessionStorage.setItem('session',session)
    } catch { return disconnected() }
  }
  if (!session) return disconnected()
  clearInterval(timer)
  restoreChat(handoff,!!ticket&&!returned)
  await sync()
  if(!remote&&!handoff&&!reauthorize&&data&&session&&owner()&&requestedPage)
    await center.route(requestedPage).catch(showError)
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
  if (!document.hidden && remote && session){
    if(!locked&&!pending)sync()
    void refreshRemoteTurn()
  }
})
if(remote){
  setInterval(()=>void refreshRemoteTurn(),600)
  window.addEventListener('online',()=>{
    if(!session){void connect();return}
    void sync()
    void refreshRemoteTurn()
  })
  window.addEventListener('offline',()=>{
    const turn=page==='conversation'&&remoteTurns.get(thread)
    if(turn){turn.disconnected=true;paintRemoteTurn(turn)}
  })
}
window.addEventListener('pagehide',()=>chatUI().quiet())
desktopPanel?.onClose(()=>{
  session=null
  workspaceEpoch++
  chatUI().detach()
  chatUI().quiet()
  inbox.reset()
  dialogs.close()
})
connect()
