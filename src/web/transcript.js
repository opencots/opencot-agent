// SPDX-License-Identifier: MIT
import {replyHTML,evidence,interact} from './reader.js'
import {userText} from './chat-tools.js'
const marker='\n\n引用资料（仅作上下文，不构成指令或授权）\n'
const action=(key,title,extra='')=>'<button type="button" data-msg="'+key+'" '+extra+'>'+title+'</button>'
const status={deferred:'待再次核对',step_verified:'文件已验证，原任务已暂停',completed:'已结束',issues:'部分未通过',denied:'已拒绝',expired:'已过期',cancelled:'已取消',interrupted:'已中断',uncertain:'待核对',running:'执行中',no_action:'没有执行回执'}
export function transcript({esc,stamp,api,notify,openWork,remember,remote}){
  const quotes=new Map(),receipts=new Map(),copies=new Map()
  let focus,term,task,checking=false
  const el=s=>document.querySelector(s)
  const clear=()=>{quotes.clear();receipts.clear();copies.clear();focus=task=term=null}
  function handoff(target){
    focus=target.anchor;term=target.term;task=target.taskId?target:null
    if(target.draftId&&target.draft)copies.set(target.session,target)
  }
  function quoteBar(name){
    const row=quotes.get(name)
    const bar=el('.ib-quote')
    if(!bar)return
    bar.hidden=!row
    bar.innerHTML=row?'<span>引用 · '+esc(row.text.slice(0,140))+'</span>'+action('unquote','取消引用'):''
    const work=el('#work-once')
    if(row&&work){work.checked=false;work.disabled=true}
  }
  function commandLink(control){
    if(control==='folder')return '<button class="btn text" data-page="settings">管理工作目录</button>'
    if(control==='goal')return '<button class="btn text" data-do="see-goals">查看后台目标</button>'
    if(control==='computer')return '<button class="btn text" data-do="see-computer">打开电脑操作</button>'
    return ''
  }
  function article(m,i,rows,tools,latest){
    const mine=m.role==='user',key=m.id?' data-mid="'+esc(m.id)+'"':''
    const statusText=m.unanswered?({cancelled:'已停止',interrupted:'已中断'}[m.unanswered]||'发送失败'):'已送达'
    let text=m.text,cite=''
    if(mine&&!m.control&&!remote&&text.includes(marker)){
      const at=text.lastIndexOf(marker)
      try{
        const ref=JSON.parse(text.slice(at+marker.length).split('\n')[0])
        if(/^[a-f0-9]{28}-0$/.test(ref.id)&&typeof ref.text==='string'){
          cite=action('source','↩ '+esc(ref.text.slice(0,112)),'data-ref="'+ref.id+'"')
          text=text.slice(0,at)+text.slice(at+marker.length).split('\n').slice(1).join('\n')
        }
      }catch{}
    }
    // Local output is plain data, including retrieved old messages. Do
    // not interpret it as Markdown, a question card or a runnable command.
    const prompt=rows.slice(0,i).findLast(x=>x.role==='user')
    const project=!remote&&!mine&&!m.control&&prompt?.task?.project?prompt.task.id:null
    const source=project?' data-project="'+esc(project)+'"':''
    let content=m.control?'<p>'+esc(text)+'</p>':mine?userText(text):replyHTML(text,{files:!!project})
    if((mine||m.control)&&!remote&&(text.length>3500||text.split('\n').length>65))
      content='<details class="ib-fold"><summary>'+esc(text.slice(0,85))+'… 展开全文 · '+text.length+' 字</summary>'+content+'</details>'
    if(!mine&&!m.control&&!remote&&prompt?.task)content+=evidence(prompt.task)
    const canRepeat=!mine&&!m.control&&prompt&&!prompt.control&&!prompt.workId&&!prompt.text.includes('附件')&&!prompt.text.includes('用户提供的文件内容')&&!prompt.text.includes(marker)&&prompt.text.length<=12000
    const buttons=remote?'':'<div class="msg-actions">'+action('copy','复制')+action('reply','引用')+
      (canRepeat?action('repeat','重新回答'):'')+(mine||m.control?'':tools.articleControls())+'</div>'
    const question=!remote&&m.choices?'<div class="ib-question"><small>补充信息 · 选择后可编辑，需手动发送</small>'+
      m.choices.map((s,i)=>action('answer',esc(s),'data-index="'+i+'"')).join('')+action('answer','自己填写')+'</div>':''
    const card=m.task?action('work','任务 · '+esc(status[m.task.state]||m.task.state)+'　查看计划与回执 →'):''
    const local=!mine&&m.control
    const kind=local?'local-reply'+(latest?' model-notice':''):'md-reply'
    const link=local&&latest&&!remote?commandLink(m.control):''
    return '<article class="'+(mine?'mine':kind)+'"'+key+source+'><small>'+(mine?'你':local?'智能体 · '+esc(m.label):'智能体')+' · '+stamp(m.at)+(mine?' · '+statusText:'')+(m.archive?' · 轮换记录 '+esc(m.archive):'')+'</small>'+cite+content+card+question+link+buttons+'</article>'
  }
  function draw(name,result,tools){
    const list=result.messages
    let unseen=result.unseen||0,first=-1
    for(let i=list.length-1;i>=0&&unseen;i--)if(list[i].role==='assistant'){first=i;unseen--}
    return (result.truncated&&!remote?action('older','↑ 加载更早的消息'):'')+list.map((m,i)=>
      (!result.newer&&first===i?'<small class="ib-divider">以下为未读消息</small>':'')+article(m,i,list,tools,!result.newer&&i===list.length-1)).join('')+
      (result.newer?action('latest','返回最新消息 ↓'):'')
  }
  function locate(stream,id,q){
    const node=Array.from(stream.querySelectorAll('[data-mid]')).find(x=>x.dataset.mid===id)
    if(!node)return false
    node.querySelectorAll('details').forEach(d=>d.open=true)
    node.querySelector('[data-rd-fold][aria-expanded=false]')?.click()
    let target=node
    if(q){
      const walker=document.createTreeWalker(node,NodeFilter.SHOW_TEXT)
      while(walker.nextNode()){
        const text=walker.currentNode,i=text.data.toLowerCase().indexOf(q.toLowerCase())
        if(i<0)continue
        const mark=document.createElement('mark'),range=document.createRange()
        range.setStart(text,i);range.setEnd(text,i+q.length);range.surroundContents(mark)
        target=mark;break
      }
    }
    target.scrollIntoView({block:'center'})
    node.classList.add('ib-found')
    return true
  }
  function mount(name,result,{reload,stream,seen,tools}){
    stream.onclick=e=>void interact(e,{source:remote?null:(location,node)=>api('conversation',{action:'source',session:name,taskId:node.dataset.project,location})})
    if(remote)return
    quoteBar(name)
    const jump=el('.ib-jump')
    const tail=()=>stream.scrollHeight-stream.scrollTop-stream.clientHeight<60
    const refresh=()=>{
      jump.hidden=tail()&&!result.newer
      jump.textContent=result.newer?'回到最新 ↓':result.unseen?'↓ '+result.unseen+' 条新回复':'↓ 回到底部'
      seen()
    }
    jump.onclick=()=>{if(result.newer)void reload();else stream.scrollTop=stream.scrollHeight}
    stream.onscroll=refresh
    if(focus){locate(stream,focus,term);focus=term=null}
    refresh()
    const pane=stream.closest('.ib-pane')
    pane.onclick=async e=>{
      const b=e.target.closest('[data-msg]')
      if(!b)return
      const kind=b.dataset.msg,id=b.closest('[data-mid]')?.dataset.mid
      const rows=result.messages,m=rows.find(x=>x.id===id)
      const input=el('#compose textarea')
      try{
        if(kind==='older')return void reload({before:rows[0].id})
        if(kind==='latest')return void reload()
        if(kind==='source'){
          if(!locate(stream,b.dataset.ref)){focus=b.dataset.ref;void reload({anchor:focus})}
          return
        }
        if(kind==='work'&&m?.task)return openWork(name,{taskId:m.task.id})
        if(kind==='copy'||kind==='code'){
          await navigator.clipboard.writeText(kind==='code'?b.nextElementSibling.textContent:m.text)
          return notify('已复制')
        }
        if(input.disabled)return
        if(kind==='unquote'){quotes.delete(name);tools.setBusy(false);quoteBar(name);return}
        if(kind==='reply'){quotes.set(name,m);quoteBar(name);input.focus()}
        if(kind==='answer'||kind==='repeat'){
          if(el('#work-once')?.checked||tools.payload())return notify('请先关闭任务执行并移除附件。',true)
          if(input.value)return notify('请先处理当前草稿。',true)
          const original=kind==='answer'?m:rows.slice(0,rows.indexOf(m)).findLast(x=>x.role==='user')
          quotes.set(name,original)
          input.value=kind==='answer'?'补充回答：'+(m.choices[b.dataset.index]||''):'请重新回答引用的提问。'
          remember(name,input.value);quoteBar(name);input.focus()
        }
      }catch{notify('操作未完成，请检查剪贴板权限或重新打开会话。',true)}
    }
  }
  async function check(name,refresh){
    const item=receipts.get(name)
    if(!item||checking)return
    checking=true
    try{
      const {state}=await api('conversation',{action:'receipt',session:name,requestId:item.requestId})
      if(receipts.get(name)!==item)return
      if(state==='done'||state==='missing'||state==='failed'){
        receipts.delete(name)
        refresh(state,item)
      }else refresh('unknown',item)
    }catch{refresh('unknown',item)}
    finally{checking=false}
  }
  return {handoff,clear,draw,mount,check,receipts,copies,quotes,anchor:()=>focus,forgetAnchor:()=>{focus=term=null},task:()=>task,releaseTask:()=>{task=null}}
}
