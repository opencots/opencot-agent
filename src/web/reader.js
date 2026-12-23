// SPDX-License-Identifier: MIT
// Shared by the local Windows reader and the console. Model HTML is text.
// Only the host can supply a file reader, and only a click can invoke it.
import {Marked} from './vendor-marked.js'
import hl from './vendor-highlight.js'

export const escape=s=>String(s??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'})[c])
const ext='(?:md|mdx|txt|rs|go|tsx?|jsx?|mjs|cjs|vue|css|html?|json|toml|ya?ml|py|java|c|cpp|cs|h|sql|sh|xml|kt|swift)'
const pathPattern=new RegExp('^(?:[a-z]:[\\\\/])?(?:[\\p{L}\\p{N}_@ +.-]+[\\\\/])*[\\p{L}\\p{N}_@ +.-]+\\.'+ext+'(?:(?:#L|:)[1-9]\\d{0,6}(?:-L?\\d+)?)?$','iu')
const plainPath=new RegExp('(^|[\\s（(「【：])((?:[a-z]:[\\\\/])?(?:[\\p{L}\\p{N}_@+.-]+[\\\\/])*[\\p{L}\\p{N}_@+.-]+\\.'+ext+'(?:(?:#L|:)[1-9]\\d{0,6})?)(?=$|[\\s，。：、,;；）)」】])','giu')
const ref=(path,text)=>'<button type="button" class="rd-ref" data-source="'+escape(path)+'" title="只读查看 '+escape(path)+'">'+text+'</button>'
const language=s=>String(s||'').trim().split(/\s/)[0].toLowerCase().slice(0,30)
function highlight(text,lang){
  if(text.length<=24000&&/^[a-z0-9_+-]+$/.test(lang)&&hl.getLanguage(lang)){
    try{return hl.highlight(text,{language:lang,ignoreIllegals:true}).value}catch{}
  }
  return escape(text)
}
function parser(files){
  return new Marked({gfm:true,breaks:true,async:false,renderer:{
    html({text}){return escape(text)},
    image({text}){return escape(text||'图片')},
    link({href,text}){
      let path=href
      try{path=decodeURIComponent(href)}catch{}
      if(files&&pathPattern.test(path))return ref(path,escape(text||path))
      if(/^https?:\/\//i.test(href)&&href.length<=2048)try{
        const u=new URL(href)
        if(!u.username&&!u.password)return '<button class="rd-link" type="button" data-external="'+escape(u.href)+'">'+escape(text||href)+'</button>'
      }catch{}
      return escape(text)
    },
    codespan({text}){
      const code='<code>'+escape(text)+'</code>'
      return files&&pathPattern.test(text)?ref(text,code):code
    },
    text(token){
      if(!files||token.tokens||token.escaped||token.text.length>4096)return false
      let html='',offset=0
      for(const match of token.text.matchAll(plainPath)){
        const pos=match.index+match[1].length
        html+=escape(token.text.slice(offset,pos))+ref(match[2],escape(match[2]))
        offset=pos+match[2].length
      }
      return html+escape(token.text.slice(offset))
    },
    code({text,lang}){
      lang=language(lang)
      return '<section class="rd-code"><header><span>'+escape(lang||'代码')+'</span><button type="button" data-rd-copy>复制代码</button></header><pre><code>'+highlight(text,lang)+'</code></pre></section>'
    },
    table(token){
      const row=(cells,tag)=>'<tr>'+cells.map(c=>'<'+tag+'>'+this.parser.parseInline(c.tokens)+'</'+tag+'>').join('')+'</tr>'
      return '<div class="md-scroll"><table><thead>'+row(token.header,'th')+'</thead><tbody>'+token.rows.map(c=>row(c,'td')).join('')+'</tbody></table></div>'
    }
  }})
}
const normal=parser(false),local=parser(true)
export function markdown(value,files=false){
  if(value.length<=100000&&value.split('\n').length<2500){
    try{return (files?local:normal).parse(value)}catch{}
  }
  return '<div class="rd-plain">'+escape(value)+'</div>'
}

// Never cut a paragraph, fence or table at a character offset. The source
// stays intact for search, code copy and citations, even when folded.
export function replyHTML(value,{files=false,streaming=false,expanded=false}={}){
  const body='<div class="md-body">'+markdown(value,files)+'</div>'
  if(streaming||value.length<1800&&value.split('\n').length<42||!body.match(/<(?:p|h[1-6]|ul|ol|blockquote|section|div)\b/g)?.[4])return body
  return '<div class="rd-fold'+(expanded?' rd-open':'')+'">'+body+
    '<button type="button" data-rd-fold aria-expanded="'+expanded+'">'+(expanded?'收起':'展开全文 · '+value.length+' 字')+'</button></div>'
}
export function evidence(task){
  if(!task?.steps?.length)return ''
  const step=e=>'<li><span>'+escape(e.name)+'</span> '+(e.path?ref(e.path,escape(e.path)):'')+
    '<small>'+escape(e.result)+'</small></li>'
  return '<details class="rd-tools"><summary>工具调用 · '+task.steps.length+' 次</summary><ol>'+task.steps.map(step).join('')+'</ol></details>'
}

function panel(title){
  const dialog=document.createElement('dialog')
  dialog.className='rd-panel'
  dialog.innerHTML='<header><strong></strong><button type="button">关闭</button></header><div class="rd-content"></div>'
  dialog.querySelector('strong').textContent=title
  dialog.querySelector('button').onclick=()=>dialog.close()
  dialog.onclose=()=>dialog.remove()
  document.body.append(dialog)
  dialog.showModal()
  return dialog
}
export async function interact(e,{source,copy,external}={}){
  const b=e.target.closest('button')
  if(!b)return
  if(b.hasAttribute('data-rd-fold')){
    const wrap=b.closest('.rd-fold')
    const open=wrap.classList.toggle('rd-open')
    b.setAttribute('aria-expanded',String(open))
    b.textContent=open?'收起':'展开全文'
    if(!open)wrap.scrollIntoView({block:'nearest'})
  }else if(b.hasAttribute('data-rd-copy')){
    const text=b.closest('.rd-code').querySelector('code').textContent
    try{
      if(copy)await copy(text)
      else await navigator.clipboard.writeText(text)
      b.textContent='已复制'
    }catch{b.textContent='复制失败'}
    setTimeout(()=>{b.textContent='复制代码'},1500)
  }else if(b.dataset.external){
    const url=b.dataset.external
    if(!/^https?:\/\//i.test(url))return
    const d=panel('打开外部链接')
    const box=d.querySelector('.rd-content')
    box.textContent=url
    const go=document.createElement('button')
    go.textContent='在浏览器打开'
    go.onclick=()=>{if(external)external(url);else window.open(url,'_blank','noopener,noreferrer');d.close()}
    box.append(go)
  }else if(b.dataset.source&&source){
    const d=panel(b.dataset.source)
    const box=d.querySelector('.rd-content')
    box.textContent='正在读取项目文件…'
    try{
      const r=await source(b.dataset.source,b.closest('article'))
      if(!d.isConnected)return
      const code=document.createElement('pre')
      code.className='rd-lines'
      for(const [index,line] of r.lines.entries()){
        const span=document.createElement('span')
        const n=r.start+index
        span.dataset.line=n
        span.textContent=line||' '
        if(n===r.line)span.className='rd-target'
        code.append(span)
      }
      const caption=document.createElement('p')
      caption.textContent='只读 · 第 '+r.start+'–'+(r.start+r.lines.length-1)+' 行 / 共 '+r.total+' 行'
      box.replaceChildren(caption,code)
      code.querySelector('.rd-target')?.scrollIntoView({block:'center'})
    }catch{box.textContent='无法打开此位置。请核对当前项目、文件路径或行号，重新分析后再试。'}
  }
}
