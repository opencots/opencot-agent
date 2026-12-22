// SPDX-License-Identifier: MIT
import {enginesPanel} from './engines.js'
export function marketPanel({api,service,esc,btn,heading,open,confirmAction,notify,render,ready,offline,close}){
  let installed,catalog,pending,preview,updates,servers=[],mcpTicket
  const call=(action,id,options)=>api('plugin',{action:'external-'+action,id,options})
  const b=(action,title,id,primary=false)=>btn('mk-'+action,title,null,primary?'primary':'',id)
  const mcp=(action,id,options)=>api('mcp',{action,id,options})
  const kinds={adapter:'独立双向渠道',skill:'模型技能',tool:'文本工具',channel:'渠道模板',invalid:'不可用'}
  const pre=text=>'<pre class="ext-output">'+esc(text)+'</pre>'
  const row=(title,detail,actions)=>'<div class="focus-entry"><div><strong>'+esc(title)+'</strong><small>'+esc(detail)+'</small></div><div class="row">'+actions+'</div></div>'
  const section=(title,actions,content)=>'<section class="panel focus-list"><div class="panel-top"><h2>'+esc(title)+'</h2>'+actions+'</div>'+content+'</section>'
  const label=x=>[x.name,x.version,kinds[x.kind]].filter(Boolean).join(' · ')
  const rights={'owner-dm':'接收绑定主人的私聊',reply:'仅回复绑定会话',text:'处理输入文本',model:'将输入发送给当前模型，可能产生费用','owner-message':'确认后发送到已绑定的主人私聊'}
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
  const engines=enginesPanel({api,b,esc,row,section,open,confirmAction,finish,pre,form,btn})
  async function load(){
    if(!service())await engines.load()
    const [a,c]=await Promise.all([call('list'),call('catalog')])
    installed=a.packages;catalog=c.packages
    servers=service()?[]:(await mcp('list')).servers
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
      if(x.kind==='adapter')return row(label(x),[x.id,x.bound?(x.enabled?(x.online?'在线':'等待适配器'):'已绑定，待启用'):'待绑定',status].filter(Boolean).join(' · '),
        b('info','详情',x.id)+(x.bound?b('queue','收发队列',x.id)+(x.enabled?b('disable','停用',x.id):b('enable','启用',x.id,true)):b('bind','绑定说明',x.id,true))+
        (update?.available?b('update','审阅更新',x.id):'')+(x.rollback?b('rollback','回退',x.id):'')+b('uninstall','卸载',x.id))
      return row(label(x),x.error||[x.enabled?'已启用':'已停用',x.id,status].filter(Boolean).join(' · '),
        (x.error?'':b('info','详情',x.id)+(x.enabled?b('run','使用',x.id,true)+b('disable','停用',x.id):b('enable','启用',x.id,true))+
        (update?.available?b('update','审阅更新',x.id):'')+(x.rollback?b('rollback','回退',x.id):''))+b('uninstall','卸载',x.id))
    }).join('')
    const entries=catalog.map(x=>row(label(x),x.description,
      installed.some(y=>y.id===x.id&&y.version===x.version)?'已安装':b('review','查看权限',x.id))).join('')
    return heading('插件市场','仅本机主人可用。安装后默认停用，启用前请核对作者、权限和执行步骤。',b('source','从 GitHub 添加',null,true))+
      '<div id="mk-panel" class="stack">'+section('已安装 · '+installed.length,'<div class="row">'+b('updates','检查更新')+b('batch-review','批量审阅')+'</div>',list||'<p>从下方目录选择插件，或输入独立仓库地址。</p>')+
      section('发现插件',b('refresh','刷新目录'),entries)+
      (service()?'':engines.page()+section('本地 MCP 工具',b('mcp-help','登记说明'),servers.map(x=>row(x.id+' · '+(x.enabled?'已启用':'已停用'),x.catalog.map(t=>t.tool).join(' · '),
        b('mcp-info','详情',x.id)+b(x.enabled?'mcp-disable':'mcp-enable',x.enabled?'停用':'启用',x.id)+b('mcp-remove','移除',x.id))).join('')||'<p>在本机命令行登记已审核的工具，启用后可在自主目标或电脑任务中逐次审批调用。</p>'))+'</div>'
  }
  async function review(ref){
    pending=await call('review',undefined,{ref})
    open(label(pending),details(pending)+'<p>'+esc(pending.kind==='adapter'&&pending.upgrade?'更新会撤销当前绑定，请先核对未投递消息。':pending.pinned?'作者与本机记录一致，请检查新版本的权限。':'首次安装，请通过可信来源独立核对上方完整指纹。签名只证明内容来自该密钥。')+
      '</p><div class="dialog-actions">'+btn('close','取消')+b('install',pending.upgrade?'确认指纹并更新':'确认指纹并安装',pending.id,true)+'</div>')
  }
  async function click(action,id){
    if(action.startsWith('rt-'))return engines.click(action,id)
    const item=installed.find(x=>x.id===id)
    if(action==='bind')return open('绑定独立渠道','<p>在本机终端通过标准输入提供 owner 和 conversation。绑定结果包含私密凭据，仅交给已审核的本地适配器。完成后在这里启用。</p>'+pre('opencot-agent plugin external-bind '+id+' --confirm')+'<small>停用、更新或回退会撤销绑定，请核对未投递的消息。</small>')
    if(action==='queue'){
      const {messages}=await call('queue',id)
      return open('收发队列 · '+id,messages.map(m=>row('#'+m.seq+' · '+m.state,'分段 '+(m.part||0)+' · 重试 '+(m.retries||0),m.state==='uncertain'&&item.enabled?b('retry','核对后重发',id+':'+m.seq):'')).join('')||'<p>暂无消息。</p>')
    }
    if(action==='retry'){
      const [server,seq]=id.split(':')
      return confirmAction('重新投递 #'+seq,'消息可能已经送达。请先核对目标渠道，确认尚未送达后再重发。',async()=>{
        await call('retry',server,{seq:Number(seq),confirm:true});await finish('已重新排队')
      },true)
    }
    if(action==='mcp-help')return open('登记本地 MCP 工具','<p>仅限本机普通实例。核对入口代码及 SHA-256 后，从命令行通过标准输入提供 entry、sha256 和 tools。登记会启动本地程序读取工具声明，请只选择可信代码。</p>'+pre('opencot-agent mcp register 服务编号 --confirm'))
    if(action==='mcp-info'){
      const x=servers.find(s=>s.id===id)
      return open('本地 MCP · '+id,pre('SHA-256\n'+x.sha256)+x.catalog.map((t,i)=>row(t.tool,t.description,x.enabled?b('mcp-review','试用',id+':'+i):'')).join(''))
    }
    if(action==='mcp-review'){
      const [server,n]=id.split(':')
      const t=servers.find(s=>s.id===server).catalog[n]
      return open('试用 · '+t.tool,pre(JSON.stringify({fields:t.fields,required:t.required},null,2))+form('mcp','<label>输入参数（JSON）<textarea rows="4" name="args" required maxlength="8000">{}</textarea></label>','预览调用',id))
    }
    if(action==='mcp-call'){
      const result=await mcp('call',id,{ticket:mcpTicket,confirm:true})
      return open('MCP 工具回执',pre(result.output)+(result.truncated?'<small>结果过长，已截断。</small>':''))
    }
    if(['mcp-enable','mcp-disable','mcp-remove'].includes(action)){
      const title={'mcp-enable':'启用','mcp-disable':'停用','mcp-remove':'移除'}[action]
      return confirmAction(title+' '+id,action==='mcp-enable'?'模型可申请使用这个服务，实际调用仍需确认。':'未执行的审批将失效。不会删除你的入口文件。',async()=>{await mcp(action.slice(4),id,{confirm:true});await finish('已'+title)},action==='mcp-remove')
    }
    if(action==='refresh'){await api('plugin',{action:'refresh'});return finish('已刷新目录')}
    if(action==='batch-review'){
      const {packages,skipped,ticket}=await call(action)
      const body=packages.map(x=>'<h3>'+esc(x.name+' · '+x.previousVersion+' → '+x.version)+'</h3>'+details(x)).join('')
      return open('批量审阅 · '+packages.length+' 个更新',(body||'<p>没有可批量安装的更新。</p>')+
        skipped.map(x=>row(x.id,x.error,'')).join('')+
        (ticket?'<p>请核对以上全部签名与权限。安装后全部停用，可逐个启用或回退。任一项安装失败将撤销整批变更。</p>':'')+
        '<div class="dialog-actions">'+btn('close','关闭')+(ticket?b('batch-apply','确认全部指纹并更新',ticket,true):'')+'</div>')
    }
    if(action==='batch-apply'){
      const {packages}=await call(action,id,{confirm:true})
      return finish('已更新 '+packages.length+' 个插件，请逐个启用')
    }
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
      return finish(pending.kind==='adapter'?'安装完成，请先在本机绑定主人再启用':'安装完成，请单独启用')
    }
    if(action==='run')return open(label(item),form('run','<label>输入文本<textarea name="text" required maxlength="8000" rows="6"></textarea></label><p>'+
      esc(item.kind==='skill'?'会将输入发送给当前模型，可能产生费用。':item.kind==='channel'?'只生成预览，确认后才会发送给已绑定的主人。':'仅处理本次输入。')+'</p>',item.kind==='channel'?'预览':'执行',id))
    if(action==='send'){
      await call(action,id,{delivery:preview.delivery,confirm:true})
      return finish('已加入主人私聊队列')
    }
    const actions={enable:['启用','启用后可手动调用。此插件可'+permissions(item)+'。'],disable:['停用','将停止接受新调用。'],rollback:['回退','恢复上一版本并停用，请重新检查后启用。'],uninstall:['卸载','移除本机包，保留作者指纹与版本记录。']}
    const [title,text]=actions[action]
    confirmAction(title+' '+item.name,text+(item.kind==='adapter'&&action!=='enable'?'本次操作还会撤销绑定并停止未完成的投递。':''),async()=>{await call(action,id,{confirm:true});await finish('已'+title)},action==='uninstall')
  }
  async function submit(form,data){
    if(form.dataset.mode==='source')return review(data.ref.trim())
    const id=form.dataset.id
    if(form.dataset.mode==='engine')return engines.review(id,data.input)
    if(form.dataset.mode==='mcp'){
      const [server,n]=id.split(':')
      const tool=servers.find(s=>s.id===server).catalog[n].tool
      const {review,ticket}=await mcp('review',server,{tool,args:JSON.parse(data.args)})
      mcpTicket=ticket
      return open('确认调用本地工具',pre(JSON.stringify(review,null,2))+'<p>确认后会调用本地程序。请核对所有参数和潜在影响。</p><div class="dialog-actions">'+btn('close','取消')+b('mcp-call','确认调用',server,true)+'</div>')
    }
    preview=await call('run',id,{text:data.text,confirm:true})
    open(preview.channel?'发送预览 · '+preview.channel:'执行结果',pre(preview.result)+
      (preview.channel&&!preview.delivery?'<p>当前没有可用的主人私聊渠道。</p>':'')+
      '<div class="dialog-actions">'+btn('close','关闭')+(preview.delivery?b('send','确认发送给主人',id,true):'')+'</div>')
  }
  return {load,page,click,submit}
}
