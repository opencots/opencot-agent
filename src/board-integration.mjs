// SPDX-License-Identifier: MIT
// Local-owner project integrations. A crew template is a list of roles, not a grant.
// Only the board can assign an expert and only the existing change protocol can write.
import {createHash, randomUUID} from 'node:crypto'
import {terminalAction,terminalSnapshot} from './project-terminals.mjs'
import {developmentInstruction} from './board-plans.mjs'
import {expertModelMatches} from './project-experts.mjs'
import {transport,receiptDetails,compareReview,requireSources} from './route-evidence.mjs'
import {routeCommand} from './board-routes.mjs'
import {reconcileBoard} from './board-reconciliation.mjs'
import {decisionLog,trackDecision} from './board-notices.mjs'
import {accountRoute,billingSchema,bindAccountRun,costAssignment,dailyCosts,recoverAccountRuns,roundLedger,routeIdentity,settleBilling} from './board-billing.mjs'
const hash=v=>createHash('sha256').update(JSON.stringify(v)).digest('hex')
const check=(v,msg='团队、目录或执行器已变化，请重新核对。')=>{if(!v)throw Error(msg)}
const safe=(v,n=96)=>typeof v==='string'&&v.trim()===v&&!!v&&v.length<=n&&!/[\p{C}]/u.test(v)
const money=n=>Number.isSafeInteger(n)&&n>=0&&n<=1e9
const canAdjust=lead=>!lead||lead.budgetPause===true||['confirmation','clarification','write','failed','interrupted'].includes(lead.state)
const day=()=>new Date().toISOString().slice(0,10)
const ready=new WeakSet()
function init(b){
  if(ready.has(b.db))return
  b.db.exec(`CREATE TABLE IF NOT EXISTS board_caps(owner TEXT PRIMARY KEY,revision TEXT NOT NULL,policy TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS board_calls(owner TEXT,scope TEXT,job TEXT,card TEXT,uid TEXT,day TEXT,started INTEGER,finished INTEGER,route TEXT,status TEXT,usage TEXT,held INTEGER,charge INTEGER,PRIMARY KEY(owner,job));
    CREATE INDEX IF NOT EXISTS board_call_day ON board_calls(owner,day);
    CREATE INDEX IF NOT EXISTS board_call_role ON board_calls(owner,scope,uid);
    CREATE INDEX IF NOT EXISTS board_call_project ON board_calls(owner,scope);
    CREATE TABLE IF NOT EXISTS board_tariffs(owner TEXT,identity TEXT,revision TEXT,input REAL,output REAL,PRIMARY KEY(owner,identity));
    CREATE TABLE IF NOT EXISTS board_links(scope TEXT,card TEXT,external TEXT,PRIMARY KEY(scope,card));
    CREATE TABLE IF NOT EXISTS board_proposals(scope TEXT,card TEXT,request TEXT PRIMARY KEY,session TEXT,created INTEGER);`)
  billingSchema(b.db)
  ready.add(b.db)
}
// The profile's enrolled owner shares limits across all their boards in this instance.
const owner=b=>hash([b.profile,b.wb.instance,b.wb.getOwnerAccount?.()??null])
// A soft threshold is applied only between dispatches. It never aborts work
// already released and never treats a hold as money that has been spent.
function overThreshold(b,{scope,board}){
  const limit=board.team?.softMicros
  if(!limit)return false
  init(b)
  const ledger=roundLedger(b.db,owner(b),scope,board,true)
  check(ledger,'无法核定本轮费用，已暂停新派发。')
  return ledger.spentMicros>=limit
}
export function pauseForBudget(b,data,checkOnly=false){
  if(!overThreshold(b,data))return false
  const lead=data.board.lead
  if(!checkOnly&&lead&&!lead.budgetPause)Object.assign(lead,{state:'interrupted',updated:Date.now(),budgetPause:true,
    reason:'本轮已达到费用软阈值，请核对在途费用，调整阈值后再继续。'})
  return true
}
export function settledRound(b,ctx,id,round){
  init(b)
  const {db}=b,key=owner(b),saved=round.evidence
  const roundLedgerNow=roundLedger(db,key,ctx.scope,{...round,round:id},true)
  if(!roundLedgerNow||roundLedgerNow.calls!==round.used)return {roundLedger:saved?.roundLedger,evidence:saved}
  const corrections=db.prepare('SELECT job,at,kind,original,current FROM board_account_corrections WHERE owner=? AND scope=? AND round=? ORDER BY rowid')
    .all(key,ctx.scope,id).map(c=>({...c,original:JSON.parse(c.original),current:JSON.parse(c.current)}))
  const result={roundLedger:roundLedgerNow,corrections,notices:decisionLog(db,ctx.scope,id)}
  if(saved&&!Array.isArray(saved.calls))return {...result,evidence:saved}
  if(saved){
    const calls=saved.calls.map(c=>{
      const change=corrections.findLast(r=>r.job===c.job)
      if(!change)return c
      const corrected={...c,usage:change.kind==='account-rejected'?change.current:{...c.usage,...change.current}}
      if(change.current.manualDebit||change.current.accountDebit?.complete||change.kind==='account-rejected')delete corrected.nextCheck
      return corrected
    })
    result.evidence={...saved,...result,calls,accountDebit:roundLedgerNow.accountDebit,
      completeCosts:calls.length===round.used&&!roundLedgerNow.unknown&&!roundLedgerNow.manualDebit,
      reconciledCosts:calls.length===round.used&&!roundLedgerNow.unknown,
      sealedCosts:{roundLedger:saved.roundLedger,completeCosts:saved.completeCosts,reconciledCosts:saved.reconciledCosts}}
  }
  return result
}
export function boardRun(b,data,job,run,session,route){
  bindAccountRun(b.db,owner(b),data.scope,job.id,run,session,route)
}
const reconciledOwner=new WeakMap()
export function recoverBoardDebits(b,core,onRead=false,background=false){
  const key=owner(b)
  const prior=reconciledOwner.get(b)
  const same=prior?.key===key
  // A slow read-only wallet query must not block cancellation, approval or
  // a project refresh. Startup recovery can still join the pending sweep.
  if(same&&prior.running)return background||onRead&&prior.background?undefined:prior.running
  if(onRead&&same&&prior.next>Date.now())return
  init(b)
  // Preserve backoff across restarts. Only reservations predating the first
  // sweep can be crash recovery. A live CLI review can be outside b.active.
  const state={key,cutoff:same?prior.cutoff:Date.now(),next:0,background}
  let remaining=8
  const eligible=(scope,job,status,started)=>{
    if(remaining<=0||b.active?.has(scope)||same&&status==='reserved'&&started>=state.cutoff)return false
    remaining--
    return true
  }
  state.running=recoverAccountRuns(b.db,key,core,()=>owner(b),eligible,b.wb.models?.profiles,!same).finally(()=>{
    state.next=Date.now()+15000
    state.running=undefined
  })
  reconciledOwner.set(b,state)
  return state.running
}
function accounting(b) {
  init(b)
  const key=owner(b)
  const row=b.db.prepare('SELECT * FROM board_caps WHERE owner=?').get(key)
  const policy=row?JSON.parse(row.policy):{calls:0,micros:0}
  const totals=dailyCosts(b.db,key,day())
  return {key,policy,totals,revision:row?.revision??'initial'}
}
function templates(b,ctx){
  return b.wb.experts?.cot?.projectCrews?.(ctx.directory,b.wb.scope(ctx.session)?.uid)??[]
}
function activeEngine(b,id){
  const ref=b.wb.tasks.plugins.engines.pinProject(id)
  check(ref&&['codex','claude'].includes(ref.kind)&&(!ref.auth||ref.auth==='codex-project'),'请先启用并解锁登记的代码引擎。')
  return ref
}
function routeView(route){
  const clean=s=>safe(s,160)&&!/(?:secret|bearer |sk-|:\/\/)/i.test(s)?s:'未报告'
  const provider=route?.auth==='account'?'OpenCoT ID':clean(route?.providerId??route?.kind)
  let host
  try{host=new URL(route?.baseUrl).hostname}catch{}
  return {provider,model:clean(route?.model),host,...transport(route),identity:routeIdentity(route),
    ...(accountRoute(route)?{accountBilling:1,accountOrigin:route.desktop?'desktop':'agent'}:{})}
}
function pricedRoute(b,key,route){
  const visible=routeView(route)
  const rates=b.db.prepare('SELECT revision,input,output FROM board_tariffs WHERE owner=? AND identity=?').get(key,visible.identity)
  return rates?{...visible,rates}:visible
}
function roleRoute(b,ctx,uid){
  const entry=b.wb.experts.list(ctx.directory).find(e=>e.agentUid===uid)
  if(!entry)return
  const rt=b.wb.experts.runtime
  const source=rt.source(entry,ctx.core.config,expertModelMatches)
  if(source&&(!rt.models?.supported||rt.models.supported(source)))return pricedRoute(b,owner(b),source)
}
function previewBudget(b,ctx,board,routes,key,policy,totals,ledger){
  if(!board.team||!ledger)return
  const {team}=board
  const left=Math.max(0,team.budget-ledger.calls)
  const daily=policy.calls?Math.max(0,policy.calls-totals.calls):undefined
  const available=Math.min(left,daily??left)
  const primary=ctx.core?.config,models=b.wb.models
  const choices=accountRoute(primary)?[...new Set([primary,...models?.profiles??[]]
    .filter(r=>accountRoute(r)&&r.accountId===primary.accountId&&!!r.desktop===!!primary.desktop&&
      (!models?.supported||models.supported(r))).map(r=>r.model))]:[]
  const latest=b.db.prepare(`SELECT finished,json_extract(usage,'$.accountDebit') debit,
    json_extract(usage,'$.manualDebit') manual,charge FROM board_calls WHERE owner=? AND scope=? AND uid=?
    AND status='completed' AND json_extract(route,'$.identity')=? ORDER BY rowid DESC LIMIT 1`)
  const verified=b.db.prepare(`SELECT MAX(finished) at FROM board_calls WHERE owner=? AND scope=? AND uid=?
    AND status='completed' AND json_extract(route,'$.identity')=? AND
    (json_extract(usage,'$.accountDebit.complete')=1 OR json_extract(usage,'$.source') IS NOT NULL)`)
  // Lead dispatch uses the pinned expert model even for a member who also
  // has a CLI engine for separately authorized, manual code proposals.
  const entries=b.wb.experts.list(ctx.directory)
  const bindings=routes.map(({uid,route})=>{
    const assigned=team.crew?.roles.find(r=>r.uid===uid)
    const entry=entries.find(e=>e.agentUid===uid)
    const role=assigned?.roleName??entry?.name??uid
    const enabled=!!(route&&entry&&(!assigned||assigned.expertRevision===entry.revision)&&!team.crew?.revokedAt)
    const row=route&&latest.get(key,ctx.scope,uid,route.identity)
    const cost=row&&JSON.parse(row.manual??row.debit??'null')
    const estimate=cost?.complete&&typeof cost.charge==='string'?Math.ceil(Number(cost.charge)*1e6):row?.charge
    return {uid,role,route,enabled,engine:assigned?.engine,lead:uid===team.lead,reviewer:uid===team.crew?.reviewerUid,
      lastResponse:row?.finished,lastVerified:route&&verified.get(key,ctx.scope,uid,route.identity)?.at,
      estimateMicros:Number.isSafeInteger(estimate)?estimate:undefined}
  })
  const calls=bindings.length+1 // plan + one per member + review + report
  const estimate=bindings.reduce((sum,t)=>sum+t.estimateMicros*(t.lead?2:1),0)
  return {available,daily,bindings,choices,calls,estimateMicros:Number.isSafeInteger(estimate)?estimate:undefined,
    retrySlots:Math.max(0,Math.min(bindings.length-2,available-calls-2)),canAdjust:canAdjust(board.lead)}
}
export function boardTeam(b,ctx,team,input,board){
  const crew=input.crew
  const soft=input.softMicros??board.team?.softMicros??0
  check(money(soft),'请用整数微美元指定本轮费用软阈值。')
  if(soft)team.softMicros=soft
  const hold=input.reserveMicros??0
  check(money(hold))
  if(hold)team.reserveMicros=hold
  if(crew){
    const {source,id,version,roles}=crew
    check(['desktop','cot','portable'].includes(source)&&safe(id,160)&&safe(version,128)&&Array.isArray(roles)&&roles.length===team.members.length)
    const entries=b.wb.experts.list(ctx.directory)
    const seen=new Set(),bound=new Set()
    const members=roles.map(r=>{
      check(r&&safe(r.memberId,160)&&safe(r.roleName,64)&&!seen.has(r.memberId)&&!bound.has(r.uid)&&team.members.includes(r.uid))
      seen.add(r.memberId);bound.add(r.uid)
      const entry=entries.find(x=>x.agentUid===r.uid)
      check(entry&&r.enabled!==false)
      const role={memberId:r.memberId,roleName:r.roleName,uid:r.uid,lead:r.uid===team.lead,expertRevision:entry.revision}
      if(r.engine){
        const engine=activeEngine(b,r.engine)
        check(!role.lead&&safe(r.engine)&&safe(r.folder,180)&&r.folder.split('/').every(p=>p!=='.'&&p!=='..'&&p&&!/[\\:]/.test(p)&&!p.startsWith('.')),
          '代码岗位须指定项目内独立子目录，不可由负责人兼任。')
        Object.assign(role,{engine:r.engine,engineVersion:hash(engine),folder:r.folder,kind:engine.kind})
      }
      return role
    }).sort((x,y)=>x.memberId.localeCompare(y.memberId))
    const dirs=members.filter(r=>r.folder).map(r=>r.folder.normalize('NFC').toLowerCase()+'/')
    check(!dirs.some((x,i)=>dirs.some((y,j)=>i!==j&&x.startsWith(y))),'开发成员必须使用互不重叠的目录。')
    if(source==='portable')check(id==='role-template'&&version==='1')
    const reviewerUid=crew.reviewerUid
    team.crew={source,id,version,roles:members,...(reviewerUid?{reviewerUid}:{})}
    if(dirs.length||reviewerUid)boardReviewer(b,ctx,team)
    if(board.team?.crew?.revokedAt&&board.cards.length)throw Error('本轮已停用，请结束后再绑定。')
    checkTeam(b,ctx,team)
  }
  if(board.cards.length)check(hash(team.crew??null)===hash(board.team?.crew??null),'封存本轮后再更换 Crew 或人员。')
  return team
}
// Both paths pin a confirmed role, never a display name or an unrelated
// expert who happens to be readable in this project.
export function boardReviewer(b,ctx,team,authorUid){
  const c=team?.crew,uid=c?.reviewerUid
  const role=c?.roles.find(r=>r.uid===uid)
  const matches=uid&&b.wb.experts.list(ctx.directory).filter(e=>e.agentUid===uid)
  check(!c?.revokedAt&&role&&!role.engine&&uid!==authorUid&&team.members.includes(uid)&&matches?.length===1&&
    matches[0].read&&matches[0].revision===role.expertRevision,'请明确绑定独立、可读项目的复核人，核对其身份和版本。')
  return matches[0]
}
export function checkTeam(b,ctx,team){
  const c=team?.crew
  if(!c)return
  check(!c.revokedAt,'已停用本轮 Crew，不能继续派单。')
  const entries=b.wb.experts.list(ctx.directory)
  if(c.source==='cot'){
    const t=templates(b,ctx).find(t=>t.id===c.id&&t.digest===c.version)
    check(t&&t.roles.length===c.roles.length&&t.roles.every(x=>c.roles.some(y=>x.memberId===y.memberId&&x.roleName===y.roleName&&!!x.lead===y.lead)))
  }
  for(const r of c.roles)check(entries.some(e=>e.agentUid===r.uid&&e.revision===r.expertRevision),'绑定的项目专家已变化，请重新核对 Crew。')
  if(c.reviewerUid)boardReviewer(b,ctx,team)
}
export function boardReserve(b,data,job,uid,route){
  const {key,policy,totals}=accounting(b)
  check(!overThreshold(b,data),'本轮已达到费用软阈值，请核对在途费用，调整阈值后再继续。')
  const held=data.board.team?.reserveMicros??0
  check(!policy.calls||totals.calls<policy.calls,'本实例今日项目调用已达上限。')
  // No tariff can prove a maximum for unmetered CLI routes. A strict money
  // ceiling therefore fails closed unless the route supplies a verified cap.
  if(policy.micros){
    check(Number.isSafeInteger(route?.maxCostMicros)&&route.maxCostMicros>0&&route.maxCostMicros<=held&&!totals.unknown,
      '无法核实调用费用上限或尚有未对账记录。严格费用限制已暂停本次调用。')
    check(totals.micros+held<=policy.micros,'本实例今日项目金额额度不足。')
  }
  b.db.prepare("INSERT INTO board_calls(owner,scope,job,card,uid,day,started,route,status,held) VALUES(?,?,?,?,?,?,?,?,'reserved',?)")
    .run(key,data.scope,job.id,job.card??null,uid,day(),Date.now(),JSON.stringify({...pricedRoute(b,key,route),...costAssignment(data.board,job,uid),
      ...(job.op==='probe'?{probe:true}:{}),...(job.card&&data.board.cards?.find(c=>c.id===job.card)?.independentReview?{independent:true}:{})}),held)
}
// Some providers omit usage. The native bridge then returns an all-zero
// record, even for nonempty completions. Also normalize older stored rows.
function reportedUsage(stat){
  if(stat.inputTokens===0&&stat.outputTokens===0&&!stat.totalTokens&&
     !stat.cacheReadTokens&&!stat.cacheWriteTokens&&!stat.cacheRead&&!stat.cacheWrite){
    delete stat.inputTokens
    delete stat.outputTokens
    delete stat.totalTokens
  }
  return stat
}
export function boardSettle(b,data,job,result){
  init(b)
  const usage=result?.usage
  const stat={}
  for(const k of ['inputTokens','outputTokens','totalTokens','input','output','cacheRead','cacheWrite','cacheReadTokens','cacheWriteTokens','reasoningTokens','messages','cliEstimatedMicros','priceVersion']){
    if(Number.isSafeInteger(usage?.[k])&&usage[k]>=0)stat[k]=usage[k]
  }
  const saved=b.db.prepare('SELECT route,status,usage FROM board_calls WHERE scope=? AND job=? AND owner=?').get(data.scope,job.id,owner(b))
  if(!saved||saved.status!=='reserved'&&!(saved.status==='unknown'&&usage))return
  const route=JSON.parse(saved.route),rates=route.rates
  // A recovered debit is final even when the task's own result was lost.
  if(saved.status==='unknown'&&route.accountBilling===1&&JSON.parse(saved.usage??'{}').accountDebit?.complete===true)return
  Object.assign(stat,receiptDetails(route,usage,result?.ok))
  // A private rate card is a display estimate only. Never use it for payment,
  // hard-limit checks, or to fill in a missing provider usage field.
  const sum=stat.inputTokens+stat.outputTokens
  if(rates&&Number.isSafeInteger(sum)&&sum>0&&(!stat.totalTokens||stat.totalTokens===sum)&&
    !stat.cacheReadTokens&&!stat.cacheWriteTokens&&!stat.cacheRead&&!stat.cacheWrite){
    const estimate=Math.ceil(stat.inputTokens*rates.input+stat.outputTokens*rates.output)
    if(Number.isSafeInteger(estimate))stat.estimatedMicros=estimate
  }
  const cost=route.accountBilling===1?null:(usage?.cost?.total??usage?.totalCost)
  const charge=typeof cost==='number'&&Number.isFinite(cost)&&cost>0&&money(Math.ceil(cost*1e6))?Math.ceil(cost*1e6):null
  const key=owner(b)
  settleBilling(b.db,key,data.scope,job.id,route,usage,accountDebit=>{
    if(accountDebit)stat.accountDebit=accountDebit
    return b.db.prepare('UPDATE board_calls SET finished=?,status=?,usage=?,charge=? WHERE scope=? AND job=? AND owner=? AND status=?')
      .run(Date.now(),result?.ok?'completed':result?'failed':'unknown',JSON.stringify(reportedUsage(stat)),charge,data.scope,job.id,key,saved.status)
  })
}
export function boardExtras(b,ctx,board,limit=40){
  const {key,policy,totals,revision}=accounting(b)
  const links=b.db.prepare('SELECT card,external FROM board_links WHERE scope=? ORDER BY card').all(ctx.scope)
    .filter(x=>board.cards.some(c=>c.id===x.card)&&board.external.some(e=>e.id===x.external))
  check(Number.isInteger(limit)&&limit>=0&&limit<=100)
  const calls=b.db.prepare('SELECT c.job,card,uid,started,finished,route,status,usage,held,charge,r.next AS nextCheck FROM board_calls c LEFT JOIN board_debit_retry r USING(owner,job) WHERE c.owner=? AND c.scope=? ORDER BY c.rowid DESC LIMIT ?')
    .all(key,ctx.scope,limit).map(c=>({...c,route:JSON.parse(c.route),usage:reportedUsage(JSON.parse(c.usage??'{}'))}))
  const proposals=b.db.prepare('SELECT card,request FROM board_proposals WHERE scope=? AND session=? ORDER BY created DESC LIMIT 40').all(ctx.scope,ctx.session)
    .filter(p=>board.cards.some(c=>c.id===p.card))
  const engines=(b.wb.tasks.plugins?.engines?.rows?.()??[]).flatMap(({id,kind,model,enabled,auth})=>{
    if(!enabled||auth&&auth!=='codex-project'||!['claude','codex'].includes(kind))return []
    try{const ref=activeEngine(b,id);return [{id,kind,model,version:hash(ref),host:routeView(ref).host}]}catch{return []}
  })
  const routes=(board.team?.members??[]).map(uid=>{
    try{return {uid,route:roleRoute(b,ctx,uid)}}catch{return {uid}}
  })
  for(const row of calls)if(row.job.endsWith('/review'))row.independence=compareReview(b.db,ctx.scope,row.job.slice(0,-7))
  const targets=routes.map(({uid,route})=>{
    const role=board.team.crew?.roles.find(r=>r.uid===uid)
    if(role?.engine)try{
      const engine=activeEngine(b,role.engine)
      check(hash(engine)===role.engineVersion)
      route=pricedRoute(b,key,engine)
    }catch{route=undefined}
    return {uid,role:role?.roleName??uid,route}
  })
  const terminals=terminalSnapshot(b,ctx,board)
  const ledger=roundLedger(b.db,key,ctx.scope,board)
  for(const item of b.attention?.(ctx.core)??[])if(item.scope===ctx.scope)trackDecision(b.wb,item)
  return {integrationRevision:hash([revision,links,proposals,routes,targets,engines,terminals.version]),execution:{terminals,links,calls,proposals,policy,totals,
    notices:decisionLog(b.db,ctx.scope,board.round),
    corrections:board.round?b.db.prepare('SELECT job,kind,at FROM board_account_corrections WHERE owner=? AND scope=? AND round=? ORDER BY rowid')
      .all(key,ctx.scope,board.round):[],
    preview:previewBudget(b,ctx,board,routes,key,policy,totals,ledger),
    roundLedger:ledger,roundDebit:ledger?.accountDebit,day:day(),engines,routes,targets,templates:templates(b,ctx)}}
}
export function boardCommand(b,core,ctx,o,busy,recheck){
  const data=b.data(ctx),{board}=data
  const {op,id}=o
  if(op==='project-reconcile'||op==='project-link-debit'){
    check(!b.active.has(ctx.scope)&&!board.attempts?.some(j=>j.state==='running')&&!busy.has(ctx.session),'请等待当前任务结束。')
    return reconcileBoard(b,core,data,o,recheck,()=>owner(b))
  }
  check(o.confirm===true&&o.revision===data.stamp)
  if((op==='project-detach'||op==='project-forget-draft'||op==='project-watch'&&o.enabled===false)&&board.cards.some(c=>c.id===id))
    return terminalAction(b,ctx,o,recheck)
  if(op==='project-revoke'){
    init(b)
    check(board.team?.crew&&!board.team.crew.revokedAt)
    recheck()
    const revokedAt=Date.now()
    board.team.crew.revokedAt=revokedAt
    for(const job of board.attempts??[])if(job.state==='running')job.stop=revokedAt
    delete board.planDraft
    // Persist revocation before cancellation. Never abort unrelated personal
    // sessions, other boards or a previous round associated with this owner.
    const pending=new Set(board.cards.flatMap(c=>c.changeId?[c.changeId]:[]))
    const query=b.db.prepare('SELECT request FROM board_proposals WHERE scope=? AND card=?')
    for(const card of board.cards)for(const p of query.all(ctx.scope,card.id))pending.add(p.request)
    b.save(data,board)
    for(const controller of b.active.get(ctx.scope)?.values()??[])controller.abort()
    const changes=b.wb.tasks.plugins?.projectChanges
    for(const request of pending)changes?.active.get(request)?.stop('conflict')
    return b.view(ctx)
  }
  check(!b.active.has(ctx.scope)&&!board.attempts?.some(j=>j.state==='running')&&!busy.has(ctx.session),'请等待当前任务结束。')
  const {key}=accounting(b)
  if(op==='project-soft-limit'){
    const {softMicros}=o.policy??{}
    check(money(softMicros)&&board.team&&canAdjust(board.lead),'请在派发前或等待主人处理时调整本轮软阈值。')
    recheck()
    if(softMicros)board.team.softMicros=softMicros
    else delete board.team.softMicros
    b.save(data,board)
    return b.view(ctx)
  }
  if(op.startsWith('route-'))return routeCommand(b,data,o,busy,recheck,{checkTeam,boardReviewer,hash,
    engine:activeEngine,view:routeView,reserve:boardReserve,settle:boardSettle,run:boardRun})
  if(op==='project-rebind'){
    checkTeam(b,ctx,board.team)
    const role=board.team?.crew?.roles.find(r=>r.uid===o.uid)
    check(role?.engine&&board.team.crew.reviewerUid&&!board.planDraft,'请重新确认本轮复核岗位。')
    const engine=activeEngine(b,role.engine)
    const version=hash(engine)
    check(o.crewVersion===version&&version!==role.engineVersion&&role.kind===engine.kind,'解锁信息已变化，请刷新后再次确认。')
    const cards=board.cards.filter(c=>c.uid===o.uid)
    check(!cards.some(c=>c.worktreeId||c.changeId&&c.state!=='accepted'&&c.state!=='cancelled'),
      '请先结束待审提案或放弃旧候选。')
    const ids=new Set(cards.map(c=>c.id))
    for(const {request,card} of b.db.prepare('SELECT request,card FROM board_proposals WHERE scope=?').all(ctx.scope)){
      if(ids.has(card))check(!b.wb.tasks.plugins.projectChanges?.active.has(request),'请先核对正在进行的修改。')
    }
    recheck()
    const changes=board.engineRebindings??=[]
    check(changes.length<32)
    changes.push({round:board.round,uid:o.uid,at:Date.now(),from:role.engineVersion,to:version})
    role.engineVersion=version
    b.save(data,board)
    return b.view(ctx)
  }
  if(op==='project-tariff'){
    const {identity,input,output}=o.policy??{}
    check(typeof identity==='string'&&board.team?.members.some(uid=>{
      if(roleRoute(b,ctx,uid)?.identity===identity)return true
      const id=board.team.crew?.roles.find(r=>r.uid===uid)?.engine
      try{return !!id&&routeView(activeEngine(b,id)).identity===identity}catch{return false}
    }))
    check([input,output].every(n=>Number.isFinite(n)&&n>=0&&n<=1000000))
    if(!input&&!output)b.db.prepare('DELETE FROM board_tariffs WHERE owner=? AND identity=?').run(key,identity)
    else b.db.prepare('INSERT OR REPLACE INTO board_tariffs VALUES(?,?,?,?,?)').run(key,identity,randomUUID(),input,output)
    return b.view(ctx)
  }
  if(op==='project-policy'){
    const {calls,micros}=o.policy??{}
    check(Number.isInteger(calls)&&calls>=0&&calls<=10000&&money(micros))
    b.db.prepare('INSERT OR REPLACE INTO board_caps VALUES(?,?,?)').run(key,randomUUID(),JSON.stringify({calls,micros}))
    return b.view(ctx)
  }
  const card=board.cards.find(c=>c.id===id)
  check(card)
  if(['project-attach','project-watch','project-draft'].includes(op))return terminalAction(b,ctx,o,recheck)
  if(op==='project-link'||op==='project-unlink'){
    if(op==='project-link'){
      check(board.external.some(e=>e.id===o.externalId))
      b.db.prepare('INSERT OR REPLACE INTO board_links VALUES(?,?,?)').run(ctx.scope,card.id,o.externalId)
    }else b.db.prepare('DELETE FROM board_links WHERE scope=? AND card=?').run(ctx.scope,card.id)
    return b.view(ctx)
  }
  checkTeam(b,ctx,board.team)
  check(['project-prepare','project-execute'].includes(op)&&card.state==='queued'&&!card.changeId&&!card.worktreeId&&!card.after?.some(dep=>!board.cards.some(x=>x.id===dep&&x.state==='accepted')))
  const deps=[...(card.after??[])],visited=new Set()
  while(deps.length){
    const parent=deps.pop(),dep=board.cards.find(x=>x.id===parent)
    check(dep?.state==='accepted'&&(!dep.changeId||data.changes.some(c=>c.id===dep.changeId&&c.verified&&c.receipt===dep.artifact)),
      '前置验收证据变化，请先重新核对。')
    if(!visited.has(dep.id)){visited.add(dep.id);deps.push(...(dep.after??[]))}
  }
  for(const prior of b.db.prepare('SELECT request FROM board_proposals WHERE scope=? AND card=?').all(ctx.scope,card.id)){
    const status=b.wb.tasks.plugins.projectChanges.status(prior.request)
    check(status&&['rejected','aborted','failed','expired','conflict','rolled-back'].includes(status.state),'请先核对已发起的提案及写回状态。')
  }
  const role=board.team?.crew?.roles.find(r=>r.uid===card.uid)
  const multi=o.files!==undefined
  const paths=multi?o.files:[o.file]
  check(role?.engine&&Array.isArray(paths)&&(!multi||o.file===undefined&&paths.length>=2&&paths.length<=6)&&
    paths.every(f=>typeof f==='string'&&f.startsWith(role.folder+'/')&&!f.includes('\\')&&!f.split('/').some(x=>!x||x.startsWith('.'))))
  const engine=activeEngine(b,role.engine)
  check(hash(engine)===role.engineVersion,'引擎授权已更新，请在团队页确认新的授权再预览。')
  const reviewer=boardReviewer(b,ctx,board.team,role.uid)
  if(card.independentReview){
    check(card.independentReviewer===reviewer.agentUid)
    requireSources(b,ctx.scope,card,engine,b.origin(core,reviewer).route)
  }
  const plugin=b.wb.tasks.plugins.projectChanges
  const engines=b.wb.tasks.plugins.engines
  const requestId=o.requestId
  check(/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(requestId))
  const stamp=hash([ctx.scope,ctx.session,data.stamp,role,paths,requestId,id])
  if(op==='project-prepare'){
    if(multi){
      check(!card.type&&!card.key&&!card.file,'已确认计划的开发卡仅能更改明确授权的文件。')
      return plugin.previewBatch(core,role.engine,{session:ctx.session,requestId,files:paths,instruction:card.title,expertUid:reviewer.agentUid},()=>{
        recheck()
        check(b.data(ctx).stamp===data.stamp&&!busy.has(ctx.session)&&!b.active.has(ctx.scope))
      }).then(preview=>{
        recheck()
        const issued=engines.issue('board-change',requestId,{stamp,ticket:preview.ticket})
        return {...b.view(ctx),preview:{...preview,...issued,kind:engine.kind,baseUrl:engine.baseUrl}}
      })
    }
    const preview=plugin.command(core,'preview-change',role.engine,{session:ctx.session,requestId,
      file:o.file,instruction:developmentInstruction(board,card,o.file),expertUid:reviewer.agentUid})
    const issued=engines.issue('board-change',requestId,{stamp,ticket:preview.ticket})
    return {...b.view(ctx),preview:{...preview,...issued,kind:engine.kind,baseUrl:engine.baseUrl}}
  }
  const permit=engines.take(o.ticket,'board-change',requestId)
  check(permit.stamp===stamp&&board.used+2<=board.team.budget,'预览已变化或额度不足。')
  recheck()
  const job={id:requestId,card:card.id}
  // Debit before dispatch. A crash may leave a charged attempt with unknown
  // outcome, never a second, invisible dispatch.
  b.wb.tasks.transaction(()=>{
    boardReserve(b,data,job,card.uid,engine)
    boardReserve(b,data,{...job,id:requestId+'/review'},reviewer.agentUid,b.origin(core,reviewer).route)
    b.db.prepare('INSERT INTO board_proposals VALUES (?,?,?,?,?)').run(ctx.scope,id,requestId,ctx.session,Date.now())
    board.used+=2
    b.save(data,board)
  })
  try{
    plugin.command(core,'run-change',requestId,{ticket:permit.ticket,confirm:true})
  }catch(error){
    boardSettle(b,data,job,null)
    boardSettle(b,data,{id:requestId+'/review'},null)
    throw error
  }
  return {...b.view(ctx),changeId:requestId}
}


