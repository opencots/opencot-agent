// SPDX-License-Identifier: MIT
export function memoryPanel({api,btn,esc,open,close,heading,ready,offline,notify,render,confirmAction,dateTime}){
  let info,facts=[],saved=[],query='',view
  const call=(action,id,options)=>api('library',{action,id,options})
  const b=(action,text,id,main=false)=>btn('lib-'+action,text,null,main?'primary':'',id)
  const pre=s=>'<pre class="ext-output">'+esc(s)+'</pre>'
  const names={handoffs:'会话交接',sessions:'会话日志',archive:'冷归档',projects:'项目页面',decisions:'决策页面',diaries:'记忆日记'}
  const form=(a,html,label)=>'<form id="lib-form" data-action="'+a+'">'+html+
    '<div class="dialog-actions"><button type="submit" class="btn primary">'+label+'</button></div></form>'
  const row=(label,small,buttons)=>'<div class="focus-entry"><div><strong>'+esc(label)+'</strong><small>'+esc(small)+'</small></div><div class="row">'+buttons+'</div></div>'
  async function load(){
    info=await call('list')
    const rows=(await api('fact',{action:'list'})).filter(f=>f.origin==='local')
    facts=rows.filter(f=>f.state==='review')
    saved=rows.filter(f=>['private','shared'].includes(f.state))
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
      row('项目 '+info.counts.projects+' 项 · 决策 '+info.counts.decisions+' 项','已确认的资料按主题分开保存，详情包含来源。',
        b('logs','项目页面','projects')+b('logs','决策页面','decisions'))+
      row('记忆日记 · '+info.counts.diaries+' 份','按确认日期回顾当前有效的记录。',
        b('logs','浏览日记','diaries')+b('file','纠正记录','reference/corrections.jsonl')+b('file','思考方式','users/owner/thinking-patterns.md'))+
      row('对话整理 · '+schedule+' · 待处理 '+(m?.pending||0)+' 轮',m?.problem||sync,
        (m?.enabled?b('reflect','提取一批'):'')+(!m?.enabled||!m?.nightly?b('auto','开启夜间整理'):'')+(m?.enabled?b('pause','关闭并清空队列'):''))+
      '<small>立即整理仅在本地去重与归档。用模型提取的新内容须在下方确认后生效。模型整理仅限本机普通实例。</small></section>'+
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
    open(mode==='logs'?names[key]:'搜索结果',
      (result.rows.map(r=>row(r.path,r.excerpt,b('file','查看',r.path))).join('')||'<p>暂无匹配的记忆。</p>')+
      (offset?b('page','上一页',[mode,key,offset-50].join(':')):'')+(result.more?b('page','下一页',[mode,key,offset+50].join(':')):''))
  }
  async function click(action,key){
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
      return listing(mode,id,Number(n))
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
    if(form.dataset.action==='search'){query=d.query.trim();return listing('search','')}
    const r=await call('edit',view.id,{text:d.text,rev:view.rev,confirm:true})
    return finish(r.problem||'记忆已更新')
  }
  return {load,page,click,submit}
}
