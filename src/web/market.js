// SPDX-License-Identifier: MIT
export function marketPanel({api,esc,btn,heading,open,confirmAction,notify,render,ready,offline,close}){
  let installed,catalog,pending,preview,updates
  const call=(action,id,options)=>api('plugin',{action:'external-'+action,id,options})
  const b=(action,title,id,primary=false)=>btn('mk-'+action,title,null,primary?'primary':'',id)
  const kinds={skill:'模型技能',tool:'文本工具',channel:'渠道模板',invalid:'不可用'}
  const pre=text=>'<pre class="ext-output">'+esc(text)+'</pre>'
  const row=(title,detail,actions)=>'<div class="focus-entry"><div><strong>'+esc(title)+'</strong><small>'+esc(detail)+'</small></div><div class="row">'+actions+'</div></div>'
  const section=(title,actions,content)=>'<section class="panel focus-list"><div class="panel-top"><h2>'+esc(title)+'</h2>'+actions+'</div>'+content+'</section>'
  const label=x=>[x.name,x.version,kinds[x.kind]].filter(Boolean).join(' · ')
  const rights={text:'处理输入文本',model:'将输入发送给当前模型，可能产生费用','owner-message':'确认后发送到已绑定的主人私聊'}
  const permissions=x=>x.permissions.map(key=>rights[key]||key).join('、')
  function details(x){
    const dependencies=Object.entries(x.requires.plugins).map(([id,version])=>id+' '+version)
    return '<p>'+esc(x.description)+'</p>'+pre([
      '插件 ID  '+x.id, '来源  '+x.ref, '权限  '+permissions(x),
      '最低 Agent 版本  '+x.requires.agent,
      x.requires.channel&&'目标渠道  '+x.requires.channel,
      dependencies.length&&'依赖工具  '+dependencies.join('、'),
      '执行步骤\n'+x.steps.map((step,i)=>(i+1)+'. '+step).join('\n'),
      '作者公钥指纹 (SHA-256)\n'+x.author,'内容摘要\n'+x.digest
    ].filter(Boolean).join('\n'))
  }
  const form=(action,fields,title,id='')=>'<form id="mk-form" data-mode="'+action+'" data-id="'+esc(id)+'">'+fields+
    '<div class="dialog-actions">'+btn('close','返回')+'<button class="btn primary" type="submit">'+esc(title)+'</button></div></form>'
  async function load(){
    const [a,c]=await Promise.all([call('list'),call('catalog')])
    installed=a.packages;catalog=c.packages
  }
  async function finish(message){
    close();updates=null;pending=null;preview=null
    await load();render();notify(message)
  }
  function page(){
    if(!installed||!ready())return offline()
    const list=installed.map(x=>{
      const update=updates?.find(a=>a.id===x.id)
      const status=update?.error||(update?.available?'可更新至 '+update.available:update?'已是最新版本':'')
      return row(label(x),x.error||[x.enabled?'已启用':'已停用',x.id,status].filter(Boolean).join(' · '),
        (x.error?'':b('info','详情',x.id)+(x.enabled?b('run','使用',x.id,true)+b('disable','停用',x.id):b('enable','启用',x.id,true))+
        (update?.available?b('update','审阅更新',x.id):'')+(x.rollback?b('rollback','回退',x.id):''))+b('uninstall','卸载',x.id))
    }).join('')
    const entries=catalog.map(x=>row(label(x),x.description,
      installed.some(y=>y.id===x.id&&y.version===x.version)?'已安装':b('review','查看权限',x.id))).join('')
    return heading('插件市场','仅本机主人可用。安装后默认停用，启用前请核对作者、权限和执行步骤。',b('source','从 GitHub 添加',null,true))+
      '<div id="mk-panel" class="stack">'+section('已安装 · '+installed.length,b('updates','检查更新'),list||'<p>从下方目录选择插件，或输入独立仓库地址。</p>')+
      section('发现插件',b('refresh','刷新目录'),entries)+'</div>'
  }
  async function review(ref){
    pending=await call('review',undefined,{ref})
    open(label(pending),details(pending)+'<p>'+esc(pending.pinned?'作者与本机记录一致，请检查新版本的权限。':'首次安装，请通过可信来源独立核对上方完整指纹。签名只证明内容来自该密钥。')+
      '</p><div class="dialog-actions">'+btn('close','取消')+b('install',pending.upgrade?'确认指纹并更新':'确认指纹并安装',pending.id,true)+'</div>')
  }
  async function click(action,id){
    const item=installed.find(x=>x.id===id)
    if(action==='refresh'){await api('plugin',{action:'refresh'});return finish('已刷新目录')}
    if(action==='updates'){
      updates=(await call('updates')).updates
      render();return notify('已检查 '+updates.length+' 个 GitHub 来源的插件')
    }
    if(action==='info')return open(label(item),details(item))
    if(action==='source')return open('从 GitHub 添加',form('source','<label>签名包来源<input required name="ref" maxlength="240" placeholder="github:owner/repo/folder@tag"></label><p>推荐固定到版本或提交。只读取声明式签名包。</p>','预览'))
    if(action==='review'){
      const x=catalog.find(a=>a.id===id)
      return review(x.offline||x.ref)
    }
    if(action==='update')return review(item.source)
    if(action==='install'){
      await call(action,id,{review:pending.review,author:pending.author,confirm:true})
      return finish('安装完成，请单独启用')
    }
    if(action==='run')return open(label(item),form('run','<label>输入文本<textarea name="text" required maxlength="8000" rows="6"></textarea></label><p>'+
      esc(item.kind==='skill'?'会将输入发送给当前模型，可能产生费用。':item.kind==='channel'?'只生成预览，确认后才会发送给已绑定的主人。':'仅处理本次输入。')+'</p>',item.kind==='channel'?'预览':'执行',id))
    if(action==='send'){
      await call(action,id,{delivery:preview.delivery,confirm:true})
      return finish('已加入主人私聊队列')
    }
    const actions={enable:['启用','启用后可手动调用。此插件可'+permissions(item)+'。'],disable:['停用','将停止接受新调用。'],rollback:['回退','恢复上一版本并停用，请重新检查后启用。'],uninstall:['卸载','移除本机包，保留作者指纹与版本记录。']}
    const [title,text]=actions[action]
    confirmAction(title+' '+item.name,text,async()=>{await call(action,id,{confirm:true});await finish('已'+title)},action==='uninstall')
  }
  async function submit(form,data){
    if(form.dataset.mode==='source')return review(data.ref.trim())
    const id=form.dataset.id
    preview=await call('run',id,{text:data.text,confirm:true})
    open(preview.channel?'发送预览 · '+preview.channel:'执行结果',pre(preview.result)+
      (preview.channel&&!preview.delivery?'<p>当前没有可用的主人私聊渠道。</p>':'')+
      '<div class="dialog-actions">'+btn('close','关闭')+(preview.delivery?b('send','确认发送给主人',id,true):'')+'</div>')
  }
  return {load,page,click,submit}
}
