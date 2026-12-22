// SPDX-License-Identifier: MIT
export function memoryPanel({api,btn,esc,open,close,heading,ready,offline,notify,render,confirmAction,dateTime}){
  let info,facts=[],query='',view
  const call=(action,id,options)=>api('library',{action,id,options})
  const b=(action,text,id,main=false)=>btn('lib-'+action,text,null,main?'primary':'',id)
  const pre=s=>'<pre class="ext-output">'+esc(s)+'</pre>'
  const form=(a,html,label)=>'<form id="lib-form" data-action="'+a+'">'+html+
    '<div class="dialog-actions"><button type="submit" class="btn primary">'+label+'</button></div></form>'
  const row=(label,small,buttons)=>'<div class="focus-entry"><div><strong>'+esc(label)+'</strong><small>'+esc(small)+'</small></div><div class="row">'+buttons+'</div></div>'
  async function load(){
    info=await call('list')
    facts=(await api('fact',{action:'list'})).filter(f=>f.origin==='local'&&f.state==='review')
  }
  async function finish(message){
    close()
    await load()
    render()
    notify(message)
  }
  function page(){
    if(!info||!ready())return offline()
    const doc=info.docs.map(d=>{
      const ratio=Math.round(100*d.bytes/d.budget)
      return '<article class="lib-doc"><div class="panel-top"><strong>'+esc(d.label)+'</strong><small>v'+d.rev+'</small></div>'+
        '<code>'+esc(d.path)+'</code><progress max="'+d.budget+'" value="'+d.bytes+'" aria-label="'+esc(d.label)+'容量"></progress>'+
        '<small>'+d.bytes+' / '+d.budget+' B · '+ratio+'%'+(info.overflow[d.id]?' · '+info.overflow[d.id]+' 条仅在索引中':'')+'</small>'+
        '<div class="row">'+b('show','查看',d.id)+b('edit','编辑',d.id)+b('history','历史',d.id)+'</div></article>'
    }).join('')
    return heading('记忆中心','本机私有 · 每个工作区单独保存',b('search','搜索全部')+b('sync','立即整理','',true))+
      '<div id="lib-panel">'+(info.problem?'<p class="warning">'+esc(info.problem)+'</p>':'')+
      '<section class="panel focus-list"><div class="panel-top"><h2>身份、状态与参考资料</h2><small>上次同步 '+esc(dateTime(info.last))+'</small></div>'+
      '<div class="lib-grid">'+doc+'</div><small>身份、工作状态、资源索引和主人画像随本机对话加载。其他资料按话题召回。</small></section>'+
      '<section class="panel focus-list"><div class="panel-top"><h2>会话与归档</h2>'+b('detail',info.detail?'关闭对话摘录':'开启对话摘录')+'</div>'+
      row('会话日志 · '+info.counts.logs+' 份',info.day+' · 已处理至第 '+info.seq+' 条记录',b('logs','浏览日志','sessions'))+
      row('冷归档 · '+info.counts.archive+' 份','每周整理，超过 30 天的日志移入归档',b('logs','查看归档','archive'))+
      '<details><summary>查看文件位置</summary>'+pre(info.root)+'<p>这些文件由数据库生成。请在本页修改，外部编辑不会自动进入对话。</p></details></section>'+
      '<section class="panel focus-list"><div class="panel-top"><h2>待确认记忆 · '+facts.length+'</h2><button class="btn" data-page="notes">长期笔记</button></div>'+
      (facts.map(f=>row(f.note,f.quote?'原文 · '+f.quote:'来自本机对话',b('forget','忽略',f.id)+b('private','确认记住',f.id,true))).join('')||
        '<p>暂无待确认内容。可在本机聊天中用“项目：”“决策：”“想法：”等前缀提出记忆。</p>')+'</section></div>'
  }
  async function listing(mode,key,offset=0){
    const result=await call(mode,key,{query,offset})
    open(mode==='logs'?key==='archive'?'冷归档':'会话日志':'搜索结果',
      (result.rows.map(r=>row(r.path,r.excerpt,b('file','查看',r.path))).join('')||'<p>暂无匹配的记忆。</p>')+
      (offset?b('page','上一页',[mode,key,offset-50].join(':')):'')+(result.more?b('page','下一页',[mode,key,offset+50].join(':')):''))
  }
  async function click(action,key){
    if(action==='sync'){
      await call('sync',null,{confirm:true})
      return finish('已完成记忆整理')
    }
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
    return open(doc.path,pre(doc.body)+(doc.editable?b('edit','编辑',id)+b('history','版本历史',id):''))
  }
  async function submit(form,d){
    if(form.dataset.action==='search'){query=d.query.trim();return listing('search','')}
    const r=await call('edit',view.id,{text:d.text,rev:view.rev,confirm:true})
    return finish(r.problem||'记忆已更新')
  }
  return {load,page,click,submit}
}
