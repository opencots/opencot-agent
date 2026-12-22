// SPDX-License-Identifier: MIT
const titles={work_extension:'扩展操作',work_create:'新建文件',work_replace:'修改文件',work_plan:'执行计划',work_check:'校验文件',work_command:'运行预设命令',work_browser:'访问网页',work_search:'联网搜索',work_text:'处理文本'}
const states={step_verified:'文件已验证，原任务已暂停',deferred:'待再次核对',uncertain:'结果待核对',running:'处理中',completed:'已结束',planned:'已规划',verified:'已验证',denied:'已拒绝',expired:'审批已超时',cancelled:'已取消',failed:'未通过',waiting:'等待审批',executing:'执行中',issues:'部分操作未通过',interrupted:'已中断',no_action:'未收到执行结果'}
const quote=x=>JSON.stringify(x,null,2).replace(/[\u202a-\u202e\u2066-\u2069\u200b-\u200f\ufeff]/g,c=>'\\u'+c.charCodeAt(0).toString(16))
const clock=n=>new Date(n).toLocaleTimeString('zh-CN',{hour12:false})
export function workPanel({api,esc,showError}){
  let timer, generation=0,expandedFor
  function watch(node,session,target){
    clearTimeout(timer)
    const epoch=++generation
    if(!node)return
    let previous,updating=false,lastApproval
    const shell=node.closest('.ib-work'),button=shell?.querySelector('.ib-status')
    const toggle=expanded=>{
      if(!shell)return
      button.setAttribute('aria-expanded',String(expanded))
      expandedFor=expanded?session:undefined
      node.hidden=!expanded
      shell.classList.toggle('expanded',expanded)
    }
    if(button)button.onclick=()=>toggle(node.hidden)
    const alive=()=>node.isConnected&&epoch===generation
    const refresh=async()=>{
      if(!alive()||updating)return
      updating=true
      let after=3000
      try{
        const r=await api('work',{session,action:'status',id:target?.taskId})
        if(target&&r.id!==target.taskId)throw Error('任务编号不符')
        const stale=target?.approvalId&&r.pending?.id!==target.approvalId
        if(stale)delete r.pending
        if(!alive())return
        after=r.state==='running'?850:3000
        const next=JSON.stringify(r)
        if(previous===next)return
        const initial=!previous
        previous=next
        if(shell)shell.hidden=r.state==='idle'
        else node.hidden=r.state==='idle'
        if(r.state==='idle')return
        if(shell){
          button.textContent='任务详情 · '+(r.pending?'待你审批':r.stopping?'正在停止':states[r.state]||r.state)
          shell.classList.toggle('pending',!!r.pending)
          if((initial&&target)||(r.pending&&lastApproval!==r.pending.id)||expandedFor===session||r.state==='running'&&initial)toggle(true)
          lastApproval=r.pending?.id
        }
        const plan=r.events.findLast(e=>e.steps)
        const p=r.pending
        const active=r.state==='running'&&!stale
        const changes=d=>d&&(typeof d.content==='string'||typeof d.before==='string')?
          '<div class="ib-diff">'+(d.line?'第 '+esc(d.line)+' 行':'新建文件')+
          (d.before?'<pre class="removed">− '+esc(d.before)+'</pre>':'')+'<pre>＋ '+esc(d.after??d.content)+'</pre></div>':''
        const warning=['interrupted','uncertain','issues','cancelled'].includes(r.state)?'<p class="ib-receipt">请核对实际文件、目标网站或收件记录和下列回执。未验证的操作可能已生效，系统不会自动重发。</p>':''
        const entries=r.events.filter(e=>!e.steps).map(e=>'<li><span>'+esc(titles[e.tool])+'</span> '+esc(e.path||e.command||'')+' <strong>'+esc(states[e.status]||e.status)+'</strong>'+
          (e.receipts?.length?'<small> · '+e.receipts.map(r=>esc(({download:'下载回读',verify:'页面核对',upload:'上传响应',post:'提交回执'})[r.action]||r.action)+' '+esc(r.tab)).join(' · ')+'</small>':'')+
          (e.change?'<details><summary>查看改动与原始参数</summary>'+changes(e.change)+'<pre>'+esc(quote(e.change))+'</pre></details>':'')+
          (e.approval?'<small>申请 '+esc(e.approval)+' · '+esc(({approved:'已批准',denied:'已拒绝',expired:'已过期',cancelled:'已取消'})[e.decision]||'待核对')+'</small>':'')+
          (e.reason?'<div class="danger">'+esc(e.reason)+'</div>':'')+
          (e.sha256?'<div class="work-hash">SHA-256 '+esc(e.sha256)+'</div>':'')+'</li>').join('')
        const planHtml=plan?'<ol>'+plan.steps.map((x,i)=>'<li'+(active&&i+1===plan.current?' class="work-current"':'')+'>'+esc(x)+'</li>').join('')+'</ol>':''
        const review=p?'<div class="work-review"><strong>'+esc(titles[p.tool])+' · 仅允许本次操作</strong>'+
          '<p>目标　'+esc(p.goal)+'</p><p>工作区　'+esc(p.workspace)+'</p>'+
          '<p>'+esc(session)+' · 截止 '+clock(p.expires)+' · 请核对全部参数'+(['work_browser','work_search'].includes(p.tool)?'，批准后将向外部站点发送请求':'')+'</p>'+
          (p.tool==='work_command'?'<p class="danger">以当前系统账户运行，可能执行项目代码。输出会交给当前模型，请核对程序和参数。</p>':'')+
          changes(p.details)+'<details open><summary>完整参数</summary><pre dir="ltr">'+esc(quote(p.details))+'</pre></details><div class="row"><button type="button" class="btn primary" data-work="approve">批准本次</button>'+
          '<button type="button" class="btn danger" data-work="deny">拒绝</button></div>'+
          (p.forwarded?'<p>已转交主人私聊 · '+esc(p.forwarded)+'</p>':p.destinations?.length?'<p>转交将把上方完整操作参数发送到对应主人私聊，请先核对隐私。</p>'+p.destinations.map(([k,v])=>'<button type="button" class="btn" data-work="forward" data-channel="'+esc(k)+'">转交'+esc(v)+'</button>').join(''):'')+'</div>':''
        node.innerHTML=(shell?'<button class="btn text ib-close" type="button">收起详情 ×</button>':'')+'<div class="panel-top"><strong>'+(active?'本机执行':target?'任务记录':'最近一次执行')+' · '+esc(states[r.state]||r.state)+'</strong><small>'+esc(new Date(r.started).toLocaleString('zh-CN',{hour12:false}))+'</small>'+
          (active?'<button type="button" class="btn text danger" data-work="cancel">停止执行</button>':'')+'</div>'+
          '<small class="work-hash">'+esc(r.id)+'</small>'+warning+
          (target?'<button class="btn text ib-latest" type="button">查看最新任务</button>':'')+
          (stale?'<p>原审批已处理或失效，请以本次记录为准。</p>':'')+
          (planHtml||entries?'<details '+(active?'open':'')+'><summary>计划与回执 · '+r.events.length+' 条</summary>'+planHtml+'<ul>'+entries+'</ul></details>':
            active?'<small>正在等待模型选择工具…</small>':'<small>此轮未产生执行工具回执。</small>')+review
        if(shell)node.querySelector('.ib-close').onclick=()=>toggle(false)
        if(target)node.querySelector('.ib-latest').onclick=()=>watch(node,session)
        for(const button of node.querySelectorAll('[data-work]'))button.onclick=async()=>{
          if(!alive()||!button.isConnected)return
          const action=button.dataset.work
          for(const b of node.querySelectorAll('[data-work]'))b.disabled=true
          try{
            await api('work',{session,action,channel:button.dataset.channel,id:action==='cancel'?r.id:p.id})
          }catch(e){if(alive())showError(e)}
          if(alive()){previous=null;clearTimeout(timer);void refresh()}
        }
      }catch(e){
        if(alive()){
          if(shell){shell.hidden=false;button.textContent='任务状态暂不可用';toggle(true)}
          else node.hidden=false
          node.textContent='无法读取执行状态，请刷新控制台。'
          previous=null
        }
      }finally{
        updating=false
        if(alive())timer=setTimeout(refresh,after)
      }
    }
    void refresh()
  }
  return watch
}
