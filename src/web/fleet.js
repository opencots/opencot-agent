// SPDX-License-Identifier: MIT
export function fleetPanel({api,esc,btn,heading,open,close,confirmAction,notify,ready,offline,render}){
  const call=(action,id,options)=>api('fleet',{action,id,options})
  const b=(action,title,id,primary=false)=>btn('fleet-'+action,title,null,primary?'primary':'',id)
  const code=v=>'<pre class="ext-output">'+esc(typeof v==='string'?v:JSON.stringify(v,null,2))+'</pre>'
  const option=(v,title,selected)=>'<option value="'+esc(v)+'" '+(selected?'selected':'')+'>'+esc(title)+'</option>'
  const field=(key,name,value='',optional=false,type='text')=>'<label>'+esc(name)+'<input name="'+key+'" type="'+type+'" value="'+esc(value)+'" '+(optional?'':'required')+'></label>'
  const area=(key,name,value='',optional=false)=>'<label>'+esc(name)+'<textarea name="'+key+'" rows="4" '+(optional?'':'required')+'>'+esc(value)+'</textarea></label>'
  const pick=(key,name,values)=>'<label>'+esc(name)+'<select name="'+key+'">'+values+'</select></label>'
  const check=(key,text)=>'<label class="pc-check"><input type="checkbox" name="'+key+'">'+esc(text)+'</label>'
  const at=t=>t?new Date(t).toLocaleString('zh-CN',{hour12:false}):'—'
  const form=(action,id,html,submit)=>'<form id="fleet-form" data-action="'+action+'" data-id="'+esc(id||'')+'" autocomplete="off">'+html+
    '<div class="dialog-actions"><button type="submit" class="btn primary">'+esc(submit)+'</button></div></form>'
  const row=(name,small,buttons)=>'<div class="focus-entry"><div><strong>'+esc(name)+'</strong><small>'+esc(small)+'</small></div><div class="row">'+buttons+'</div></div>'
  const block=(name,actions,body)=>'<section class="panel focus-list"><div class="panel-top"><h2>'+esc(name)+'</h2><div class="row">'+actions+'</div></div>'+body+'</section>'
  const kind={window:'窗口操作',report:'模型报告',browser:'独立浏览器',transfer:'文件与文本传输'}
  const state={queued:'排队中',offered:'等待领取',running:'执行中',approval:'等待审批',receipt:'等待分享',review:'待验收',
    completed:'已完成',cancelled:'已取消',failed:'失败',uncertain:'结果不明',paused:'已暂停'}
  const pending=['queued','offered','running','approval','receipt','review']
  let data,tab='jobs',models=[],draft,selected
  async function load(){data=await call('list')}
  const skill=id=>data.skills.find(s=>s.id===id)
  const target=(current='local')=>pick('target','执行位置',option('auto','按能力自动分配',current==='auto')+
    data.nodes.filter(n=>!n.revoked).map(n=>option(n.id,n.name+' · '+(n.online?'在线':'离线'),n.id===current)).join(''))
  function page(){
    if(!ready()||!data)return offline()
    const {jobs,nodes,skills,schedules,habits,remote,results}=data
    const active=jobs.filter(j=>pending.includes(j.state))
    const waiting=active.filter(j=>['approval','review','receipt'].includes(j.state))
    const head=heading('电脑调度',data.linked?(data.connected?'执行节点已连接':'等待主控连接'):'管理可复用技能、计划和执行设备。',b('refresh','刷新')+
      (!remote&&!data.linked?b('batch','分配任务','',true):''))+
      '<div id="fleet-panel"><div class="fleet-stats">'+[['在线设备',nodes.filter(n=>n.online).length],['执行与排队',active.length],['等待确认',waiting.length]].map(([k,v])=>
        '<div><small>'+k+'</small><strong>'+v+'</strong></div>').join('')+'</div>'+
      (data.problem?'<p class="warning">'+esc(data.problem)+'</p>':'')+
      '<div class="row fleet-tabs">'+(remote?[['jobs','任务'],['devices','设备']]:[['jobs','任务'],['skills','技能库'],['schedule','定时计划'],['devices','设备']]).map(([id,label])=>b('tab',label,id,id===tab)).join('')+'</div>'
    let body
    if(tab==='jobs')body=block('最近任务','',jobs.map(j=>row(j.name+' · '+state[j.state],
      at(j.updated)+' · '+(nodes.find(n=>n.id===j.node)?.name||j.target)+' · 调用 '+j.calls+' / '+j.limit+' 次',
      b('show','查看',j.id,!!j.approved===false&&['approval','receipt','review'].includes(j.state))+b('group','查看汇总',j.group))).join('')||
      '<p>暂无任务。可从技能库学习已验收的电脑任务，或创建一份报告技能。</p>')+
      (!remote&&results.length?block('节点成果','',results.map(r=>row(r.id,at(r.at),b('result','查看结果',r.id))).join('')):'')
    if(tab==='skills'&&!remote)body=block('可复用技能',b('import','导入')+b('new','新建技能','',true),
      skills.map(s=>row(s.name+' · '+(s.enabled?'已启用':'待授权'),s.id+' · '+kind[s.kind]+' · v'+s.version+' · 完成 '+s.uses+' 次',
        b('history','版本',s.id)+b('enable',s.enabled?'重新授权':'核对与启用',s.id,!s.enabled)+
        (s.enabled?b('disable','停用',s.id)+(!data.linked?b('run','执行',s.id,true):''):''))).join('')||'<p>从已验收的任务学习，或先新建一个仅处理指定文本的技能。</p>')+
      block('按使用习惯推荐','',habits.map(h=>row(h.goal,h.app+' · '+(h.lane==='semantic'?'控件':'截图')+' · 已验收 '+h.count+' 次',b('learn','提炼技能',h.id))).join('')||
        '<p>完成并验收电脑任务后，这里会列出常用流程。</p>')
    if(tab==='schedule'&&!remote)body=block('定时执行',data.linked?'':b('schedule','新建计划','',true),
      schedules.map(s=>row(s.key.split('@')[0]+' · '+(s.enabled?'启用':'暂停'),s.cron+' · '+s.zone+' · 下次 '+at(s.next)+' '+(s.reason||''),b('unschedule','移除计划',s.id))).join('')||
      '<p>请先为技能勾选允许定时执行。上次任务未结束时自动跳过本次触发。</p>')
    if(tab==='skills'&&!remote)body+=block('内置示例','',data.examples.map(({spec})=>row(spec.name,spec.goal,
      b('example','预览示例',spec.id))).join(''))
    if(tab==='devices')body=block('执行设备',remote?'':data.linked?b('leave','断开主控'):b('join','作为节点加入')+b('grant','注册设备','',true),
      nodes.map(n=>row(n.name+' · '+(n.revoked?'已撤销':n.online?'在线':'离线'),[n.kind==='vm'?'虚拟机':n.kind==='local'?'本机':'电脑',
        n.stats?n.stats.platform+' · '+n.stats.cpus+' 核 · 可用内存 '+n.stats.memory+' MB':'尚未上报',
        n.busy?'正在运行 '+n.busy:'',n.allowed?'许可 '+n.allowed.join('、'):'',n.skills.length?'可用 '+n.skills.join('、'):'',n.id==='local'?'':'授权至 '+at(n.expires)].filter(Boolean).join(' · '),
        remote||n.revoked||n.id==='local'?'':b('revoke','撤销',n.id))).join('')+
      (remote?'':'<p>跨设备调度需在主控启用 HTTPS 和 <code>--allow-fleet</code>。在已准备好的独立电脑或虚拟机内安装 Agent，导入相同版本的技能，并单独授权。</p>'))
    return head+body+'</div>'
  }
  async function change(action,id,options={}){
    const result=await call(action,id,{...options,confirm:true})
    close()
    if(action==='run'||action==='retry')tab='jobs'
    if(action==='schedule')tab='schedule'
    await load()
    render()
    if(action==='grant')return open('保存设备凭据','<p>只显示一次，请仅交给指定设备。首台连接的实例将绑定此凭据。</p>'+code(result.credential))
    if(action==='decide')return notify('已提交本次确认，等待节点回执。')
    notify('已保存')
  }
  const download=(name,text)=>{
    const link=document.createElement('a')
    link.href=URL.createObjectURL(new Blob([text],{type:typeof text==='string'?'text/plain;charset=UTF-8':'application/octet-stream'}))
    link.download=name
    link.click()
    setTimeout(()=>URL.revokeObjectURL(link.href),5000)
  }
  async function show(id){
    const j=await call('show',id)
    selected=j
    const p=j.pending
    open(j.name+' · '+state[j.state],'<p>'+esc(j.id)+' · '+esc(j.node||j.target)+' · 模型调用 '+j.calls+' / '+j.limit+' 次</p>'+
      (j.reason?'<p>'+esc(j.reason)+'</p>':'')+
      (j.file?code(j.file)+b('attachment','下载成果文件',j.id):'')+
      (j.output?code(j.output)+'<small>SHA-256 '+esc(j.sha256)+'</small>'+b('download','下载文本',j.id)+(!data.remote&&!data.service?b('write','保存到工作区',j.id):''):'')+
      (p?code(p.review)+(p.answer?code(p.answer):'')+'<p>授权截止 '+esc(at(p.expires))+'。请核对本次参数和实际结果。</p>'+
        (j.image?b('frame','查看授权截图',id):'')+b('decide',j.state==='review'?'确认验收':j.state==='receipt'?'确认分享观察':'批准这一步',id,true):'')+
      '<div class="row">'+b('show','刷新',id)+(pending.includes(j.state)?b('pause','暂停',id)+b('cancel','停止',id):'')+
      (!data.remote&&!j.retried&&['uncertain','failed','paused'].includes(j.state)?b('retry','核对后改派',id):'')+'</div>')
  }
  function editor(spec={}){
    const win=spec.kind==='window'
    open(win?'核对学习结果':'编辑技能',form('save',spec.id,field('skillId','英文编号',spec.id||'')+field('name','名称',spec.name||'')+
      (win?'<p>'+esc(spec.app)+' · '+esc(spec.lane)+'</p>'+code(spec.steps):pick('kind','技能类型',['report','browser','transfer'].map(k=>option(k,kind[k],k===spec.kind)).join(''))+
      field('url','公开 HTTPS 网页，仅浏览器技能需要',spec.url||'',true))+
      area('goal','任务目标',spec.goal||'')+'<p>请移除私人内容。保存已有编号会创建新版本、停用旧授权并暂停对应计划。</p>','保存新版本'))
  }
  async function enable(id){
    const {spec,hash}=await call('export',id)
    draft={spec,hash}
    const needModel=['window','report'].includes(spec.kind)
    models=needModel?await call('models'):[]
    open('授权 · '+spec.name,form('enable',id,code(spec)+
      check('dispatch','仅用于分配到其他节点，本机不执行')+
      (needModel?pick('model','本机接收模型',models.map((m,i)=>option(i,m.name+' · '+m.model)).join('')):'')+
      (spec.kind==='window'?(spec.app==='opencot-pad'?check('virtual','允许每次在本机新建专用虚拟桌面，最长 15 分钟，结束后清空'):'')+
        field('title','授权窗口的完整标题',spec.app==='opencot-pad'?'OpenCoT Pad':'',true)+check('auto','同窗口后续观察自动分享给模型')+
        check('navigation','自动批准已学习的唯一控件聚焦、展开或折叠，每步仅一次')+
        check('finish','允许自动验收未派发任何操作的只读结果')+
        (spec.lane==='visual'?check('screens','允许向主控及所选渠道共享待审批截图'):''):'')+
      (['transfer','report'].includes(spec.kind)?field('file','固定工作区文本路径（每次读取最新内容）','',true):'')+
      (spec.kind!=='browser'?check('moreInput','允许接收任务补充材料'):'')+
      (!data.service&&spec.app!=='opencot-pad'&&['window','transfer'].includes(spec.kind)?check('attachments','允许传输成果附件（上限 2 MiB）')+
        field('resultFile','可选，固定回传文件路径。窗口任务要求文件有更新。','',true):'')+
      check('peer','允许已配对的主控在本机调用这个版本')+
      check('schedule','允许定时运行')+pick('channel','允许指挥的主人私聊',option('','关闭')+
        data.channels.map(([v,k])=>option(v,k)).join(''))+target()+
      check('returnText','允许回传审批详情和结果正文')+
      '<p class="warning">启用后可按以上范围自动读取和处理数据，可能产生模型费用。重新授权将停止旧任务并暂停原计划。</p>','确认启用'))
  }
  async function click(a,id){
    if(a==='refresh'){await load();return render()}
    if(a==='tab'){tab=id;return render()}
    if(a==='show')return show(id)
    if(a==='new'){draft=null;return editor()}
    if(a==='result')return open('节点结果',code((await call('result',id)).output))
    if(a==='group'){
      const g=await call('group',id)
      return open('批次汇总','<p>共 '+g.results.length+' 项 · 模型调用 '+g.calls+' 次</p>'+g.results.map(r=>
        '<h3>'+esc(r.name)+' · '+state[r.state]+'</h3>'+code(r.output||'等待结果')).join('')+b('group','刷新',id))
    }
    if(a==='learn')return open('学习已验收的工作',form('learn',id,field('skill','英文编号')+field('name','技能名称'),'生成草稿'))
    if(a==='example'){
      const item=data.examples.find(s=>s.spec.id===id)
      return open('预览示例',code(item.spec)+form('example',id,'<p>导入后默认停用。若已有同名技能，导入新版本将暂停其任务和计划。</p>','核验并导入'))
    }
    if(a==='enable')return enable(id)
    if(a==='history'){
      const s=await call('history',id)
      return open('技能版本',s.history.slice().reverse().map(h=>'<h3>v'+h.version+' · '+esc(at(h.created))+'</h3>'+code(h.spec)+
        (s.hash===h.hash?b('edit','修改并另存版本',id)+b('export','导出 JSON',id):b('rollback','回到此版本',id+':'+h.hash))).join(''))
    }
    if(a==='edit'){draft=await call('export',id);return editor(draft.spec)}
    if(a==='export')return download(id+'.json',JSON.stringify(await call('export',id),null,2))
    if(a==='import')return open('导入电脑技能',form('import','',area('data','粘贴已导出的 JSON，导入后需重新授权'),'核验并导入'))
    if(a==='grant')return open('注册执行设备',form(a,'',field('name','名称')+pick('kind','设备类型',option('pc','独立电脑')+option('vm','独立虚拟机'))+
      field('skills','允许接收的技能编号，多个用逗号隔开')+field('days','凭据有效期（1 至 180 天）','30',false,'number'),'生成凭据'))
    if(a==='join')return open('连接主控',form(a,'',field('url','主控 HTTPS 地址')+field('credential','设备凭据','',false,'password')+
      area('ca','可选，私有证书的 PEM 内容','',true)+'<p>将上报本机状态和已授权的技能编号、摘要。仅连接你信任的主控。</p>','连接主控'))
    if(a==='run'||a==='schedule'||a==='batch'){
      const schedules=a==='schedule'
      const choices=data.skills.filter(s=>s.enabled&&(!schedules||s.grant.schedule))
      if(!choices.length)throw Error('请先到技能库启用符合条件的技能。')
      const fields=i=>pick('skill'+i,'技能 '+(i||''),(i?option('','跳过'):'')+choices.map(s=>option(s.id,s.name+' · v'+s.version,s.id===id)).join(''))+
        pick('target'+i,'执行位置',option('','沿用技能授权')+option('auto','自动分配')+data.nodes.filter(n=>!n.revoked).map(n=>option(n.id,n.name)).join(''))
      return open(schedules?'定时运行':'分配任务',form(a,'',fields('')+
        (schedules?field('cron','五段 Cron（例为每周五 17 点）','0 17 * * 5')+field('zone','时区',Intl.DateTimeFormat().resolvedOptions().timeZone):
        a==='batch'?fields('2')+fields('3'):'<p>只可传送已授权的文本。</p>'+area('input','补充材料','',true)+
        field('file','或发送工作区文件（需核对预览）','',true))+
        check('notify','向已授权的主人私聊通知结果')+'<p>节点会读取授权文件或调用选定模型。自动分配可能把材料传给匹配的其他设备。</p>',schedules?'创建计划':'核对并提交'))
    }
    if(a==='frame'){
      const f=await call('frame',id,{ticket:selected.pending.ticket})
      return open('待确认窗口','<img class="pc-window" alt="待审批截图" src="data:image/png;base64,'+esc(f.png)+'">'+b('show','返回',id))
    }
    if(a==='attachment'){
      const file=await call('attachment',id)
      if(file.sha256!==selected.file.sha256)throw Error('文件摘要变化，请重新检查。')
      const bytes=Uint8Array.from(atob(file.data),c=>c.charCodeAt(0))
      const calculated=Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256',bytes)),n=>n.toString(16).padStart(2,'0')).join('')
      if(calculated!==file.sha256)throw Error('成果文件校验失败。')
      return download(file.name,bytes)
    }
    if(a==='download')return download('result-'+id+'.txt',selected.output)
    if(a==='write')return open('保存结果',form(a,id,field('path','工作区新文件名','report-'+id+'.txt'),'新建文件'))
    if(a==='retry')return open('重新派发',form(a,id,target()+
      check('checked','我已核对上次执行结果，确认可以新建任务再次执行，重新计算调用上限。'),'确认再次执行'))
    if(a==='decide')return change(a,id,{ticket:selected.pending.ticket})
    const tips={pause:'暂停派发。已经提交的操作可能仍会完成。',cancel:'停止任务。已发出的操作无法撤销。',disable:'停用后现有任务和计划将停止。',
      rollback:'切回该版本并清除原授权，启用前需要重新确认。',unschedule:'删除后将不再触发新任务。',leave:'停止接收任务并移除本机保存的主控连接。',revoke:'立即拒绝该凭据的后续请求，执行过的动作仍需核对。'}
    if(tips[a]){
      const [key,version]=id.split(':')
      const opts=['disable','rollback'].includes(a)?{version,hash:skill(key).hash}:{}
      return confirmAction('确认操作',tips[a],()=>change(a,key,opts),true)
    }
  }
  async function submit(form,d){
    const {action:a,id}=form.dataset
    if(a==='learn'){draft=await call(a,id,d);return editor(draft.spec)}
    if(a==='save'){
      const spec={...draft?.spec,id:d.skillId,name:d.name,goal:d.goal,kind:d.kind||draft?.spec.kind}
      if(d.kind==='browser')spec.url=d.url
      else delete spec.url
      return change('save',null,{spec})
    }
    if(a==='example')return change('import',null,data.examples.find(s=>s.spec.id===id))
    if(a==='import')return change(a,null,JSON.parse(d.data))
    if(a==='enable'){
      const o={hash:draft.hash,title:d.title,file:d.file,resultFile:d.resultFile,local:!d.dispatch,model:models[Number(d.model)],target:d.target,channel:d.channel}
      for(const k of ['peer','virtual','auto','navigation','finish','attachments','schedule','moreInput','screens','returnText'])o[k]=!!d[k]
      return change(a,id,o)
    }
    if(a==='grant')return change(a,null,{...d,skills:d.skills.split(/[,，\s]+/).filter(Boolean),days:Number(d.days)})
    if(a==='join')return change(a,null,d)
    if(a==='write')return change(a,id,{path:d.path,sha256:selected.sha256})
    if(a==='retry')return change(a,id,{target:d.target,checked:!!d.checked})
    if(['run','schedule','batch'].includes(a)){
      const items=['','2','3'].filter(i=>d['skill'+i]).map(i=>{
        const s=skill(d['skill'+i])
        return {skill:s.id,hash:s.hash,target:d['target'+i]||s.target,notify:!!d.notify}
      })
      if(a==='schedule')return change(a,null,{...items[0],zone:d.zone,cron:d.cron})
      if(d.input)items[0].input=d.input
      if(d.file){
        const f=await call('material',null,{file:d.file})
        items[0].file=f.path
        items[0].sha256=f.sha256
        return confirmAction('发送这些文件内容',f.path+' · '+items[0].target+'\n'+f.text,()=>change('run',null,{items}))
      }
      return change('run',null,{items})
    }
  }
  return {page,load,submit,click}
}
