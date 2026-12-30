// SPDX-License-Identifier: MIT
// The owner authorizes one isolated, two-delivery test. Neither a planner nor
// the renderer can provide an exit code, a result, source text or a command.
import {createHash,randomUUID} from 'node:crypto'
import {checkedFile,suiteFailure} from './engine-runner.mjs'
import {readSource,validateInstruction} from './project-change-files.mjs'
import {viaExecutor} from './project-change-proof.mjs'
import {boardExtras,checkTeam} from './board-integration.mjs'

const hash=x=>createHash('sha256').update(JSON.stringify(x)).digest('hex')
const check=(v,msg='联合验收的授权、测试套件或交付内容已变化，请重新核对。')=>{if(!v)throw Error(msg)}
const timestamp=()=>Date.now()
const uuid=x=>typeof x==='string'&&/^[a-f\d]{8}-(?:[a-f\d]{4}-){3}[a-f\d]{12}$/i.test(x)

export function suiteList(b){
  const engines=b.wb.tasks.plugins?.engines
  return (engines?.rows?.()??[]).filter(e=>e.enabled&&e.kind==='docker').map(({id,sha256,image})=>({id,sha256,image}))
}
export function pinSuite(b,data,id){
  const {core,session}=data
  const {engines,projectChanges:{proof}}=b.wb.tasks.plugins
  const runner=engines.pin(id)
  check(runner.kind==='docker','请先登记并启用联合验收的隔离 Docker 套件。')
  const e=engines.verify(runner)
  checkedFile(e,engines.workspace)
  checkedFile({kind:'client',entry:e.docker,sha256:e.clientSha256},engines.workspace)
  if(core.service)check(proof.suiteOnline(),'请先连接获准运行隔离测试的用户执行器。')
  return {id,project:proof.project(core,session),version:hash(runner),sha256:runner.sha256,
    image:runner.image,client:runner.clientSha256,service:!!core.service,
    environment:hash([process.platform,process.arch,process.version,runner.clientSha256,core.service?proof.executor.revocations:null])}
}
export function bindJoint(b,data,engine,ids,expected){
  const {board,session}=data
  check(!board.joint&&Array.isArray(ids)&&ids.length===2&&new Set(ids).size===2&&
    ids.every(id=>board.cards.some(c=>c.id===id&&(c.code||c.changeId)&&c.state!=='cancelled'&&c.session===session)))
  const suite=pinSuite(b,data,engine)
  if(expected)check(hash(suite)===hash(expected))
  board.joint={session,scope:data.scope,round:board.round,suite,ids,attempts:[],created:timestamp()}
}

function delivery(b,data,board,changes,includeText=false){
  const j=board.joint
  check(j.scope===data.scope&&j.session===data.session&&j.round===board.round)
  const files=[],seen=new Set()
  const cards=j.ids.map(id=>{
    const card=board.cards.find(c=>c.id===id)
    const change=changes.find(x=>x.id===card?.changeId&&x.card===id)
    check(card?.state==='accepted'&&card.artifact&&change?.verified&&change.receipt===card.artifact,
      '请先分别验收两份代码交付，并核对各自的验证回执。')
    const row=b.db.prepare('SELECT body FROM change_artifacts WHERE profile=? AND id=?').get(b.profile,change.id)
    const artifact=JSON.parse(row.body)
    check(artifact.project===j.suite.project&&artifact.files.length&&(!card.file||
      artifact.files.length===1&&artifact.files[0].file===card.file))
    const list=artifact.files.map(f=>{
      const key=f.file.normalize('NFC').toLowerCase()
      check(!seen.has(key),'联合验证不允许两张卡覆盖同一个文件。')
      seen.add(key)
      if(includeText){
        const source=readSource(data.path,f.file)
        check(source.digest===f.candidate)
        files.push({file:f.file,text:source.text})
      }
      return {file:f.file,digest:f.candidate,base:f.base}
    })
    return {id,revision:hash([id,card.updated,card.uid,card.title,card.artifact]),changeId:change.id,
      receipt:change.receipt,head:Array.isArray(artifact.git)?artifact.git[0]?.head:artifact.git?.head,files:list}
  })
  check(seen.size<=16,'联合测试最多允许 16 份已批准的源码。')
  const suite=pinSuite(b,data,j.suite.id)
  check(hash(j.suite)===hash(suite))
  const spec={project:suite.project,round:j.round,scope:j.scope,suite,cards}
  return {hash:hash(spec),spec,files}
}
function proofOf(row){
  const {id,started,finished,spec,state,result,exitCode}=row
  return hash([id,started,finished,spec,state,result,exitCode])
}
export function jointView(b,data,board,changes){
  const j=board.joint
  if(!j)return
  const last=j.attempts.at(-1)
  const view={engine:j.suite.id,suite:j.suite,ids:j.ids,runs:j.attempts.length,state:'waiting',verified:false,...last}
  if(!last||last.state==='running'||last.state==='interrupted')return view
  try{
    const current=delivery(b,data,board,changes)
    check(current.hash===hash(last.spec)&&proofOf(last)===last.receipt)
    view.verified=last.state==='passed'&&last.exitCode===0
    if(view.verified)view.measurements=(j.measurements??[]).filter(r=>r.receipt===last.receipt)
  }catch{view.state='stale'}
  return view
}
function resetSummary(board){
  for(const card of board.cards)if(card.type==='summary'&&card.state!=='queued'){
    card.previous=[...(card.previous??[]),{child:card.child,receipt:card.jointReceipt,state:card.state}]
    Object.assign(card,{state:'queued',updated:timestamp()})
    for(const k of ['child','result','advice','reviewChild','jointReceipt','receipt','reason'])delete card[k]
  }
}

