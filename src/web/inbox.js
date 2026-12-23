// SPDX-License-Identifier: MIT
// A view of a single authenticated instance. Only the local owner receives
// snippets, work actions or the companion handoff.
import {channelView} from './channel-center.js'
export function inboxView({api,esc,icon,stamp,open,notify,remote,drafts,inflight}){
  const channels=channelView({api,esc,stamp,icon,notify})
  let rows=[],active,last,tracking=false,query='',listTimer=0
  let hits=[],seq=0,debounce,archived=false,candidates=[]
  const find=s=>document.querySelector(s)
  const valid=s=>/^(?!probe-)[a-zA-Z0-9_-]{1,64}$/.test(s)
  const loose=s=>s==='main'?'主会话':s==='pet'?'桌宠会话':/^(chat|pet)-[a-f0-9]{32}$/.test(s)?'新会话':s
  function layout(name,data,center,picker,work){
    channels.close()
    active=name
    last=null
    query='';hits=[];archived=false;seq++
    const instance=remote?'远程服务':data.instance.name||'默认'
    return '<section class="inbox" aria-label="会话">'+
      '<aside class="ib-side"><div class="ib-identity"><span class="ib-mark">'+icon('conversation',20)+'</span><div><b>'+esc(instance)+'</b><small><i></i> 在线 · '+(remote?'远程':'本机')+'</small></div><button type="button" data-ib="list" class="btn text ib-close-list">返回</button></div>'+
      '<button class="btn ib-new" type="button" data-ib="new">'+icon('plus',16)+'新会话</button>'+
      '<form id="pick"><input id="thread" name="name" autocomplete="off" aria-label="搜索会话" placeholder="'+(remote?'搜索会话':'搜索标题或正文')+'" maxlength="64"><button class="btn text" data-ib="id" type="button" title="用左侧输入的会话编号打开">按编号打开</button></form>'+
      '<div class="ib-tabs"><button type="button" data-ib="mine" aria-pressed="true">我的会话</button>'+
      (remote?'':'<button type="button" data-ib="archive" aria-pressed="false">归档</button><button type="button" data-ib="channels" aria-pressed="false">外部渠道</button>')+'</div>'+
      '<div class="ib-list"></div><div class="ib-channels" hidden>'+
      (remote?'':channels.side)+'</div></aside>'+(remote?'':channels.panel())+
      '<section class="workspace ib-pane"><div class="ib-heading"><button type="button" class="btn text ib-menu" data-ib="list" aria-label="会话列表">'+icon('layers',17)+'</button>'+
      '<div class="ib-name"><strong id="current-name">'+esc(rows.find(row=>row.name===name)?.title||(/^(chat|pet)-[a-f0-9]{32}$/.test(name)?'正在打开会话…':loose(name)))+'</strong><small id="ib-space">'+esc(instance)+' · 个人会话</small></div>'+
      (remote?'':'<button type="button" class="btn text" data-ib="edit">改名</button>')+
      '<button class="btn text ib-new-mobile" type="button" data-ib="new" aria-label="新会话">'+icon('plus',17)+'</button></div>'+
      '<form class="ib-edit" hidden><input aria-label="修改会话标题" maxlength="48" required><button class="btn primary">保存</button><button type="button" class="btn" data-ib="edit">取消</button></form>'+
      '<div class="ib-model">'+picker+(remote?'':'<div class="ib-flags"></div>')+'</div>'+center+'</section>'+work+'</section>'
  }
  function draw(){
    const list=find('.ib-list')
    if(!list)return
    const flags=find('.ib-flags'),current=rows.find(s=>s.name===active)
    if(flags&&current&&active!=='main')flags.innerHTML='<button data-ib="pin">'+(current.pinned?'取消置顶':'置顶')+'</button><button data-ib="hide">'+(current.archived?'移回会话':'归档')+'</button>'
    const visible=rows.filter(s=>query?[s.name,s.title||loose(s.name)].join(' ').toLowerCase().includes(query.toLowerCase()):!!s.archived===archived)
    const mark=text=>{
      const i=query?text.toLowerCase().indexOf(query.toLowerCase()):-1
      return i<0?esc(text):esc(text.slice(0,i))+'<mark>'+esc(text.slice(i,i+query.length))+'</mark>'+esc(text.slice(i+query.length))
    }
    const groups=new Set(),today=new Date().toDateString()
    candidates=visible.map(s=>({name:s.name}))
    const html=visible.map(s=>{
      const title=s.title||loose(s.name)
      const draft=!inflight.has(s.name)&&drafts.get(s.name)
      const subtitle=draft?'[草稿] '+draft.slice(0,56):(s.boundFolder?'['+s.boundFolder+'] ':'')+(s.snippet||(s.name==='main'?'常用对话':s.name===title?'个人会话':s.name))
      const state=[s.waiting?'待审批':s.busy||inflight.has(s.name)?'正在回复':'',s.alerts?'有通知':s.unread?'未读':''].filter(Boolean).join(' · ')
      const group=s.pinned?'置顶':new Date(s.updated).toDateString()===today?'今天':'更早'
      const label=query||groups.has(group)?'':'<small class="ib-group">'+group+'</small>'
      groups.add(group)
      return label+'<button type="button" data-ib="open" data-key="'+esc(s.name)+'" aria-label="'+esc(title)+'" '+(s.name===active?'aria-current="true"':'')+
        '><span><b>'+mark(title)+'</b><small>'+(state?'<em>'+state+'</em>':s.updated?stamp(s.updated).slice(group==='今天'?-5:0,group==='今天'?undefined:5):'')+'</small></span><small>'+esc(subtitle)+'</small></button>'
    }).join('')+hits.map(h=>{
      if(!candidates.some(c=>c.name===h.name))candidates.push(h)
      return '<button data-ib="open" data-key="'+esc(h.name)+'" data-anchor="'+esc(h.id)+'"><b>'+esc(rows.find(s=>s.name===h.name)?.title||h.name)+'</b><small>'+mark(h.snippet)+'</small><small>'+(h.archive?'轮换记录 · ':'')+stamp(h.at)+'</small></button>'
    }).join('')||'<small>没有匹配的会话</small>'
    if(list.rendered!==html){list.innerHTML=html;list.rendered=html}
  }
  function fill(sessions){
    rows=[...sessions]
    if(!rows.some(s=>s.name==='main'))rows.unshift({name:'main'})
    if(!rows.some(s=>s.name===active))rows.splice(1,0,{name:active})
    for(const [name,draft] of drafts)if(draft&&!rows.some(s=>s.name===name))rows.push({name})
    draw()
  }
  function loaded(list,result){
    last=result
    const name=find('#current-name')
    name.textContent=result.title||loose(active)
    name.title=active
    const space=find('#ib-space')
    const folder=result.folder||(result.folderBound?'基础目录':'个人会话')
    space.textContent=find('.ib-identity b').textContent+' · '+folder+(result.folderBound?' · 会话绑定':'')
    space.title=result.folderBound?'当前会话使用 '+folder+'。发送「解除工作目录绑定」可跟随实例默认目录。':space.textContent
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
    result.messages=[...last.messages,...result.messages]
    result.truncated=last.truncated
  }
  function seen(){
    if(channels.visible()||!last||last.newer||remote||document.hidden||!last.rev||!find('.ib-pane')||last.ack)return
    const entry=last
    const stream=find('.ib-pane .stream')
    if(stream.scrollHeight-stream.clientHeight-stream.scrollTop>64)return
    entry.ack=true
    api('conversation',{session:active,action:'seen',rev:entry.rev}).then(()=>{
      if(last!==entry)return
      const row=rows.find(r=>r.name===active)
      if(row){row.unread=false;draw()}
    }).catch(()=>{entry.ack=false})
  }
  async function syncList(){
    const pane=find('.ib-pane')
    if(!pane)return
    const list=await api('conversation',{action:'list'})
    if(pane.isConnected)fill(list.sessions,list.channels)
  }
  async function tick(refresh){
    if(channels.visible())return channels.refresh()
    const pane=find('.ib-pane'),snapshot=last
    if(!pane||snapshot?.newer||remote||document.hidden||tracking||!snapshot)return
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
  async function search(){
    const id=++seq,term=query
    if(term&&!remote){
      try{
        const result=await api('conversation',{session:active,action:'search',query:term})
        if(id!==seq)return false
        hits=result.hits
        if(result.limited)notify('只展示前 50 处命中，最多检索 300 段历史。')
      }catch{if(id===seq)notify('无法搜索正文，已显示标题匹配项。',true)}
    }
    draw()
    return true
  }
  async function pick(value){
    if(!value.trim())return notify('请选择会话，或点「新会话」。',true)
    clearTimeout(debounce)
    if(!await search())return
    if(candidates.length===1)return open(candidates[0].name,candidates[0].id,query)
    if(matchMedia('(max-width:780px)').matches)find('.inbox')?.classList.add('ib-browse')
    notify(candidates.length?'有多个匹配，请从列表选择。':'没有匹配。可按编号打开或新建会话。')
  }
  document.addEventListener('input',e=>{
    if(e.target.id==='thread'){query=e.target.value.trim();hits=[];seq++;clearTimeout(debounce);draw();if(query)debounce=setTimeout(search,300)}
    if(e.target.matches('.ib-pane textarea'))queueMicrotask(draw)
  })
  document.addEventListener('click',e=>{
    const b=e.target.closest('[data-ib]')
    if(!b)return
    const a=b.dataset.ib,root=b.closest('.inbox')
    if(a==='open')open(b.dataset.key,b.dataset.anchor,query)
    if(a==='id'){
      const name=find('#thread').value.trim()
      if(valid(name))open(name)
      else notify('请在搜索框输入有效的会话编号。',true)
    }
    if(a==='pin'||a==='hide'){
      const row=rows.find(s=>s.name===active)
      const change={pinned:a==='pin'?!row.pinned:!!row.pinned,archived:a==='hide'?!row.archived:!!row.archived}
      api('conversation',{action:'flags',session:active,...change}).then(()=>{
        if(root.isConnected){Object.assign(row,change);rows.sort((a,b)=>Number(b.pinned)-Number(a.pinned));draw()}
      }).catch(()=>notify('无法更新会话。',true))
    }
    if(a==='new')open('chat-'+crypto.randomUUID().replaceAll('-',''))
    if(a==='edit'){
      const form=find('.ib-edit')
      form.hidden=!form.hidden
      if(!form.hidden){form.querySelector('input').value=find('#current-name').textContent;form.querySelector('input').select()}
    }
    if(a==='list')root.classList.toggle('ib-browse')
    if(a==='mine'||a==='channels'||a==='archive'){
      archived=a==='archive';draw()
      channels.toggle(a==='channels')
      find('.ib-list').hidden=a==='channels'
      find('.ib-channels').hidden=a!=='channels'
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
  return {draw,syncList,current:()=>last,layout,loaded,delta,merge,pick,tick,rename,seen,reset(){channels.reset();seq++;clearTimeout(debounce);hits=[];last=null;rows=[];query=''}}
}
