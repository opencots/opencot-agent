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
      [p.phase==='sleep'?'休眠中':'活动中',p.items.length+' 个任务',dateTime(p.latest)].join(' · '),button('show','项目详情',p.id))).join(''),
      '把分步计划和任务汇总到项目。只有指定的主人私聊可以查询你选择共享的进度。',button('create','新建项目',null,true))
  }
  function details(p){
    const sleeping=p.phase==='sleep'
    const controls=button('note','编辑记忆',p.id)+button('link','关联任务',p.id)+
      (!sleeping?button('schedule','安排计划',p.id,true):'')+button('grant','私聊授权',p.id)+
      (sleeping?button('wake','唤醒',p.id):button('pause','休眠',p.id))+button('archive','归档',p.id)
    const items=p.items.map(x=>{
      const job=jobs.find(j=>j.id===x.task)
      return row(job?.title||x.task.slice(0,8),[label(x.state),x.done+'/'+x.total+' 步',
        x.managed?['紧急','优先','普通','后台'][x.priority]:'仅关联',x.due>Date.now()?dateTime(x.due):''].filter(Boolean).join(' · '),
        b('show','工作交接',x.task)+(x.managed&&!sleeping&&x.state==='interrupted'?button('resume','继续',x.task,true):''))
    }).join('')
    const grants=p.grants.map(g=>row(g.channel,[g.valid?'至 '+dateTime(g.expires):'已失效',g.relay?'可确认续办':'仅查询',g.notify?'完成提醒':'',g.excerpt].filter(Boolean).join(' · '),
      button('revoke','撤销',g.id))).join('')
    return open('项目详情',pre(p.summary+(p.wake?'\n唤醒时间 '+dateTime(p.wake):'')+(p.note?'\n'+p.note:'')+
      (p.session?'\n记忆共享给本机会话模型 · '+p.session:''))+'<div class="row ext-tabs">'+controls+'</div>'+
      '<h3>关联任务</h3>'+(items||'<p>在此安排新的分步计划，或关联调度中心已有的任务。</p>')+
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
      box('share','允许上述会话的模型在对话时接收项目名称、进度和备注')+
      '<p>留空会话名可解除绑定。已发送的内容无法收回，已安排的计划继续使用创建时的记忆快照。</p>','保存记忆'))
    if(op==='schedule')return open('安排分步计划',input(op,
      '<label>每行一个步骤<textarea name="steps" rows="5" maxlength="12000" required></textarea></label>'+
      '<label>最早启动时间（本地，留空即入队）<input type="datetime-local" name="due"></label>'+
      '<label>优先级<select name="priority"><option value="0">紧急</option><option value="1">优先</option><option value="2" selected>普通</option><option value="3">后台</option></select></label>'+
      box('share','将当前项目记忆快照与进度一并发送给主模型')+
      '<p>各步骤及上一步结果会发给主模型，可能产生费用。不会执行电脑操作或外部工具。</p>'+notice,'确认安排'))
    if(op==='pause')return open('项目休眠',input(op,'<label>自动唤醒时间（本地，留空需手动唤醒）<input type="datetime-local" name="wake"></label>'+
      '<p>休眠期间暂停项目计划的新步骤、会话记忆注入和完成通知。已发出请求和仅关联的其他任务继续运行。私聊仍可查询进度。</p>','确认休眠'))
    if(op==='grant'){
      if(!p.choices.length)return open('私聊授权','<p>请先绑定 Telegram 或启用官方渠道并完成一次主人私聊。</p>')
      return open('授权项目接力',input(op,pre(p.summary)+
        '<label>主人私聊<select name="channel">'+p.choices.map(x=>option(x.channel,x.channel)).join('')+'</select></label>'+
        '<label>单独共享的备注<input name="excerpt" maxlength="240"></label>'+
        '<label>有效期（小时）<input type="number" name="hours" min="1" max="168" value="24" required></label>'+
        (p.items.some(x=>x.managed&&!['cancelled','completed'].includes(x.state))?box('relay','允许二次确认后继续唯一中断的项目计划，可能再次计费'):'')+
        box('notify','全部任务完成时推送一次进度')+
        '<p>仅共享上面的摘要、步骤数和单独填写的备注。不会转发任务正文、结果或本机项目记忆。替换本项目在该渠道的现有授权。</p>','确认授权'))
    }
    const warnings={wake:'恢复项目的计划调度、已授权的本机会话记忆和完成提醒。可能产生模型费用。',
      archive:'从活动项目中移除，撤销私聊授权和会话绑定。保留项目和任务记录。归档后无法重新打开。',
      revoke:'撤销该私聊的进度查询、接力和通知。已发出的信息无法收回。',resume:'请先核对已有结果。继续缺失的步骤可能重复计费。'}
    if(warnings[op])return confirmAction('确认项目操作',warnings[op],async()=>{
      await action(op,p.id,{revision:p.revision,...(op==='revoke'?{grant:id}:op==='resume'?{task:id,checkpoint:p.items.find(x=>x.task===id)?.revision}:{})})
      await finish('项目已更新')
    },true)
  }
  async function submit(op,d){
    const p=op==='create'?null:selected
    const data=op==='note'?{...d,share:!!d.share}:op==='schedule'?{steps:d.steps.split(/\r?\n/).map(x=>x.trim()).filter(Boolean),
      priority:Number(d.priority),due:d.due?Date.parse(d.due):undefined,share:!!d.share}:
      op==='pause'?{wake:d.wake?Date.parse(d.wake):undefined}:
      op==='grant'?{...d,binding:p.choices.find(x=>x.channel===d.channel)?.binding,hours:Number(d.hours),relay:!!d.relay,notify:!!d.notify}:d
    await action(op,p?.id,{...data,revision:p?.revision})
    await finish(op==='create'?'项目已创建':'项目已更新')
  }
  return {load,page,click,submit}
}
