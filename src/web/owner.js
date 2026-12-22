// SPDX-License-Identifier: MIT
// Only this local view can produce a review action. The transcript is inert.
const stamp=n=>new Date(n).toLocaleString('zh-CN',{hour12:false})
const quote=value=>JSON.stringify(value,null,2).replace(/[\u202a-\u202e\u2066-\u2069\u200b-\u200f\ufeff]/g,c=>'\\u'+c.charCodeAt(0).toString(16))
const describe=r=>r.state==='deferred'?'稍后处理':!r.channel?'本机确认':r.delivery==='sent'?'已送达 '+r.channel:
  r.delivery==='uncertain'?'送达未知，不重发':/failed|expired|revoked|cancelled/.test(r.delivery)?'私聊未送达，请在此确认':'正在投递'
export function ownerPanel({api,esc,notify,showError,go}){
  let timer,epoch=0
  return node=>{
    clearTimeout(timer)
    const e=++epoch
    if(!node)return
    const current=()=>epoch===e&&node.isConnected
    const call=(action,extra={})=>api('work',{session:'main',action,...extra})
    const button=(a,label,id='',cls='text')=>'<button type="button" class="btn '+cls+'" data-owner="'+a+'" data-review="'+esc(id)+'">'+esc(label)+'</button>'
    const bar=node.querySelector('.od-bar'),panel=node.querySelector('.od-panel')
    let data,last,view='',selected,detail,rendered,loading=false
    const review=r=>button('inspect',r.title+' · '+r.session+' · '+(r.result||describe(r)),r.id)
    function show(){
      panel.hidden=!view
      if(!view){panel.replaceChildren();return}
      let body=''
      if(view==='profile'){
        body='<form class="od-settings"><label>主人称呼<input maxlength="32" name="nickname" placeholder="留空时使用账号显示名" value="'+esc(data.nickname)+'"></label>'+
          '<small>称呼只用于对话。绑定主人私聊后，可在这里选择接收提醒的渠道。</small>'+
          '<label>首选主人私聊<select name="channel"><option value="">仅本机</option>'+data.targets.map(([id,name])=>'<option value="'+esc(id)+'" '+(id===data.channel?'selected':'')+'>'+esc(name)+'</option>').join('')+'</select></label>'+
          '<label>私聊权限<select name="mode"><option value="notice">仅提醒，回到本机确认</option><option value="files" '+(data.mode==='files'?'selected':'')+'>允许确认简短的 TXT 和 Markdown 变更</option></select></label>'+
          '<small>启用文件审批会将文件路径和变更正文发送到该私聊。请勿处理机密内容。其他操作仅提醒，主会话始终可查。</small>'+
          '<button type="submit" class="btn primary">确认并保存</button></form>'
      }else if(view==='inspect'){
        const r=selected,d=detail
        const live=data.pending.find(x=>x.id===r.id&&x.state===d.state&&x.expires>Date.now())
        body='<strong>'+esc(data.instance+' · '+r.title+' · '+r.session)+'</strong><small>'+esc(r.taskId||r.run)+'</small>'+
          '<p>'+esc(d.state==='deferred'?'仅执行下面这一步，不继续原任务。':live?'允许后将执行下列操作。请核对完整参数。':'这项申请已结束。')+'</p>'+
          '<pre>'+esc(quote({任务:d.goal,工作区:d.workspace,动作:d.tool,参数:d.details}))+'</pre>'+
          (live?'<small>有效期至 '+stamp(d.expires)+'</small><div class="od-row">'+(d.state==='deferred'?
            button('resume','仅执行此文件操作',r.id,'primary')+button('dismiss','放弃',r.id):
            button('approve','仅本次允许',r.id,'primary')+button('deny','拒绝',r.id)+(d.recoverable?button('defer','稍后处理',r.id):''))+'</div>':'')+
          '<small>'+esc(d.events.map(x=>stamp(x.at)+' · '+x.via+' · '+x.kind).join('\n'))+'</small>'
      }else{
        body=(data.messages.map(m=>'<div>'+esc(m.body)+button('read','知道了',m.id)+'</div>').join(''))+
          '<strong>等待确认</strong>'+(data.pending.map(review).join('')||'<small>暂无待办</small>')+
          data.interrupted.map(r=>'<small>'+esc(r.session+' · '+r.id.slice(0,13))+' 已中断，请在原会话核对。</small>').join('')+
          '<strong>最近处理</strong>'+(data.recent.map(review).join('')||'<small>暂无记录</small>')
      }
      panel.scrollTop=0
      panel.innerHTML='<div class="od-row"><b>'+({profile:'主人设置',inspect:'核对操作',list:'主会话通知'})[view]+'</b>'+button('close','收起')+'</div>'+body
    }
    async function refresh(){
      if(!current()||loading)return
      loading=true
      try{
        const s=await call('inbox')
        if(!current())return
        const snapshot=JSON.stringify(s)
        if(snapshot===last)return
        last=snapshot
        data=s
        const count=s.pending.length+s.messages.length
        bar.innerHTML=button('profile','主人 · '+s.owner)+button('list',count?count+' 项待处理':'通知与审批','',count?'primary':'text')+
          (s.login?button('login','重新登录'):s.offline?button('login','账号暂时离线'):!s.linked?button('profile','私聊失效，请重选'):'')+
          (s.pending.length?review(s.pending[0]):'')
        if(view==='list')show()
        if(view==='inspect'&&rendered&&!s.pending.some(r=>r.id===selected.id&&r.state===detail.state)){
          view='list';show()
        }
      }catch{if(current()){last=null;bar.textContent='通知暂不可用，正在重连…';view='';show()}}
      finally{loading=false}
    }
    async function update(){
      await refresh()
      if(current())timer=setTimeout(update,1800)
    }
    node.onclick=async event=>{
      const el=event.target.closest('[data-owner]')
      if(!el||el.disabled)return
      const {owner:a,review:id}=el.dataset
      try{
        if(a==='login')return go('models')
        if(a==='profile'||a==='list'||a==='close'){view=a==='close'||view===a?'':a;return show()}
        el.disabled=true
        if(a==='inspect'){
          const r=[...data.pending,...data.recent].find(x=>x.id===id)
          const d=await call('inspect',{id,session:r.session})
          if(!current()||!el.isConnected)return
          selected=r;detail=d;rendered=!!r.expires;view='inspect'
          return show()
        }
        if(a==='read')await call('read',{id})
        else{
          if(view!=='inspect'||id!==detail?.id||!['approve','deny','defer','resume','dismiss'].includes(a))return
          for(const b of panel.querySelectorAll('button'))b.disabled=true
          await call(a,{id,session:selected.session,challenge:detail.challenge})
          if(current())notify(({approve:'已允许本次操作，执行结果见通知与审批',deny:'已拒绝',defer:'已暂存，24 小时内可重新核对',resume:'文件已写入并验证',dismiss:'已放弃'})[a])
        }
        view=a==='read'?'list':''
        last=null;show();await refresh()
      }catch(err){if(current()){view='';show();last=null;showError(err);await refresh()}}
      finally{el.disabled=false}
    }
    panel.onsubmit=async event=>{
      event.preventDefault()
      const {nickname,channel,mode}=Object.fromEntries(new FormData(event.target))
      try{
        await call('policy',{nickname,channel,mode:channel?mode:'local',confirm:true})
        if(current()){view='';show();last=null;notify('已更新本实例的主人设置');await refresh()}
      }catch(err){showError(err)}
    }
    void update()
  }
}
