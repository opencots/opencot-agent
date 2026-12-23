// SPDX-License-Identifier: MIT
// Local management only. The HTTP dispatcher independently denies every
// operation in this panel to HTTPS sessions, including remote owners.
export function createPanel({$,api,esc,btn,tool,icon,rows,field,select,save,blank,heading,power,open,
  confirmAction,notify,showError,stamp,refresh,active,dialog}) {
  const kinds={account:'账户模型',token:'独立 Token',byok:'自有服务商 · BYOK'}
  const money=value=>value==null?'暂不可用':'$'+esc(value)
  let catalog,identity,service=false,flow,details,epoch=0
  const pendingKey='agent-account-flow'
  const cloud=(action,id)=>api('cloud',{action,id,service})
  const models=(action,extra={})=>api('models',{action,...extra})
  const selected=()=>catalog?.profiles.find(s=>s.name===catalog.active)

  function cancel() {
    if (!flow) return
    sessionStorage.removeItem(pendingKey)
    const previous=flow
    clearTimeout(previous.timer)
    flow=null
    if (active()) void api('cloud',{action:'cancel',id:previous.id,service:previous.service}).catch(()=>{})
  }
  function reset() {
    epoch++
    cancel()
    catalog=identity=details=null
    service=false
  }
  async function load(instance) {
    const token=++epoch
    const result=await models('list')
    if (token!==epoch) return
    catalog=result
    service=!!instance?.service && selected()?.kind==='account' && instance.state==='ready'
    identity=await cloud('status').catch(()=>({unavailable:true}))
    if (token!==epoch) {identity=null;return}
    details=null
  }

  function page(data,scm) {
    if (!catalog) return blank('models','正在读取模型配置…')
    const user=identity||{}
    const current=selected()
    const stopped=data.instance.state==='stopped'
    const enabled=stopped&&!scm?.installed
    const last=data.instance.lastSelection
    const disabled=scm?.installed?'Windows 服务已安装。切换模型前需先卸载该服务，切换后再安装。':
      !stopped?'当前会话可在「智能对话」直接切换模型。添加模型或更改实例主模型前，请先停止实例。':data.config?.bound?'切换模型前需解除 Telegram 绑定。':''
    const choice=current?.kind==='account'&&user.signedIn&&user.accountId!==current.accountId
    return heading('账号与模型','登录后自动获取账户模型，在「智能对话」中直接选择。',data.config?power():'')+
      `<div class="pair model-pair"><section class="panel">
        <div class="panel-top"><h2>OpenCoT ID</h2><small>${service?'Windows 服务身份':'当前系统用户'}</small></div>
        <div class="model-number">${user.signedIn?esc(user.displayName||user.accountId):user.unavailable?'暂时无法连接':'尚未登录'}</div>
        <p>${user.signedIn?'账户余额　'+money(user.balance?.balance)+'　·　'+(user.models?.length??'—')+' 个模型':'登录后可使用平台模型并查看账户余额。'}</p>
        ${user.signedIn?'<small class="account-model-ids">'+(user.models?.length?user.models.map(esc).join(' · '):
          user.models?'当前账号暂无可用模型':'暂时无法读取账户模型，请刷新重试')+'</small>':''}
        ${user.signedIn?'<small>'+(user.provider==='casdoor'?'Casdoor · ':'')+(user.offline?'已授权离线续期，可在退出账号时撤销':'普通登录，重新授权后可离线续期')+'</small>':''}
        <div class="row">${user.signedIn?(user.offline?'':btn('m-login','重新授权'))+btn('m-wallet','账户用量','logs')+btn('m-devices','管理设备','shield')+btn('m-logout','退出账号',null,'text'):
          data.platform==='win32'?btn('m-login','登录 OpenCoT ID','arrow','primary after'):'账号登录需要 Windows 加密存储'}
          ${tool('refresh','更新账号状态','refresh')}</div>
      </section>
      <section class="panel"><div class="panel-top"><h2>当前模型</h2><small>${current?esc(kinds[current.kind]):'待配置'}</small></div>
        <div class="model-number">${esc(current?.model||'未选择')}</div>
        <p>${current?'配置 '+esc(current.name)+'　·　备用 '+esc(catalog.fallback||'未启用'):'可使用自己的密钥、独立 Token 或登录账号。'}</p>
        ${last?`<small>最近一次选择　${esc(last.name)}${last.fallback?' · 备用模型':''}</small>`:''}
        <div class="row">${current&&current.kind!=='byok'?btn('m-wallet','余额与用量','logs','',current.name):''}
        ${enabled?btn('m-new','添加模型','plus',current?'':'primary'):''}</div></section></div>
        ${choice?'<div class="warning">当前登录账号与主模型绑定的账号不一致，请切回原账号或重新配置。</div>':''}
        ${disabled?`<div class="note">${icon('shield')}${esc(disabled)}</div>`:''}
        <section class="model-list"><div class="panel-top inset"><h2>本机配置</h2><small>${catalog.profiles.length} / 24</small></div>
        ${catalog.profiles.map(s=>{
          const primary=s.name===catalog.active, backup=s.name===catalog.fallback
          const canSwitch=enabled&&!data.config?.bound
          return `<div class="model-item"><div><strong>${esc(s.name)}</strong>
            ${primary||backup?`<span class="badge ${primary?'green':'blue'}">${primary?'主模型':'备用'}</span>`:''}
            <small>${esc(kinds[s.kind])} · ${esc(s.model)}</small>
            <small>${esc(s.baseUrl)} · ${esc(({stored:'Windows 加密存储',env:'环境变量',account:'OpenCoT ID',none:'免密'})[s.auth])}</small></div>
            <div class="row">${s.kind!=='byok'?btn('m-wallet','用量',null,'text',s.name):''}
            ${canSwitch&&!primary?btn('m-use','设为主模型',null,'',s.name):''}
            ${canSwitch&&current.kind!=='byok'&&s.kind==='byok'&&s.auth!=='env'?btn('m-backup',backup?'停用备用':'设为备用',null,'text',backup?'off':s.name):''}
            ${enabled&&!primary&&!backup?tool('m-remove','移除模型','close',s.name):''}</div></div>`
        }).join('')||blank('models','还没有模型配置')}
        </section><p>账户模型和独立 Token 分别计费。BYOK 的账单请在对应服务商查看。</p>`
  }

  function form(data) {
    const options={byok:kinds.byok,token:kinds.token}
    if (identity?.signedIn) options.account=kinds.account
    const initial=identity?.signedIn?'account':'byok'
    const auth=data.platform==='win32'?{stored:'Windows 加密存储',env:'环境变量',none:'无需密钥'}:{env:'环境变量',none:'无需密钥'}
    open('添加模型',`<form id="model-add" autocomplete="off">
      <div class="pair">${field('配置名称','name','','required maxlength="40" pattern="[A-Za-z0-9_\\-]+" placeholder="work"')}
      ${select('模型来源','sourceType',initial,options)}</div>
      ${field('服务地址','baseUrl','','type="url" placeholder="https://api.example.com/v1" maxlength="2048"')}
      ${select('凭据保存','storage',Object.keys(auth)[0],auth)}
      ${field('API 密钥','secret','','type="password" autocomplete="new-password" maxlength="16384"')}
      <small id="model-hint"></small><div id="model-fetch">${btn('m-fetch','读取 Token 可用模型','refresh','text')}</div>
      <label>模型 ID<input list="model-ids" name="model" maxlength="256" required placeholder="选择或输入模型 ID"></label>
      <datalist id="model-ids"></datalist>
      <small id="model-found"></small>
      ${catalog.active?'':field('工作区目录','workspace','','placeholder="'+esc(data.defaultWorkspace)+'"','留空使用默认工作区')}
      <div class="dialog-actions">${btn('close','取消')}${save(catalog.active?'保存模型':'保存并设为主模型')}</div></form>`)
    fields(true)
  }
  function suggestions(models) {
    $('#model-ids').innerHTML=(models||[]).map(m=>`<option value="${esc(m)}"></option>`).join('')
    $('#model-found').textContent=models?'读取到 '+models.length+' 个模型，点击输入框选择。':''
  }
  function fields(resetModel) {
    const f=$('#model-add').elements,kind=f.sourceType.value
    if (resetModel) {
      f.model.value=''
      suggestions(kind==='account'?identity.models:null)
    }
    f.secret.value=''
    f.baseUrl.closest('label').hidden=kind!=='byok'
    f.baseUrl.disabled=kind!=='byok'
    f.baseUrl.required=kind==='byok'
    f.storage.closest('label').hidden=kind==='account'
    f.storage.disabled=kind==='account'
    f.storage.querySelector('[value=none]').disabled=kind==='token'
    if (kind==='token'&&f.storage.value==='none') f.storage.selectedIndex=0
    const saved=kind!=='account'&&f.storage.value==='stored'
    f.secret.closest('label').hidden=!saved
    f.secret.disabled=!saved
    f.secret.required=saved
    $('#model-fetch').hidden=kind!=='token'||!saved
    $('#model-hint').textContent=kind==='account'?'使用当前 OpenCoT ID 及其账户余额。':
      (kind==='token'?'仅使用 oct_ 开头的独立 Token，固定连接 dev.opencot.ai。':'填写兼容 OpenAI Chat Completions 的服务地址。')+
      (f.storage.value==='env'?'请在启动服务前设置 OPENCOT_AGENT_API_KEY。':'')
  }
  async function commit(action,fields) {
    await models(action,{...fields,revision:catalog.revision})
    dialog.close()
    await refresh()
    notify('模型配置已更新')
  }
  async function submit(d) {
    return commit('add',{kind:d.sourceType,name:d.name.trim(),model:d.model.trim(),baseUrl:d.baseUrl?.trim(),
      auth:d.storage,key:d.secret?.trim(),workspace:d.workspace?.trim()})
  }

  async function login(direct=false) {
    const {loginUrl,id}=await cloud('login')
    sessionStorage.setItem(pendingKey,JSON.stringify({id,service,started:Date.now()}))
    if(direct){location.assign(loginUrl);return}
    open('登录 OpenCoT ID',`<p>在本机浏览器中授权 OpenCoT Agent，完成后自动返回此页面。链接五分钟内有效，请勿转发。</p>
      <p><a id="sign-continue" href="${esc(loginUrl)}" referrerpolicy="no-referrer">前往 ${esc(new URL(loginUrl).hostname)} 登录并授权 →</a></p>
      <p>桌面端如无法跳转，请复制到本机系统浏览器，完成后返回此窗口。</p>
      <textarea readonly id="sign-url" aria-label="登录地址">${esc(loginUrl)}</textarea>
      <div class="dialog-actions">${btn('close','取消登录')}${btn('m-copy','复制地址','logs','primary')}</div>`)
    watch(id,service)
  }
  function resume() {
    const raw=sessionStorage.getItem(pendingKey)
    if (!raw) return
    const prior=JSON.parse(raw)
    if (Date.now()-prior.started>390000) {
      sessionStorage.removeItem(pendingKey)
      return notify('授权已超时，请重新登录。',true)
    }
    open('返回 OpenCoT Agent',`<p>正在确认授权结果…</p><div class="dialog-actions">${btn('close','取消登录')}</div>`)
    watch(prior.id,prior.service)
  }
  function watch(id,serviceIdentity) {
    const state=flow={id,service:serviceIdentity}
    const poll=async()=>{
      if (flow!==state || !active()) return
      try {
        const result=await api('cloud',{action:'poll',id,service:state.service})
        if (flow!==state) return
        if (result.waiting) {state.timer=setTimeout(poll,1200);return}
        sessionStorage.removeItem(pendingKey)
        flow=null
        dialog.close()
        await refresh()
        notify(result.cancelled?'已取消授权':result.initialModel?'已登录，主模型为 '+result.initialModel+'，可启动智能体。':
          result.signedIn?'登录成功':'登录已失效',!result.signedIn&&!result.cancelled)
      } catch(e) {
        if (flow===state) {
          sessionStorage.removeItem(pendingKey)
          flow=null
          dialog.close()
          showError(e)
        }
      }
    }
    state.timer=setTimeout(poll,1200)
  }
  async function wallet(name,before) {
    const source=catalog.profiles.find(s=>s.name===name)
    const {balance,models:available,usage}=name?await models('wallet',{name,before}):await cloud('wallet',before)
    details={name,next:usage?.next}
    open(name?kinds[source.kind]+' · '+name:'OpenCoT ID · 账户用量',`<div class="wallet">
      ${rows([['可用余额 (USD)',money(balance?.balance??usage?.balance)],['累计消费 (USD)',money(usage?.spent)],
        ['可用模型',available?.length],['凭据到期',usage?.expires?new Date(usage.expires).toLocaleString():'—']])}
      <h3>调用明细</h3>
      ${!usage?'<p>暂时无法读取明细。</p>':usage.items.length?`<div class="table-wrap"><table><thead><tr><th>时间 / 模型</th><th>输入 / 缓存 / 输出</th><th>费用 (USD)</th></tr></thead>
        <tbody>${usage.items.map(i=>`<tr><td>${stamp(i.created)}<small>${esc(i.model)}</small></td><td>${esc(i.prompt)} / ${esc(i.cached)} / ${esc(i.completion)}</td><td>${money(i.charge)}</td></tr>`).join('')}</tbody></table></div>`:blank('logs','暂无调用记录')}
      <div class="dialog-actions">${btn('m-wallet','最新',null,'',name)}${usage?.next?btn('m-more','下一页','right','after'):''}</div></div>`)
  }
  async function click(action,id,data) {
    if (action==='m-login') return login()
    if (action==='m-copy') {
      const input=$('#sign-url')
      input.select()
      try {await navigator.clipboard.writeText(input.value);notify('已复制登录地址')}
      catch {notify('地址已选中，请按 Ctrl+C 复制')}
    }
    if (action==='m-new') form(data)
    if (action==='m-fetch') {
      const result=await models('discover',{key:$('#model-add [name=secret]').value.trim()})
      suggestions(result.models)
    }
    if (action==='m-wallet') return wallet(id)
    if (action==='m-more'&&details?.next) return wallet(details.name,details.next)
    if (action==='m-devices') open('账号设备',`<p>账号绑定与本机主人、控制台设备授权分别管理。</p>
      ${identity.devices.map(d=>`<div class="model-item"><div><b>${esc(d.name)}</b><small>${d.id===identity.current?'当前设备 · ':''}${esc(d.status)}</small></div>
      ${d.status==='revoked'?'':btn('m-revoke','撤销',null,'danger',d.id)}</div>`).join('')||blank('shield','暂无绑定设备')}
      <div class="dialog-actions">${identity.canBind&&!identity.current&&!service?btn('m-bind','绑定本机','shield','primary'):''}</div>`)
    const changes={
      'm-bind':['绑定本机','请在系统确认窗口核对账号并确认绑定。','bind'],
      'm-revoke':['撤销设备','撤销后该设备需要重新授权。','revoke'],
      'm-logout':['退出当前账号','账号模型将无法继续调用，已配置的 BYOK 和独立 Token 仍可使用。','logout'],
    }
    if (changes[action]) {
      const [title,text,op]=changes[action]
      confirmAction(title,text,async()=>{
        const result=await cloud(op,id)
        dialog.close()
        await refresh()
        if (result.pending) notify('本机登录已清除，云端注销尚未确认。',true)
      },op!=='bind')
    }
    if (action==='m-remove') confirmAction('移除模型','将移除配置 '+id+' 及其专用密钥，不影响已有备份。',()=>commit('remove',{name:id}),true)
    if (action==='m-use') confirmAction('切换主模型','启用 '+id+' 后会关闭备用模型，旧计划可能因配置变更暂停。',()=>commit('use',{name:id}))
    if (action==='m-backup') confirmAction('更改备用模型',id==='off'?'关闭自动切换。':
      '当平台不可用、余额不足或所选模型下线时，'+id+' 将收到完整会话、相关记忆及任务上下文。请确认你信任该服务商。',()=>commit('fallback',{name:id,confirm:true}))
  }
  return {load,page,click,fields,submit,reset,cancel,resume,relogin:()=>login(true)}
}
