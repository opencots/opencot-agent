// SPDX-License-Identifier: MIT
import {randomUUID} from 'node:crypto'
import {chat} from './core.mjs'
import {checkedFile} from './engine-runner.mjs'
import {classifyFailure,failureLabels,modelLabel} from './route-usage.mjs'
import {nativeUsage} from './board-billing.mjs'
import {markProbe,recentProbe,routeStamp} from './route-evidence.mjs'
const ensure=(v,m='请刷新团队和模型后重新检查。')=>{if(!v)throw Error(m)}
const sample='Reply with exactly PONG. No tools.'
const warning='只发送固定样例和必要系统上下文。可能计费，计入本轮及当日调用次数，不自动重试。'

export async function routeCommand(b,data,o,busy,recheck,api){
  const {core,board,scope,session}=data,{uid,op}=o
  const {team}=board
  ensure(team?.members.includes(uid))
  api.checkTeam(b,data,team)
  const role=team.crew?.roles.find(r=>r.uid===uid)
  if(op==='route-require'){
    const card=board.cards.find(c=>c.id===o.id&&c.uid===uid)
    ensure(role?.engine&&typeof o.require==='boolean'&&card?.state==='queued'&&(!card.type||card.type==='code')&&!card.changeId&&!card.worktreeId)
    ensure(!b.db.prepare('SELECT 1 FROM board_proposals WHERE scope=? AND card=?').get(scope,card.id),
      '已开始派单，不能变更此卡的复核条件。')
    const reviewer=api.boardReviewer(b,data,team,uid)
    if(o.require)Object.assign(card,{independentReview:true,independentReviewer:reviewer.agentUid})
    else{delete card.independentReview;delete card.independentReviewer}
    recheck()
    card.updated=Date.now()
    b.save(data,board)
    return b.view(data)
  }
  ensure(op==='route-preview'||op==='route-probe')
  const engines=b.wb.tasks.plugins.engines
  const resolve=()=>{
    if(role?.engine){
      const route=api.engine(b,role.engine)
      ensure(api.hash(route)===role.engineVersion,'执行器版本或授权发生变化，请重新确认。')
      const registered=engines.rows().find(r=>r.id===role.engine&&r.grant===route.grant&&r.enabled)
      ensure(registered,'执行器已停用。')
      checkedFile(registered,engines.workspace)
      return route
    }
    const entry=b.wb.experts.list(data.directory).find(e=>e.agentUid===uid)
    ensure(entry)
    const route=b.origin(core,entry).route
    ensure(route&&route.model&&(route===core.config||b.wb.experts.runtime.models.supported(route)),'模型不可用或登录已失效。')
    return route
  }
  const route=resolve(),stamp=api.hash([scope,session,data.stamp,uid,routeStamp(route)])
  const verify=()=>{
    recheck()
    const next=b.data(data)
    ensure(api.hash(next.board.team)===api.hash(team))
    api.checkTeam(b,next,next.board.team)
    ensure(routeStamp(resolve())===routeStamp(route))
  }
  const status={uid,role:role?.roleName??uid,route:api.view(route),sample,warning,
    locallyReady:true,verified:recentProbe(b,scope,uid,route)}
  if(op==='route-preview'){
    const id=randomUUID()
    const permit=engines.issue('board-probe',id,{stamp})
    return {...b.view(data),routeCheck:{...status,...permit,id}}
  }
  ensure(typeof o.id==='string'&&engines.take(o.ticket,'board-probe',o.id)?.stamp===stamp,'探测授权过期或路由已变化。')
  ensure(board.used<team.budget,'本轮调用已达上限。')
  const job={id:'probe-'+o.id,op:'probe'}
  recheck()
  b.wb.tasks.transaction(()=>{
    api.reserve(b,data,job,uid,route)
    board.used++
    b.save(data,board)
  })
  busy.add(session)
  markProbe(b,scope,uid,route,false)
  let usage,ok=false,failure
  try{
    const signal=AbortSignal.timeout(60000)
    if(role?.engine){
      await engines.invokeProject(route,sample,signal,v=>{usage=v})
    }else{
      const chosen=route===core.config?route:await b.wb.experts.runtime.models.prepare(core,route)
      ensure(chosen&&chosen.model===route.model&&chosen.baseUrl===route.baseUrl)
      verify()
      const sink=nativeUsage(chosen)
      try{
        await chat(core,job.id,sample,55000,chosen,{isolated:true,target:'helper-'+o.id,signal,onUsage:sink.add,
          delivery:{submitting:verify,started:(run,session)=>api.run(b,data,job,run,session,chosen)},context:'Connectivity check only. No tools, no project context.'})
        sink.finish?.()
      }finally{usage={...sink.result(),wireModel:modelLabel(route.model)}}
    }
    ok=true
  }catch(error){failure=usage?.failure??error.routeFailure??classifyFailure(error)}
  finally{
    busy.delete(session)
    api.settle(b,data,job,{ok,usage:{...usage,failure}})
  }
  verify()
  const evidence=JSON.parse(b.db.prepare('SELECT usage FROM board_calls WHERE scope=? AND job=?').get(scope,job.id).usage)
  const verified=!!(ok&&evidence?.source)
  markProbe(b,scope,uid,route,verified)
  return {...b.view(data),routeCheck:{...status,verified,ok,job:job.id,
    message:ok?'已收到响应':failureLabels[failure]??failureLabels.unknown}}
}
