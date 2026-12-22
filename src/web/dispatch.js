// SPDX-License-Identifier: MIT
import {toolsPanel} from './tool-skills.js'
import {flowPanel} from './flows.js'
import {projectPanel} from './projects.js'
export function dispatchPanel({api,esc,btn,heading,open,confirmAction,notify,render,ready,offline,dateTime,close,labels}){
  let info,preview
  const call=(action,id,options)=>api('dispatch',{action,id,options})
  const b=(action,text,id,primary=false)=>btn('dq-'+action,text,null,primary?'primary':'',id)
  const names={workflow:'工作流',needs_review:'需复核',uncertain:'结果不明','telegram-out':'Telegram 投递',local:'本机',remote:'授权设备',post:'排队提问',schedule:'定时任务',telegram:'Telegram',plugin:'渠道',team:'协作',run:'技能',save:'技能保存',goal:'自主目标',compare:'对照试跑',plan:'分步计划',computer:'电脑操作',fleet:'设备调度',reply:'待投递',done:'已处理',waiting:'等待审批',approval:'待审批',receipt:'待核对',review:'待复核',exhausted:'预算耗尽',thinking:'规划中',...labels}
  const label=k=>names[k]||k
  const row=(title,text,actions='')=>'<div class="focus-entry"><div><strong>'+esc(title)+'</strong><small>'+esc(text)+'</small></div><div class="row">'+actions+'</div></div>'
  const pre=text=>'<pre class="ext-output">'+esc(text)+'</pre>'
  const section=(title,items,empty,extra='')=>'<section class="panel focus-list"><div class="panel-top"><h2>'+esc(title)+'</h2>'+extra+'</div>'+(items||'<p>'+esc(empty)+'</p>')+'</section>'
  async function load(){info=await call('list');await Promise.all([projects.load(info.work.items),tools.load()])}
  async function finish(message){
    close()
    await load()
    render()
    if(message)notify(message)
  }
  function page(){
    if(!info||!ready())return offline()
    const {work,shares,destinations,rows}=info
    const jobs=work.items.map(x=>row(label(x.kind)+' · '+x.title,
      [label(x.state),x.done+' / '+x.total+' 步',x.stale?'进度停滞':'',x.next].filter(Boolean).join(' · '),
      (x.kind==='workflow'?b('flow-show','工作流详情',x.id):'')+b('show','查看交接',x.id))).join('')
    const messages=rows.map(r=>row([label(r.channel),r.session||r.id.slice(0,8),label(r.state)].join(' · '),
      [['紧急','优先','普通','后台'][r.priority],dateTime(r.changed),r.reason,r.stop&&!['cancelled','completed'].includes(r.state)?'已请求取消':''].filter(Boolean).join(' · '),
      (r.source==='post'?b('result','详情',r.id):'')+(r.cancellable?b('cancel','取消',r.id):''))).join('')
    return heading('调度中心','本机专用。按会话依次处理，任务中断后先核对已完成的步骤。',b('refresh','刷新')+b('post','排队提问',null,true))+
      '<div id="dq-panel" class="stack">'+
      projects.page()+section('工作交接 · '+work.attention+' 项需关注',jobs,'还没有分步计划、目标、技能或电脑任务。',b('flow-create','新建工作流',null,true))+
      tools.page()+section('主人私聊交接',shares.map(s=>row(s.channel,'有效至 '+dateTime(s.expires),b('revoke','撤销',s.id))).join(''),
        destinations.length?'仅共享你填写的内容，不会转发会话或记忆文件。':'先绑定 Telegram，或在已启用的渠道完成一次主人私聊。',destinations.length?b('share','添加交接'):'')+
      section('消息与任务 · '+info.stale+' 项等待过久',messages,'暂无调度记录。')+'</div>'
  }
  const form=(kind,fields,title)=>'<form id="dq-form" data-kind="'+kind+'">'+fields+
    '<div class="dialog-actions">'+btn('close','返回')+'<button type="submit" class="btn primary">'+title+'</button></div></form>'
  const flows=flowPanel({call,b,row,pre,form,esc,open,label,finish,confirmAction,dateTime})
  const tools=toolsPanel({call,b,row,section,open,form,esc,pre,confirmAction,finish,dateTime})
  const projects=projectPanel({call,b,btn,row,section,pre,form,esc,open,dateTime,label,finish,confirmAction})
  async function click(action,id){
    if(action.startsWith('ts-'))return tools.click(action.slice(3),id)
    if(action.startsWith('flow-'))return flows.click(action.slice(5),id)
    if(action.startsWith('pr-'))return projects.click(action.slice(3),id)
    if(action==='refresh')return finish()
    if(action==='post')return open('排队提问',form(action,
      '<p>以普通只读对话处理。未开始的问题会在重启后继续，可能产生模型费用。</p>'+
      '<label>会话名称<input name="session" maxlength="64" required value="main"></label>'+
      '<label>优先级<select name="priority"><option value="2">普通</option><option value="1">优先</option><option value="0">紧急</option><option value="3">后台</option></select></label>'+
      '<label>问题<textarea name="prompt" rows="5" required maxlength="12000"></textarea></label>','确认入队'))
    if(action==='share')return open('交接给主人私聊',form(action,
      '<p>仅将以下文字提供给指定私聊后续使用的模型。会替换同渠道旧交接，不能收回已读内容。请勿填写隐私或凭据。</p>'+
      '<label>目标<select name="channel">'+info.destinations.map(d=>'<option value="'+esc(d.channel)+'">'+esc(d.channel)+'</option>').join('')+'</select></label>'+
      '<label>有效小时数<input name="hours" type="number" value="24" min="1" max="168" required></label>'+
      '<label>交接内容<input name="text" maxlength="600" required></label>','确认交接'))
    if(action==='show'){
      const x=await call(action,id)
      preview={id,revision:x.revision}
      return open('工作交接',pre(x.title+'\n'+x.id)+row(label(x.state),[x.reason,x.next,x.budget!=null?'剩余调用 '+x.budget:null].filter(Boolean).join(' · '))+
        (x.acceptance?pre('结果验收\n'+JSON.stringify(x.acceptance,null,2)):'')+
        (x.usage?pre('模型请求 '+x.usage.attempts+' 次 · 用量回报 '+x.usage.reported+' 次 · 预估费用 '+(x.usage.estimatedUSD==null?'未知':x.usage.estimatedUSD+' USD')):'')+
        (x.steps||[]).map(s=>row(s.name,label(s.state))+(s.result?pre(s.result):'')).join('')+
        ([...x.files,...x.tools].length?pre([...x.files,...x.tools].join('\n')):'')+
        '<details><summary>进度历史</summary>'+pre(x.history.map(h=>dateTime(h.at)+' · '+label(h.state)+' · '+h.done+'/'+h.total).join('\n'))+'</details>'+
        (x.canResume?b('resume','继续未完成步骤',id,true):''))
    }
    if(action==='result'){
      const r=await call(action,id)
      return open('排队提问详情',pre(r.prompt)+pre(r.answer||r.reason||label(r.state))+
        (['interrupted','failed'].includes(r.state)?b('retry','重新提交',id):''))
    }
    const warnings={cancel:'请求停止等待或运行中的消息。已发生的操作不会撤销。',retry:'请先核对原会话。重新提交可能重复计费，将按当前会话模型运行。',resume:'请先核对已有成果。未保存的模型请求可能已扣费，继续可能再次计费。',revoke:'停止向该私聊注入交接内容，之前已发给模型的内容不会撤回。'}
    if(warnings[action])return confirmAction('确认调度操作',warnings[action],async()=>{
      await call(action,id,{confirm:true,...(action==='resume'?{revision:preview?.id===id?preview.revision:-1}:{})})
      await finish('已提交，请刷新查看进度')
    },true)
  }
  async function submit(form,d){
    if(form.dataset.kind==='ts-preview')return tools.submit(d)
    if(form.dataset.kind.startsWith('flow-'))return flows.submit(form.dataset.kind.slice(5),d)
    if(form.dataset.kind.startsWith('pr-'))return projects.submit(form.dataset.kind.slice(3),d)
    const share=form.dataset.kind==='share'
    const options=share?{...d,hours:Number(d.hours),binding:info.destinations.find(t=>t.channel===d.channel)?.binding}:{...d,priority:Number(d.priority)}
    await call(form.dataset.kind,undefined,{...options,confirm:true})
    await finish(share?'交接已生效':'已入队，稍后刷新查看结果')
  }
  return {load,page,click,submit}
}