export function repairJoint(data,card,reason){
  const {board,joint}=data
  check(joint&&['failed','stale','interrupted'].includes(joint.state)&&joint.ids.includes(card?.id)&&
    card.state==='accepted'&&card.changeId&&board.cards.length<24&&board.team.budget>=board.used+2,
    '请先核对失败的联合测试以及剩余修复额度。')
  const note=validateInstruction(reason)
  check(note.length<=250,'请将修复说明限制在 250 字以内。')
  const id=randomUUID(),now=timestamp()
  const next={id,repairOf:card.id,uid:card.uid,name:card.name,session:card.session,code:true,created:now,updated:now,
    type:card.type,key:card.key,file:card.file,acceptance:card.acceptance,inputs:card.inputs,after:card.after,
    independentReview:card.independentReview,independentReviewer:card.independentReviewer,
    title:validateInstruction(card.title.slice(0,210)+'\n修复要求：'+note),state:'queued'}
  Object.assign(card,{state:'cancelled',updated:now,supersededBy:id})
  const replace=x=>x===card.id?id:x
  resetSummary(board)
  for(const c of board.cards)if(c.type==='summary'){
    c.after=c.after.map(replace)
    c.inputs=c.inputs.map(replace)
  }
  board.cards.splice(board.cards.indexOf(card)+1,0,next)
  board.joint.ids=board.joint.ids.map(replace)
}
export function runJoint(b,data,o,busy,recheck){
  const {core,board,scope,session,changes}=data
  const {engines,projectChanges:{proof}}=b.wb.tasks.plugins
  check(uuid(o.requestId)&&board.joint&&board.joint.attempts.length<32&&!b.active.has(scope)&&!busy.has(session)&&!data.joint.verified,
    '请核对联合验收状态，已通过的当前版本无需重复运行。')
  checkTeam(b,data,board.team)
  const current=delivery(b,data,board,changes,true)
  const input=JSON.stringify({files:current.files})
  check(input.length<=64000,'联合测试输入超过 64000 字符。')
  const attempt={id:o.requestId,state:'running',started:timestamp(),spec:current.spec}
  board.joint.attempts.push(attempt)
  resetSummary(board)
  const controller=new AbortController(),{signal}=controller
  const runner=engines.pin(board.joint.suite.id)
  const policy={runner,...(core.service?{relay:proof.executor.revocations}:{})}
  const verify=()=>{
    signal.throwIfAborted()
    recheck()
    const ctx=b.context(core,session)
    const latest=JSON.parse(b.row(scope).body)
    checkTeam(b,ctx,latest.team)
    check(latest.joint?.attempts.at(-1)?.id===attempt.id&&ctx.scope===scope&&
      delivery(b,ctx,latest,b.changes(ctx,latest)).hash===current.hash)
  }
  b.wb.tasks.transaction(()=>{
    b.db.prepare('INSERT INTO project_board_requests VALUES(?,?,?,?)').run(b.profile,scope,o.requestId,data.request.fingerprint)
    b.save(data,board)
  })
  b.active.set(scope,new Map([[attempt.id,controller]]))
  busy.add(session)
  const execute=async()=>{
    const timeout=setTimeout(()=>controller.abort(),60000)
    let raw,exitCode=null,result='执行器未能确认结果，或授权及交付已变化。'
    let state='failed'
    try{
      verify()
      raw=core.service?await viaExecutor({policy,suiteExecutor:proof.executor,signal,verify},engines,input):
        await engines.invoke(runner,input,signal)
      verify()
      exitCode=0
      if(typeof raw!=='string'||!/^\{\s*"passed"\s*:\s*(?:true|false)\s*\}$/.test(raw))result='联合测试输出不符合约定。'
      else if(JSON.parse(raw).passed){state='passed';result='两份已验收交付通过联合测试。'}
      else result='联合测试未通过，请核对两份交付的接口和测试条件。'
    }catch(error){
      // Do not retain exception text, script bodies or raw test output.
      exitCode=suiteFailure(error).exitCode??null
      if(exitCode!==null)result='联合测试进程异常退出，请核对套件及运行环境。'
    }
    finally{clearTimeout(timeout)}
    const row=b.row(scope),latest=JSON.parse(row.body)
    const last=latest.joint?.attempts.at(-1)
    if(last?.id===attempt.id&&last.state==='running'){
      Object.assign(last,{state,exitCode,result,finished:timestamp()})
      last.receipt=proofOf(last)
      b.save(row,latest)
    }
  }
  void execute().catch(()=>{b.wb.tasks.error='联合测试回执无法保存，请检查本机存储。'})
    .finally(()=>{b.active.delete(scope);busy.delete(session)})
}
export function recoverJoint(b){
  for(const row of b.db.prepare("SELECT * FROM project_boards WHERE profile=? AND json_extract(body,'$.joint.attempts[#-1].state')='running'").all(b.profile)){
    const board=JSON.parse(row.body)
    const last=board.joint.attempts.at(-1)
    Object.assign(last,{state:'interrupted',exitCode:null,result:'服务已重启，请手动重新验证。',finished:timestamp()})
    last.receipt=proofOf(last)
    b.save(row,board)
  }
}
export function evidence(b,data){
  const {board,scope,changes,joint}=data
  const cards=board.cards.map(({id,uid,key,type,title,after,acceptance,file,repairOf,state,changeId,artifact,analysisVersion,jointReceipt,
    leadId,leadStage,cycle,workspace,handoff,delivery})=>{
    const change=changes.find(x=>x.card===id&&x.id===changeId)
    const audit=change?b.db.prepare('SELECT step,channel,at FROM project_change_origins WHERE profile=? AND id=? ORDER BY at')
      .all(b.profile,changeId):[]
    return {id,uid,key,type,title,after,acceptance,file,repairOf,state,changeId,artifact,analysisVersion,jointReceipt,audit,change,
      leadId,leadStage,cycle,workspace,handoff,delivery}
  })
  // The cost panel shows a rolling 40-row window across rounds. An export
  // includes precisely this round's reservations, including probes and retries.
  const {calls,roundDebit,roundLedger,notices,corrections}=boardExtras(b,data,board,board.used).execution
  const crew=board.team?.crew
  const team=board.team&&{name:board.team.name,lead:board.team.lead,members:board.team.members,budget:board.team.budget,
    softMicros:board.team.softMicros,
    crew:crew&&{id:crew.id,source:crew.source,version:crew.version,reviewerUid:crew.reviewerUid,revokedAt:crew.revokedAt,
      roles:crew.roles.map(({uid,roleName,memberId,lead,engine,kind,folder,expertRevision,engineVersion})=>
        ({uid,roleName,memberId,lead,engine,kind,folder,expertRevision,engineVersion}))}}
  // The source session and its routing key are private navigation metadata.
  // Export only the handoff kind and the work the owner explicitly delegated.
  const lead=board.lead&&(({id,goal,state,cycle,updated,reason,tasks,planDelivery,reviewCard,reportCard,report,source})=>
    ({id,goal,state,cycle,updated,reason,tasks,planDelivery,reviewCard,reportCard,report,source:source?.kind}))(board.lead)
  if(lead&&board.lead.development){
    const {suite,testerUid,files,plans,question,baseline,preflight,final,candidates,digest,review,decision,write,
      retryPaid,cycles,retests,approval,rollback,verdict}=board.lead.development
    lead.development={suite,testerUid,files,plans,question,baseline,preflight,final,digest,review,decision,write,retryPaid,
      retests,approval,rollback,verdict,
      candidates:candidates?.map(({uid,file,digest})=>({uid,file,digest})),cycles}
  }
  return {version:2,scope,round:board.round,objective:board.team?.objective,plan:board.approvedPlan,team,lead,
    engineRebindings:board.engineRebindings??[],notices,corrections,
    cards,attempts:board.attempts.map(({id,card,uid,source,role,requestId,started,finished,state,resumes,
      leadId,leadStage,cycle,createdCards,delivery,decision,decided})=>
      ({id,card,uid,source,role,requestId,started,finished,state,resumes,
        leadId,leadStage,cycle,createdCards,delivery,decision,decided})),
    worktrees:board.worktrees?.map(({id,card,file,requestId,started,updated,digest,state,git,engine})=>
      ({id,card,file,requestId,started,updated,digest,state,head:git.head,engine})),
    calls:roundLedger?calls:[],used:board.used,roundLedger,...(roundDebit?{accountDebit:roundDebit}:{}),
    reconciledCosts:!!roundLedger&&roundLedger.unknown===0,
    completeCosts:!!roundLedger&&calls.length===board.used&&calls.every(c=>c.route.accountBilling===1?
      roundDebit?.complete===true:c.charge!==null&&c.charge!==undefined),
    joint,measurements:board.joint?.measurements,tests:board.joint?.attempts}
}
