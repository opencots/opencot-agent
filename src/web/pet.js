// SPDX-License-Identifier: MIT
import {escape,replyHTML,evidence,interact} from './reader.js'
const bridge=window.chrome.webview
const main=document.querySelector('main'),jump=document.querySelector('#latest'),menu=document.querySelector('#more')
const pending=new Map()
let revision=0,sequence=0,following=true,thread='',rows=[],avatar=''
const post=(action,data={})=>bridge.postMessage({action,revision,...data})
function bottom(){
  scrollTo(0,document.documentElement.scrollHeight)
  tail()
}
function tail(){
  const at=document.documentElement.scrollHeight-scrollY-innerHeight<36
  jump.hidden=at
  if(at!==following){following=at;post('scroll',{at})}
}
jump.onclick=bottom
addEventListener('scroll',()=>{menu.hidden=true;tail()},{passive:true})
addEventListener('resize',()=>following?bottom():tail())
const button=(action,label,tag='')=>'<button type="button" data-action="'+action+'" '+tag+'>'+escape(label)+'</button>'
function draw(data){
  const reset=thread!==data.thread
  if(reset){
    main.replaceChildren()
    rows=[]
    document.querySelectorAll('dialog').forEach(d=>d.close())
    for(const p of pending.values())p.reject()
    pending.clear()
  }
  const follow=reset||following||data.follow
  const prev=Array.from(main.children)
  const anchor=prev.find(el=>el.getBoundingClientRect().bottom>0)
  const offset=anchor?.getBoundingClientRect().top
  if(data.avatar)avatar=data.avatar
  thread=data.thread
  revision=data.revision
  menu.hidden=true
  if(!data.rows.length){
    main.innerHTML='<div id="empty">'+(avatar?'<img alt="" src="'+avatar+'">':'')+'<b>'+escape(data.title)+'</b>发一条消息，开始对话</div>'
  }else{
    let task=null
    data.rows.forEach((item,index)=>{
      if(item.mine)task=item.task
      const old=prev[index]
      const sig=JSON.stringify([item,task?.id])
      if(old?.signature===sig)return
      const article=document.createElement('article')
      article.dataset.index=index
      article.signature=sig
      const mine=item.mine
      if(mine)article.className='mine'
      const files=!mine&&!item.kind&&task?.project
      if(files)article.dataset.project=task.id
      const actions=item.id?button('copy','复制')+button('quote','引用')+button('open','网页')+(item.taskId?button('work','任务回执'):''):''
      const options=item.choices?.length?'<div class="choices">'+[...item.choices,'自己填写'].map((s,i)=>button('answer',s,'data-choice="'+i+'"')).join('')+'</div>':''
      const rich=!mine&&!item.kind
      const expanded=old?.dataset.id===item.id&&!!old?.querySelector('.rd-open')
      const body=!item.text?'正在思考…':rich?replyHTML(item.text,{files,expanded,streaming:!item.id}):'<span class="plain">'+escape(item.text)+'</span>'
      article.dataset.id=item.id||''
      article.innerHTML=(!mine&&avatar?'<img alt="" src="'+avatar+'">':'')+'<div class="bubble">'+body+(rich?evidence(task):'')+options+'</div>'+(actions?'<footer>'+actions+'</footer>':'')
      if(old)old.replaceWith(article)
      else main.append(article)
    })
    for(const old of prev.slice(data.rows.length))old.remove()
  }
  rows=data.rows
  if(follow)bottom()
  else if(anchor?.isConnected)scrollBy(0,anchor.getBoundingClientRect().top-offset)
  tail()
}
function roundtrip(action,params){
  const ticket=++sequence
  return new Promise((resolve,reject)=>{
    pending.set(ticket,{resolve,reject})
    post(action,{ticket,...params})
    setTimeout(()=>{if(pending.delete(ticket))reject()},10000)
  })
}
bridge.addEventListener('message',({data})=>{
  if(data.ticket){
    const p=pending.get(data.ticket)
    pending.delete(data.ticket)
    if(p)data.ok?p.resolve(data.result):p.reject()
  }else if(data.rows)draw(data)
})
main.addEventListener('contextmenu',e=>{
  const article=e.target.closest('article')
  if(!article||String(getSelection()))return
  e.preventDefault()
  menu.innerHTML=article.querySelector('footer')?.innerHTML||''
  menu.dataset.index=article.dataset.index
  menu.hidden=false
  menu.style.left=Math.max(0,Math.min(e.clientX,innerWidth-menu.offsetWidth))+'px'
  menu.style.top=Math.max(0,Math.min(e.clientY,innerHeight-menu.offsetHeight))+'px'
})
document.addEventListener('click',e=>{
  menu.hidden=true
  const b=e.target.closest('[data-action]')
  if(b){
    const index=Number(b.closest('[data-index]').dataset.index)
    const row=rows[index]
    if(row?.id)post(b.dataset.action,{index,id:row.id,choice:Number(b.dataset.choice||0)})
    return
  }
  void interact(e,{
    copy:text=>roundtrip('code',{text}),
    external:url=>post('external',{url}),
    source:(location,article)=>roundtrip('source',{taskId:article.dataset.project,location})
  })
})
document.addEventListener('keydown',e=>{if(e.key==='Escape')menu.hidden=true})
document.addEventListener('dragover',e=>e.preventDefault())
document.addEventListener('drop',e=>{
  e.preventDefault()
  if(e.dataTransfer.files.length)bridge.postMessageWithAdditionalObjects({action:'drop',revision},Array.from(e.dataTransfer.files))
})
post('ready')
