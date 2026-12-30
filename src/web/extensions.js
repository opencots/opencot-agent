// SPDX-License-Identifier: MIT
import {engineSelector,routingSummary,routeIds} from './engines.js'
import {rolePicker,roleChoices,roleSummary} from './roles.js'
import {computerPanel} from './computer.js'
export function extensions({api,service,supports=()=>!service?.(),esc,btn,heading,open,confirmAction,notify,render,updateCount,thread,ready,offline,bound,close}){
  let routingChoices=[]
  const tabs={plugin:'渠道和工具',computer:'电脑操作',studio:'技能与协作',plan:'分步计划',fact:'记忆审核',thread:'会话管理'}
  const titles={available:'可安装',disabled:'已停用',offline:'离线重连中',ready:'运行中',starting:'连接中',blocked:'需要重新配置',
    approval:'等待工具审批',receipt:'待核对工具回执',tool_running:'工具运行中',failed:'执行失败',needs_review:'需人工复核',pending:'未完成',queued:'等待运行',running:'正在执行',completed:'已完成',cancelled:'已取消',cancelling:'取消中',interrupted:'已中断',
    superseded:'已被更新',review:'待审核',shared:'跨私聊共享',private:'仅当前来源',sent:'已送达',uncertain:'待复核',reply:'等待发送',sending:'发送中'}
  const fieldNames={botToken:'Bot Token',appId:'App ID',appSecret:'App Secret',clientId:'Client ID',clientSecret:'Client Secret',secret:'Secret',botId:'Bot ID',token:'iLink Bot Token'}
  const users={'adapter-telegram':'数字 ID',loopback:'demo-user',feishu:'Open ID',wecom:'User ID',wechat:'iLink User ID',dingtalk:'Staff ID 或 senderId'}
  const info={'adapter-telegram':'使用未配置 Webhook 的独立机器人。仅限主人私聊，不启用远程审批。',computer:'可选的 NOCA 兼容插件。使用内置原生控制器时无需安装。',loopback:'无需平台账号，发送模拟消息，验证完整的队列和回复流程。',feishu:'在飞书开放平台启用机器人和长连接，订阅 im.message.receive_v1。',wecom:'使用企业微信智能机器人的长连接凭据。',dingtalk:'开启企业内部应用机器人的 Stream 模式。',wechat:'使用已绑定微信账号的 iLink 凭据。',tools:'输入 count、json 或 sha256 和空格，再输入待处理的文本。',browser:'读取公开 HTTPS 网页。执行模式支持同站点交互、表单、文件和截图。',search:'输入关键词，查询 Wikipedia 和 GitHub。'}
  let tab='plugin',items=[],inspected,expanded=false,allNotices=false,sourceTodo
  const action=(a,label,id='',primary=false)=>btn('x-'+a,label,null,primary?'primary':'',id)
  const label=s=>esc(titles[s]||s)
  const panel=(title,sub,body,actions)=>`<section class="panel ext-item"><div class="panel-top"><h2>${esc(title)}</h2><small>${sub}</small></div><div class="ext-copy">${body}</div><div class="row">${actions}</div></section>`
  const form=(name,id,fields,submit)=>`<form id="ext-form" data-action="${name}" data-id="${esc(id)}" autocomplete="off">${fields}<div class="dialog-actions"><button class="btn primary">${submit}</button></div></form>`
  const input=(name,title,value='',secret=false,optional=false)=>`<label>${esc(title)}<input name="${name}" value="${esc(value)}" ${optional?'':'required'} maxlength="512" type="${secret?'password':'text'}" autocomplete="off"></label>`
  const textarea=title=>`<label>${esc(title)}<textarea required name="text" rows="5" maxlength="8000"></textarea></label>`
  const code=s=>'<pre class="ext-output">'+esc(s)+'</pre>'
  let files=[]
  const fileLines=f=>f.first||f.last?'第 '+(f.first||1)+' 至 '+(f.last||'末')+' 行':'全文'
  const material=f=>'<strong>'+esc(f.path)+'</strong><small> · '+esc(fileLines(f))+'</small>'+code(f.text)
  function updateFiles(){
    document.getElementById('goal-picked').innerHTML=files.map((f,index)=>'<div class="goal-picked"><span>'+esc(f.path)+
      ' · '+esc(fileLines(f))+'</span>'+action('dropFile','移除',String(index))+'</div>').join('')
    const form=document.getElementById('ext-form')
    form.querySelector('.dialog-actions button').textContent=files.length||[...form.querySelectorAll('.engine-routing select')].some(x=>x.value)||form.elements.offline?.checked||form.querySelector('.goal-assist input:checked')?'预览并核对材料':'提交后台任务'
  }
  function ownerForm(prev){
    const column=(key,label,value='')=>input(key,label,value,false,true)
    return '<details id="owner-rules"'+(prev?' open':'')+'><summary>验收条件与费用估算（可选）</summary>'+
      '<label>成品必含原文 · 每行一项，最多十项<textarea name="requiredText" rows="2" maxlength="1210">'+esc(prev?.required?.join('\n')||'')+'</textarea></label>'+
      '<small>按下方选中的 CSV 或 JSON 文件片段重算合计，CSV 须含表头。金额最多两位小数。</small>'+
      column('sumColumn','求和列',prev?.sum?.column)+column('sumKey','去重编号列（可选）',prev?.sum?.key)+
      column('filterColumn','筛选列（可选）',prev?.sum?.equals?.column)+column('filterValue','需要匹配的值',prev?.sum?.equals?.value)+
      '<small>可为单个模型填写每百万 Token 的美元单价，仅供本机估算。用量不全或涉及缓存时不估价。</small>'+
      ['输入','输出'].map((label,i)=>'<label>'+label+'单价<input type="number" min="0" max="1000000" step="any" name="rate'+i+'"></label>').join('')+'</details>'
  }
  function ownerSummary(r){
    return (r.required?'<p>主人必含原文</p>'+code(r.required.join('\n')):'')+
      (r.sum?'<p>按原始行重算</p>'+code('求和列 '+r.sum.column+(r.sum.key?' · 去重 '+r.sum.key:'')+
        (r.sum.equals?' · '+r.sum.equals.column+' = '+r.sum.equals.value:'')):'')
  }
  function assessment(r){
    const v=r.acceptance,u=r.usage
    if(!u)return ''
    const status={pending:'待人工核对',failed:'验收未通过',checked:'指定条件通过',reviewed:'仅通过模型复核'}
    return '<section class="goal-summary" id="goal-proof"><strong>'+esc(status[v?.state]||'暂无独立验收记录')+'</strong>'+
      (r.revision?'<p>第 '+r.revision.number+' 版</p>'+action('openRun','查看修订前的目标',r.revision.previous):'')+
      ownerSummary(r)+(v?v.checks.map(c=>'<p>'+esc((c.pass?'✓ ':'· ')+c.note)+'</p>'+
        (c.quote?code('第 '+c.first+' 行 · '+c.quote):'')+(c.count?'<small>有效 '+c.count+' 行 · 已去重 '+c.duplicates+' 行</small>':'')).join('')+
        '<small>主观质量、引文相关性和未列明的要求仍需自行判断。</small>':'')+
      (r.planned?'<details><summary>模型规划的检查项与成品引文</summary>'+
        r.planned.map((item,i)=>'<p>'+esc(item)+'</p>'+(v?.results[i]?.evidence?code(v.results[i].evidence):'')).join('')+
        (v?code('成果 SHA-256\n'+v.answerHash):'')+'</details>':'')+
      '<p>已取得 '+u.reported+' / '+u.attempts+' 次完整用量 · 累计调用 '+(u.elapsedMs/1000).toFixed(1)+' 秒</p>'+
      (u.tokens?'<p>已知输入 '+u.tokens.inputTokens+' · 输出 '+u.tokens.outputTokens+' Token · 缓存读取 '+u.tokens.cacheReadTokens+' · 缓存写入 '+u.tokens.cacheWriteTokens+'</p>':'')+
      '<small>'+(u.estimatedUSD==null?'费用未知，实际金额以平台结算为准。':'按指定单价估算 $'+esc(String(u.estimatedUSD))+'，以平台结算为准。')+'</small></section>'
  }
  function picker(){
    return '<div><details id="goal-picker"><summary>添加工作区文件（可选）</summary>'+
      '<small>最多 4 份 UTF-8 文本，共 12000 字。支持 .md、.txt、.csv、.json，单文件上限 512 KiB。</small>'+
      '<div class="goal-browse"><input id="goal-path" aria-label="工作区相对路径" maxlength="240" placeholder="例如 notes/week.md">'+action('folder','浏览工作区')+'</div>'+
      '<div id="goal-entries" hidden></div><div class="goal-range">'+
      '<input type="number" id="goal-first" min="1" aria-label="起始行" placeholder="首行">'+
      '<input type="number" id="goal-last" min="1" aria-label="结束行" placeholder="末行">'+action('addFile','加入材料')+'</div>'+
      '<small>行号从 1 开始，留空读取全文。请勿加入密钥或隐私信息。</small></details><div id="goal-picked"></div></div>'
  }
  async function browse(dir){
    const result=await api('studio',{action:'files',options:{dir}})
    const block=document.getElementById('goal-entries')
    if(!block)return
    block.hidden=false
    block.innerHTML='<div class="goal-picked"><span>工作区 / '+esc(result.dir)+'</span>'+
      (dir?action('folder','上一级',dir.split('/').slice(0,-1).join('/')):'')+'</div>'+
      (result.entries.map(f=>action(f.directory?'folder':'file',f.name+(f.directory?' /':''),f.path)).join('')||'<small>没有支持的文件</small>')+
      (result.truncated?'<small>仅显示部分条目，也可输入相对路径。</small>':'')
    block.scrollTop=0
  }
  async function preview(form,options){
    const review=await api('studio',{action:'preview',session:thread(),options:{...options,files}})
    if(!form.isConnected)return
    form.hidden=true
    const panel=document.createElement('div')
    panel.id='goal-preview'
    panel.innerHTML='<p class="warning">确认后，所选模型可能收到以下原文、文件名和行号。材料将随任务保存在本机及备份中。请再次核对敏感信息。</p>'+
      '<p><strong>接收模型</strong> · '+esc(review.models.join('、'))+' · 上限 '+review.limit+' 次</p>'+
      routingSummary(esc,review)+roleSummary(esc,{routes:review.roles})+'<p>目标</p>'+code(review.input)+ownerSummary(review)+
      (review.continuous?'<p>持续推进 · 安全进度可在重启后自动续跑，可能继续消耗调用次数。每个外部操作单独审批。</p>':'')+
      (review.teamwork?'<p>动态分工 · 可并行安排 2 至 3 个独立角色。角色可能收到全部确认材料，共用上述调用上限。</p>':'')+
      (review.routes?.length?'<div class="goal-summary"><strong>主人私聊提醒</strong><p>'+esc(review.routes.map(r=>r.name).join('、'))+'</p>'+
        '<small>仅发送目标短编号和状态。'+(review.routes[0].quiet?'静默时段 '+esc(review.routes[0].quiet+' · '+review.routes[0].zone):'不设静默时段')+'</small></div>':'')+
      (review.reference?'<p>参考技能步骤</p>'+code(review.reference.join('\n')):'')+
      (review.memories?'<p>本次引用的记忆 · '+review.memories.length+' 条</p>'+(review.memories.map(code).join('')||'<small>没有找到相关的已审核记忆。</small>'):'')+
      (review.tools?'<p>可用工具 · '+(review.continuous?'最多 3 次，每次核对后再继续':'最多 1 次')+'</p>'+code(review.tools.map(t=>({inspect:'片段统计和 JSON 校验',browser_flow:'临时浏览器 · 同源交互和回执核验',browser:'读取公开网页',search:'联网搜索',mcp:'MCP · '+t.server+' / '+t.tool,command:'预设命令 · '+t.command})[t.name]).join('\n'))+
        '<small>仅片段统计和校验自动执行，联网和运行命令需另行批准。</small>':'')+
      review.materials.map(material).join('')+
      '<small>五分钟内有效，确认后使用此版本的材料。</small><div class="dialog-actions">'+
      action('editFiles','返回修改')+action('approveFiles','确认材料并提交',review.ticket,true)+'</div>'
    form.after(panel)
    panel.closest('dialog').scrollTop=0
  }
  const pc=computerPanel({api,esc,action,open,close,confirmAction,notify,form,code,refresh:async()=>{await load();render()}})
  async function load(){
    if(!ready())return
    if(tab==='studio'&&!supports('studio'))tab='plugin'
    const target=tab
    const result=await api(tab,{action:tab==='thread'?'status':'list',session:thread()})
    if(target!==tab)return
    items=result
    if(items.inbox)updateCount(items.inbox.length+(items.learning?.suggestions.length||0))
    return !!items.inbox
  }
  function pluginCard(p){
    const active=!['available','disabled'].includes(p.state)
    const channel=p.kind==='channel'
    const buttons=[]
    if(!p.installed)buttons.push(action('install','安装',p.id,true))
    else{
      if(p.id==='wechat')buttons.push(action('pair','微信扫码',p.id,true))
      if(channel)buttons.push(action('configure',p.configured?'重新绑定':'配置',p.id,!p.configured))
      if(!channel||p.configured)buttons.push(active?action('disable','停用',p.id):action('enable','启用',p.id,true))
      if(active)buttons.push(action('probe','检测',p.id))
      if(channel)buttons.push(action('queue','收发队列',p.id))
      if(active&&p.id==='computer')buttons.push(action('tab','打开电脑操作','computer',true))
      else if(active&&(!channel||p.id==='loopback'))buttons.push(action('tool',channel?'模拟消息':'运行',p.id,true))
      if(p.installed!==p.version)buttons.push(action('update','更新到 '+p.version,p.id))
      if(p.rollback)buttons.push(action('rollback','回退',p.id))
      buttons.push(action('uninstall','卸载',p.id))
    }
    const status=p.installed?'v'+esc(p.installed)+' · '+(p.sleeping?'按需启动':label(p.state)):label(p.state)
    const d=p.diagnostics
    const resident={busy:'正在处理请求',sleeping:'按需休眠','idle-timeout':'等待空闲超时',channel:'常驻监听渠道',controller:'常驻设备控制',unreviewed:'尚未核准休眠'}
    const wake={request:'工具请求',probe:'连接检测',activation:'启用或服务启动'}
    const diagnosis=d?'<small>'+esc([resident[d.residency]||'常驻','上次唤醒 '+(wake[d.lastWake]||'暂无'),
      '冷启动 '+(d.coldStartMs==null?'暂无':d.coldStartMs+' ms'),'未完成请求 '+d.inFlight].join(' · '))+'</small>':''
    return panel(p.name,status,esc(info[p.id])+'<small>'+esc(p.permissions.join(' · ')||'仅本机')+
      (p.pending?' · 待处理 '+p.pending:'')+(p.review?' · 待复核 '+p.review:'')+'</small>'+diagnosis,buttons.join(''))
  }
  const kindName={trial:'草稿试跑',compare:'技能对照',goal:'自主目标',run:'运行技能',save:'技能试跑',team:'多角色协作'}
  function learning(l){
    if(!l)return ''
    const offers=l.suggestions.map(s=>'<div class="focus-entry"><div><strong>'+esc(s.name)+'</strong>'+
      '<small>'+(s.revise?'收到至少两次需改进评价，建议补上复核步骤':s.topic==='process'?'从同一会话的三个复核通过目标中提炼':'最近 45 天已重复 '+s.seen+' 次')+' · 草稿仅处理文本</small></div><div class="row">'+
      action('workflow','核对草稿',s.id,true)+action('ignoreFlow','忽略建议',s.id)+'</div></div>').join('')
    const routines=l.routines.map(r=>'<div class="focus-entry"><div><strong>'+esc(r.name)+' · v'+esc(r.version)+'</strong>'+
      '<small>'+esc(({active:'运行中',done:'已完成',paused:'已暂停',ended:'已结束'})[r.state])+' · 已提交 '+r.issued+' / '+r.rounds+' 轮 · '+
      esc(r.cron+' · '+r.zone)+(r.file?' · '+esc(r.file):'')+(r.state==='active'&&r.due?' · 下次 '+esc(new Date(r.due).toLocaleString()):'')+
      (r.reason?' · '+esc(r.reason):'')+'</small></div><div class="row">'+(r.latest?action('openRun','最近结果',r.latest):'')+
      (['active','paused'].includes(r.state)?action('stopRoutine','结束计划',r.id):'')+'</div></div>').join('')
    return '<section class="panel focus-list"><div class="panel-top"><h2>技能建议</h2>'+
      '<div class="row">'+(l.enabled?action('processes',l.processes?'关闭流程学习':'开启流程学习'):'')+
      action('offer',l.enabled?'关闭建议':'开启建议')+'</div></div><small>'+esc(l.problem||(l.enabled?
        l.processes?'已开启流程学习。同一会话的三个自主目标通过复核后，尝试提取共同方法。查看草稿不调用模型。':'同类本机任务达到三次时提供建议。也可单独开启流程学习，从自主目标中发现新技能。':'可选择在本机识别重复的任务，生成可编辑草稿。默认关闭。'))+
      '</small>'+offers+'</section>'+(routines?'<section class="panel focus-list"><h2>定时技能</h2>'+routines+'</section>':'')
  }
  function evaluation(r){
    const x=r.outcome
    if(!x)return ''
    return '<section class="goal-summary"><strong>结果核对 · v'+esc(x.version)+'</strong><p>输出 '+x.characters+
      ' 字 · '+esc(x.warnings.join(' ')||'未发现原样返回或遗留占位符，内容质量请自行判断。')+'</p><div class="row">'+
      (x.ticket?action('adoptTrial','结果合适，采用并停用',r.id+':'+x.ticket,true):'')+
      action('useful',x.helpful===true?'已评为有用':'有用',r.id)+action('poor',x.helpful===false?'已评为需改进':'需改进',r.id)+'</div></section>'
  }
  function scorecard(s){
    const scores=items.learning?.reports.filter(r=>r.skill===s.id)||[]
    const runs=items.learning?.performance?.filter(r=>r.skill===s.id)||[]
    return runs.map(r=>'<small>'+(r.previous?'上版':'当前')+' v'+esc(r.version)+' · 正式运行完成率 '+r.rate+'%（'+
      r.completed+'/'+r.total+'） · 连续完成 '+r.streak+' 次'+(r.votes?' · 有用 '+r.helpful+'/'+r.votes:'')+'</small>'+
      (r.advice?'<small>'+esc(r.advice)+'</small>':'')).join('')+
      (scores.length?'<small>全部评价（含试跑） · '+scores.map(r=>'v'+esc(r.version)+' 有用 '+r.helpful+' / '+r.votes).join(' · ')+'</small>':'')
  }
  function tracking(rows){
    if(!rows?.length)return ''
    const active=rows.filter(f=>f.state==='active').length
    return '<section class="panel focus-list follow-list"><div class="panel-top"><h2>长期跟进</h2><small>'+active+' 项开启</small></div>'+
      rows.map(f=>{
        const running=f.state==='active',paused=f.state==='paused'
        const state=running?'跟进中':paused?'已暂停':f.state==='done'?'已停止':'已结束'
        const status=f.reason||(paused?'后续轮次已暂停':f.due?'下次 '+new Date(f.due).toLocaleString('zh-CN',{hour12:false}):
          '当前任务 · '+label(f.current))
        return '<div class="focus-entry"><div><small>'+state+' · '+esc(f.root.slice(0,8))+' · 已安排 '+f.issued+' / '+f.rounds+' 轮</small>'+
          '<strong>'+esc(f.direction.slice(0,85))+'</strong><small>'+esc(status)+' · 每 '+f.hours+' 小时 · 每轮上限 '+f.limit+' 次</small></div>'+
          '<div class="row">'+action('trackInfo','计划详情',f.root)+action('openRun','查看最新成果',f.latest)+
          (running?action('hold','暂停跟进',f.root):paused?action('unhold','恢复跟进',f.root):'')+
          (running||paused?action('end','结束跟进',f.root):'')+'</div></div>'
      }).join('')+'</section>'
  }
  function experiment(r){
    const c=r.comparison
    if(!c||r.state!=='completed')return ''
    return '<section class="goal-summary skill-test"><div class="panel-top"><strong>'+esc(c.name)+'</strong><small>同一样例 · 相同前置步骤</small></div>'+
      '<h4>原版 · v'+esc(c.oldVersion)+'</h4>'+code(r.parts.at(-2).result)+
      '<h4>候选版 · v'+esc(c.newVersion)+'</h4>'+code(r.parts.at(-1).result)+
      '<details class="goal-member"><summary>核对最后一步变化</summary>'+code(c.original)+code(c.proposed)+'</details>'+
      (c.ticket?action('adopt','采用候选版',r.id+':'+c.ticket,true):'<small>已采用，启用状态请查看技能列表。</small>')+'</section>'
  }
  function controls(r){
    const switchable=r.canRoute&&supports('engines')
    return (switchable&&['queued','running'].includes(r.state)?action('pauseEngine','暂停并保留进度',r.id):'')+
      (switchable&&r.state==='interrupted'?action('route','更换引擎',r.id):'')+
      (r.state==='interrupted'&&r.diagnosis?.retryable!==false?action('resume','继续未完成部分',r.id,true):'')+
      (['queued','running','interrupted','approval','receipt'].includes(r.state)?action('cancel','取消任务',r.id):'')
  }
  function inbox(rows){
    if(!rows?.length)return ''
    const show=allNotices?rows:rows.slice(0,3)
    const entries=show.map(r=>{
      const todo=r.source==='todo',task=r.source==='schedule'
      const urgent=['approval','receipt'].includes(r.state)
      const title=task?'定时任务失败':todo?'待办':(r.state==='uncertain'?'工具结果未确认':label(r.state))+' · '+esc(r.id.slice(0,8))
      const key=r.source+':'+r.id+':'+r.revision
      const next=task?btn('detail','查看任务',null,'',r.id):todo?action('fromTodo','转为目标',r.id,true):
        action('openRun',urgent?'查看并核对':'打开任务',r.id,urgent)
      return '<div class="focus-entry"><div><small>'+title+' · '+esc(new Date(r.at).toLocaleString('zh-CN',{hour12:false}))+'</small>'+
        '<strong>'+esc(r.title)+'</strong></div><div class="row">'+next+action('snooze','一小时后提醒',key)+
        (urgent?'':action('dismiss',todo?'标记已处理':'知道了',key))+'</div></div>'
    }).join('')
    return '<section class="panel focus-list"><div class="panel-top"><h2>待处理提醒</h2><small>仅本机 · '+rows.length+
      (rows.length===40?' 项以上':' 项')+'</small></div>'+entries+
      (rows.length>3?action('moreNotices',allNotices?'收起提醒':'展开提醒'):'')+'</section>'
  }
  function coordination(r){
    const roles=r.roles||[],routes=r.routes||[]
    const states={watching:'已开启',muted:'已停止',pending:'待投递',queued:'已入队',reply:'已入队',sent:'已送达',sending:'发送中',
      failed:'投递失败',uncertain:'送达情况待核对',revoked:'绑定已变更或提醒已失效',cancelled:'已取消'}
    const alerts=routes.map(row=>'<div class="goal-destination"><span>'+esc(row.name)+'</span><small>'+
      (row.event?label(row.event)+' · ':'')+esc(states[row.state]||row.state)+'</small></div>').join('')
    const work=roles.map((m,i)=>'<details class="goal-member"><summary>'+esc(m.role)+' · '+label(m.state)+'</summary>'+
      '<p>'+esc(m.task)+'</p>'+(m.result?code(m.result):'')+'</details>').join('')
    const earlier=(r.toolHistory||[]).map((h,i)=>'<details class="goal-member"><summary>第 '+(i+1)+' 次工具回执 · '+
      esc(({browser_flow:'临时浏览器核验',browser:'公开网页',inspect:'片段统计',search:'联网搜索',command:'预设命令'})[h.name])+'</summary>'+
      (h.input||h.command?code(h.input||h.command):'')+code(JSON.stringify(h.result,null,2))+'</details>').join('')
    if(!r.continuous&&!r.teamwork&&!alerts&&!earlier)return ''
    return '<section class="goal-summary"><div class="panel-top"><strong>目标 '+esc(r.id.slice(0,8))+'</strong>'+
      (r.continuous?'<small>持续推进</small>':'')+'</div>'+
      (alerts?'<h4>主人私聊提醒</h4>'+alerts+
        (routes[0].quiet?'<small>静默时段 '+esc(routes[0].quiet+' · '+routes[0].zone)+'</small>':'')+
        (routes.some(x=>x.enabled)?action('mute','停止本目标推送',r.id):''):'')+
      (r.teamwork?'<h4>动态分工'+(roles.length?' · '+roles.filter(m=>m.state==='completed').length+' / '+roles.length:'')+'</h4>'+
        (work||'<small>'+(r.parts[0].result?'本次无需分工':'等待规划')+'</small>'):'')+earlier+'</section>'
  }
  function toolCard(r){
    const t=r.tool
    if(!t)return ''
    const title={browser_flow:'核验临时浏览器流程',mcp:'调用已登记的 MCP 工具',command:'运行预设命令',browser:'读取公开网页',search:'联网搜索',inspect:'片段统计与校验'}[t.name]
    const approval=r.state==='approval',receipt=r.state==='receipt'
    const json=value=>code(JSON.stringify(value,null,2).replace(/[\u202a-\u202e\u2066-\u2069\u200b-\u200f\ufeff]/g,c=>'\\u'+c.charCodeAt(0).toString(16)))
    const detail=t.review?json(t.review):t.name==='browser_flow'?json(t.args):t.command?code(t.command):t.input?code(t.input):''
    const account=service?.()?'当前 Agent 的 Windows 服务账户':'当前用户账户'
    const risk=approval?(t.name==='mcp'?'MCP 工具将以'+account+'运行，请核对工具及参数。':t.name==='command'?'命令将以'+account+'运行，可能执行项目代码或修改数据。':'批准后将向外部站点发送上方请求，请核对是否含有私人信息。')+
      '回执会保存在本机及备份中，交给模型前还需确认。':receipt?'确认后，上方回执将交给所选模型。请逐项检查是否存在隐私信息。':''
    if(t.shared&&t.receipt){
      const summary=t.name==='inspect'?t.receipt.map(v=>'片段 '+v.index+' · '+v.lines+' 行 · '+v.characters+' 字符 · '+v.bytes+' 字节'+
        (v.json?' · JSON '+(v.json==='invalid'?'语法有误':v.json):'')).join('\n'):null
      return '<details class="goal-member"><summary>'+title+' · 已确认回执</summary>'+detail+(summary?code(summary):json(t.receipt))+'</details>'
    }
    return '<section class="goal-tool"><h3>'+title+'</h3>'+detail+
      (t.problem?'<p class="warning">'+esc(t.problem)+'</p>':'')+
      (t.receipt?'<small>工具回执'+(t.shared?' · 已允许用于后续步骤':' · 尚未分享')+'</small>'+
        (t.name==='inspect'?json(t.receipt):
          (t.name==='command'?'<p>退出码 · '+esc(t.receipt.exitCode)+(t.receipt.verified?' · 命令执行成功':' · 命令未成功')+'</p>':'')+
          (t.receipt.truncated?'<p class="warning">回执过长，已截断。</p>':'')+json(t.receipt.output)):'')+
      (t.ticket?'<p class="warning">'+risk+'</p><p>所选模型 · '+esc(t.models.join('、'))+'</p>'+
        '<div class="row">'+action(approval?'approve':'share',approval?'批准本次操作':'确认回执并继续',r.id+':'+t.ticket,true)+action('cancel','拒绝并取消目标',r.id)+'</div>':'')+'</section>'
  }
  function history(rows){
    if(!rows?.length)return ''
    const active=rows.filter(r=>['queued','running','cancelling'].includes(r.state)).length
    const show=expanded?rows:rows.slice(0,Math.max(3,active))
    return '<section class="panel studio-runs"><div class="panel-top"><h2>后台任务</h2><small>'+
      (active?active+' 项正在运行或排队':'最近 '+rows.length+' 项')+'</small></div>'+
      show.map(r=>'<div class="studio-run" data-state="'+esc(r.state)+'"><div><strong>'+esc(r.title)+'</strong><small>'+
        kindName[r.kind]+(r.kind==='goal'?' · '+esc(r.id.slice(0,8)):'')+' · '+esc(new Date(r.created).toLocaleString('zh-CN',{hour12:false}))+'</small></div>'+
        '<div><span>'+label(r.state)+' · '+r.done+' / '+r.total+'</span>'+
        '<progress aria-label="完成步骤" max="'+r.total+'" value="'+r.done+'"></progress></div>'+
        '<div class="row">'+action('detail',['completed','needs_review'].includes(r.state)?'查看结果':'查看进度',r.id)+controls(r)+'</div></div>').join('')+
        (rows.length>Math.max(3,active)?action('expand',expanded?'收起':'展开最近 '+rows.length+' 项'):'')+'</section>'
  }
  async function detail(id){
    const r=await api('studio',{action:'show',id})
    const done=r.state==='completed'
    const goal=r.kind==='goal'
    const outcome={started:'已发起',completed:'有结果',failed:'失败',cancelled:'取消',unknown:'未确认'}
    const usage=goal?'<details class="studio-part"><summary>模型调用 · '+r.calls.length+' / '+r.limit+' 次</summary>'+
      r.calls.map(c=>'<p>'+esc(c.phase==='coordinate'?'核对回执':c.phase==='role'?r.roles?.[c.role]?.role:r.parts[c.step]?.name||c.phase)+' · '+esc(c.name)+' · '+esc(c.model)+(c.fallback?' · 备用':'')+' · '+esc(outcome[c.status])+'</p>').join('')+'</details>':''
    const output=r.comparison?experiment(r):goal?(r.answer?'<h3>'+(done?'成果 · 已通过模型复核':'待核对的成果')+'</h3>'+code(r.answer):''):done?'<h3>'+(r.kind==='save'?'试跑通过，已保存为停用技能':r.kind==='team'?'汇总结果':'运行结果')+'</h3>'+code(r.parts.at(-1).result):''
    const steps=r.parts.map((p,i)=>'<details class="studio-part"><summary>'+esc(p.name)+' · '+label(p.state)+'</summary><p>'+esc(p.goal)+'</p>'+
      (p.result==null||(goal?r.answer&&i===r.parts.length-2:done&&i===r.parts.length-1)?'':code(p.result))+'</details>').join('')
    open(r.title,'<p>'+label(r.state)+' · '+r.done+' / '+r.total+' 步</p>'+
      (r.reference?'<p>参考技能 · '+esc(r.reference)+'</p>':'')+
      (r.follow?'<p>跟进第 '+r.follow.round+' / '+r.follow.rounds+' 轮 · '+esc(r.follow.root.slice(0,8))+'</p>'+
        (r.follow.proof?'<strong>已满足停止条件 · 成果原文</strong>'+code(r.follow.proof):'')+action('openRun','查看上一轮',r.follow.from):'')+
      (r.diagnosis?'<div class="warning run-diagnosis"><strong>自动诊断 · '+esc(r.diagnosis.title)+'</strong>'+
        '<p>'+(r.diagnosis.step?'第 '+r.diagnosis.step+' 步未完成。':'')+esc(r.diagnosis.action)+'</p></div>':
        r.reason?'<p class="warning">'+esc(r.reason)+'</p>':'')+routingSummary(esc,r)+roleSummary(esc,r.execution)+output+(goal?assessment(r):'')+evaluation(r)+coordination(r)+toolCard(r)+usage+steps+
      (r.memories?.length?'<details class="studio-part"><summary>本次引用的记忆 · '+r.memories.length+' 条</summary>'+r.memories.map(code).join('')+'</details>':'')+
      (r.lesson?action('lesson','保存复核经验',id):'')+
      (r.canImprove?action('improve','改进原技能',id):'')+
      (r.materials?.length?'<details class="studio-part"><summary>已确认的文件片段 · '+r.materials.length+' 份</summary>'+r.materials.map(material).join('')+'</details>':'')+
      (r.input?'<details class="studio-part"><summary>输入材料</summary>'+code(r.input)+'</details>':'')+
      '<div class="dialog-actions">'+(r.answer?action('exportGoal','下载文本',id)+action('reviseGoal','修订目标',id):'')+(goal&&done?(!r.runtime&&!r.switches?.length&&!items.tracks?.some(f=>f.root===id||f.latest===id&&['active','paused'].includes(f.state))?action('follow','设置长期跟进',id):'')+action('write','保存到工作区',id)+ (r.canLearn?action('learn','提炼为技能',id,true):''):'')+(['queued','running','cancelling'].includes(r.state)?action('detail','刷新进度',id):'')+controls(r)+'</div>')
  }
  function page(){
    const head=heading('插件与渠道','仅本机主人可操作。新平台适配器为预览版，启用后请用真实私聊验证收发。',tab==='plugin'?action('refresh','同步 GitHub 目录'):'')
    if(!ready())return head+offline()
    const nav='<div class="row ext-tabs">'+Object.entries(tabs).filter(([k])=>k!=='studio'||supports('studio')).map(([k,v])=>action('tab',v,k,k===tab)).join('')+'</div>'
    if(tab==='computer')return head+nav+pc.page(items)
    let cards='',extra=''
    if(tab==='plugin')cards=(items.plugins||[]).map(pluginCard).join('')+
      panel('Telegram',bound()?'内置 · 已绑定':'内置 · 待绑定','保留已有主人私聊、远程审批和任务推送。请用本机命令行管理绑定。','<code>telegram queue</code>')
    if(tab==='studio'&&items.memory){
      const {memory,skills,jobs}=items
      extra=inbox(items.inbox)+learning(items.learning)+tracking(items.tracks)+history(items.runs)
      cards=panel('自主目标','规划 · 执行 · 复核','输入目标和材料，自动拆解任务并检查成果。可以给复杂步骤指定模型，设置调用上限。',action('goal','新建目标','',true))+
        panel('多角色协作','2 至 4 个角色','独立会话并行分析，再汇总结果。每个角色和汇总会各调用一次模型。',action('team','拆分任务','',true))+
        panel('创建技能','最多 5 步','编辑提示词和样例。逐步试跑通过后保存，默认停用。每步调用一次模型。',action('save','编辑并试跑'))+
        panel('整理本机对话',memory.processing?'整理中':memory.enabled?'已开启':'已关闭','待整理 '+memory.pending+' 轮。候选项目事实、决策和纠正可在「记忆审核」核对。',memory.enabled?action('reflect','立即整理')+action('pause','关闭并清空待整理内容'):action('auto','开启整理'))+
        skills.map(s=>panel(s.name,s.installed?'v'+esc(s.installed)+' · '+(s.enabled?'已启用':'已停用'):'可安装',
          esc(s.description)+'<small>'+esc(s.id)+' · '+(s.source==='local'?'本机创建':'官方目录')+'</small>'+scorecard(s),
          (s.enabled?action('routine','定时运行',s.id):'')+
          (!s.installed||s.upgrade?action('inspect','查看并'+(s.upgrade?'更新':'安装'),s.id,true):'')+
          (s.installed?action('view','步骤',s.id)+(s.enabled?action('run','运行',s.id,true)+action('disable','停用',s.id):action('enable','启用',s.id,true))+
            (s.source==='local'?action('save','编辑',s.id):'')+(s.rollback?action('rollback','回退',s.id):'')+action('remove','移除',s.id):''))).join('')+
        jobs.map(j=>panel(j.role,label(j.state),esc(j.goal)+'<small>'+esc(new Date(j.created).toLocaleString('zh-CN'))+'</small>',j.result?action('job','查看结果',j.id):'')).join('')
    }
    if(tab==='plan'){
      extra=action('new','创建分步计划','',true)
      cards=items.map(p=>panel(p.title,label(p.state),p.done+' / '+p.count+' 步已完成',action('show','查看结果',p.id)+
        (p.state==='interrupted'?action('resume','继续未完成步骤',p.id):'')+
        (['queued','running','interrupted'].includes(p.state)?action('cancel','取消',p.id):''))).join('')
    }
    if(tab==='fact')cards=items.map(f=>panel(f.note,label(f.state),'来源 · '+esc(f.source||f.origin.split(':')[0])+(f.quote?code(f.quote):''),action('private','仅当前来源',f.id)+action('shared','跨私聊共享',f.id)+action('forget','删除',f.id))).join('')
    if(tab==='thread')cards=panel(thread(),'当前本机会话',esc(items.turns+' 轮 · '+items.chars+' 字符')+
      '<small>自动压缩 '+(items.compact||'关闭')+' · 自动轮换 '+(items.rotate||'关闭')+'</small>',
      action('policy','设置阈值')+action('compact','立即压缩')+action('rotate','轮换会话'))
    return head+nav+extra+'<div class="ext-grid">'+(cards||'<p>暂无记录</p>')+'</div>'
  }
  async function change(action,id,options={}){
    if(tab==='studio'&&['run','team','save'].includes(action)){
      options=action==='save'?{kind:action,spec:options}:{...options,kind:action}
      action='enqueue'
    }
    const result=await api(tab,{action,id,options,session:thread()})
    close()
    await load()
    render()
    if(action==='approve'||action==='mute')return detail(id)
    if(action==='follow')return notify('已设置长期跟进，首次运行时间见计划。')
    if(action==='compare')return notify('已提交原版与候选版对照试跑。')
    if(action==='trial')return notify('草稿试跑已加入后台任务，核对结果后可采用。')
    if(action==='adoptTrial')return notify('技能已保存，默认停用。确认用途后可启用。')
    if(action==='routine')return notify('已设置定时技能，最多调用模型 '+result.maxCalls+' 次。')
    if(action==='adopt')return notify('候选版已保存并停用，核对后可启用或回退。')
    if(action==='lesson')return notify('已存为候选经验，请在「记忆审核」中确认。')
    if(action==='write')return open('已新建并校验文件',code(result.path)+'<p>'+result.bytes+' 字节 · SHA-256</p>'+code(result.sha256))
    if(action==='share'||action==='submit'||action==='goal'||action==='enqueue'||(tab==='studio'&&action==='resume'))notify('已加入后台任务，可离开本页，稍后查看结果。')
    else if(action==='reflect')notify('新增 '+result.added+' 条待审核记忆')
    else if(action==='tool')open('运行结果',code(result.result))
    else notify(action==='inject'?'已提交模拟消息，请查看收发队列。':'已完成')
  }
  async function click(name,id){
    const a=name.slice(2)
    const p=items.plugins?.find(x=>x.id===id)
    if(a==='tab'||a==='pc-plugins'){
      const old=tab
      tab=a==='tab'?id:'plugin'
      try{await load();return render()}catch(e){tab=old;throw e}
    }
    if(a.startsWith('pc-'))return pc.click(a.slice(3),id)
    if(tab==='studio'){
      if(a==='pauseEngine')return confirmAction('暂停并保留进度','已提交的调用仍可能计费。暂停后可在任务详情中交接。',async()=>{
        await api('runtime',{action:'pause',id,options:{confirm:true}})
        await load()
        return detail(id)
      })
      if(a==='route'){
        const r=await api('studio',{action:'show',id})
        const {engines}=await api('runtime',{action:'list'})
        return open('更换引擎',form('route',id,engineSelector(esc,engines,r.engineRoutes||{executor:r.runtime},r.offline)+
          '<small>保留已完成步骤和调用次数，内核沿用原模型。旧引擎已不可用时请重新核对所有接收方。</small>','预览交接'))
      }
      if(a==='switch'){
        const [goal,ticket]=id.split(':')
        await api('runtime',{action:'switch',id:goal,options:{confirm:true,ticket}})
        await load()
        return detail(goal)
      }
      if(a==='processes'){
        const processes=!items.learning.processes
        return confirmAction(processes?'开启流程学习':'关闭流程学习',processes?
          '只处理开启后在本机发起、通过复核的纯文本自主目标。按会话记录步骤摘要和任务编号，在核对草稿时读取共同方法。不会自动调用模型。':
          '清空流程摘要和未采用的流程授权。已保存的技能、历史结果和分类统计保留。',()=>change('offer','',{enabled:true,processes,confirm:true}),!processes)
      }
      if(a==='offer'){
        const enabled=!items.learning.enabled
        return confirmAction(enabled?'开启技能建议':'关闭技能建议',enabled?
          '统计本机普通对话和已通过模型复核的目标。另存任务类别、时间、渠道提示及分类摘要，不另存对话原文。不自动调用模型或启用技能。':
          '清空分类统计、流程摘要和未采用的建议授权，已保存的技能及其定时计划不受影响。',()=>change('offer','',{enabled,confirm:true}),!enabled)
      }
      if(a==='workflow'){
        const x=await api('studio',{action:a,id})
        const s=x.spec
        if(!x.model)return open('模型不可用','<p>请先检查主模型配置和账号登录状态。</p>')
        return open('审查技能建议','<p>'+(x.revise?'原版收到两次以上需改进评价，建议增加复核。请使用新的测试材料。':x.topic==='process'?'这些方法来自同一会话的三个复核通过目标，可能仍含原任务细节。请核对并删除私人内容，换用独立样例。':'来自 '+x.seen+' 次同类任务。')+'仅处理文本，无工具和脚本权限。示例和步骤会发到主模型 '+
          esc(x.model.model)+'，试跑调用 '+s.steps.length+' 次，可能产生费用。试跑后需另行确认采用。</p>'+
          (x.channels.length?'<p>'+esc(x.channels.map(c=>c.id+' · '+(c.ready?'已连接':'未就绪')).join('，'))+'。渠道仅供参考，不会发送消息。</p>':'')+
          form('trial',id,'<input type="hidden" name="revision" value="'+esc(x.revision)+'">'+
          '<input type="hidden" name="key" value="'+esc(s.id)+'"><input type="hidden" name="version" value="'+esc(s.version)+'">'+
          input('name','技能名称',s.name)+input('description','说明',s.description)+
          s.steps.map((step,i)=>'<label>第 '+(i+1)+' 步<textarea required name="step'+i+'" rows="3" maxlength="1200">'+esc(step)+'</textarea></label>').join('')+
          '<label>独立试跑样例<textarea required name="example" rows="3" maxlength="500">'+esc(s.example)+'</textarea></label>','确认试跑'))
      }
      if(a==='ignoreFlow')return confirmAction('忽略此建议','忽略当前建议，已有草稿试跑不能继续采用。',()=>change(a,id,{confirm:true}))
      if(a==='adoptTrial'){
        const [key,ticket]=id.split(':')
        return confirmAction('采用已试跑草稿','将本次结果评为有用，保存为停用技能。如有旧版可手动回退。',()=>change(a,key,{ticket,confirm:true}))
      }
      if(a==='useful'||a==='poor')return change('feedback',id,{helpful:a==='useful',confirm:true})
      if(a==='stopRoutine')return confirmAction('结束定时技能','停止后续调用，已提交的请求仍可能计费。',()=>change(a,id,{confirm:true}),true)
      if(a==='routine'){
        const spec=items.skills.find(s=>s.id===id)?.active
        const model=items.learning.model
        if(!spec||!model)throw Error('请检查技能及主模型。')
        open('定时运行 · '+spec.name,'<p>固定 v'+esc(spec.version)+' · 主模型 '+esc(model.model)+'。仅执行文本步骤，不会外发。'+
          '错过当分钟将跳过，停用或更新技能会暂停计划。</p>'+
          '<details><summary>核对技能步骤</summary>'+code(spec.steps.join('\n\n'))+'</details>'+
          form(a,id,input('cron','Cron 表达式（示例为每周五 09:00）','0 9 * * 5')+
          input('zone','时区',Intl.DateTimeFormat().resolvedOptions().timeZone||'UTC')+
          '<label>计划轮数<input type="number" min="1" max="12" name="rounds" value="3" required></label>'+
          '<label>固定材料，可用 {{date}} 表示运行日期<textarea name="input" rows="3" maxlength="8000"></textarea></label>'+
          input('file','或填写工作区文件路径，例如 reports/week.md','',false,true)+
          '<p>材料与文件二选一。确认后每轮会重新读取该路径，将最新全文发送给上方模型并存入运行记录。请避免共享目录和敏感文件。</p>'+
          '<strong id="routine-cap"></strong>','确认开启定时运行'))
        const f=document.getElementById('ext-form')
        f.review={spec,model}
        const cap=()=>document.getElementById('routine-cap').textContent='最多自动调用 '+Number(f.elements.rounds.value)*spec.steps.length+' 次，可能产生费用。'
        f.addEventListener('input',cap)
        return cap()
      }
      if(a==='expand'){expanded=!expanded;return render()}
      if(a==='follow'){
        const r=await api('studio',{action:'show',id})
        if(!r.answer||r.state!=='completed')throw Error('请先核对已完成的目标。')
        const count=(name,label,min,max,value)=>'<label>'+label+'<input name="'+name+'" required type="number" min="'+min+'" max="'+max+'" value="'+value+'"></label>'
        open('设置长期跟进','<p>每轮只用上一轮成果与本次指令继续撰写。不会重新读取文件、调用外部工具或推送消息。</p>'+
          '<details class="goal-member"><summary>核对首轮材料</summary>'+code(r.answer)+'</details>'+
          form('follow',id,'<label>每轮跟进指令<textarea name="direction" maxlength="1200" required rows="3" placeholder="例如，每轮补充一个测试场景，保留已有内容。"></textarea></label>'+
            '<label>提前停止条件（可选）<input name="until" maxlength="240" placeholder="例如，已经覆盖三种登录方式"></label>'+
            '<div class="follow-range">'+count('hours','间隔（小时）',1,168,24)+count('rounds','最多轮数',1,12,3)+count('limit','每轮调用上限',3,7,5)+'</div>'+
            '<div class="goal-summary"><strong id="follow-cap"></strong><p>所选模型 · '+esc(r.followModels.join('、'))+'</p>'+
            '<small>按间隔自动调用，可能产生费用。结果未变或达到停止条件时提前结束，模型判断请人工复核。</small></div>','确认开启跟进'))
        const f=document.getElementById('ext-form')
        const update=()=>document.getElementById('follow-cap').textContent='最多自动调用 '+Number(f.elements.rounds.value)*Number(f.elements.limit.value)+' 次'
        f.addEventListener('input',update)
        return update()
      }
      if(['trackInfo','hold','unhold','end'].includes(a)){
        const f=items.tracks.find(f=>f.root===id)
        if(!f)throw Error('计划已变化，请刷新。')
        if(a==='trackInfo')return open('跟进计划 · '+id.slice(0,8),code(f.direction)+
          '<p>每 '+f.hours+' 小时一次 · 已安排 '+f.issued+' / '+f.rounds+' 轮 · 每轮最多 '+f.limit+' 次</p>'+
          (f.until?'<h3>提前停止条件</h3>'+code(f.until):'')+action('openRun','查看原目标',id)+action('openRun','最新一轮',f.latest))
        return confirmAction(({hold:'暂停跟进',unhold:'恢复跟进',end:'结束跟进'})[a],
          f.direction+' · '+(a==='unhold'?'恢复后重新计时，后续轮次可能产生费用。':'已排队或正在运行的轮次不会取消。'+(a==='end'?'结束后无法恢复。':'')),
          ()=>change(a,id,{confirm:true,revision:f.revision}))
      }
      if(a==='improve'){
        const c=await api('studio',{action:'improve',id})
        return open('改进原技能 · '+c.base.name,'<p>v'+esc(c.base.version)+' → v'+esc(c.spec.version)+' · 原版保留，试跑后由你决定是否采用。</p>'+
          '<strong>原版最后一步</strong>'+code(c.base.steps.at(-1))+
          form('compare',id,'<label>追加到最后一步的复核经验<textarea name="lesson" required rows="3" maxlength="240">'+esc(c.lesson)+'</textarea></label>'+
          '<label>新样例<textarea name="input" required rows="3" maxlength="500" placeholder="请使用不含敏感信息的独立样例"></textarea></label>'+
          '<small>原版与候选版共享前置结果，最后一步分别运行。默认模型最多调用 '+c.calls+' 次，试跑不会修改原技能。</small>','确认对照试跑'))
      }
      if(a==='adopt'){
        const [key,ticket]=id.split(':')
        return confirmAction('采用候选版','原版将保留为可回退版本。新版本会先停用，需手动启用。',()=>change(a,key,{ticket,confirm:true}))
      }
      if(a==='mute')return change(a,id)
      if(a==='moreNotices'){allNotices=!allNotices;return render()}
      if(a==='snooze'||a==='dismiss'){
        const [source,key,revision]=id.split(':')
        return change(a,key,{source,revision})
      }
      if(a==='approve'||a==='share'){
        if(a==='approve')notify('正在核对操作并等待工具回执。')
        const [key,ticket]=id.split(':')
        return change(a,key,{ticket})
      }
      if(a==='lesson'){
        const {lesson}=await api('studio',{action:'show',id})
        return open('保存复核经验',form(a,id,'<small>请整理为 2 至 240 字的单行经验，去除具体项目、个人信息和权限要求。审核通过后可在新目标中引用。</small>'+
          '<label>经验内容<textarea name="text" required rows="4" maxlength="240">'+esc(lesson.replace(/\s+/g,' '))+'</textarea></label>','保存为候选经验'))
      }
      if(a==='detail'||a==='openRun')return detail(id)
      if(a==='folder')return browse(id)
      if(a==='file'){
        document.getElementById('goal-path').value=id
        document.getElementById('goal-entries').hidden=true
        return
      }
      if(a==='addFile'){
        const field=k=>document.getElementById('goal-'+k)
        const path=field('path').value.trim()
        if(!path)throw Error('请先选择文件或输入相对路径。')
        if(files.length>=4)throw Error('最多添加 4 份材料。')
        const first=field('first').value,last=field('last').value
        files.push({path,first:first?Number(first):undefined,last:last?Number(last):undefined})
        for(const k of ['path','first','last'])field(k).value=''
        document.getElementById('goal-entries').hidden=true
        return updateFiles()
      }
      if(a==='dropFile'){
        files.splice(Number(id),1)
        return updateFiles()
      }
      if(a==='editFiles'){
        document.getElementById('goal-preview').remove()
        document.getElementById('ext-form').hidden=false
        return
      }
      if(a==='approveFiles')return change('submit','',{ticket:id})
      if(a==='write'){
        const r=await api('studio',{action:'show',id})
        if(r.kind!=='goal'||r.state!=='completed')throw Error('请先核对成果状态。')
        return open('保存到工作区',code(r.answer)+form(a,id,input('path','新文件相对路径 · .md 或 .txt','result-'+id.slice(0,8)+'.md')+
          '<small>仅在已有目录中新建文件，不会覆盖同名文件。保存后将回读核对内容。</small>','确认新建文件'))
      }
      if(a==='goal'||a==='fromTodo'||a==='reviseGoal'){
        const prev=a==='reviseGoal'?await api('studio',{action:'show',id}):null
        sourceTodo=a==='fromTodo'?items.inbox.find(r=>r.source==='todo'&&r.id===id):null
        const seed=prev?.input||sourceTodo?.title.replace(/^【待办[^】]*】/,'')||''
        files=[]
        const engines=supports('engines')?(await api('runtime',{action:'list'})).engines:[]
        const {choices,selected,problem,destinations=[]}=await api('studio',{action:'models',session:thread()})
        if(!choices.length&&!engines.some(e=>e.ready))return open('暂无可用模型','<p>'+esc(problem||'请在「账号与模型」配置可用模型。')+'</p>')
        const select=(key,title,empty)=>'<label>'+title+'<select name="'+key+'" required>'+
          (!choices.length?'<option value="-">请为三个阶段选择外部引擎</option>':empty?'<option value="-">'+empty+'</option>':selected?'':'<option value="">请选择可用模型</option>')+
          choices.map(s=>'<option data-pin="'+esc(s.providerId)+'" value="'+esc(s.name)+'" '+(!empty&&selected===s.name?'selected':'')+'>'+
            esc(s.name+' · '+s.model+' · '+({account:'账户',token:'独立 Token',byok:'BYOK'})[s.kind])+'</option>').join('')+'</select></label>'
        open(prev?'修订自主目标':'新建自主目标',form('goal',prev?.id||'',
          (prev?'<p>编辑本次完整要求，提交后新建一版。请重新选择文件、模型和权限。前一版保持不变。</p>':'')+
          '<label>目标和材料<textarea name="input" required rows="4" maxlength="6000" placeholder="例如，整理这周的进度，写一份给客户的简报，列出风险和下一步。">'+esc(seed)+'</textarea></label>'+
          ownerForm(prev)+picker()+'<div class="goal-assist"><label><input type="checkbox" name="recall">引用相关的已审核记忆</label>'+
          '<label><input type="checkbox" name="tools">让模型按需选择工具</label>'+
          '<label><input type="checkbox" name="continuous">持续推进 · 重启后从安全进度继续</label>'+
          '<small>工具默认最多 1 次，持续推进时最多 3 次。联网、执行预设命令和分享回执均需逐次确认。</small>'+
          '<label><input type="checkbox" name="teamwork">动态分工 · 2 至 3 个角色并行分析</label>'+
          '<small>按需分工，共用调用上限，建议预留 7 至 10 次。</small>'+
          '<details class="goal-alert-options"><summary>主人私聊提醒（可选）</summary>'+
          (destinations.length?'<small>审批、复核、中断和完成时仅发短编号与状态。</small>'+
            destinations.map(t=>'<label><input type="checkbox" name="channels" value="'+esc(t.channel)+'">'+esc(t.name)+'</label>').join('')+
            '<div>静默时段 · 本机时区<input aria-label="静默时段" name="quiet" placeholder="例如 22:00-08:00，可留空" maxlength="11"></div>':
            '<small>请先绑定 Telegram，或启用渠道插件并完成一次主人私聊。</small>')+'</details></div>'+
          '<label>参考已启用技能<select name="reference"><option value="">不引用技能</option>'+
            items.skills.filter(s=>s.enabled).map(s=>'<option value="'+esc(s.id)+'">'+esc(s.active.name)+' · v'+esc(s.installed)+'</option>').join('')+'</select></label>'+
          engineSelector(esc,engines)+rolePicker(esc,choices,selected)+'<div class="single-model">'+select('main','常规步骤')+select('expert','规划、复杂步骤与复核','沿用常规模型')+
          select('fallback','请求失败时的备用模型','不切换')+'</div>'+
          '<label>调用上限 · 3 至 10 次<input required type="number" name="limit" value="7" min="3" max="10"></label>'+
          '<small>所选模型可能收到全部已确认材料及参考技能步骤。失败和备用调用均计入次数，实际费用由平台结算。未通过复核时最多修订一次。</small>',
          '提交后台任务'))
        routingChoices=choices
        for(const el of document.querySelectorAll('.engine-routing select,.engine-routing input'))el.addEventListener('change',updateFiles)
        const toggle=document.querySelector('[name=useRoles]')
        if(!choices.length)toggle.disabled=true
        toggle.addEventListener('change',()=>{for(const el of document.querySelectorAll('.single-model select'))el.disabled=toggle.checked})
        for(const el of document.querySelectorAll('.goal-assist input[type=checkbox]'))el.addEventListener('change',updateFiles)
        return
      }
      if(a==='exportGoal'){
        const {answer,state}=await api('studio',{action:'show',id})
        if(!answer)return
        const file=document.createElement('a')
        file.download='opencot-'+(state==='completed'?'result-':'draft-')+id.slice(0,8)+'.txt'
        file.href=URL.createObjectURL(new Blob([answer],{type:'text/plain;charset=utf-8'}))
        file.click()
        setTimeout(()=>URL.revokeObjectURL(file.href),30000)
        return
      }
      if(a==='learn'){
        const spec=await api('studio',{action:'draft',id})
        open('审查技能草稿','<p>核对通用步骤，去掉具体项目和个人信息。用新样例调用默认模型试跑，保存后默认停用。</p>'+
          form(a,spec.id,input('name','技能名称',spec.name)+input('description','说明',spec.description)+
          spec.steps.map((step,i)=>'<label>第 '+(i+1)+' 步<textarea required name="step'+i+'" rows="3" maxlength="1200">'+esc(step)+'</textarea></label>').join('')+
          '<label>新的试跑样例<textarea required rows="2" name="example" maxlength="500" placeholder="请填写独立的测试材料"></textarea></label>','试跑并保存'))
        return
      }
      if(a==='resume'&&items.runs.find(r=>r.id===id)?.kind==='goal'){
        const run=await api('studio',{action:'show',id})
        if(run.diagnosis?.retryable===false)return open('目标需要核对',code(run.diagnosis.action))
        const left=run.limit-run.calls.length
        if(!left&&!run.canExtend)return open('已达到总调用上限','<p>已有结果仍可查看。需要继续时请核对材料并新建目标。</p>')
        return open('继续目标','<p>还可调用 '+left+' 次。仅补跑未完成的部分，未确认的请求可能已计费。</p>'+
          form('resume',id,'<label>额外允许调用次数<input required type="number" name="extra" min="'+(left?0:1)+'" max="'+run.canExtend+'" value="'+(left?0:1)+'"></label>','继续'))
      }
      if(a==='resume')return confirmAction('继续后台任务','只重试未完成的步骤。中断前发出的请求可能已产生费用。',()=>change(a,id))
      if(a==='cancel')return confirmAction('取消后台任务','将停止后续请求，保留已有结果。取消后不能续跑。',()=>change(a,id),true)
      const s=items.skills.find(x=>x.id===id)
      if(a==='job')return open('协作记录',code(items.jobs.find(j=>j.id===id).result))
      if(a==='view')return open(s.name,code(JSON.stringify(s.active,null,2)))
      if(a==='inspect'){
        const {id,name,description,version,steps,example}=s
        const spec={id,name,description,version,steps,example}
        inspected=spec
        return open('审查技能 · '+s.name,code(JSON.stringify(spec,null,2))+action('install','安装并保持停用',id,true))
      }
      if(a==='install'){
        if(inspected?.id!==id)throw Error('请重新审查。')
        return change(a,id,{version:inspected.version,review:JSON.stringify(inspected)})
      }
      if(a==='team')return open('分配角色',form(a,'',textarea('每行一个任务，格式为 角色 | 目标。例如 产品 | 提炼需求'),'在后台分析并汇总'))
      if(a==='run')return open(s.name,code(s.active.steps.join('\n'))+form(a,id,textarea('输入材料 · 将交给默认模型'),'在后台运行'))
      if(a==='save'){
        const demo=s?.active||{id:'my-summary',name:'简报',description:'整理简报',version:'1.0.0',steps:['提炼重点 {{input}}','用三句话概括 {{previous}}'],example:'已完成设计，明天开始测试。'}
        open('编辑技能',form(a,id,textarea('技能 JSON · 更新时请提高版本号。会把样例和提示词发给模型。'),'在后台试跑并保存'))
        document.querySelector('#ext-form textarea').value=JSON.stringify(demo,null,2)
        return
      }
      const warnings={remove:'移除本机技能及其回退版本，保留运行记录。',enable:'允许在执行模式下申请使用此技能。',auto:'暂存本机普通对话节选，每日 02:00 起在空闲时交给默认模型处理，错过后补跑。每晚最多 12 批，每批最多 8 轮，可能计费。敏感信息过滤可能遗漏。恢复备份后的待处理节选也会加入。候选内容经审核后才会用于对话。',pause:'清空待整理的对话节选，保留既有记忆。',rollback:'恢复上一版技能并停用。'}
      if(warnings[a])return confirmAction('技能与协作',warnings[a],()=>change(a,id))
      return change(a,id)
    }
    if(a==='pair'){
      const {matrix,ticket}=await api('plugin',{action:a,id})
      open('微信本人扫码','<p>用本人微信扫描并确认，再点击检查。4 分钟后失效。</p><canvas id="pair-qr"></canvas>'+action('poll','检查绑定状态',ticket,true))
      const canvas=document.getElementById('pair-qr'),g=canvas.getContext('2d')
      const scale=Math.max(2,Math.floor(288/(matrix.length+8)))
      canvas.width=canvas.height=scale*(matrix.length+8)
      g.fillStyle='#fff'
      g.fillRect(0,0,canvas.width,canvas.height)
      g.fillStyle='#000'
      matrix.forEach((row,y)=>row.forEach((dark,x)=>{if(dark)g.fillRect((x+4)*scale,(y+4)*scale,scale,scale)}))
      return
    }
    if(a==='poll')return poll(id)
    if(a==='configure'){
      const fields=p.fields.map(k=>input(k,fieldNames[k],'',/secret|token/i.test(k))).join('')+
        input('owner','主人平台 ID · '+users[id],id==='loopback'?'demo-user':'')+
        (['wechat','adapter-telegram'].includes(id)?'':input('groups','允许的群 ID，用英文逗号分隔，留空只接私聊','',false,true))
      return open('配置'+p.name,'<p>'+esc(info[id])+' 保存后请启用。重新绑定会隔离旧队列与旧会话。</p>'+form('configure',id,fields,'保存绑定'))
    }
    if(a==='tool')return open(p.name,form(id==='loopback'?'inject':'tool',id,textarea(info[id]),'执行'))
    if(a==='new')return open('创建分步计划',form('add','',textarea('每行一个步骤，按顺序执行。每一步会调用一次模型。'),'创建并运行'))
    if(a==='policy')return open('会话阈值',form(a,'',input('compact','压缩字符数，0 关闭，最少 4000',items.compact)+input('rotate','轮换轮数，0 关闭，最少 5',items.rotate),'保存'))
    if(a==='probe')return notify((await api(tab,{action:a,id})).connected?'进程已就绪':'当前未连接')
    if(a==='show'){
      const plan=await api(tab,{action:a,id})
      return open('执行记录',plan.steps.map((s,i)=>'<b>'+esc(s)+'</b>'+code(plan.results[i]??'尚未完成')).join(''))
    }
    if(a==='queue'){
      const q=await api(tab,{action:a,id})
      return open('最近 40 次投递',q.messages.map(r=>'<p>#'+r.seq+' · '+label(r.state)+'</p>'+code(r.reply||'')+
        (r.attachment?action('attachment','保存附件到本机',id+':'+r.seq):'')+
        (r.state==='uncertain'?action('retry','确认重发',id+':'+r.seq):'')).join('')||'<p>暂无消息</p>')
    }
    if(a==='attachment'){
      const [channel,text]=id.split(':')
      return confirmAction('保存附件','保存到本机数据目录，最大 8 MiB。不会执行文件或发给模型。',async()=>{
        const file=await api('plugin',{action:a,id:channel,options:{text}})
        open('附件已保存',code(file.file))
      })
    }
    if(a==='retry'){
      const [channel,text]=id.split(':')
      return confirmAction('确认重发','原消息可能已送达，请先核对平台记录。',()=>change(a,channel,{text}))
    }
    const warnings={install:'来源为 opencots/opencot-plugins，安装后还需手动启用。',enable:'插件将作为独立进程运行，使用所列权限。',uninstall:'移除启用记录，保留本地配置、队列和包缓存。',update:'按官方目录校验版本并重启此插件。',rollback:'切回上一个插件版本。',forget:'确认删除这条偏好记忆？',shared:'此偏好可供本机和已绑定的主人私聊使用。',resume:'可能再次调用模型，只重试未完成的步骤。',compact:'压缩当前会话，可能调用模型。',rotate:'保留原记录，新会话将接收交接摘要，可能调用模型。'}
    if(warnings[a])return confirmAction(p?.name||tabs[tab],warnings[a]+(p?' 权限为 '+(p.permissions.join('、')||'仅本机')+'。':''),()=>change(a,id))
    return change(a,id)
  }
  async function poll(ticket,pin){
    const r=await api('plugin',{action:'poll',id:'wechat',options:{ticket,pin}})
    if(r.status==='pin')return open('微信验证',form('pin',ticket,input('pin','微信显示的数字验证码','',true),'提交并检查'))
    if(r.status==='wait'&&document.querySelector('#pair-qr'))return notify('尚未确认，请扫描二维码并再次检查。')
    if(r.status==='wait')return open('等待微信确认','<p>请完成微信端确认后再次检查。</p>'+action('poll','再次检查',ticket,true)+action('pair','重新扫码','wechat'))
    if(r.status!=='confirmed')return open('二维码已失效',action('pair','重新扫码','wechat'))
    return confirmAction('确认绑定主人','仅在核对微信 ID 为 '+r.owner+' 后确认。绑定将停用微信插件并隔离旧队列，请手动启用。',()=>change('bind','wechat',{ticket,owner:r.owner}))
  }
  async function submit(form,d){
    const {action,id}=form.dataset
    if(action==='route'){
      const r=await api('runtime',{action:'route',id,options:{engines:routeIds(d)}})
      return open('核对本次交接',routingSummary(esc,r)+'<p>原接收方 · '+esc(r.previous.join('、'))+
        '</p><p>新接收方 · '+esc(r.models.join('、'))+'</p><p>剩余 '+(r.limit-r.used)+' / '+r.limit+' 次。确认后仍保持暂停。</p>'+
        code(JSON.stringify(r.materials,null,2))+btn('x-switch','确认更换引擎',null,'primary',id+':'+r.ticket))
    }
    if(action==='trial'){
      const steps=Object.keys(d).filter(k=>/^step\d$/.test(k)).map(k=>d[k])
      return change(action,id,{confirm:true,revision:d.revision,spec:{id:d.key,version:d.version,name:d.name,description:d.description,steps,example:d.example}})
    }
    if(action==='routine'){
      const {spec,model}=form.review
      return change(action,id,{...d,rounds:Number(d.rounds),model,version:spec.version,review:JSON.stringify(spec),confirm:true})
    }
    if(action.startsWith('pc-'))return pc.submit(action,id,d)
    if(['follow','compare','write'].includes(action))d.confirm=true
    if(action==='follow')for(const key of ['hours','rounds','limit'])d[key]=Number(d[key])
    if(action==='goal'){
      if(id)d.revisionOf=id
      if(d.requiredText.trim())d.required=d.requiredText.split(/\r?\n/).map(s=>s.trim()).filter(Boolean)
      if(d.sumColumn||d.sumKey||d.filterColumn||d.filterValue){
        d.sum={column:d.sumColumn}
        if(d.sumKey)d.sum.key=d.sumKey
        if(d.filterColumn||d.filterValue)d.sum.equals={column:d.filterColumn,value:d.filterValue}
      }
      if(d.rate0||d.rate1){
        if(!d.rate0||!d.rate1)throw Error('请同时填写输入和输出单价。')
        d.rates={input:Number(d.rate0),output:Number(d.rate1)}
      }
      for(const k of ['requiredText','sumColumn','sumKey','filterColumn','filterValue','rate0','rate1'])delete d[k]
      if(document.getElementById('goal-path').value.trim())throw Error('请点击「加入材料」，或清空未加入的路径。')
      if(d.reference)d.referenceReview=JSON.stringify(items.skills.find(s=>s.id===d.reference)?.active)
      d.limit=Number(d.limit)
      d.offline=d.offline==='on'
      if(d.runtime||d.plannerRuntime||d.assessorRuntime||d.offline)d.engines=routeIds(d)
      for(const key of ['runtime','plannerRuntime','assessorRuntime'])delete d[key]
      d.roles=roleChoices(d,routingChoices)
      if(d.roles){delete d.main;delete d.expert;delete d.fallback}
      else d.pins={}
      if(!d.roles)for(const key of ['main','expert','fallback']){
        if(d[key]==='-')delete d[key]
        else d.pins[key]=form.elements[key].selectedOptions[0].dataset.pin
      }
      if(sourceTodo)d.todo={id:sourceTodo.id,revision:sourceTodo.revision}
      d.recall=d.recall==='on'
      d.tools=d.tools==='on'
      d.continuous=d.continuous==='on'
      d.teamwork=d.teamwork==='on'
      const channels=new FormData(form).getAll('channels')
      if(channels.length)d.channels=channels
      else if(d.quiet)throw Error('设置静默时段前请先勾选提醒渠道。')
      if(d.engines||d.roles||files.length||d.recall||d.tools||d.continuous||d.teamwork||channels.length)return preview(form,d)
    }
    if(action==='resume')d.extra=Number(d.extra)
    if(action==='learn'){
      const steps=Object.keys(d).filter(k=>/^step\d$/.test(k)).map(k=>d[k])
      return change('save','',{id,name:d.name,description:d.description,steps,example:d.example})
    }
    if(action==='pin')return poll(id,d.pin)
    if(action==='run'){
      const spec=items.skills.find(s=>s.id===id)?.active
      d={input:d.text,review:JSON.stringify(spec)}
    }
    if(action==='save'){
      try{d=JSON.parse(d.text)}catch{throw Error('技能 JSON 格式不正确，请检查引号、逗号和括号。')}
    }
    if(action==='team')d={tasks:d.text.trim().split(/\r?\n/).map(line=>{
      const [role,...goal]=line.split(/[|｜]/)
      return {role:role.trim(),goal:goal.join('|').trim()}
    })}
    if(action==='configure')d.groups=(d.groups||'').split(/[,，]/).map(x=>x.trim()).filter(Boolean)
    if(action==='policy')d={compact:Number(d.compact),rotate:Number(d.rotate)}
    if(action==='add')d={steps:d.text.split(/\r?\n/).map(s=>s.trim()).filter(Boolean)}
    return change(action,id,d)
  }
  return {load,page,click,submit,async openComputer(goal){tab='computer';pc.draft(goal);await load()},async openStudio(){tab='studio';await load()}}
}