export function boardHasProposal(b,ctx,cardId){
  init(b)
  return !!b.db.prepare('SELECT 1 FROM board_proposals WHERE scope=? AND card=?').get(ctx.scope,cardId)
}
export function boardProposalMatches(b,ctx,cardId,requestId){
  init(b)
  const row=b.db.prepare('SELECT * FROM board_proposals WHERE request=?').get(requestId)
  if(row)return row.scope===ctx.scope&&row.card===cardId&&row.session===ctx.session
  const body=b.row?.(ctx.scope)?.body
  if(body){
    const board=JSON.parse(body),uid=board.cards.find(c=>c.id===cardId)?.uid
    if(board.team?.crew?.roles.some(r=>r.uid===uid&&r.engine))return false
  }
  return !boardHasProposal(b,ctx,cardId)
}
export function boardChangeReceipt(b,id,step,value){
  init(b)
  const row=b.db.prepare('SELECT scope FROM board_proposals WHERE request=?').get(id)
  if(!row)return
  if(step==='review-started')return boardRun(b,row,{id:id+'/review'},value.run,value.session,value.route)
  if(step==='end'){
    const failure=value==='unknown'?null:{ok:false}
    boardSettle(b,row,{id},failure)
    boardSettle(b,row,{id:id+'/review'},failure)
  }else{
    const job=step==='review'?id+'/review':id
    boardSettle(b,row,{id:job},value)
    const call=b.db.prepare('SELECT route,usage FROM board_calls WHERE scope=? AND job=? AND owner=?').get(row.scope,job,owner(b))
    if(call&&JSON.parse(call.route).independent&&value?.ok){
      check(step==='review'?compareReview(b.db,row.scope,id).passed:JSON.parse(call.usage??'{}').source,
        '复核来源缺少证据或与生成方冲突，已停止本次验收。')
    }
  }
}
