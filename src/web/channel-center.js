// SPDX-License-Identifier: MIT
import {replyHTML,interact} from './reader.js'
const states={ready:'已连接',offline:'离线',disabled:'已停用',starting:'连接中',blocked:'不可用',failed:'失败',
  queued:'排队中',running:'处理中',reply:'待发送',sending:'发送中',sent:'已发送',uncertain:'投递待核对',revoked:'已撤销',
  expired:'已过期',cancelled:'已取消',waiting:'等待审批',deciding:'确认中',done:'已处理',requested:'发起调用',started:'开始执行',
  completed:'已完成',pending:'发起审批',answered:'已答复',approved:'已批准',denied:'已拒绝',forward:'已转发',
  verified:'已验证',deferred:'已暂缓',fallback:'转主会话',unavailable:'无法转发',interrupted:'已中断',replaced:'已重新申请'}
const label=s=>states[s]||s||''
const authors={owner:'我 · 直接回复',approval:'审批请求',notice:'渠道通知',agent:'智能体'}
const warning=s=>['uncertain','failed','expired','revoked','cancelled'].includes(s)
export function channelView({api,esc,stamp,icon,notify}){
  const find=s=>document.querySelector(s)
  const drafts=new Map(),pending=new Set()
  let selected='',rows=[],older=null,threads=[],query='',filter='',revision=0,polling=false,timer
  const call=(action,id,options)=>api('plugin',{action,id,options})
  const visible=()=>!!find('.inbox.channel-mode')
  const side='<input id="ch-filter" type="search" placeholder="筛选渠道或话题" aria-label="筛选渠道或话题">'+
    '<div class="ib-list ch-list"></div><div class="ch-states"></div>'+
    '<button type="button" class="btn text" data-page="plugins">管理渠道</button>'
  function panel(){
    return '<section class="ch-pane" aria-label="渠道对话">'+
      '<div class="ib-heading"><button type="button" class="btn text ch-menu" data-ib="list" aria-label="渠道列表">'+icon('layers',17)+'</button>'+
      '<div class="ib-name"><strong id="ch-title">外部渠道</strong><small id="ch-sub"></small></div>'+
      '<input type="search" id="ch-query" maxlength="80" placeholder="查找历史消息" aria-label="查找历史消息" hidden>'+
      '<button class="btn text" data-ch="refresh">刷新</button></div>'+
      '<small class="ch-warning" role="status" hidden></small><div class="ch-stream" tabindex="0"></div>'+
      '<div class="ch-editor" hidden><textarea maxlength="3500" rows="2" aria-label="直接回复" placeholder="输入要发到原渠道的文字"></textarea>'+
      '<div><small></small><button type="button" class="btn primary" data-ch="send">直接回复</button></div></div></section>'
  }
  function drawList(){
    const list=find('.ch-list')
    const html=threads.filter(t=>(t.label+t.title).toLowerCase().includes(filter)).map(t=>
      '<button type="button" data-ch="open" data-channel="'+esc(t.key)+'" '+(t.key===selected?'aria-current="true"':'')+'>'+
      '<span><b>'+esc(t.label)+'</b><small class="'+(warning(t.status)?'ch-bad':'')+'">'+esc(label(t.status))+'</small></span>'+
      '<small>'+esc(t.title)+'</small><small>'+esc((drafts.has(t.key)?'[草稿] ':'')+t.preview)+'</small></button>').join('')||
      '<small>'+(threads.length?'没有匹配的渠道会话':'暂无渠道消息')+'</small>'
    if(list.rendered!==html){list.innerHTML=html;list.rendered=html}
  }
  function record(r){
    const time=r.at?stamp(r.at):'早期记录 · 时间未保存'
    const badge='<span class="'+(warning(r.state)?'ch-bad':'')+'">'+esc(label(r.state))+
      (r.part>1?' · '+r.part+' 段':'')+(r.retries?' · 重试 '+r.retries:'')+'</span>'
    const notes=r.events?.map(e=>'<li>'+esc([stamp(e.at,'time'),e.type==='tool'?'工具':'审批',e.tool,label(e.state),e.via].filter(Boolean).join(' · '))+'</li>').join('')
    const text=s=>{
      const q=query.toLowerCase(),i=q?s.toLowerCase().indexOf(q):-1
      return i<0?esc(s):esc(s.slice(0,i))+'<mark>'+esc(s.slice(i,i+q.length))+'</mark>'+esc(s.slice(i+q.length))
    }
    return '<article data-seq="'+r.seq+'"><div class="ch-date">'+esc(time)+'</div>'+
      (r.incoming!=null?'<div class="ch-in"><small>收到'+(r.attachment?' · 含附件':'')+(r.outgoing==null?' · '+badge:'')+
        '</small><div dir="auto">'+text(r.incoming)+'</div></div>':'')+
      (notes?'<details><summary>工具调用与审批记录 · '+r.events.length+'</summary><ol>'+notes+'</ol></details>':'')+
      (r.outgoing!=null?'<div class="ch-out '+(r.author==='owner'?'ch-manual':'')+'"><small>'+authors[r.author]+' · '+badge+
        '</small><div dir="auto">'+(r.author==='agent'&&!query?replyHTML(r.outgoing):text(r.outgoing))+'</div></div>':'')+'</article>'
  }
  function warn(message=''){
    const box=find('.ch-warning')
    box.textContent=message;box.hidden=!message
  }
  function editor(thread){
    const box=find('.ch-editor'),busy=pending.has(selected)
    box.hidden=!thread
    if(!thread)return
    box.querySelector('small').textContent=!thread.writable?'当前只读 · 请检查渠道连接和绑定':
      '发往 '+thread.label+' · '+thread.title+'，不调用模型'
    box.querySelector('button').disabled=box.querySelector('textarea').disabled=busy||!thread.writable
    box.querySelector('button').textContent=busy?'提交中…':'直接回复'
  }
  function draw(thread,mode){
    const stream=find('.ch-stream')
    find('#ch-title').textContent=thread?.label||'外部渠道'
    find('#ch-sub').textContent=thread?[thread.title,label(thread.state),thread.total+' 条记录'].join(' · '):'仅本机主人可见'
    find('#ch-query').hidden=!thread
    editor(thread)
    const html=(older?'<button type="button" class="btn text ch-more" data-ch="older">加载更早'+(query?'匹配':'消息')+'</button>':'')+
      (rows.map(record).join('')||'<p class="ch-empty">'+(query?'找不到匹配的消息':'渠道收到消息后，对话会出现在这里。')+'</p>')
    if(stream.rendered===html)return
    const pinned=stream.scrollHeight-stream.scrollTop-stream.clientHeight<68
    const anchor=[...stream.querySelectorAll('article')].find(x=>x.getBoundingClientRect().bottom>stream.getBoundingClientRect().top)
    const offset=anchor?.getBoundingClientRect().top
    stream.onclick=e=>void interact(e)
    const open=[...stream.querySelectorAll('.rd-open')].map(x=>x.closest('article').dataset.seq)
    const expanded=[...stream.querySelectorAll('details[open]')].map(x=>x.parentElement.dataset.seq)
    stream.innerHTML=html;stream.rendered=html
    if(mode!=='reset')for(const key of open)stream.querySelector('[data-seq="'+key+'"] [data-rd-fold]')?.click()
    if(mode!=='reset')for(const key of expanded){
      const d=stream.querySelector('[data-seq="'+key+'"] details')
      if(d)d.open=true
    }
    const next=anchor&&stream.querySelector('[data-seq="'+anchor.dataset.seq+'"]')
    if(mode==='reset'||mode!=='older'&&pinned)stream.scrollTop=stream.scrollHeight
    else if(next)stream.scrollTop+=next.getBoundingClientRect().top-offset
  }
  function select(key){
    selected=key;rows=[];older=null;query=''
    find('#ch-query').value=''
    find('.ch-editor textarea').value=drafts.get(key)?.text||''
    editor(null)
    const stream=find('.ch-stream')
    stream.textContent=key?'正在读取…':'';stream.rendered=null
    drawList()
  }
  async function refresh(mode='poll'){
    if(!visible()||document.hidden&&mode==='poll'||mode==='poll'&&polling)return
    const rev=++revision
    const valid=()=>visible()&&revision===rev
    polling=true
    try{
      if(mode!=='older'){
        const data=await call('inbox')
        if(!valid())return
        threads=data.threads
        find('.ch-states').innerHTML=data.channels.map(c=>'<p>'+esc(c.label)+' · '+esc(label(c.state))+' · '+c.count+' 个会话</p>').join('')||'暂无已安装渠道'
        if(!selected||!threads.some(t=>t.key===selected)){
          const stale=!!selected
          select(stale?'':threads[0]?.key||'')
          mode='reset'
          if(stale)notify('绑定已变化，原会话已关闭。',true)
        }
        drawList()
        if(!selected){draw(null,'reset');warn();return}
      }
      const result=await call('history',selected,{query,before:mode==='older'?older:undefined})
      if(!valid())return
      const fresh=result.rows
      if(mode==='older'){
        rows=[...fresh,...rows];older=result.before
      }else if(mode==='reset'||!result.before||!rows.some(r=>r.seq===fresh[0]?.seq)){
        rows=fresh;older=result.before
      }else{
        rows=[...rows.filter(r=>r.seq<fresh[0].seq),...fresh]
      }
      warn(result.unavailable?'工具事件暂时无法读取，消息仍可查看。':'')
      draw(result.thread,mode)
    }catch{
      if(valid()){warn('读取失败，请检查实例和渠道后刷新。');editor(null)}
    }finally{if(rev===revision)polling=false}
  }
  async function send(){
    const key=selected,thread=threads.find(t=>t.key===key),draft=drafts.get(key)
    if(!thread?.writable||pending.has(key))return
    if(!draft?.text.trim())return notify('请输入回复内容。',true)
    const instance=find('.ib-identity b').textContent
    if(!confirm('从「'+instance+'」直接发送到 '+thread.label+' · '+thread.title+'？\n\n'+draft.text))return
    pending.add(key);editor(thread)
    try{
      const result=await call('reply',key,draft)
      if(drafts.get(key)===draft)drafts.delete(key)
      if(visible()&&selected===key){
        find('.ch-editor textarea').value=''
        find('#ch-query').value=query=''
        notify(result.duplicate?'这条回复已提交，未重复发送。':'已加入渠道队列，请查看发送状态。')
      }
    }catch{
      if(visible())notify('提交未确认。请先核对历史，原文重试会沿用同一编号。',true)
    }finally{
      pending.delete(key)
      if(visible())await refresh(selected===key?'reset':'manual')
    }
  }
  document.addEventListener('input',e=>{
    if(!visible())return
    if(e.target.id==='ch-filter'){filter=e.target.value.trim().toLowerCase();drawList()}
    if(e.target.id==='ch-query'){
      revision++;clearTimeout(timer)
      query=e.target.value.trim()
      timer=setTimeout(()=>refresh('reset'),300)
    }
    if(e.target.matches('.ch-editor textarea')){
      if(e.target.value)drafts.set(selected,{text:e.target.value,requestId:crypto.randomUUID()})
      else drafts.delete(selected)
      drawList()
    }
  })
  document.addEventListener('click',e=>{
    const b=e.target.closest('[data-ch]')
    if(!b||!visible())return
    const action=b.dataset.ch
    if(action==='open'){
      select(b.dataset.channel);find('.inbox').classList.remove('ib-browse')
      void refresh('reset')
    }
    if(action==='send')void send()
    if(action==='refresh'||action==='older')void refresh(action)
  })
  function close(){revision++;polling=false;clearTimeout(timer)}
  return {side,panel,visible,refresh,close,
    toggle(on){
      close()
      find('.inbox').classList.toggle('channel-mode',on)
      if(on){
        filter=find('#ch-filter').value.trim().toLowerCase()
        select(selected);void refresh('reset')
      }
    },
    reset(){close();drafts.clear();selected='';threads=[];rows=[]}
  }
}
