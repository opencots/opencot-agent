// SPDX-License-Identifier: MIT
export function memoryPanel({api,btn,esc,open,close,heading,ready,offline,notify,render,confirmAction,dateTime,visitor}){
  let info,facts=[],saved=[],query='',view
  let support,group=visitor||'supervisor'
  const call=(action,id,options)=>api('library',{action,id,options})
  const b=(action,text,id,main=false)=>btn('lib-'+action,text,null,main?'primary':'',id)
  const pre=s=>'<pre class="ext-output">'+esc(s)+'</pre>'
  const names={handoffs:'会话交接',sessions:'会话日志',archive:'冷归档',projects:'项目页面',decisions:'决策页面',diaries:'记忆日记',reviews:'项目复盘',lessons:'长期经验'}
  const form=(a,html,label)=>'<form id="lib-form" data-action="'+a+'">'+html+
    '<div class="dialog-actions"><button type="submit" class="btn primary">'+label+'</button></div></form>'
  const row=(label,small,buttons)=>'<div class="focus-entry"><div><strong>'+esc(label)+'</strong><small>'+esc(small)+'</small></div><div class="row">'+buttons+'</div></div>'
  async function load(){
    support=null
    info=await call('list')
    support=await call('support-index').catch(()=>({unavailable:true}))
    const rows=(await api('fact',{action:'list'})).filter(f=>f.origin==='local')
    facts=rows.filter(f=>f.state==='review')
    saved=rows.filter(f=>['private','shared'].includes(f.state))
  }
  const labels={
    'supervisor/profile.md':'监管者身份','supervisor/directives.md':'授权指令','supervisor/decisions.md':'授权决策',
    'supervisor/reports/customer-support.md':'使用报告','supervisor/reviews/customer-support.md':'监管复盘',
    'identity.md':'服务身份','state.md':'服务状态','references.md':'知识来源','procedures.md':'服务流程','experience.md':'服务经验',
    profile:'用户画像',state:'当前状态',preferences:'用户偏好',sessions:'会话记忆',archive:'历史归档'
  }
  function docLabel(d){
    const parts=d.path.split('/')
    if(d.user)return labels[parts[2].replace('.md','')]
    return labels[d.path]||labels[parts.at(-1)]
  }
  function supportPanel(){
    if(!support||support.disabled)return ''
    if(support.unavailable)return '<section class="panel focus-list">'+row('监管、服务与用户记忆','请确认已登录此实例的主人账号，并使用支持监管记忆的运行时。',b('support-refresh','重新加载'))+'</section>'
    const {users,docs}=support
    const current=users.find(u=>u.id===group)
    const states={active:'已授权',paused:'已暂停',revoked:'已撤销'}
    const nav=(id,label,sub)=>'<button type="button" data-do="lib-support-group" data-id="'+esc(id)+'" aria-pressed="'+(id===group)+'"><strong>'+esc(label)+'</strong><small>'+esc(sub)+'</small></button>'
    const visible=docs.filter(d=>d.user?d.user===group:d.path.startsWith(group+'/'))
    const title=group==='supervisor'?'监管者记忆':group==='services'?'客服服务':current?.name
    const summary=current?
      [current.alias?'备注 '+current.alias:'',states[current.status]||current.status,current.workspace,current.expert,...current.sources].filter(Boolean).join(' · '):
      group==='supervisor'?'查看主人确认的授权范围、变更记录和访客服务报告。':'查看客服处理流程和从实际咨询中整理的经验。'
    return '<section class="panel focus-list lib-private"><div class="panel-top"><div><h2>监管、服务与用户记忆</h2>'+
      '<small>opencot-memory '+esc(support.version)+' · '+docs.length+' 份文件 · 仅本机主人可读</small></div>'+
      '<div class="row">'+b('support-find','搜索监管记忆')+b('support-refresh','刷新')+'</div></div>'+
      (support.problem?'<p class="warning">'+esc(support.problem)+'</p>':'')+
      '<div class="lib-browser"><div class="lib-tree" role="navigation" aria-label="监管记忆目录">'+nav('supervisor','监管者记忆','supervisor/')+
      nav('services','服务记忆','customer-support/')+
      '<details open><summary>用户记忆 · '+users.length+'</summary><div>'+
      (users.map(u=>nav(u.id,u.name,[u.uid?'UID '+u.uid:u.id.slice(0,8),states[u.status]||u.status].join(' · '))).join('')||'<small>授权后显示访客。</small>')+
      '</div></details></div><div class="lib-files">'+
      (title?'<strong>'+esc(title)+'</strong><p>'+esc(summary)+'</p>'+
        (current?'<div class="lib-usage">'+esc([current.questions+' 次提问',current.calls+' 次专家调用',current.last?'最近活动 '+dateTime(current.last):'暂无活动'].join('　'))+'</div>':'')+
        visible.map(d=>'<button type="button" data-do="lib-support-file" data-id="'+esc(d.id)+'" title="'+esc(d.path)+'">'+
          '<span><strong>'+esc(docLabel(d))+'</strong><small>'+esc(d.user?d.path.split('/').slice(2).join('/'):d.path.slice(d.path.indexOf('/')+1))+'</small></span>'+
          '<small>'+d.bytes+' B</small><span aria-hidden="true">›</span></button>').join(''):
        '<p>此访客的授权已变更，请重新选择用户。</p>')+
      '</div></div><small>会话记忆保留筛选后的内容。完整消息请在访客会话查看，授权变更请在主会话确认。</small></section>'
  }
  async function finish(message){
    close()
    await load()
    render()
    notify(message)
  }
  function page(){
    if(!info||!ready())return offline()
    const personal=info.personal, imported=personal?.backfill
    const m=info.reflection
    const review=info.review
    const outcome={reviewed:'已核对来源',local:'本地整理',fallback:'模型未返回有效结果，已保留原文',interrupted:'已中断',running:'整理中'}
    const schedule=m?.enabled?(m.nightly?'每日 02:00':'旧版每小时'):'未开启'
    const sync=m&&m.enabled?(m.processing?'整理中':'下次检查 '+dateTime(m.next)):'开启后默认模型会处理普通本机对话节选，可能产生费用'
    const doc=info.docs.map(d=>{
      const ratio=Math.round(100*d.bytes/d.budget)
      return '<article class="lib-doc"><div class="panel-top"><strong>'+esc(d.label)+'</strong><small>v'+d.rev+'</small></div>'+
        '<code>'+esc(d.path)+'</code><progress max="'+d.budget+'" value="'+d.bytes+'" aria-label="'+esc(d.label)+'容量"></progress>'+
        '<small>'+d.bytes+' / '+d.budget+' B · '+ratio+'%'+(info.overflow[d.id]?' · '+info.overflow[d.id]+' 条仅在索引中':'')+'</small>'+
        '<div class="row">'+b('show','查看',d.id)+b('edit','编辑',d.id)+b('history','历史',d.id)+'</div></article>'
    }).join('')
    return heading('记忆中心','本机私有 · 每个工作区单独保存',b('search','搜索全部')+b('sync','立即整理','',true))+
      '<div id="lib-panel">'+(info.problem?'<p class="warning">'+esc(info.problem)+'</p>':'')+
      supportPanel()+
      (personal?'<section class="panel focus-list"><div class="panel-top"><h2>'+esc(personal.agent)+' 的个人记忆</h2>'+b('changes','变更记录')+'</div>'+
        row('称呼你为「'+personal.owner+'」',personal.owner!=='主人'?'更改称呼不会更改账号或授权范围。':'在本机对话说“以后叫我小林”，即可保存称呼。',b('show','主人画像','profile'))+
        row('当前记忆 · '+saved.length+' 条','明确表达的称呼和偏好实时保存。历史线索、重复反馈和模型推测先由你确认。',b('remembered','管理记忆'))+
        row('历史回忆与来源','按日期、话题或关键字检索。重复反馈先生成待确认建议，原话只在本机查看。',b('recall','查回忆'))+
        row('本机夜间整理 · 每日 02:00',personal.night.problem||(personal.night.busy?'整理中':personal.night.last?'最近整理 '+dateTime(personal.night.last):'自动汇总主题，无需调用模型'),b('logs','会话交接','handoffs')+b('night','立即汇总'))+
        row('本机历史整理',imported?dateTime(imported.at)+' · 本机 '+imported.local+' 条 · 主人私聊 '+imported.channel+' 条 · 新增主题记录 '+imported.added+' 条'+(imported.undated?' · 日期未知 '+imported.undated+' 条':''):'只在这台设备归纳话题，不会调用模型。',b('backfill','整理历史'))+
        '</section>':'')+
      '<section class="panel focus-list"><div class="panel-top"><h2>身份、状态与参考资料</h2><small>上次同步 '+esc(dateTime(info.last))+'</small></div>'+
      '<div class="lib-grid">'+doc+'</div><small>身份、工作状态、资源索引和主人画像随本机对话加载。其他资料按话题召回。</small></section>'+
      '<section class="panel focus-list"><h2>项目与学习</h2>'+
      (review?row('后台复盘 · '+(review.running?'整理中':review.enabled?'已开启':'已暂停')+' · 待处理 '+review.pending+' 轮',
        '今日模型额度已用 '+review.callsToday+'/'+review.dailyLimit+' 次 · '+
        (review.last?'最近一次 '+dateTime(review.last.at)+' · '+outcome[review.last.state]:'项目空闲 5 分钟后整理，每日 02:00 补查')+
        '。决策保留原话，经验供后续会话参考。',
        b('logs','项目复盘','reviews')+b('logs','长期经验','lessons')+
        (review.enabled?b('review-off','暂停复盘'):b('review-on','开启复盘'))):'')+
      row('项目 '+info.counts.projects+' 项 · 决策 '+info.counts.decisions+' 项','已确认的资料按主题分开保存，详情包含来源。',
        b('logs','项目页面','projects')+b('logs','决策页面','decisions'))+
      row('记忆日记 · '+info.counts.diaries+' 份','按确认日期回顾当前有效的记录。',
        b('logs','浏览日记','diaries')+b('file','纠正记录','reference/corrections.jsonl')+b('file','思考方式','users/owner/thinking-patterns.md'))+
      (personal?row('本机对话整理 · '+schedule+' · 待处理 '+(m?.pending||0)+' 轮',m?.problem||sync,
        (m?.enabled?b('reflect','提取一批'):'')+(!m?.enabled||!m?.nightly?b('auto','开启夜间整理'):'')+(m?.enabled?b('pause','关闭并清空队列'):''))+
      '<small>本机普通对话提取的新记忆须在下方确认后生效。</small>':'')+
      '<small>立即整理仅在本机去重与归档。</small></section>'+
      '<section class="panel focus-list"><div class="panel-top"><h2>会话与归档</h2>'+b('detail',info.detail?'关闭对话摘录':'开启对话摘录')+'</div>'+
      row('会话日志 · '+info.counts.logs+' 份',info.day+' · 已处理至第 '+info.seq+' 条记录',b('logs','浏览日志','sessions'))+
      row('冷归档 · '+info.counts.archive+' 份','每周整理，超过 30 天的日志移入归档',b('logs','查看归档','archive'))+
      '<details><summary>查看文件位置</summary>'+pre(info.root)+'<p>这些文件由数据库生成。请在本页修改，外部编辑不会自动进入对话。</p></details></section>'+
      '<section class="panel focus-list"><div class="panel-top"><h2>待确认记忆 · '+facts.length+'</h2><button class="btn" data-page="notes">长期笔记</button></div>'+
      (facts.map(f=>row(f.note,(f.source||'本机对话')+(f.quote?' · 原文 '+f.quote:'')+
        (f.replaces?.length?' · 确认后将替代 '+f.replaces.join(' / '):''),b('forget','忽略',f.id)+b('private',f.replaces?.length?'确认替代':'确认记住',f.id,true))).join('')||
        '<p>暂无待确认内容。可在本机聊天中用“项目：”“决策：”“想法：”等前缀提出记忆。</p>')+'</section></div>'
  }
  async function listing(mode,key,offset=0){
    const result=await call(mode,key,{query,offset})
    const extra=mode==='search'&&support?.docs?await call('support-search',null,{query,offset}).catch(()=>({unavailable:true})):null
    const privateRows=mode==='support-search'?result.rows:extra?.rows||[]
    const matches=privateRows.map(r=>row(docLabel(r)+' · '+(support.users.find(u=>u.id===r.user)?.name||r.path),r.excerpt,b('support-file','查看',r.id))).join('')
    open(mode==='logs'?names[key]:'搜索结果',
      (extra?.unavailable?'<p class="warning">监管记忆暂时无法检索，请刷新后重试。</p>':'')+
      (((matches?'<h3>监管、服务与用户记忆</h3>'+matches:'')+
      (mode==='support-search'?'':result.rows.map(r=>row(r.path,r.excerpt,b('file','查看',r.path))).join('')))||'<p>暂无匹配的记忆。</p>')+
      (offset?b('page','上一页',[mode,key,offset-50].join(':')):'')+(result.more||extra?.more?b('page','下一页',[mode,key,offset+50].join(':')):''))
  }
  async function click(action,key){
    if(action==='support-refresh'){await load();return render()}
    if(action==='support-group'){
      group=key
      return render()
    }
    if(action==='support-file'){
      const d=await call('support-show',key)
      const user=support.users.find(u=>u.id===d.user)
      return open(docLabel(d)+(user?' · '+user.name:''),'<div class="lib-reading"><small>只读 · '+esc(dateTime(d.at))+'</small><code>'+esc(d.path)+'</code>'+pre(d.body)+'</div>')
    }
    if(action==='support-find')return open('搜索监管记忆',form('support-search','<label>关键词<input name="query" required maxlength="100" placeholder="访客名、UID、文件名或正文" value="'+esc(query)+'"></label>','查找'))
    if(action==='review-on'||action==='review-off'){
      const enable=action==='review-on'
      return confirmAction(enable?'开启后台复盘':'暂停后台复盘',enable?
        '将本实例已完成的共享会话按项目隔离，筛选节选交给默认模型。每天最多调用 4 次，可能计费。过滤可能遗漏敏感信息。':
        '停止处理新内容，保留已有复盘、会话和记忆。',async()=>{
        await call('skill-'+action,null,{confirm:true})
        await finish(enable?'已开启后台复盘':'已暂停后台复盘')
      })
    }
    if(['auto','pause','reflect'].includes(action)){
      const warning={auto:'暂存符合条件的本机普通对话节选，每天按记忆时区从 02:00 起在空闲时提取，错过后会补跑。每晚最多 12 批，每批最多 8 轮。内容将发给默认模型，可能计费。敏感信息过滤可能遗漏，恢复备份后尚未处理的节选也会加入。',pause:'停止整理并清空待处理的对话节选。已有记忆和历史会话将保留。',reflect:'将最早的至多 8 轮待整理节选发送给默认模型，可能产生费用。'}
      return confirmAction('对话整理',warning[action],async()=>{
        const result=await api('studio',{action})
        await finish(action==='reflect'?'新增 '+result.added+' 条待确认记忆':'已更新整理设置')
      })
    }
    if(action==='night'){
      const r=await call('night',null,{confirm:true})
      return finish(r.busy?'本机正在整理':'已汇总 '+r.days+' 天的记忆日记')
    }
    if(action==='backfill')return confirmAction('整理历史对话','按原日期归纳本机对话和已绑定主人私聊的话题。仅本机历史会提出待确认事实。不执行历史指令，也不把对话发给模型。',async()=>{
      const r=await call('backfill',null,{confirm:true})
      await finish(r.problem||'新增 '+r.added+' 条主题记录，'+r.pending+' 条待确认')
    })
    if(action==='changes')return open('最近的记忆变化',info.personal.changes.map(c=>row(c.action+(c.note?' · '+c.note:''),dateTime(c.at)+' · '+c.source,'')).join('')||'<p>还没有记忆变更。</p>')
    if(action==='remembered')return open('当前记忆',saved.map(r=>row(r.note,(r.source||'本机')+' · '+dateTime(r.at)+' · '+r.id.slice(0,8),b('erase','遗忘',r.id))).join('')||'<p>还没有确认过的事实。</p>')
    if(action==='erase')return confirmAction('遗忘此条记忆','从已保存事实及当前索引移除。原会话、已生成的历史备份和独立手动笔记仍保留。',async()=>{
      await api('fact',{action:'forget',id:key})
      await finish('已从当前记忆中移除')
    })
    if(action==='sync'){
      await call('sync',null,{confirm:true})
      return finish('已完成记忆整理')
    }
    if(action==='recall')return open('回忆与来源',form('recall','<label>日期或话题<input name="query" required maxlength="240" placeholder="昨天聊了什么、上周的项目、微信"></label>','查回忆'))
    if(action==='search')return open('搜索记忆',form('search','<label>关键词<input name="query" required maxlength="100" value="'+esc(query)+'"></label>','查找'))
    if(action==='page'){
      const [mode,id,n]=key.split(':')
      return listing(mode,id||null,Number(n))
    }
    if(action==='logs')return listing('logs',key)
    if(action==='detail')return confirmAction('对话摘录',info.detail?'停止记录新摘录。已保存的日志会保留，旧摘录将停止自动召回。':
      '保存后续本机对话的简短摘录，用于继续上次任务。内容可能包含私人信息，并随实例备份。请勿输入密钥。',async()=>{
        await call('policy',null,{detail:!info.detail,confirm:true})
        await finish('已更新对话摘录设置')
      })
    if(action==='private'||action==='forget'){
      await api('fact',{action,id:key})
      return finish(action==='private'?'已写入私有记忆':'已忽略')
    }
    if(action==='history'){
      const h=await call('history',key)
      return open('手动编辑历史',(h.rows.map(r=>row('版本 '+r.rev,dateTime(r.at),b('version','预览',key+':'+r.rev+':'+h.rev))).join('')||
        '<p>还没有旧版本。自动整理的内容跟随已确认的记忆更新。</p>'))
    }
    if(action==='version'||action==='rollback'){
      const [id,version,rev]=key.split(':')
      if(action==='version')return open('预览版本 '+version,pre((await call('version',id,{version:Number(version)})).base)+b('rollback','恢复此版本',key,true))
      return confirmAction('恢复旧版本','将保留当前手动正文的历史版本，自动整理内容仍以现有授权为准。',async()=>{
        await call('rollback',id,{version:Number(version),rev:Number(rev),confirm:true})
        await finish('版本已恢复')
      })
    }
    const id=action==='file'?info.docs.find(d=>d.path===key)?.id||key:key
    const doc=await call('show',id)
    if(action==='edit'){
      view={id,rev:doc.rev}
      return open('编辑 '+doc.path,form('edit','<label>Markdown 正文<textarea name="text" rows="11" spellcheck="false">'+esc(doc.base)+'</textarea></label>'+
        '<small>上限 '+doc.budget+' 字节。自动整理的内容请在原条目中修改。记忆无法改变身份和操作权限。</small>','保存版本'))
    }
    return open(doc.path,pre(doc.body||'暂无已确认的记录。')+(doc.editable?b('edit','编辑',id)+b('history','版本历史',id):''))
  }
  async function submit(form,d){
    if(form.dataset.action==='recall'){
      const r=await call('recall',null,{query:d.query.trim()})
      return open('回忆与来源 · '+esc(r.label),r.rows.map(x=>row(x.text,[x.kind,x.day==='undated'?'日期未知':x.day,x.source,x.ref].join(' · '),x.diary?b('file','查看当日日记',x.diary):'')).join('')+
        (r.rows.length?'':'<p>暂无匹配的可用记忆。</p>')+(r.partial||r.more?'<p>显示部分结果，请按日期缩小范围。</p>':'')+b('recall','再次查询'))
    }
    if(['search','support-search'].includes(form.dataset.action)){query=d.query.trim();return listing(form.dataset.action,null)}
    const r=await call('edit',view.id,{text:d.text,rev:view.rev,confirm:true})
    return finish(r.problem||'记忆已更新')
  }
  return {load,page,click,submit}
}
