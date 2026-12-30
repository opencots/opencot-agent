// SPDX-License-Identifier: MIT
import {available} from './capabilities.js'
export function folderView({api,esc,notify,icon}){
  const button=(a,title,id='',primary=false)=>'<button type="button" class="btn '+(primary?'primary':'text')+'" data-folder="'+a+'" data-id="'+esc(id)+'">'+title+'</button>'
  const selector=win=>win?button('pick','浏览…'):''
  function panel(data){
    const enabled=data.instance.state==='ready'&&available(data.instance,'folders')
    return '<section class="panel folders" aria-label="工作目录">'+
      '<div class="panel-top"><h2>工作目录</h2>'+(enabled?button('list','刷新列表'):'')+'</div>'+
      (enabled?'<small>这里设置实例默认目录。可在聊天中说「切换到 项目名 项目」单独绑定会话，或说「解除工作目录绑定」。定时任务和渠道仍使用基础目录。</small>'+
        '<div id="folder-list" aria-live="polite">正在读取…</div><div id="folder-agents" hidden></div>'+
        '<div class="folder-add"><input type="text" autocomplete="off" id="folder-path" aria-label="新工作目录完整路径" placeholder="输入已有目录或要新建的完整路径" maxlength="1024">'+
        selector(data.platform==='win32')+button('create','新建并添加')+button('add',icon('plus',15)+'添加已有目录','',true)+'</div>'+
        '<small>新建时请填写完整路径，父目录需已存在。移除仅隐藏工作目录，保留文件和工作区归属。</small>':
        '<p>'+esc(data.config.workspace)+'</p><small>此实例尚未提供目录管理，请检查启动状态和版本。</small>')+'</section>'
  }
  function mount(){
    const list=document.querySelector('#folder-list')
    const area=document.querySelector('.folders')||document.querySelector('#config')
    if(!area)return
    const panel=area.querySelector('#folder-agents')
    let state,loading=false,opened,pending
    function renderAgents(row,data){
      opened={row,...data}
      row.workspaceId=data.workspaceId
      render(state)
      panel.hidden=false
      panel.innerHTML='<div class="panel-top"><h3>'+esc(row.name)+' · 智能体</h3>'+button('close','收起')+'</div>'+
        '<small>工作区 '+esc(data.workspaceId)+' · 由本实例管理</small>'+
        (data.agents.map(a=>'<div class="folder-item"><div><b>'+esc(a.name)+'</b><small>'+(a.personal?'个人助手 · ':'')+esc(a.modelId||'未配置模型')+'</small>'+
          '<div dir="ltr">UID <code>'+esc(a.agentUid)+'</code></div></div><div>'+button('agent-rename','改名',a.agentUid)+(a.personal?'':button('agent-delete','删除',a.agentUid))+'</div></div>').join('')||
          '<p>这个工作区还没有智能体。</p>')+
        '<div class="folder-add"><input id="folder-agent-name" maxlength="80" placeholder="智能体名称，可重名" aria-label="智能体名称">'+button('agent-create','新建智能体','',true)+'</div>'+
        '<small>新建时使用实例模型，执行前询问。现有会话的归属保持不变。</small>'
    }
    async function agents(action,id){
      if(action==='close'){panel.hidden=true;opened=null;return}
      const row=action==='manage'?state.folders.find(r=>r.id===id):opened?.row
      if(!row)return
      const options={id:row.id,workspaceId:row.workspaceId,confirm:true}
      if(action==='manage'){
        if(!row.workspaceId&&!confirm('将此目录登记为本实例管理的工作区？登记后其他独立实例无法接管此目录。\n\n'+row.path))return
      }else if(action==='agent-create'){
        options.name=panel.querySelector('#folder-agent-name').value.trim()
        if(!options.name)return notify('请输入名称。',true)
        if(!pending||pending.name!==options.name||pending.workspaceId!==row.workspaceId)
          pending={name:options.name,workspaceId:row.workspaceId,key:crypto.randomUUID()}
        options.requestId=pending.key
      }else{
        const agent=opened.agents.find(a=>a.agentUid===id)
        if(!agent)return
        options.agentUid=id
        if(action==='agent-rename'){
          options.name=(await prompt('修改显示名，UID 保持不变',agent.name))?.trim()
          if(!options.name||options.name===agent.name)return
        }else if(!confirm('删除「'+agent.name+'」和其目录中的私有文件？旧会话将只读。此操作无法撤销。\n\n'+id))return
      }
      const result=await api('folders',{action,options})
      if(!area.isConnected)return
      if(action==='agent-create')pending=null
      renderAgents(row,result)
      if(action==='manage')panel.scrollIntoView({block:'nearest'})
    }
    function render(data){
      state=data
      const item=(row,actions)=>'<div class="folder-item"><div><b>'+esc(row.name)+'</b>'+
        (row.active?'<span>当前使用 · 实例默认</span>':'')+(row.bindings?'<small>'+row.bindings+' 个会话独立绑定</small>':'')+(row.id==='base'?'<small>基础目录</small>':'')+
        (row.available===false?'<small>目录不可用</small>':'')+'<div dir="ltr">'+esc(row.path)+'</div></div><div>'+actions+'</div></div>'
      list.innerHTML=data.requests.map(r=>item({...r,name:(r.action==='create'?'新建并添加':'添加已有目录')+' · 来自 '+(r.source==='local'?'本机会话':r.source)+(r.use?' · 同时绑定会话 '+r.session:'')},
        button('dismiss','忽略',r.key)+button('accept','核对',r.key,true))).join('')+
        data.folders.map(r=>item(r,(r.available?button('manage',r.workspaceId?'管理智能体':'登记工作区',r.id):'')+(r.active||!r.available?'':button('use','使用',r.id))+
          (r.active||r.bindings||r.id==='base'?'':button('remove','移除',r.id)))).join('')
    }
    async function act(action,id){
      if(loading)return
      loading=true
      try{
        if(action==='manage'||action==='close'||action.startsWith('agent-')){
          await agents(action,id)
          return
        }
        const field=area.querySelector('#folder-path,[name=workspace]')
        if(action==='pick'){
          const result=await api('folders',{action})
          if(result.path)field.value=result.path
          return
        }
        let options={}
        if(action!=='list'){
          const request=state?.requests.find(r=>r.key===id)
          const path=request?.path||state?.folders.find(r=>r.id===id)?.path||field.value.trim()
          if(!path)return notify('请先填写完整路径。',true)
          const verb={add:'添加已有目录',create:'新建并添加目录',remove:'从列表移除，保留磁盘文件',use:'切换实例默认目录，保留各会话的独立绑定',dismiss:'忽略请求'}[request&&action==='accept'?request.action:action]
          if(!verb||!confirm(verb+(request?.use&&action==='accept'?'并绑定到会话 '+request.session:'')+'？\n\n'+path))return
          options={confirm:true,...(request?{key:id}:id?{id}:{path})}
        }
        const result=await api('folders',{action,options})
        if(!area.isConnected)return
        if(panel){panel.hidden=true;opened=null}
        render(result)
        if(['create','add'].includes(action))field.value=''
        if(action!=='list')notify(action==='use'?'已切换，未独立绑定的本机会话将使用该目录。':'工作目录列表已更新。')
      }catch(e){
        if(action==='list')list.textContent='暂时无法读取，请刷新列表。'
        notify(/^[\u3400-\u9fff]/.test(e.message)?e.message:'请核对本机路径、目录权限和实例状态。',true)
      }finally{loading=false}
    }
    area.addEventListener('click',e=>{
      const b=e.target.closest('[data-folder]')
      if(b)void act(b.dataset.folder,b.dataset.id)
    })
    if(list)void act('list')
  }
  return {mount,panel,selector}
}
