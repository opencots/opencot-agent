// SPDX-License-Identifier: MIT
export function extensions({api,esc,btn,heading,open,confirmAction,notify,render,thread,ready,offline,bound,close}){
  const tabs={plugin:'渠道和工具',studio:'技能与协作',plan:'分步计划',fact:'记忆审核',thread:'会话管理'}
  const titles={available:'可安装',disabled:'已停用',offline:'离线重连中',ready:'运行中',starting:'连接中',blocked:'需要重新配置',
    queued:'等待运行',running:'正在执行',completed:'已完成',cancelled:'已取消',cancelling:'取消中',interrupted:'已中断',
    superseded:'已被更新',review:'待审核',shared:'跨私聊共享',private:'仅当前来源',sent:'已送达',uncertain:'待复核',reply:'等待发送',sending:'发送中'}
  const fieldNames={appId:'App ID',appSecret:'App Secret',clientId:'Client ID',clientSecret:'Client Secret',secret:'Secret',botId:'Bot ID',token:'iLink Bot Token'}
  const users={loopback:'demo-user',feishu:'Open ID',wecom:'User ID',wechat:'iLink User ID',dingtalk:'Staff ID 或 senderId'}
  const info={loopback:'无需平台账号，发送模拟消息，验证完整的队列和回复流程。',feishu:'在飞书开放平台启用机器人和长连接，订阅 im.message.receive_v1。',wecom:'使用企业微信智能机器人的长连接凭据。',dingtalk:'开启企业内部应用机器人的 Stream 模式。',wechat:'使用已绑定微信账号的 iLink 凭据。',tools:'输入 count、json 或 sha256 和空格，再输入待处理的文本。',browser:'读取公开 HTTPS 网页。执行模式支持同站点交互、表单、文件和截图。',search:'输入关键词，查询 Wikipedia 和 GitHub。'}
  let tab='plugin',items=[],inspected
  const action=(a,label,id='',primary=false)=>btn('x-'+a,label,null,primary?'primary':'',id)
  const label=s=>esc(titles[s]||s)
  const panel=(title,sub,body,actions)=>`<section class="panel ext-item"><div class="panel-top"><h2>${esc(title)}</h2><small>${sub}</small></div><div class="ext-copy">${body}</div><div class="row">${actions}</div></section>`
  const form=(name,id,fields,submit)=>`<form id="ext-form" data-action="${name}" data-id="${esc(id)}" autocomplete="off">${fields}<div class="dialog-actions"><button class="btn primary">${submit}</button></div></form>`
  const input=(name,title,value='',secret=false,optional=false)=>`<label>${esc(title)}<input name="${name}" value="${esc(value)}" ${optional?'':'required'} maxlength="512" type="${secret?'password':'text'}" autocomplete="off"></label>`
  const textarea=title=>`<label>${esc(title)}<textarea required name="text" rows="5" maxlength="8000"></textarea></label>`
  const code=s=>'<pre class="ext-output">'+esc(s)+'</pre>'
  async function load(){
    if(!ready())return
    items=await api(tab,{action:tab==='thread'?'status':'list',session:thread()})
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
      if(active&&(!channel||p.id==='loopback'))buttons.push(action('tool',channel?'模拟消息':'运行',p.id,true))
      if(p.installed!==p.version)buttons.push(action('update','更新到 '+p.version,p.id))
      if(p.rollback)buttons.push(action('rollback','回退',p.id))
      buttons.push(action('uninstall','卸载',p.id))
    }
    const status=p.installed?'v'+esc(p.installed)+' · '+label(p.state):label(p.state)
    return panel(p.name,status,esc(info[p.id])+'<small>'+esc(p.permissions.join(' · ')||'仅本机')+
      (p.pending?' · 待处理 '+p.pending:'')+(p.review?' · 待复核 '+p.review:'')+'</small>',buttons.join(''))
  }
  function page(){
    const head=heading('插件与渠道','仅本机主人可操作。新平台适配器为预览版，启用后请用真实私聊验证收发。',tab==='plugin'?action('refresh','同步 GitHub 目录'):'')
    if(!ready())return head+offline()
    const nav='<div class="row ext-tabs">'+Object.entries(tabs).map(([k,v])=>action('tab',v,k,k===tab)).join('')+'</div>'
    let cards='',extra=''
    if(tab==='plugin')cards=(items.plugins||[]).map(pluginCard).join('')+
      panel('Telegram',bound()?'内置 · 已绑定':'内置 · 待绑定','保留已有主人私聊、远程审批和任务推送。请用本机命令行管理绑定。','<code>telegram queue</code>')
    if(tab==='studio'&&items.memory){
      const {memory,skills,jobs}=items
      cards=panel('多角色协作','2 至 4 个角色','独立会话并行分析，再汇总结果。每个角色和汇总会各调用一次模型。',action('team','拆分任务','',true))+
        panel('创建技能','最多 5 步','编辑提示词和样例。逐步试跑通过后保存，默认停用。每步调用一次模型。',action('save','编辑并试跑'))+
        panel('整理本机对话',memory.processing?'整理中':memory.enabled?'已开启':'已关闭','待整理 '+memory.pending+' 轮。候选项目事实、决策和纠正可在「记忆审核」核对。',memory.enabled?action('reflect','立即整理')+action('pause','关闭并清空待整理内容'):action('auto','开启整理'))+
        skills.map(s=>panel(s.name,s.installed?'v'+esc(s.installed)+' · '+(s.enabled?'已启用':'已停用'):'可安装',
          esc(s.description)+'<small>'+esc(s.id)+' · '+(s.source==='local'?'本机创建':'官方目录')+'</small>',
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
    const result=await api(tab,{action,id,options,session:thread()})
    close()
    await load()
    render()
    if(tab==='studio'&&['run','save','team'].includes(action))open(action==='save'?'已保存，等待启用':result.partial?'部分完成':'运行结果',code(result.summary||result.result||result.trial))
    else if(action==='reflect')notify('新增 '+result.added+' 条待审核记忆')
    else if(action==='tool')open('运行结果',code(result.result))
    else notify(action==='inject'?'已提交模拟消息，请查看收发队列。':'已完成')
  }
  async function click(name,id){
    const a=name.slice(2)
    const p=items.plugins?.find(x=>x.id===id)
    if(a==='tab'){tab=id;await load();return render()}
    if(tab==='studio'){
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
      if(a==='team')return open('分配角色',form(a,'',textarea('每行一个任务，格式为 角色 | 目标。例如 产品 | 提炼需求'),'并行分析并汇总'))
      if(a==='run')return open(s.name,code(s.active.steps.join('\n'))+form(a,id,textarea('输入材料 · 将交给当前模型'),'运行'))
      if(a==='save'){
        const demo=s?.active||{id:'my-summary',name:'简报',description:'整理简报',version:'1.0.0',steps:['提炼重点 {{input}}','用三句话概括 {{previous}}'],example:'已完成设计，明天开始测试。'}
        open('编辑技能',form(a,id,textarea('技能 JSON · 更新时请提高版本号。会把样例和提示词发给模型。'),'试跑并保存'))
        document.querySelector('#ext-form textarea').value=JSON.stringify(demo,null,2)
        return
      }
      const warnings={remove:'移除本机技能及其回退版本，保留运行记录。',enable:'允许在执行模式下申请使用此技能。',auto:'将本机普通对话节选暂存在数据目录。累计 4 轮后，空闲时最多每小时发送一批给默认模型，可能产生费用。敏感信息过滤可能遗漏。候选内容经审核后才会用于对话。',pause:'清空待整理的对话节选，保留既有记忆。',rollback:'恢复上一版技能并停用。'}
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
        (id==='wechat'?'':input('groups','允许的群 ID，用英文逗号分隔，留空只接私聊','',false,true))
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
    if(action==='pin')return poll(id,d.pin)
    if(action==='run')d={input:d.text}
    if(action==='save')d=JSON.parse(d.text)
    if(action==='team')d={tasks:d.text.trim().split(/\r?\n/).map(line=>{
      const [role,...goal]=line.split(/[|｜]/)
      return {role:role.trim(),goal:goal.join('|').trim()}
    })}
    if(action==='configure')d.groups=(d.groups||'').split(/[,，]/).map(x=>x.trim()).filter(Boolean)
    if(action==='policy')d={compact:Number(d.compact),rotate:Number(d.rotate)}
    if(action==='add')d={steps:d.text.split(/\r?\n/).map(s=>s.trim()).filter(Boolean)}
    return change(action,id,d)
  }
  return {load,page,click,submit}
}
