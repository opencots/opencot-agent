// SPDX-License-Identifier: MIT
// Only the two files explicitly granted by the owner enter the isolated suite.
// No shell, paths or test outcome supplied by a model are executable authority.
import {createHash,randomUUID} from 'node:crypto'
import {pinSuite} from './board-joint.mjs'
import {viaExecutor} from './project-change-proof.mjs'
import {readSource,checkPublished,propose,stageSource,discardStaged,replaceSource} from './project-change-files.mjs'
import {inspectGit,gitBaseline,checkoutCandidate,publishCandidate,candidateText,releaseCandidate} from './git-candidates.mjs'

const sha=x=>createHash('sha256').update(JSON.stringify(x)).digest('hex')
const check=(ok,message='项目、来源文件或测试授权已变化，请重新核对。')=>{if(!ok)throw Error(message)}
function pinned(b,data,suite){
  const pinned=pinSuite(b,data,suite)
  const policy=b.wb.tasks.plugins.projectChanges.proof.policy(pinned.project)
  check(!policy.required||policy.runner?.id===suite&&!policy.dependencies?.length,
    '请选择项目要求的验证套件。含额外依赖的项目请使用逐卡验证。')
  return {...pinned,policy:sha(policy)}
}
function sources(data,ctx,candidates){
  check(candidates?.length===ctx.files.length)
  return ctx.files.map(base=>{
    const item=candidates.find(c=>c.file===base.file&&c.uid===base.uid)
    check(item&&item.digest===createHash('sha256').update(item.text).digest('hex'))
    return item
  })
}
export function checkDevelopment(b,data,ctx,applied=false){
  check(ctx.round===data.board.round&&data.scope===ctx.scope&&sha(pinned(b,data,ctx.suite))===sha(ctx.pinned))
  const items=applied?sources(data,ctx,ctx.candidates):ctx.files
  for(const f of ctx.files){
    gitBaseline(data.path,f.file,f,f.git,applied)
    const dest=items.find(c=>c.file===f.file)
    checkPublished(data.path,f.file,dest.digest,applied?ctx.journal?.find(j=>j.file===f.file)?.receipt:f.identity)
  }
  return true
}

export async function prepareDevelopment(b,data,opt,verify){
  const {files,suite}=opt
  verify()
  check(Array.isArray(files)&&files.length===2&&new Set(files.map(f=>f.uid)).size===2&&
    new Set(files.map(f=>f.file.normalize('NFC').toLowerCase())).size===2)
  const ctx={scope:data.scope,round:data.board.round,suite,pinned:pinned(b,data,suite),files:[],pendingTrees:[]}
  for(const {uid,file} of files){
    const role=data.board.team.crew.roles.find(r=>r.uid===uid)
    check(role&&!role.engine&&(!role.folder||file.startsWith(role.folder+'/'))&&
      uid!==data.board.team.lead&&uid!==data.board.team.crew.reviewerUid&&uid!==opt.testerUid,
      '开发文件必须属于获准的账号模型岗位与目录。')
    const base=readSource(data.path,file,true)
    check(base.text.length<=9500,'文件过大，请选择 9500 字以内的源码。')
    const git=await inspectGit(data.path,file,base)
    verify()
    ctx.files.push({uid,file,...base,git})
  }
  ctx.baseline=await testDevelopment(b,data,ctx,ctx.files,'baseline',verify)
  return ctx
}

// Worktrees are short lived. The checked candidate bytes are retained by the
// board so that later approval cannot be changed by editing a temp directory.
export async function stageDevelopment(b,data,ctx,{uid,file,text,cycle},verify,checkpoint=()=>{}){
  verify()
  checkDevelopment(b,data,ctx)
  const base=ctx.files.find(f=>f.uid===uid&&f.file===file)
  check(base&&typeof text==='string'&&text.length<=12000)
  const patch=propose(base.text,text)
  check(!ctx.candidates?.some(c=>c.uid===uid&&c.digest===patch.digest),'返工未产生新差异。')
  const row={id:randomUUID(),git:base.git,file}
  ctx.pendingTrees.push(row)
  try{
    const before=await checkoutCandidate(data.path,row,base,checkpoint)
    verify()
    checkDevelopment(b,data,ctx)
    publishCandidate(data.path,row,before,patch,checkpoint)
    check(candidateText(data.path,row)===patch.text)
    return {uid,file,cycle,worktreeId:row.id,base:base.digest,head:base.git.head,...patch}
  }finally{
    const removed=await releaseCandidate(data.path,row,()=>{},stamp=>{row.reset=stamp;checkpoint()})
    if(removed)ctx.pendingTrees=ctx.pendingTrees.filter(t=>t.id!==row.id)
    checkpoint()
    check(removed,'候选工作树发生外部变更，请保留现场并检查。')
    verify()
  }
}
export async function recoverDevelopmentTrees(data,ctx){
  for(const row of [...ctx.pendingTrees??[]]){
    check(await releaseCandidate(data.path,row),'无法安全清理中断的工作树，请核对。')
    ctx.pendingTrees=ctx.pendingTrees.filter(t=>t.id!==row.id)
  }
}

