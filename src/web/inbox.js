// SPDX-License-Identifier: MIT
// A view of a single authenticated instance. Only the local owner receives
// snippets, work actions or the companion handoff.
export function inboxView({api,esc,icon,stamp,open,notify,remote,drafts}){
  let rows=[],active,last,tracking=false,query='',listTimer=0
  const find=s=>document.querySelector(s)
  const valid=s=>/^(?!probe-)[a-zA-Z0-9_-]{1,64}$/.test(s)
  const loose=s=>s==='main'?'主会话':s==='pet'?'桌宠会话':/^(chat|pet)-[a-f0-9]{32}$/.test(s)?'新会话':s
  function layout(name,data,center,picker,work){
    active=name
    last=null
    query=''
    const instance=remote?'远程服务':data.instance.name||'默认'
    return '<section class="inbox" aria-label="会话">'+
      '<aside class="ib-side"><div class="ib-identity"><span class="ib-mark">'+icon('conversation',20)+'</span><div><b>'+esc(instance)+'</b><small><i></i> 在线 · '+(remote?'远程':'本机')+'</small></div><button type="button" data-ib="list" class="btn text ib-close-list">返回</button></div>'+
      '<button class="btn ib-new" type="button" data-ib="new">'+icon('plus',16)+'新会话</button>'+
      '<form id="pick"><input id="thread" name="name" autocomplete="off" aria-label="搜索会话或打开编号" placeholder="搜索会话或打开编号" maxlength="64" list="threads"><datalist id="threads"></datalist><button class="btn text" aria-label="打开会话">'+icon('arrow',16)+'</button></form>'+
      '<div class="ib-tabs"><button type="button" data-ib="mine" aria-pressed="true">我的会话</button>'+
      (remote?'':'<button type="button" data-ib="channels" aria-pressed="false">外部渠道</button>')+'</div>'+
      '<div class="ib-list"></div><div class="ib-channels" hidden>'+
      '<div class="ib-sources">正在读取…</div>'+
      '<small>渠道消息各自保留，只在对应渠道回复。</small><button type="button" class="btn text" data-page="plugins">管理渠道</button></div></aside>'+
      '<section class="workspace ib-pane"><div class="ib-heading"><button type="button" class="btn text ib-menu" data-ib="list" aria-label="会话列表">'+icon('layers',17)+'</button>'+
      '<div class="ib-name"><strong id="current-name">'+esc(loose(name))+'</strong><small>'+esc(instance)+' · 个人会话</small></div>'+
      (remote?'':'<button type="button" class="btn text" data-ib="edit">改名</button>')+
      '<button class="btn text ib-new-mobile" type="button" data-ib="new" aria-label="新会话">'+icon('plus',17)+'</button></div>'+
      '<form class="ib-edit" hidden><input aria-label="修改会话标题" maxlength="48" required><button class="btn primary">保存</button><button type="button" class="btn" data-ib="edit">取消</button></form>'+
      '<div class="ib-model">'+picker+'</div>'+center+'</section>'+work+'</section>'
  }
  function draw(){
    const list=find('.ib-list')
    if(!list)return
    const visible=rows.filter(s=>[s.name,s.title||loose(s.name)].join(' ').toLowerCase().includes(query.toLowerCase()))
    const html=visible.map(s=>{
      const title=s.title||loose(s.name)
      const draft=drafts.get(s.name)
      const subtitle=draft?'[草稿] '+draft.slice(0,56):s.snippet||(s.name==='main'?'常用对话':s.name===title?'个人会话':s.name)
      return '<button type="button" data-ib="open" data-key="'+esc(s.name)+'" aria-label="'+esc(title)+'" '+(s.name===active?'aria-current="true"':'')+
        '><span><b>'+esc(title)+'</b><small>'+(s.name==='main'?(s.unread&&s.name!==active?'置顶 · 未读':'置顶'):s.unread&&s.name!==active?'<em>未读</em>':s.updated?stamp(s.updated).slice(0,5):'')+'</small></span><small>'+esc(subtitle)+'</small></button>'
    }).join('')||'<small>没有匹配的会话</small>'
    if(list.rendered!==html){list.innerHTML=html;list.rendered=html}
  }
  function fill(sessions,channels=[]){
    const sources=find('.ib-sources')
    if(sources&&!remote){
      const labels={ready:'已连接',offline:'离线',disabled:'已停用',starting:'连接中',blocked:'不可用',failed:'连接失败'}
      sources.innerHTML=channels.map(c=>'<p><b>'+esc(c.label)+'</b> · '+esc(labels[c.state]||'离线')+
        (c.pending?'<br>待处理 '+esc(c.pending)+' 项':'')+(c.review?' · 需核对 '+esc(c.review)+' 项':'')+'</p>').join('')||'<p>暂无已安装渠道</p>'
    }
    rows=[...sessions]
    if(!rows.some(s=>s.name==='main'))rows.unshift({name:'main'})
    if(!rows.some(s=>s.name===active))rows.splice(1,0,{name:active})
    for(const [name,draft] of drafts)if(draft&&!rows.some(s=>s.name===name))rows.push({name})
    find('#threads').innerHTML=rows.map(s=>'<option value="'+esc(s.name)+'">'+esc(s.title||loose(s.name))+'</option>').join('')
    draw()
  }
  function loaded(list,result){
    last=result
    const name=find('#current-name')
    name.textContent=result.title||loose(active)
    name.title=active
    fill(list.sessions,list.channels)
    const item=rows.find(s=>s.name===active)
    if(item&&result.title){item.title=result.title;draw()}
  }
  function delta(){
    const after=last?.messages.at(-1)?.id
    return after?{after}:{}
  }
  function merge(result){
    if(!result.after)return
    if(!last||last.messages.at(-1)?.id!==result.after)throw Error('会话已变化，请重新打开。')
    result.messages=[...last.messages,...result.messages].slice(-result.size)
  }
  function seen(){
    if(!last||remote||document.hidden||!last.rev||!find('.ib-pane')||last.ack)return
    const entry=last
    const stream=find('.ib-pane .stream')
    if(stream.scrollHeight-stream.clientHeight-stream.scrollTop>64)return
    entry.ack=true
    api('conversation',{session:active,action:'seen',rev:entry.rev}).catch(()=>{entry.ack=false})
  }
  async function tick(refresh){
    const pane=find('.ib-pane'),snapshot=last
    if(!pane||remote||document.hidden||tracking||!snapshot)return
    tracking=true
    try{
      const status=await api('conversation',{action:'pulse',session:active})
      if(!pane.isConnected||last!==snapshot)return
      if(status.rev!==snapshot.rev||status.boot!==snapshot.boot||status.title!==snapshot.title||status.busy!==snapshot.busy){
        await refresh(true)
      }else if(Date.now()>=listTimer){
        listTimer=Date.now()+10000
        const list=await api('conversation',{action:'list'})
        if(pane.isConnected&&last===snapshot)fill(list.sessions,list.channels)
      }
      seen()
    }finally{tracking=false}
  }
  function pick(value){
    const q=value.trim()
    const matches=rows.filter(s=>s.title===q)
    if(!q)return notify('请选择会话，或点「新会话」。',true)
    if(matches.length>1)return notify('有多个同名会话，请从列表中选择。',true)
    const name=rows.find(s=>s.name===q)?.name||matches[0]?.name||q
    if(!valid(name))return notify('请输入已有会话标题或有效的会话编号。',true)
    open(name)
  }
  document.addEventListener('input',e=>{
    if(e.target.id==='thread'){query=e.target.value;draw()}
    if(e.target.matches('.ib-pane textarea'))queueMicrotask(draw)
  })
  document.addEventListener('click',e=>{
    const b=e.target.closest('[data-ib]')
    if(!b)return
    const a=b.dataset.ib,root=b.closest('.inbox')
    if(a==='open')open(b.dataset.key)
    if(a==='new')open('chat-'+crypto.randomUUID().replaceAll('-',''))
    if(a==='edit'){
      const form=find('.ib-edit')
      form.hidden=!form.hidden
      if(!form.hidden){form.querySelector('input').value=find('#current-name').textContent;form.querySelector('input').select()}
    }
    if(a==='list')root.classList.toggle('ib-browse')
    if(a==='mine'||a==='channels'){
      find('.ib-list').hidden=a==='channels'
      find('.ib-channels').hidden=a==='mine'
      for(const tab of root.querySelectorAll('.ib-tabs button'))tab.setAttribute('aria-pressed',tab===b?'true':'false')
    }
  })
  async function rename(form){
    const title=form.querySelector('input').value.trim()
    if(!title)return notify('请输入标题。',true)
    const result=await api('conversation',{session:active,action:'rename',title})
    if(!form.isConnected)return
    form.hidden=true
    find('#current-name').textContent=result.title
    const row=rows.find(s=>s.name===active)
    if(row)row.title=result.title
    if(last)last.title=result.title
    draw()
  }
  return {layout,loaded,delta,merge,pick,tick,rename,seen,reset(){last=null;rows=[];query=''}}
}
