// SPDX-License-Identifier: MIT
export function projectPanel({call,b,btn,row,section,pre,form,esc,open,dateTime,label,finish,confirmAction}){
  let list=[],jobs=[],selected
  const action=(op,id,options={})=>call('project',id,{op,confirm:!['list','show'].includes(op),...options})
  const button=(op,title,id,primary)=>b('pr-'+op,title,id,primary)
  const box=(name,title,checked=false)=>'<label class="row"><input type="checkbox" name="'+name+'"'+(checked?' checked':'')+'>'+esc(title)+'</label>'
  const input=(op,fields,title)=>form('pr-'+op,fields,title)
  const option=(id,text)=>'<option value="'+esc(id)+'">'+esc(text)+'</option>'
  async function load(items){
    list=(await action('list')).projects
    jobs=items
  }
  function page(){
    return section('项目接力 · '+list.length,list.map(p=>row(p.name,
      [p.needsReview?'有决定待核对':'',p.phase==='sleep'?'休眠中':'活动中',p.items.length+' 个任务',dateTime(p.latest)].filter(Boolean).join(' · '),button('show','项目详情',p.id))).join(''),
      '把分步计划和任务汇总到项目。只有指定的主人私聊可以查询你选择共享的进度。',button('create','新建项目',null,true))
  }
  function memoryPanel(p){
    const {source,pending,active,history}=p.memory
    const value=d=>d.subject+' = '+d.value
    const provenance=d=>[d.origin,dateTime(d.at),d.quote?'原文「'+d.quote+'」':'',d.pointer?'运行 '+d.pointer.slice(0,12):'','版 '+d.id.slice(0,8),d.prior?'替代 '+d.prior.slice(0,8):'','来源 '+d.ref.slice(0,12)].filter(Boolean).join(' · ')
    const candidates=pending.map(d=>{
      const previous=active.find(x=>x.id===d.current)
      const reason=d.conflict?'已有版本发生变化，请忽略后手工更正。':previous?'将替代 '+value(previous):'待确认'
      return row(value(d),reason+' · '+provenance(d),
        (!d.conflict?button('accept','确认采用',d.id,true):'')+button('dismiss','忽略',d.id))
    }).join('')
    return '<h3>项目决定</h3>'+
      row(source?'来源 · '+source.session:'未开启本机会话采集',source?'至 '+dateTime(source.expires)+' · 发送“项目决定 主题=内容”':'只收录指定会话的新声明，需在此确认。',
        button('source','选择来源',p.id)+button('decide','新增决定',null,true))+
      (candidates?'<h4>待确认 · '+pending.length+'</h4>'+candidates:'')+
      active.map(d=>row(value(d),provenance(d),button('decide','更正',d.id)+button('withdraw','撤回',d.id))).join('')+
      (history.length?'<details><summary>最近变更 · '+history.length+'</summary>'+history.map(d=>row(value(d),(d.state==='replaced'?'已替代':'已撤回')+' · '+dateTime(d.changed)+' · '+provenance(d))).join('')+'</details>':'')
  }
  function details(p){
    const sleeping=p.phase==='sleep'
    const controls=button('note','编辑记忆',p.id)+button('link','关联任务',p.id)+
      (!sleeping?button('schedule','安排计划',p.id,true):'')+button('grant','私聊授权',p.id)+
      (sleeping?button('wake','唤醒',p.id):button('pause','休眠',p.id))+button('archive','归档',p.id)
    const items=p.items.map(x=>{
      const job=jobs.find(j=>j.id===x.task)
      const proof=p.handoff.items.find(i=>i.task===x.task.slice(0,8))
      return row(job?.title||x.task.slice(0,8),[label(x.state),x.done+'/'+x.total+' 步',
        proof?'证据 '+proof.evidence:'',proof?.version?'结果版 '+proof.version:'',
        x.managed?['紧急','优先','普通','后台'][x.priority]:'仅关联',x.due>Date.now()?dateTime(x.due):''].filter(Boolean).join(' · '),
        b('show','工作交接',x.task)+(x.managed&&!sleeping&&x.state==='interrupted'?button('resume','继续',x.task,true):''))
    }).join('')
    const grants=p.grants.map(g=>row(g.channel,[g.valid?'至 '+dateTime(g.expires):'已失效',g.relay?'可确认续办':'仅查询',g.propose?'可提交候选':'',g.decisions.length?'共享 '+g.decisions.filter(id=>p.memory.active.some(d=>d.id===id)).length+' 条决定':'',g.notify?'完成提醒':'',g.excerpt].filter(Boolean).join(' · '),
      button('revoke','撤销',g.id))).join('')
    return open('项目详情',pre(p.summary+'\n下一步 · '+p.handoff.next+(p.wake?'\n唤醒时间 '+dateTime(p.wake):'')+(p.note?'\n'+p.note:'')+
      (p.session?'\n记忆共享给本机会话模型 · '+p.session+(p.memory.live?'（含已确认决定）':''):''))+'<div class="row ext-tabs">'+controls+'</div>'+
      memoryPanel(p)+'<h3>关联任务</h3>'+(items||'<p>在此安排新的分步计划，或关联调度中心已有的任务。</p>')+
      '<h3>主人私聊</h3>'+(grants||'<p>未共享。私聊授权后可发送“项目进度 '+esc(p.name)+'”。</p>'))
  }
  async function click(op,id){
    if(op==='create')return open('新建项目',input(op,'<label>项目名称<input name="name" maxlength="48" required></label>'+
      '<label>本机项目记忆<input name="note" maxlength="600"></label><p>请勿填写凭据、链接或个人敏感信息。</p>','创建项目'))
    if(op==='show'){
      selected=await action('show',id)
      return details(selected)
    }
    const p=selected
    const notice=p.grants.length?'<p>任务范围将改变，现有私聊授权会全部撤销。</p>':''
    if(op==='source')return open('选择本机来源',input(op,
      '<label>会话名<input name="session" maxlength="64" value="'+esc(p.memory.source?.session||'')+'"></label>'+
      '<label>有效期（小时）<input type="number" name="hours" min="1" max="168" value="24" required></label>'+
      box('observe','从本机会话新消息提取“我决定把交期改为周五”等明确声明。普通对话仍会发给模型并沿用原记忆规则。',p.memory.source?.observe)+
      '<p>在此会话发送“项目决定 主题=内容”，可一次写八行。声明由本机直接收录，未确认的决定不会进入模型或私聊。</p>'+
      '<p>每次保存都将替换原授权，旧来源待确认项失效。留空撤销。此操作不会开启向该会话的记忆共享。</p>','保存来源'))
    if(op==='decide'){
      const d=p.memory.active.find(x=>x.id===id)
      return open(d?'更正项目决定':'新增项目决定',input(op,
        '<input name="prior" type="hidden" value="'+esc(d?.id||'')+'">'+
        '<label>主题<input name="subject" required maxlength="24" value="'+esc(d?.subject||'')+'"'+(d?' readonly':'')+'></label>'+
        '<label>内容<input name="value" required maxlength="120" value="'+esc(d?.value||'')+'"></label>'+
        '<p>确认后长期保存在本机。已开启决定同步的本机会话将使用新版本，原有私聊和计划需另行授权新版本。请勿填写敏感信息。</p>','确认保存'))
    }
    if(['accept','dismiss','withdraw'].includes(op)){
      const entry=[...p.memory.active,...p.memory.pending].find(x=>x.id===id)
      const previous=p.memory.active.find(x=>x.id===entry?.prior)
      const text=op==='accept'?'确认后在本机长期保存，已开启决定同步的本机会话将使用新版本。'+(previous?'将替代“'+previous.value+'”。':''):
        op==='withdraw'?'停止共享此版本，保留本机历史。已发送的信息无法收回。':'此候选记录将被丢弃。'
      return confirmAction('确认决定变更',entry.subject+' = '+entry.value+'。'+text,async()=>{
        await action(op,p.id,{revision:p.revision,entry:id,prior:entry.prior})
        await finish('项目已更新')
      },true)
    }
    if(op==='resume')return open('继续中断计划',input(op,
      '<input type="hidden" name="task" value="'+esc(id)+'">'+
      box('refresh','将当前项目备注、进度和已确认的决定重新发送给主模型')+
      '<p>不勾选时沿用原授权范围。请先核对已有结果，重试可能重复计费。</p>','确认继续'))
    if(op==='link'){
      const taken=new Set(list.flatMap(p=>p.items.map(x=>x.task)))
      const available=jobs.filter(x=>!taken.has(x.id))
      if(!available.length)return open('关联任务','<p>没有可关联的近期任务。可先创建自主目标或在项目中安排分步计划。</p>')
      return open('关联任务',input(op,'<label>选择已有任务<select name="task">'+available.map(x=>option(x.id,x.title+' · '+label(x.state)+' · '+x.id.slice(0,8))).join('')+
        '</select></label><p>仅同步进度，原任务的审批和执行方式保持不变。</p>'+notice,'确认关联'))
    }
    if(op==='note')return open('项目记忆',input(op,
      '<label>本机备注<input name="note" maxlength="600" value="'+esc(p.note)+'"></label>'+
      '<label>可选的本机会话名<input name="session" maxlength="64" value="'+esc(p.session||'')+'"></label>'+
      box('share','允许上述会话的模型在对话时接收项目名称、进度、交接证据编号和备注')+
      box('decisions','同步全部已确认的项目决定，含今后新增或更正的版本',p.memory.live)+
      '<p>留空会话名可解除绑定。已发送的内容无法收回，已安排的计划继续使用创建时的记忆快照。</p>','保存记忆'))
    if(op==='schedule')return open('安排分步计划',input(op,
      '<label>每行一个步骤<textarea name="steps" rows="5" maxlength="12000" required></textarea></label>'+
      '<label>最早启动时间（本地，留空即入队）<input type="datetime-local" name="due"></label>'+
      '<label>优先级<select name="priority"><option value="0">紧急</option><option value="1">优先</option><option value="2" selected>普通</option><option value="3">后台</option></select></label>'+
      box('share','将当前项目记忆快照与进度一并发送给主模型')+
      box('decisions','同时共享当前已确认的决定，执行前排除已撤回和被替代版本')+
      '<p>各步骤及上一步结果会发给主模型，可能产生费用。不会执行电脑操作或外部工具。</p>'+notice,'确认安排'))
    if(op==='pause')return open('项目休眠',input(op,'<label>自动唤醒时间（本地，留空需手动唤醒）<input type="datetime-local" name="wake"></label>'+
      '<p>休眠期间暂停项目计划的新步骤、会话记忆注入和完成通知。已发出请求和仅关联的其他任务继续运行。私聊仍可查询进度。</p>','确认休眠'))
    if(op==='grant'){
      if(!p.choices.length)return open('私聊授权','<p>请先绑定 Telegram 或启用官方渠道并完成一次主人私聊。</p>')
      return open('授权项目接力',input(op,pre(p.summary)+
        '<label>主人私聊<select name="channel">'+p.choices.map(x=>option(x.channel,x.channel)).join('')+'</select></label>'+
        '<label>单独共享的备注<input name="excerpt" maxlength="240"></label>'+
        '<label>有效期（小时）<input type="number" name="hours" min="1" max="168" value="24" required></label>'+
        (p.items.some(x=>x.managed&&!['cancelled','completed'].includes(x.state))?box('relay','允许选择中断计划、二次确认后继续，可能再次计费'):'')+
        box('notify','全部任务完成时推送一次进度')+
        box('propose','允许提交候选决定，需在本机确认')+
        (p.memory.active.length?'<p>同时共享选中的决定（最多四条，更正后需重新授权）</p>'+
          p.memory.active.map(d=>box('decision-'+d.id,d.subject+' = '+d.value)).join(''):'')+
        '<p>共享摘要、进度、下一步、证据编号、结果版本、单独填写的备注和勾选的决定。不会转发原始结果。替换本项目在该渠道的现有授权。</p>','确认授权'))
    }
    const warnings={wake:'恢复项目的计划调度、已授权的本机会话记忆和完成提醒。可能产生模型费用。',
      archive:'从活动项目中移除，撤销私聊授权和会话绑定。保留项目和任务记录。归档后无法重新打开。',
      revoke:'撤销该私聊的进度查询、接力和通知。已发出的信息无法收回。'}
    if(warnings[op])return confirmAction('确认项目操作',warnings[op],async()=>{
      await action(op,p.id,{revision:p.revision,...(op==='revoke'?{grant:id}:{})})
      await finish('项目已更新')
    },true)
  }
  async function submit(op,d){
    const p=op==='create'?null:selected
    const data=op==='source'?{session:d.session.trim(),hours:Number(d.hours),observe:!!d.observe}:
      op==='decide'?{...d,prior:d.prior||null}:
      op==='resume'?{task:d.task,checkpoint:p.items.find(x=>x.task===d.task)?.revision,refresh:!!d.refresh}:
      op==='note'?{...d,share:!!d.share,decisions:!!d.decisions&&!!d.session}:op==='schedule'?{steps:d.steps.split(/\r?\n/).map(x=>x.trim()).filter(Boolean),
      priority:Number(d.priority),due:d.due?Date.parse(d.due):undefined,share:!!d.share,decisions:!!d.decisions}:
      op==='pause'?{wake:d.wake?Date.parse(d.wake):undefined}:
      op==='grant'?{channel:d.channel,excerpt:d.excerpt,propose:!!d.propose,decisions:p.memory.active.filter(x=>d['decision-'+x.id]).map(x=>x.id),binding:p.choices.find(x=>x.channel===d.channel)?.binding,hours:Number(d.hours),relay:!!d.relay,notify:!!d.notify}:d
    await action(op,p?.id,{...data,revision:p?.revision})
    await finish(op==='create'?'项目已创建':'项目已更新')
  }
  return {load,page,click,submit}
}