function checkedResult(raw){
  const invalid='套件未返回可核验的结构化结果。'
  check(typeof raw==='string'&&raw.length<=9000,invalid)
  let v
  try{v=JSON.parse(raw)}catch{throw Error(invalid)}
  check(v&&typeof v.passed==='boolean'&&Object.keys(v).every(k=>['passed','tests'].includes(k)),invalid)
  const tests=v.tests??[]
  check(Array.isArray(tests)&&tests.length<=40&&tests.every(t=>t&&typeof t.name==='string'&&
    /^[\p{L}\d ,+._()°/-]{1,60}$/u.test(t.name)&&Number.isSafeInteger(t.total)&&t.total>0&&t.total<=1e7&&
    Number.isSafeInteger(t.failed)&&t.failed>=0&&t.failed<=t.total)&&
    new Set(tests.map(t=>t.name)).size===tests.length&&(!tests.length||v.passed===tests.every(t=>!t.failed)),invalid)
  return {passed:v.passed,tests:tests.map(({name,total,failed})=>({name,total,failed,passed:total-failed}))}
}
export async function testDevelopment(b,data,ctx,candidates,phase,verify){
  const applied=phase==='final'
  check(['baseline','preflight','final'].includes(phase))
  const ensure=()=>{verify();checkDevelopment(b,data,ctx,applied)}
  ensure()
  const items=sources(data,ctx,candidates)
  const files=items.map(({file,text,digest})=>{
    if(applied){
      const current=readSource(data.path,file)
      check(current.digest===digest)
      text=current.text
    }
    return {file,text}
  })
  const input=JSON.stringify({files})
  check(input.length<=64000)
  const {engines,projectChanges:{proof}}=b.wb.tasks.plugins
  const runner=engines.pin(ctx.suite),signal=AbortSignal.timeout(60000)
  const policy={runner,...data.core.service?{relay:proof.executor.revocations}:{}}
  const started=Date.now()
  const raw=data.core.service?await viaExecutor({policy,suiteExecutor:proof.executor,signal,verify:ensure},engines,input):
    await engines.invoke(runner,input,signal)
  ensure()
  const {passed,tests}=checkedResult(raw)
  const record={phase,started,finished:Date.now(),exitCode:0,passed,tests,
    suite:ctx.suite,version:sha(ctx.pinned),round:ctx.round,outputHash:sha(raw),
    files:items.map(({file,digest})=>({file,digest})),
    summary:[passed?'通过':'未通过',...tests.map(t=>t.name+' '+t.passed+'/'+t.total)].join(' · ').slice(0,850)}
  return {...record,receipt:sha(record)}
}


// Journal the exact staged inodes before the first rename. Recovery must never
// overwrite edits by a subsequent writer, including an equal-content rewrite.
export function applyDevelopment(b,data,ctx,candidates,verify,checkpoint){
  verify()
  checkDevelopment(b,data,ctx)
  const items=sources(data,ctx,candidates)
  const {receipt,...tested}=ctx.preflight??{}
  check(typeof checkpoint==='function'&&tested.phase==='preflight'&&tested.passed&&sha(tested)===receipt&&
    tested.version===sha(ctx.pinned)&&tested.round===ctx.round&&
    sha(tested.files)===sha(items.map(({file,digest})=>({file,digest})))&&!ctx.journal?.length,
    '请先取得当前两份差异的联合预检回执。')
  const stages=[]
  try{
    for(const [i,base] of ctx.files.entries()){
      const item=items[i]
      check(propose(base.text,item.text).diff===item.diff)
      stages.push(stageSource(data.path,base.file,base.digest,item.text,base.identity))
    }
    ctx.journal=stages.map((s,i)=>({file:items[i].file,digest:items[i].digest,receipt:s.receipt}))
    checkpoint()
    verify()
    checkDevelopment(b,data,ctx)
    stages.forEach(s=>s.verify())
    for(const stage of stages){
      verify()
      stage.commit()
    }
    checkDevelopment(b,data,ctx,true)
    return {at:Date.now(),receipt:sha(ctx.journal),preflight:receipt}
  }catch(error){
    if(ctx.journal?.length)rollbackDevelopment(b,data,ctx)
    throw error
  }finally{stages.forEach(s=>s.discard())}
}
export function rollbackDevelopment(b,data,ctx){
  if(!ctx.journal?.length)return true
  check(data.scope===ctx.scope&&data.board.round===ctx.round)
  const conflicts=[]
  for(const entry of [...ctx.journal].reverse()){
    const {file,receipt,digest}=entry,base=ctx.files.find(x=>x.file===file)
    try{
      const current=readSource(data.path,file,true)
      if(current.digest===digest){
        checkPublished(data.path,file,digest,receipt)
        replaceSource(data.path,file,digest,base.text,receipt)
        base.identity=readSource(data.path,file,true).identity
      }else{
        checkPublished(data.path,file,base.digest,base.identity)
        discardStaged(data.path,file,base.digest,receipt)
      }
    }catch{conflicts.push(file)}
  }
  ctx.rollback={at:Date.now(),conflicts}
  check(!conflicts.length,'回滚时检测到外部修改，已保留现场，请人工核对。')
  ctx.journal=[]
  return true
}

export async function retestDevelopment(b,data,ctx,engine,verify){
  verify()
  check(!ctx.journal?.length&&ctx.preflight?.passed===false&&ctx.candidates?.length===2&&
    typeof engine==='string'&&engine.length>0&&engine.length<=160&&engine!==ctx.suite)
  checkDevelopment(b,data,ctx)
  const next={...ctx,suite:engine,pinned:pinned(b,data,engine)}
  check(next.pinned.project===ctx.pinned.project&&next.pinned.policy===ctx.pinned.policy&&next.pinned.sha256!==ctx.pinned.sha256,
    '请选择同一项目内已登记的不同版本套件。')
  const baseline=await testDevelopment(b,data,next,next.files,'baseline',verify)
  verify()
  checkDevelopment(b,data,ctx)
  return {suite:engine,pinned:next.pinned,baseline}
}
