// SPDX-License-Identifier: MIT
// This view only reads local owner endpoints. Each action opens its original
// detail page, so approvals keep all existing checks, previews and expiry.
const actionNeeded=new Set(['approval','review','receipt','observe','uncertain','needs_review','interrupted','failed','exhausted'])
const status={approval:'等待审批',receipt:'核对回执',review:'待审核',observe:'等待观察',needs_review:'请复核',uncertain:'结果待核对',exhausted:'额度用尽',tool_running:'工具执行中',thinking:'分析中'}
const kinds={plan:'分步计划',goal:'自主目标',run:'技能',team:'协作任务',save:'技能试跑',compare:'技能对照',fleet:'电脑调度',computer:'电脑操作'}
const rank={approval:0,receipt:1,uncertain:2,observe:3,review:4}
const isToday=(at,date)=>new Date(at).toDateString()===date.toDateString()

import {available} from './capabilities.js'
import {attentionLabel} from './owner.js'
export function workbench({api,esc,icon,btn,label,badge,stamp,power}){
  let state={},generation=0
  function clear(){generation++;state={}}
  async function load(data){
    clear()
    const current=generation
    if(data.instance.state!=='ready'||data.access.role!=='owner')return
    const [dispatch,inbox,history,owner]=await Promise.all([
      api('dispatch',{action:'list'}).catch(()=>null),
      !available(data.instance,'studio')?[]:api('studio',{action:'inbox'}).catch(()=>null),
      data.access.workspace?api('conversation',{action:'list'}).catch(()=>null):{sessions:[]},
      data.access.workspace&&available(data.instance,'work')?api('work',{action:'inbox',session:'main'}).catch(()=>null):{}
    ])
    if(current===generation)state={dispatch,inbox,history,owner}
    return inbox?.length
  }
  function page(data){
    const today=new Date(),online=data.instance.state==='ready'
    const {dispatch,inbox,history,owner}=state
    const local=online&&available(data.instance,'studio')
    const incomplete=online&&(!dispatch||!inbox||!history||!owner)
    const work=dispatch?.work?.items||[],rows=dispatch?.rows||[],reminders=inbox||[]
    const needs=[],todayList=[],results=[],seen=new Set()
    const add=(list,r)=>{list.push(r);seen.add(r.id)}
    const newer=(a,b)=>(b.at||0)-(a.at||0)
    const running=work.filter(x=>!actionNeeded.has(x.state)&&!['completed','cancelled'].includes(x.state))
    const time=at=>isToday(at,today)?stamp(at,'short'):stamp(at)
    for(const item of owner?.attention??[]){
      add(needs,{id:item.id,state:'approval',title:item.title,at:item.updated,
        detail:item.session+(item.expiresAt?' · 有效至 '+time(item.expiresAt):''),
        notice:attentionLabel(item),expiresAt:item.expiresAt,action:'wb-owner'})
    }
    for(const item of work){
      const {id,kind,state,title,stale,at}=item
      const entry={id,title,at,state,action:kind==='computer'&&local?'see-computer':kind==='fleet'?'wb-fleet':
        !['computer','plan'].includes(kind)&&local?'wb-run':'wb-show',
        detail:[kinds[kind]||'工作任务',time(at),item.total?item.done+' / '+item.total+' 步':''].filter(Boolean).join(' · ')}
      if(state==='completed')add(results,entry)
      else if(actionNeeded.has(state)||stale)add(needs,{...entry,notice:stale?'进度停滞':undefined})
      else if(state!=='cancelled')add(todayList,entry)
    }
    for(const item of reminders){
      if(seen.has(item.id))continue
      const {source,state,at,id,title}=item
      const todo=source==='todo'
      add(todo?todayList:state==='completed'?results:needs,{id,state,at,title,
        detail:(todo?'待办':source==='schedule'?'定时任务':'自主目标')+' · '+time(at),
        notice:todo?'处理待办':undefined,action:todo?'see-goals':source==='schedule'?'detail':'wb-run'})
    }
    for(const t of online?data.tasks:[]){
      if(t.last==='completed'&&t.lastAt)results.push({id:t.id,title:t.name,state:t.last,detail:'定时任务 · '+time(t.lastAt),at:t.lastAt,action:'detail'})
      if(seen.has(t.id)||!['active','running','queued'].includes(t.state))continue
      if(t.next!=null&&isToday(t.next,today)||['running','queued'].includes(t.state))
        add(todayList,{...t,title:t.name,detail:'定时任务 · '+(t.next!=null?time(t.next):label(t.state)),action:'detail',at:t.next,scheduled:true,notice:t.state==='active'?'即将执行':undefined})
    }
    for(const r of rows.filter(x=>x.source==='post')){
      const entry={id:r.id,state:r.state,title:'排队提问 · '+r.session,detail:'调度中心 · '+time(r.changed),at:r.changed,action:'wb-result'}
      if(r.state==='completed')add(results,entry)
      else if(actionNeeded.has(r.state))add(needs,entry)
      else if(r.state!=='cancelled')add(todayList,entry)
    }
    needs.sort((a,b)=>(rank[a.state]??9)-(rank[b.state]??9)||
      (a.expiresAt??Infinity)-(b.expiresAt??Infinity)||newer(a,b))
    results.sort(newer)
    todayList.sort((a,b)=>Number(!!a.scheduled)-Number(!!b.scheduled)||(a.scheduled?a.at-b.at:newer(a,b)))
    const sessions=(history?.sessions||[]).sort((a,b)=>b.updated-a.updated)
    const row=r=>'<button class="wb-row" data-do="'+r.action+'" data-id="'+esc(r.id)+'"><span><b>'+esc(r.title||'未命名任务')+
      '</b><small>'+esc(r.detail)+'</small></span><span class="wb-tag">'+esc(r.notice||status[r.state]||label(r.state))+'</span>'+icon('right',15)+'</button>'
    const box=(title,glyph,tone,items,empty,more,limit=4)=>'<section class="wb-card '+tone+'"><div class="panel-top"><h2>'+icon(glyph,18)+title+
      (items.length?'<small>'+items.length+'</small>':'')+'</h2>'+more+'</div>'+(items.length?items.slice(0,limit).map(row).join(''):
        '<div class="wb-clear"><span class="symbol">'+icon(glyph,19)+'</span><p>'+esc(incomplete?'部分数据暂不可用，请刷新后查看。':empty)+'</p></div>')+'</section>'
    const date=new Intl.DateTimeFormat('zh-CN',{month:'long',day:'numeric',weekday:'long'}).format(today)
    const done=results.filter(x=>isToday(x.at,today)).length
    const title=needs.length?'有 '+needs.length+' 项工作需要你确认':running.length?'智能体正在推进 '+running.length+' 项工作':
      todayList.length?'今天有 '+todayList.length+' 项工作待跟进':done?'今天已完成 '+done+' 项工作':'今天想做点什么？'
    const head='<div class="heading wb-heading"><div><h1>工作台'+badge(data.instance.state)+'</h1><p>'+esc(date)+' · 本机时间</p></div><div class="row actions">'+
      (data.access.role==='owner'?btn('wb-agents','管理智能体','agents'):'')+btn('wb-overview','运行概览','health')+power()+'</div></div>'
    if(!online)return head+'<section class="wb-offline"><span class="symbol gray">'+icon('terminal')+'</span><h2>智能体尚未就绪</h2><p>实例启动后，今天的任务、待审批事项和最新成果会显示在这里。</p></section>'
    return head+'<section id="wb-home" class="wb-home"><div><small>'+icon('chip',15)+esc(data.config?.model||'当前模型')+'</small><h2>'+
      esc(incomplete?'暂时无法读取所有工作记录':title)+'</h2><div class="row">'+
      (data.access.workspace?btn('wb-chat','开始对话','conversation','primary','main'):'')+
      (owner?.attention?.length?btn('wb-owner','等我处理 · '+owner.attention.length,'bell'):'')+
      btn('new','新建任务','plus')+'</div></div><div class="wb-summary">'+
      [[todayList.length,'今日工作','calendar'],[needs.length,'需要确认','bell'],[done,'今日成果','check']].map(([n,k,g])=>'<div><span>'+icon(g,16)+k+'</span><strong>'+(incomplete?'—':n)+'</strong></div>').join('')+
      '</div></section>'+
      '<div id="wb-grid">'+box('今日工作','calendar','blue',todayList,'今天没有待办，创建或查看定时任务。',btn('seeTasks','任务管理','arrow','text after'))+
      box('待审批与提醒','bell',needs.length?'orange':'green',needs,'暂无待确认的事项。',btn('wb-dispatch','调度中心','arrow','text after'))+
      box('最近成果','layers','green',results,'任务完成后，可在这里查看结果。',local?btn('see-goals','目标与协作','arrow','text after'):btn('wb-dispatch','调度中心','arrow','text after'))+
      box('最近会话','conversation','purple',sessions.map(s=>({id:s.name,title:s.title||s.name,detail:s.updated?(s.unread?'未读 · ':'最近更新 · ')+time(s.updated):'常用会话',notice:'继续',action:'wb-chat'})),
        '在智能对话中打开会话，继续上次的工作。',data.access.workspace?btn('wb-chat','智能对话','arrow','text after','main'):'')+'</div>'
  }
  return {load,page,clear,request:id=>state.owner?.attention?.find(x=>x.id===id)}
}
