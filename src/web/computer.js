// SPDX-License-Identifier: MIT
import {rolePicker,roleChoices,roleSummary} from './roles.js'
export function computerPanel({api,esc,action,open,close,confirmAction,notify,form,code,refresh}){
  const call=(action,id,options)=>api('computer',{action,id,options})
  const button=(a,label,id='',primary=false)=>action('pc-'+a,label,id,primary)
  const status={thinking:'正在规划与验收',approval:'等待动作审批',observe:'核对窗口',dispatch:'正在派发',receipt:'请核对新观察',
    review:'等待主人验收',completed:'已完成',cancelled:'已取消',paused:'已接管',exhausted:'预算用尽',uncertain:'结果不明'}
  const stop=()=>'<button type="button" class="btn destructive" data-do="x-pc-stop">立即接管</button>'
  let windows=[],resume,preview,poll,revision=0,draft='',restricted=false,portable=false,physical=false,phonePicker=false
  const row=(text,buttons)=>'<div class="focus-entry"><div>'+text+'</div><div class="row">'+buttons+'</div></div>'
  const title=w=>esc((w.app||'应用')+' · '+(w.title||'无标题'))
  const observation=f=>f.receipt?code(JSON.stringify(f.receipt,null,2)):f.png?'<img class="pc-window" alt="已选择窗口的截图" src="data:image/png;base64,'+esc(f.png)+'"><small>'+
      f.width+' × '+f.height+' 像素</small>':
    '<div class="pc-nodes">'+(f.controls||[]).map(n=>'<div><small>'+esc(n.role)+'</small><strong>'+esc(n.name||'未命名控件')+
      '</strong><span>'+esc(n.value)+'</span></div>').join('')+'</div>'
  const laneName=lane=>lane==='visual'?'窗口截图':'窗口控件'
  const durations=new Map([[15,'15 分钟'],[60,'1 小时'],[240,'4 小时']])
  const phoneBinding='同一账号下，首条 <code>/电脑 任务内容</code> 会绑定发送指令的已配对手机和会话。'
  const grantScope='每次授权仅限一项任务，逐步确认，验收后自动失效。超时、切换执行器、重启 Agent、接管或撤销后需重新授权。'
  function executorPanel(s){
    const {enabled,online,phone}=s.executor
    const state=!enabled?'自动连接已关闭':online?'已连接':'等待连接'
    const connection=enabled?button('executor-disable','关闭自动连接'):button('executor-enable','启用自动连接','',true)
    const hint=!enabled?'此实例不会自动接入登录用户的桌面。':
      online?'Windows 登录后自动连接。关闭 OpenCoT 后仍可使用，注销或断开后需重新授权。':
      s.connected?'请先断开手动控制器，再等待用户执行器连接。':'请确认 Windows 已登录且用户执行器正在运行。'
    const active=phone&&enabled&&online&&phone.expires>Date.now()
    const controls=active?
      '<strong>'+title(phone.target)+'</strong><small>'+laneName(phone.lane)+' · '+esc(phone.model)+' · '+
      esc(new Date(phone.expires).toLocaleString('zh-CN',{month:'numeric',day:'numeric',hour:'2-digit',minute:'2-digit'}))+' 到期</small>'+
      '<p>'+(phone.claimed?'已绑定发起任务的手机和会话。':phoneBinding)+grantScope+
      '</p><p>在手机会话中发送 <code>/电脑 状态</code> 或 <code>/电脑 停止</code>。</p>':
      '<p>仅开放一个经过预览的窗口，手机上的每一步操作都需确认。'+
      (s.current?'请先结束或接管当前任务。':!online?'请先连接用户执行器。':'')+'</p>'
    return '<div class="pc-executor"><div class="panel-top"><div><strong>用户执行器</strong> '+
      '<span role="status" class="badge '+(online&&enabled?'green':'gray')+'"><i></i>'+state+'</span></div>'+connection+'</div>'+
      '<p>'+hint+'</p></div><div class="pc-phone"><div class="panel-top"><strong>手机操作 · '+
      (active?(phone.claimed?'已绑定':'已授权'):phone?'授权已失效':'未授权')+'</strong>'+
      (phone?button('revoke-phone','撤销授权',phone.id):
        enabled&&online&&s.connected&&!s.current?button('choose-phone','授权手机操作窗口','',true):'')+
      '</div>'+controls+'</div>'
  }
  function page(s){
    restricted=s.service||s.executorConnected||s.executor?.online
    portable=['mac','x11'].includes(s.desktopType)
    physical=portable&&s.backend==='native'
    const platform=s.desktopType==='mac'?'macOS':s.desktopType==='x11'?'Linux X11':''
    const state=s.connected?(s.backend==='virtual'?'专用桌面 · '+new Date(s.virtualExpires).toLocaleTimeString()+' 到期':s.backend==='noca'?'NOCA 兼容模式':'原生控制器已连接'):s.nativeAvailable?'已内置原生控制器':'等待连接'
    const compat=s.enabled?(s.installed?button('launch-noca','启动 NOCA')+button('remove','移除 NOCA 包'):button('install','下载 NOCA 控制器')):button('plugins','安装兼容插件')
    const connect=s.connected?(s.current?stop():button('windows','选择窗口','',!s.executor?.online)+(restricted||portable?'':button('open','打开应用')))+
      (s.executor?.online?'':button('disconnect','断开连接')):
      s.executor?.enabled?'':
      s.service?'<p>在登录用户的桌面运行 <code>opencot-agent computer bridge --confirm</code>，保持该终端打开。</p>':
      !s.supported?'<small>原生控制器支持 Windows x64、Linux X11 和 Apple Silicon Mac。其他平台可通过本机命令行连接兼容控制器。</small>':
      portable?(s.virtualAvailable?button('virtual','启动专用虚拟桌面'):'')+(s.nativeAvailable?button('launch','启动原生控制器','',true):'<p>当前用户会话无法启动原生控制器。请核对完整安装包与桌面环境。</p>'):
      (s.nativeAvailable?button('launch','启动原生控制器','',true):'<p>请安装完整 Windows 版本以使用内置控制器。</p>')+
      '<details><summary>可选 · NOCA 兼容模式</summary><p>仅手动选择时使用旧控制器。</p>'+compat+'</details>'
    return '<section id="pc-home" class="panel focus-list"><div class="panel-top"><h2>电脑操作</h2><small>'+(portable?platform+' · ':'')+state+'</small></div>'+
      (s.executor?executorPanel(s)+'<strong>本机操作</strong>':'')+
      '<p>'+(s.executor?.phone?'启动或恢复本机任务会撤销手机授权。':'')+'选择一个已登录的应用窗口。先在本机预览，确认后才会把内容发给选定的模型。</p>'+
      (s.backend==='virtual'?'<small>只开放独立的 OpenCoT Pad。断开后工作区会清空。</small>':
        portable?'<small>'+esc(s.desktopHint)+'聚焦且支持辅助功能的窗口可使用控件预览。审批后请切回目标窗口。</small>':'')+
      '<div class="row">'+connect+button('refresh','刷新状态')+'</div></section>'+
      '<section class="panel focus-list"><div class="panel-top"><h2>电脑任务</h2><small>仅本机主人可管理</small></div>'+
      (s.runs.map(r=>row('<small>'+esc(status[r.state])+' · '+esc(new Date(r.updated).toLocaleString('zh-CN'))+'</small><strong>'+
        esc(r.title)+'</strong><small>模型调用 '+r.calls+' / '+r.limit+' 次</small>',button('show','查看进度',r.id,s.current===r.id))).join('')||
        '<p>暂无电脑任务。可以先尝试让智能体核对记事本中的一份清单。</p>')+'</section>'
  }
  async function choose(id,phone=false){
    phonePicker=phone
    preview=undefined
    resume=id?await call('show',id):null
    if(physical)await focusDelay()
    const result=await call('windows')
    windows=result.windows
    open(phone?'为手机选择一个窗口':resume?'重新授权窗口':'选择应用窗口',(portable?'<p>请只选择无敏感内容的窗口。若无法预览，请完整显示目标区域并移开遮挡。</p>':'<p>已识别 '+result.displays.length+' 台显示器。优先使用控件模式，可减少截图中的隐私信息。</p>')+
      '<small>'+result.displays.map((d,i)=>'显示器 '+(i+1)+(d.primary?'（主）':'')+' · '+esc(d.bounds.width)+' × '+esc(d.bounds.height)).join('　')+'</small>'+
      '<div class="pc-list">'+(windows.map((w,i)=>row('<strong>'+title(w)+'</strong><small>PID '+esc(w.pid??'—')+(w.focused?' · 前台':'')+'</small>',
        (w.lanes.includes('semantic')?button('semantic','控件预览',String(i),true):'')+
        (w.lanes.includes('visual')?button('visual','截图预览',String(i)):'')+
        (!restricted&&!portable&&w.pid?button('focus','切换窗口',String(i)):''))).join('')||'<p>没有可操作窗口，请检查交互会话。</p>')+'</div>')
  }
  async function focusDelay(){
    notify('请在 3 秒内切回目标应用，保持窗口完整可见。')
    await new Promise(resolve=>setTimeout(resolve,3200))
  }
  async function pick(lane,i){
    if(physical&&lane==='semantic')await focusDelay()
    if(resume&&resume.lane!==lane)throw Error('请使用原来的观察模式。')
    const f=await call('preview',null,{root:windows[i].id,lane})
    const choices=resume?f.models.filter(m=>m.providerId===resume.model.providerId&&m.model===resume.model.model):
      phonePicker&&lane==='visual'?f.models.filter(m=>m.vision):f.models
    preview={ticket:f.id,choices,phone:phonePicker}
    if(phonePicker){
      const fields='<label>接收模型<select required name="model">'+choices.map((m,i)=>'<option value="'+i+'">'+esc(m.name+' · '+m.model)+'</option>').join('')+'</select></label>'+
        '<label>授权时长<select name="minutes">'+Array.from(durations,([v,text])=>'<option value="'+v+'">'+text+'</option>').join('')+'</select></label>'+
        '<p>'+phoneBinding+grantScope+'禁止剪贴板、文件工具和命令执行。</p>'+
        '<p class="warning">任务将把所选窗口的'+(lane==='visual'?'截图发送给模型，请选择支持图片的模型。':'控件内容发送给模型。')+'请避开隐私信息，模型调用可能产生费用。</p>'+
        '<label class="pc-check"><input type="checkbox" name="consent" required>我已核对窗口内容，同意在授权期间使用所选模型处理。</label>'
      return open('手机授权 · '+laneName(lane),'<p>'+title(f.target)+'</p>'+observation(f)+
        (choices.length?form('pc-phone',f.id,fields,'确认授权此窗口'):
          lane==='visual'?'<p>没有可用的视觉模型，请改用控件预览，或在「账号与模型」配置支持图片的模型。</p>':'<p>没有可用模型，请先在「账号与模型」配置。</p>'))
    }
    const fields=(resume?code(resume.requirements.join('\n')):'<label>任务要求<textarea name="goal" required rows="3" maxlength="2600" placeholder="每行一条，例如核对清单并补上验收日期">'+esc(draft)+'</textarea></label>')+
      (resume?roleSummary(esc,resume.execution):rolePicker(esc,choices,choices[0]?.name))+
      '<label class="single-model">接收模型<select required name="model">'+choices.map((m,i)=>'<option value="'+i+'">'+esc(m.name+' · '+m.model)+
        (m.vision&&lane==='visual'?' · 视觉候选':'')+'</option>').join('')+'</select></label>'+
      (f.capabilities?'<small>需要可识图的模型。此窗口支持单击、滚动和导航按键。'+
        (f.capabilities.includes('type')?'可输入短文本，每次最多 20 个 UTF-16 单元。':'不提供文本输入。')+'</small>':
        lane==='visual'?'<small>按模型名称推荐视觉候选。请确认模型支持图片，无法识图时可改用控件模式。</small>':'')+
      (resume?'<p>沿用原模型与预算，剩余 '+(resume.limit-resume.calls)+' 次。已完成的动作不会自动重放。</p>':
        '<label>最多调用次数<input type="number" name="limit" min="2" max="24" value="8" required></label>')+
      (!restricted&&f.target.app!=='opencot-pad'&&(!resume||resume.files)?'<label class="pc-check"><input type="checkbox" name="files">允许申请读取和新建工作区文本</label>':'')+
      (!restricted&&f.target.app!=='opencot-pad'&&(!resume||resume.hasTools)?'<label class="pc-check"><input type="checkbox" name="tools">允许申请浏览器阅读、搜索和预设命令</label>':'')+
      '<label class="pc-check"><input type="checkbox" name="auto">同窗口标题未变时自动分享下一次观察</label>'+
      (resume?.state==='uncertain'?'<label class="pc-check"><input type="checkbox" required name="checked">已人工核对上次操作是否生效</label>':'')+
      '<p class="warning">选中窗口的内容将发送给模型，可能产生费用。请避开隐私信息。每个动作单独审批，可随时接管。</p>'
    open('核对窗口 · '+(lane==='visual'?'截图':'控件'),'<p>'+title(f.target)+'</p>'+observation(f)+
      (choices.length?form('pc-start',resume?.id||'',fields,resume?'确认恢复':'确认并开始'):'<p>没有可用模型。</p>'))
  }
  function proposal(review,frame){
    const {kind,params}=review
    const names={click:'点击',type:'键盘输入',drag:'拖动',scroll:'滚动',key:'按键',paste:'改写剪贴板并输入相同文本',hotkey:'组合键',
      set_text:'填写控件',invoke:'触发控件',press:'按下',focus:'聚焦控件',select:'选中',expand:'展开',collapse:'收起',
      mcp:'调用本地 MCP 工具',command:'预设命令',read:'读取工作区文件',create:'新建工作区文件',browser:'读取公开页面',search:'联网搜索'}
    const name=frame?.controls?.find(n=>n.ref===params.target?.ref)?.name
    const value=params.text||params.content?.data||params.keys?.join(' + ')||params.key||params.path||params.input
    return '<div class="goal-summary"><strong>'+esc(names[kind]||kind)+(name?' · '+esc(name):'')+'</strong>'+
      (value?code(value):'')+'<details '+(!value||kind==='create'?'open':'')+'><summary>核对全部操作参数</summary>'+code(JSON.stringify(params,null,2))+'</details></div>'
  }
  async function show(id,watch=false){
    clearTimeout(poll)
    const rev=++revision
    const r=await call('show',id)
    if(rev!==revision||watch&&!document.getElementById('pc-detail'))return
    const p=r.pending
    const history=r.events.map(e=>'<li><small>'+esc(new Date(e.at).toLocaleTimeString('zh-CN'))+'</small><div>'+esc(e.what)+
      (e.kind?' · '+esc(e.kind):'')+(e.plan?'<p>'+esc(e.plan)+'</p>':'')+(e.why?'<p>'+esc(e.why)+'</p>':'')+
      (e.id?'<small>证据 '+esc(e.id)+'</small>':'')+(e.key?'<small>操作 '+esc(e.key)+'</small>':'')+
      (e.sha256?'<small>SHA-256 '+esc(e.sha256.slice(0,16))+'…</small>':'')+'</div></li>').join('')
    const running=['thinking','observe','dispatch'].includes(r.state)
    const review=p&&r.state==='approval',receipt=p&&r.state==='receipt'
    const key=p?id+':'+p.ticket:id
    const target=p&&(review||p.review.kind==='observation'||r.state==='review')?await call('view',id):null
    if(rev!==revision||watch&&!document.getElementById('pc-detail'))return
    open('电脑任务 · '+status[r.state],'<section id="pc-detail"><p>'+title(r.target)+'</p><small>'+esc(r.model.name)+' · 已调用 '+r.calls+' / '+r.limit+' 次</small>'+
      roleSummary(esc,r.execution)+'<div class="row">'+(p||running?stop():'')+button('show','刷新',id)+'</div>'+code(r.requirements.join('\n'))+
      (r.plan.length?'<h3>当前计划</h3><ol>'+r.plan.map(s=>'<li>'+esc(s)+'</li>').join('')+'</ol>':'')+
      (target?'<details class="studio-part" open><summary>'+(target.receipt?'核对工具回执':'核对窗口内容')+'</summary>'+observation(target)+'</details>':'')+
      (r.answer?'<h3>候选成果</h3>'+code(r.answer)+(r.checks||[]).map(c=>'<div class="goal-summary"><strong>'+esc(c.requirement)+'</strong><p>'+esc(c.note)+
        '</p><small>证据 '+esc(c.id)+'</small></div>').join(''):'')+
      (review?'<h3>下一步操作</h3>'+proposal(p.review,target)+
        '<p class="warning">仅批准以上参数。请核对是否会覆盖文件、发送内容或更改剪贴板。'+
        (r.lane==='visual'?'鼠标键盘操作请在批准后 3 秒内切回目标窗口。':'')+'</p>'+button('approve','批准这一步',key,true):'')+
      (receipt?'<h3>新观察或回执</h3>'+code(JSON.stringify(p.review,null,2))+button('share','确认分享并继续',key,true):'')+
      (p&&r.state==='review'?button('accept','确认验收',key,true):'')+
      (p&&!receipt&&r.calls+1<r.limit?button('replan','要求重新规划',key):'')+
      (['paused','uncertain'].includes(r.state)&&r.calls+1<r.limit?button('resume','重新选择窗口并恢复',id,true):'')+
      (r.state==='paused'?button('cancel','取消任务',id):'')+
      '<h3>过程回放</h3><ol class="pc-log">'+history+'</ol></section>')
    if(running)poll=setTimeout(()=>show(id,true).catch(()=>{}),1200)
  }
  async function change(action,id,options){
    revision++
    clearTimeout(poll)
    if(action==='approve'&&physical)notify('请在 3 秒内切回目标应用。')
    const result=await call(action,id,{...options,confirm:true})
    preview=undefined
    if(action==='start')draft=''
    close()
    await refresh()
    if(['approve','share','replan','start','resume','accept'].includes(action))return show(result.id)
    notify(({stop:'已接管，待审批动作已作废。','grant-phone':'已授权。在手机上发送「/电脑 任务内容」开始。','revoke-phone':'已撤销手机授权。'})[action]||'已完成')
  }
  async function click(a,id){
    const [key,ticket]=id.split(':')
    if(a==='refresh')return refresh()
    if(a==='choose-phone')return choose('',true)
    if(a==='revoke-phone')return change(a,id)
    if(a==='executor-enable'||a==='executor-disable'){
      const disable=a==='executor-disable'
      return confirmAction(disable?'关闭自动连接':'启用自动连接',disable?
        '此实例将断开用户执行器并撤销手机授权。其他实例不受影响，已派发的操作请检查实际结果。':
        'Windows 登录后，此实例会自动连接用户执行器。手机仍需本机单独授权窗口。',()=>change(a),disable)
    }
    if(a==='windows'||a==='resume')return choose(id)
    if(a==='show')return show(id)
    if(a==='visual'||a==='semantic')return pick(a,id)
    if(a==='focus')return change('focus',null,{root:windows[id].id})
    if(a==='replan')return open('要求重新规划',form('pc-replan',id,'<label>补充说明<textarea name="feedback" required maxlength="600"></textarea></label>','重新规划'))
    if(a==='open')return open('打开应用',form('pc-app','','<label>本机应用<select name="app"><option value="notepad">记事本</option><option value="calculator">计算器</option><option value="paint">画图</option><option value="excel">Excel</option></select></label>','确认打开'))
    const tips={install:'从 NVIDIA 官方下载 Windows x64 控制器包（约 79 MB），校验后保存在本机。第三方组件遵循各自许可。',
      virtual:'在独立 Linux 显示和临时目录中启动 OpenCoT Pad，最长 15 分钟。断开或到期后内容清空。',
      launch:'启动随安装包提供的原生控制器。仅本次登录会话可用，请只选择可授权的普通窗口。','launch-noca':'启动已独立安装的 NVIDIA 控制器。它有当前桌面的观察和操作权限。',remove:'删除已校验的 NVIDIA 控制器压缩包，保留任务记录。',
      disconnect:'接管当前任务，停止本实例启动的控制器并清理临时凭据。',cancel:'取消后无法继续。'}
    if(tips[a])return confirmAction('电脑操作',tips[a],()=>change(a,id),a==='cancel'||a==='remove')
    return change(a,key,{ticket})
  }
  async function submit(a,id,d){
    if(a==='pc-phone'){
      const choice=/^(0|[1-9][0-9]*)$/.test(d.model)?preview?.choices[Number(d.model)]:undefined,minutes=Number(d.minutes)
      if(!preview?.phone||preview.ticket!==id||!choice||!durations.has(minutes)||d.consent!=='on')throw Error('请重新预览窗口并确认授权范围。')
      return change('grant-phone',undefined,{ticket:id,providerId:choice.providerId,model:choice.model,minutes})
    }
    if(a==='pc-app')return change('open',null,{app:d.app})
    if(a==='pc-replan')return change('replan',id.split(':')[0],{ticket:id.split(':')[1],feedback:d.feedback})
    const roles=resume?.execution?.routes||roleChoices(d,preview.choices)
    const m=roles?.executor||preview.choices[Number(d.model)]
    if(roles&&!resume&&Number(d.limit)<3)throw Error('分角色执行至少需要 3 次调用。')
    return change(id?'resume':'start',id,{roles,ticket:preview.ticket,goal:d.goal,limit:Number(d.limit),model:m.model,providerId:m.providerId,
      checked:d.checked==='on',auto:d.auto==='on',tools:d.tools==='on',files:d.files==='on'})
  }
  return {page,click,submit,draft:value=>{draft=value||''}}
}
