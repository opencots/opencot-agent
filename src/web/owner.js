// SPDX-License-Identifier: MIT
// Only this local view can produce a review action. The transcript is inert.
const stamp=n=>new Date(n).toLocaleString('zh-CN',{hour12:false})
const quote=value=>JSON.stringify(value,null,2).replace(/[\u202a-\u202e\u2066-\u2069\u200b-\u200f\ufeff]/g,c=>'\\u'+c.charCodeAt(0).toString(16))
const describe=r=>r.state==='deferred'?'稍后处理':!r.channel?'本机确认':r.delivery==='sent'?'已送达 '+r.channel:
  r.delivery==='uncertain'?'送达未知，不重发':/failed|expired|revoked|cancelled/.test(r.delivery)?'私聊未送达，请在此确认':'正在投递'
export function attentionLabel(item){
  if(item.kind==='approval')return item.state==='deferred'?'稍后处理':'本机审批'
  if(item.kind==='review')return '核对审查结果'
  if(item.kind==='question')return '请回复问题'
  if(item.kind==='external')return item.state==='waiting'?'回原终端核对':'外部状态未知'
  if(item.kind==='board')return clarification(item)?'待主人澄清':({
    waiting:'回原终端核对',review:'任务待验收',confirmation:'待确认分工',write:'待批准写回',budget:'待调整费用软阈值',
    interrupted:'执行中断',failed:'执行失败',stalled:'进度停滞'
  })[item.state]||'核对看板任务'
  return ({outbound:'确认代码外发',pending:'确认写入差异','rollback-conflict':'核对回滚冲突'})[item.state]||'核对修改结果'
}
// Older servers used the same state for questions and terminal watches.
const clarification=item=>item.kind==='board'&&(item.state==='clarification'||
  item.state==='waiting'&&item.label?.startsWith('待澄清 · '))
const processingHint=item=>clarification(item)?'请在桌面项目看板打开原任务，核对问题后作答。':
  item.kind==='question'?'请回到原会话核对问题后作答。':
  item.kind==='external'||item.kind==='board'&&item.state==='waiting'?'仅查看状态，请回到原终端核对。':
  item.kind==='board'?'请在桌面项目看板中核对原任务。':
  '请在桌面或已授权的手机打开此会话，查看完整请求后处理。本机网页仅显示状态。'
export function ownerPanel({api,esc,notify,showError,go,open}){
  let timer,epoch=0
  return (node,target)=>{
    clearTimeout(timer)
    const e=++epoch
    if(!node)return
    const current=()=>epoch===e&&node.isConnected
    const call=(action,extra={})=>api('work',{session:'main',action,...extra})
    const button=(a,label,id='',cls='text')=>'<button type="button" class="btn '+cls+'" data-owner="'+a+'" data-review="'+esc(id)+'">'+esc(label)+'</button>'
    const bar=node.querySelector('.od-bar'),panel=node.querySelector('.od-panel')
    let data,last,view='',selected,detail,rendered,loading=false
    const review=r=>button('inspect',r.title+' · '+r.session+' · '+(r.result||describe(r)),r.id)
    const requests=()=>data.attention??data.pending.map(r=>({...r,kind:'approval'}))
    const request=r=>r.kind==='approval'?review(data.pending.find(p=>p.id===r.id)):
      button('locate',attentionLabel(r)+' · '+r.title+' · '+r.session,r.id)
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
            button('approve','仅本次允许',r.id,'primary')+button('deny','拒绝',r.id)+(d.recoverable&&!d.expert?button('defer','稍后处理',r.id):''))+'</div>':'')+
          '<small>'+esc(d.events.map(x=>stamp(x.at)+' · '+x.via+' · '+x.kind).join('\n'))+'</small>'
      }else if(view==='locate'){
        const r=selected
        body='<strong>'+esc(r.title)+' · '+esc(attentionLabel(r))+'</strong>'+
          '<small>'+esc(data.instance+' · '+r.session)+(r.label?' · '+esc(r.label):'')+'</small>'+
          '<p>'+processingHint(r)+'</p><small>上次更新 '+stamp(r.updated)+
          (r.expiresAt?' · 有效期至 '+stamp(r.expiresAt):'')+'</small>'+button('list','返回等我处理')
      }else{
        body=(data.messages.map(m=>'<div>'+esc(m.body)+button('read','知道了',m.id)+'</div>').join(''))+
          '<strong>等我处理</strong>'+(requests().map(request).join('')||'<small>暂无待办</small>')+
          data.interrupted.map(r=>'<small>'+esc(r.session+' · '+r.id.slice(0,13))+' 已中断，请在原会话核对。</small>').join('')+
          '<strong>最近处理</strong>'+(data.recent.map(review).join('')||'<small>暂无记录</small>')
      }
      panel.scrollTop=0
      panel.innerHTML='<div class="od-row"><b>'+({profile:'主人设置',inspect:'核对操作',locate:'原会话状态',list:'主会话通知'})[view]+'</b>'+button('close','收起')+'</div>'+body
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
        const count=requests().length
        bar.innerHTML=button('profile','主人 · '+s.owner)+button('list',(count?'等我处理 · '+count:'通知与审批')+
          (s.messages.length?' · '+s.messages.length+' 条通知':''),'',count||s.messages.length?'primary':'text')+
          (s.login?button('login','重新登录'):s.offline?button('login','账号暂时离线'):!s.linked?button('profile','私聊失效，请重选'):'')+
          (count?request(requests()[0]):'')
        if(target){
          const id=target
          target=undefined
          const row=requests().find(r=>r.id===id)
          view='list'
          if(row?.kind==='approval'){
            show()
            const match=[...panel.querySelectorAll('[data-owner="inspect"]')].find(b=>b.dataset.review===id)
            match?.click()
            return
          }
          if(row){selected=row;view='locate';show()}
          else if(id!=='list')notify('这项请求已处理或已变化，请查看最新列表。')
        }
        if(view==='list')show()
        if(view==='locate'){
          const row=requests().find(r=>r.id===selected.id)
          if(row)selected=row
          else view='list'
          show()
        }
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
        if(a==='locate'){
          const row=requests().find(r=>r.id===id)
          if(row)open(row)
          return
        }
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
