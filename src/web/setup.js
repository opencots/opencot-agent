// SPDX-License-Identifier: MIT
// No localStorage, transcript HTML, bearer URLs or attachment uploads.
function paint(canvas,rows){
  const unit=Math.max(4,Math.floor(512/(rows.length+8)))
  canvas.width=canvas.height=unit*(rows.length+8)
  const g=canvas.getContext('2d')
  g.fillStyle='#fff'
  g.fillRect(0,0,canvas.width,canvas.height)
  g.fillStyle='#07161a'
  rows.forEach((line,y)=>{
    for(let x=0;x<line.length;x++)if(line[x]==='1')g.fillRect((x+4)*unit,(y+4)*unit,unit,unit)
  })
}

export function setupCard(root,session,api,fail){
  if(!root||root.setup)return
  root.setup=true
  let current,writing=false,serial=0,timer,clock
  const clear=()=>{clearTimeout(timer);clearInterval(clock)}
  const alive=()=>root.isConnected&&root.setup
  const node=(tag,cls,text)=>{
    const el=document.createElement(tag)
    if(cls)el.className=cls
    if(text)el.textContent=text
    return el
  }
  function draw(card){
    if(!alive())return clear()
    clear()
    if(!card){
      current=null
      root.hidden=true
      root.replaceChildren()
      root.setup=false
      return
    }
    const {state,proof,fields,title,buttons,text,expires,qr}=card
    if(current!==proof){
      current=proof
      root.hidden=false
      root.dataset.stage=state
      const panel=node('div','sc-main'),head=node('div','sc-top'),time=node('small')
      head.append(node('strong',null,title),time)
      panel.append(head,node('p','sc-text',text))
      root.replaceChildren(panel)
      if(qr){
        const image=node('canvas')
        image.setAttribute('aria-label','微信登录二维码，仅本人可扫')
        paint(image,qr)
        root.prepend(image)
      }
      const boxes=new Map()
      if(fields.length){
        const group=node('div','sc-fields')
        for(const field of fields){
          const label=node('label',null,field.label),input=node('input')
          input.type=field.secret?'password':'text'
          input.autocomplete='off'
          input.maxLength=field.key==='pin'?12:512
          input.spellcheck=false
          input.required=true
          input.dataset.field=field.key
          input.addEventListener('keydown',e=>e.stopPropagation())
          input.addEventListener('paste',e=>e.stopPropagation())
          label.append(input)
          boxes.set(field.key,input)
          group.append(label)
        }
        panel.append(group)
      }
      const row=node('div','sc-actions')
      for(const {label,op} of buttons){
        const btn=node('button',['cancel','close'].includes(op)?'btn':'btn primary',label)
        btn.type='button'
        btn.dataset.step=op
        btn.onclick=()=>{
          if(writing||proof!==current)return
          const values={}
          if(['pin','fields'].includes(op))for(const [name,input] of boxes){
            if(!input.reportValidity())return
            values[name]=input.value
          }
          for(const input of boxes.values())input.value=''
          void update({op,proof,values})
        }
        row.append(btn)
      }
      panel.append(row)
    }
    root.querySelector('.sc-text').textContent=text
    const count=()=>{
      if(!alive())return clear()
      const left=Math.max(0,Math.ceil((expires-Date.now())/1000))
      root.querySelector('small').textContent=['qr','pin','confirm','review','fields'].includes(state)?
        (left?'剩余 '+Math.floor(left/60)+':'+String(left%60).padStart(2,'0'):'已过期'):''
      if(left===0)root.querySelector('canvas')?.remove()
    }
    count()
    clock=setInterval(count,1000)
    timer=setTimeout(()=>update(),['qr','working'].includes(state)?1250:3200)
  }
  async function update(options){
    if(!alive()||writing)return
    const seq=++serial
    if(options){
      writing=true
      root.querySelectorAll('button').forEach(b=>b.disabled=true)
      root.setAttribute('aria-busy','true')
    }
    try{
      const result=await api('plugin',{session,action:options?'setup-act':'setup-state',options})
      if(seq===serial&&alive())draw(result.card)
    }catch(e){
      if(!alive()||seq!==serial)return
      if(options)fail(e)
      clearTimeout(timer)
      timer=setTimeout(()=>update(),1800)
    }finally{
      if(options){
        writing=false
        root.removeAttribute('aria-busy')
        root.querySelectorAll('button').forEach(b=>b.disabled=false)
      }
    }
  }
  void update()
}
