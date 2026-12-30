// SPDX-License-Identifier: MIT
import {createHash,randomUUID} from 'node:crypto'
import {setTimeout as wait} from 'node:timers/promises'
import {checkScript,ensure} from './work-files.mjs'
import {checkPublished,propose,readSource} from './project-change-files.mjs'
import {checkedFile,suiteFailure} from './engine-runner.mjs'
import {gitBaseline} from './git-candidates.mjs'
import {applyBatch,rollbackBatch} from './project-change-batch.mjs'

const stale='恢复点、项目授权或文件已变化，请在本机重新核对。'
const hash=value=>createHash('sha256').update(JSON.stringify(value)).digest('hex')
// Earlier single-file receipts store the path in files[0] but do not
// duplicate it in git. Only use that receipt path for an already completed
// write. Never infer the target of a pending proposal or change the receipt.
export function verifyPublishedGit(root,data){
  if(Array.isArray(data.git)){
    ensure(data.git.length===data.files.length&&data.files.length>=2&&data.files.length<=6&&
      data.base===hash(data.files.map(f=>[f.file,f.base]))&&data.candidate===hash(data.files.map(f=>[f.file,f.candidate])),stale)
    for(const [i,f] of data.files.entries()){
      const git=data.git[i]
      ensure(git.digest===f.base&&git.head===data.git[0].head&&git.stamp===data.git[0].stamp,stale)
      gitBaseline(root,f.file,null,git,true)
    }
    return
  }
  ensure(data.files.length===1,stale)
  const [f]=data.files
  ensure(f.base===data.base&&f.base===data.git.digest&&f.candidate===data.candidate,stale)
  const git=Object.hasOwn(data.git,'file')?data.git:{...data.git,file:f.file}
  gitBaseline(root,f.file,null,git,true)
}
const names={
  syntax:['passed','failed','not-run'],tests:['passed','fixed','regression','baseline-failed','not-run'],
  reason:['unconfigured','unavailable','malformed'],review:['not-run','accepted','rejected','failed'],
  write:['not-written','written','rolled-back','conflict']
}
// Keep scripts, absolute paths, command output and grants off the wire.
export function publicEvidence(data){
  if(!data)return
  const value={required:data.required===true,blocked:data.blocked===true}
  for(const [key,choices] of Object.entries(names)){
    if(choices.includes(data[key]))value[key]=data[key]
    else if(key!=='reason')return
  }
  if(Number.isSafeInteger(data.restoreUntil)&&data.restoreUntil>Date.now())value.restoreUntil=data.restoreUntil
  return value
}

const edits=job=>job.entries??[{file:job.spec.file,before:job.before,candidate:job.candidate}]
const inputFile=file=>typeof file==='string'&&file.length<=180&&
  /^(?:[\p{L}\p{N}_-][\p{L}\p{N}_. -]*\/)*[\p{L}\p{N}_-][\p{L}\p{N}_. -]*\.[a-z]+$/iu.test(file)&&!/[. ]\//.test(file)
const compareFiles=files=>files.map(({file,digest,identity})=>({file,digest,identity}))
function dependencies(job,policy){
  const files=policy.dependencies??[]
  if(!files.length)return []
  const changed=edits(job).map(e=>e.file.toLowerCase())
  const rows=files.map(file=>{
    ensure(inputFile(file)&&!changed.includes(file.toLowerCase()),stale)
    return {file,...readSource(job.ctx.root,file,true)}
  })
  ensure(rows.reduce((n,x)=>n+Buffer.byteLength(x.text),0)<=96*1024,stale)
  return rows
}
function activeRelay(executor,revision){
  const worker=executor?.pc?.runtime?.nativeWorker
  if(executor?.enabled&&executor.online&&worker?.projectSuite===true&&!worker.closed&&
    (revision===undefined||revision===executor.revocations))return worker
}
export async function viaExecutor(job,engines,input){
  const {runner,relay}=job.policy
  const worker=activeRelay(job.suiteExecutor,relay)
  ensure(worker&&Number.isSafeInteger(relay)&&(!job.suite||job.suite===worker),stale)
  job.suite=worker
  return engines.withLock(job.signal,async signal=>{
    const id=randomUUID()
    const verify=()=>{
      signal.throwIfAborted()
      job.verify()
      ensure(activeRelay(job.suiteExecutor,relay)===worker,stale)
    }
    verify()
    const engine=engines.verify(runner)
    const script=checkedFile(engine,engines.workspace)
    const {clientSha256,sha256,image}=runner
    let pending=true
    try{
      let reply=await worker.checkCandidate({step:'start',id,script,input,clientSha256,sha256,image})
      while(reply.state==='busy'){
        await wait(400,undefined,{signal})
        verify()
        reply=await worker.checkCandidate({step:'poll',id})
      }
      pending=false
      verify()
      if(reply.state==='failed')throw Object.assign(Error(stale),suiteFailure(reply))
      ensure(reply.state==='done'&&typeof reply.passed==='boolean'&&(reply.exitCode===undefined||reply.exitCode===0),stale)
      return JSON.stringify({passed:reply.passed})
    }finally{
      if(pending)void worker.checkCandidate({step:'cancel',id}).catch(()=>{})
    }
  },true)
}
export function verifyInputs(job){
  if(job.suite&&job.evidence&&job.evidence.tests!=='not-run')
    ensure(activeRelay(job.suiteExecutor,job.policy.relay)===job.suite,stale)
  if(job.dependencies?.length)ensure(hash(compareFiles(dependencies(job,job.policy)))===hash(job.dependencies),stale)
}
export async function verifyChanges(job,engines,policy){
  const rows=edits(job),scripts=rows.filter(({file})=>/\.[cm]?js$/i.test(file))
  const data={syntax:'not-run',tests:'not-run',review:'not-run',write:'not-written',required:policy.required,blocked:false}
  const inputs=dependencies(job,policy)
  job.dependencies=compareFiles(inputs)
  if(scripts.length){
    try{
      for(const {file,candidate} of scripts){
        job.verify()
        await checkScript(candidate.text,file.endsWith('.cjs'),job.signal)
      }
      data.syntax='passed'
    }catch{data.syntax='failed'}
  }
  job.verify()
  if(!policy.runner)data.reason='unconfigured'
  else{
    // A project must explicitly bind an installed, digest-pinned Docker
    // engine. It receives two independent stdin snapshots, no host mounts.
    const run=async key=>{
      job.verify()
      ensure(policy.runner.kind==='docker'&&!!job.core?.service===Number.isSafeInteger(policy.relay),stale)
      const files=rows.map(row=>({file:row.file,text:row[key].text}))
      files.push(...inputs.map(({file,text})=>({file,text})))
      const input=JSON.stringify({files})
      ensure(input.length<=64000,stale)
      const raw=job.core?.service?await viaExecutor(job,engines,input):await engines.invoke(policy.runner,input,job.signal)
      job.verify()
      if(!/^\{\s*"passed"\s*:\s*(?:true|false)\s*\}$/.test(raw))return
      return JSON.parse(raw).passed
    }
    try{
      const base=await run('before'),next=await run('candidate')
      if(base===undefined||next===undefined)data.reason='malformed'
      else data.tests=next?(base?'passed':'fixed'):(base?'regression':'baseline-failed')
    }catch{data.reason='unavailable'}
  }
  job.verify()
  data.blocked=data.syntax==='failed'||(policy.required&&!['passed','fixed'].includes(data.tests))
  return data
}

export class ProjectProof{
  constructor({db,profile,tasks,engines}){
    Object.assign(this,{db,profile,tasks,engines})
    db.exec(`
      CREATE TABLE IF NOT EXISTS change_checks(profile TEXT,project TEXT,config TEXT,PRIMARY KEY(profile,project));
      CREATE TABLE IF NOT EXISTS change_proofs(profile TEXT,id TEXT,body TEXT,PRIMARY KEY(profile,id));
      CREATE TABLE IF NOT EXISTS change_artifacts(profile TEXT,id TEXT,body TEXT,PRIMARY KEY(profile,id));
      CREATE TABLE IF NOT EXISTS board_change_links(profile TEXT,id TEXT,card TEXT,approval TEXT,PRIMARY KEY(profile,id));
      CREATE TABLE IF NOT EXISTS change_points(profile TEXT,id TEXT,project TEXT,kind TEXT,expires INTEGER,payload TEXT,PRIMARY KEY(profile,id));
    `)
    this.prune()
  }
  project(core,session){
    const wb=this.tasks.workbench
    ensure(typeof session==='string'&&/^[\w-]{1,64}$/.test(session),stale)
    wb.inbox.checkVisible(session)
    const binding=wb.scope(session),d=binding?.directory
    ensure(d&&!d.cotSession&&!d.historyOnly&&d.working?.access!=='read'&&binding.uid===core.assistant?.agentUid,stale)
    wb.ownership.validateThread(binding)
    const root=this.tasks.ownerWork.currentRoot(session,d)
    return hash([wb.instance,wb.getOwnerAccount?.(),binding.uid,d.project,d.registration,d.fingerprint,root])
  }
  policy(project){
    const row=this.db.prepare('SELECT config FROM change_checks WHERE profile=? AND project=?').get(this.profile,project)
    return row?JSON.parse(row.config):{version:null,required:false,retain:false}
  }
  suiteOnline(){return !!activeRelay(this.executor)}
  configure(project,options,service=false){
    const {engine,required=false,retain=false,confirm,dependencies=[]}=options
    ensure(Array.isArray(dependencies)&&dependencies.length<=8&&(!dependencies.length||engine)&&dependencies.every(inputFile)&&
      new Set(dependencies.map(x=>x.toLowerCase())).size===dependencies.length,'请选择最多 8 个只读项目依赖文件。')
    ensure(Object.keys(options).every(k=>['engine','required','retain','dependencies','confirm','op','ticket'].includes(k))&&
      (options.op===undefined||options.op==='change-policy')&&options.ticket===undefined,stale)
    ensure(confirm===true&&typeof required==='boolean'&&typeof retain==='boolean'&&(!required||engine),stale)
    ensure(engine===undefined||typeof engine==='string'&&/^[a-z][a-z0-9-]{1,39}$/.test(engine),stale)
    const runner=engine===undefined?undefined:this.engines.pin(engine)
    ensure(!runner||runner.kind==='docker','项目验证仅允许已登记并启用的隔离 Docker 引擎。')
    const config={version:randomUUID(),runner,required,retain,...(dependencies.length?{dependencies}:{})}
    if(service&&runner){
      ensure(this.suiteOnline(),'请先连接支持隔离测试的 Windows 用户执行器。')
      config.relay=this.executor.revocations
    }
    this.db.prepare('INSERT OR REPLACE INTO change_checks VALUES(?,?,?)').run(this.profile,project,JSON.stringify(config))
    this.db.prepare('DELETE FROM change_points WHERE profile=? AND project=?').run(this.profile,project)
    return config
  }
  // A receipt never contains source, diff, prompt, credentials or the
  // permission to write. Actual file paths stay inside the owner database.
  capture(job,revision){
    const {id,project,policy,ctx,dependencies,scope,receipts,before,candidate}=job
    const receipt={project,scope,revision,git:job.spec.git,policy:hash(policy),service:!!job.core?.service,
      environment:hash([process.platform,process.arch,process.version,policy.runner]),
      reviewer:[ctx.entry.agentUid,ctx.entry.revision],base:before.digest,candidate:candidate.digest,
      dependencies,files:edits(job).map(({file,before,candidate},i)=>({
        file,base:before.digest,candidate:candidate.digest,receipt:receipts?.[i]
      })),results:hash([job.evidence.syntax,job.evidence.tests,job.evidence.required,job.evidence.blocked,job.evidence.reason])}
    this.db.prepare('INSERT OR REPLACE INTO change_artifacts VALUES(?,?,?)').run(this.profile,id,JSON.stringify(receipt))
    this.db.prepare('UPDATE board_change_links SET approval=? WHERE profile=? AND id=? AND approval IS NULL')
      .run(revision,this.profile,id)
  }
  boardRows(core,session,scope,linked){
    const project=this.project(core,session),policy=this.policy(project)
    const rows=this.db.prepare(`SELECT p.id,p.state,p.updated,p.base,p.candidate,p.decision,p.revision,
      o.at AS created,l.approval,l.card FROM project_changes p
      JOIN project_change_origins o USING(profile,id) LEFT JOIN board_change_links l USING(profile,id)
      WHERE p.profile=? AND p.session=? AND p.scope=? AND o.step='started'
      AND (l.card IS NULL OR l.id IN (SELECT value FROM json_each(?)))
      ORDER BY l.card IS NOT NULL DESC,p.rowid DESC LIMIT 48`).all(this.profile,session,scope,JSON.stringify(linked))
    const directory=this.tasks.workbench.scope(session).directory
    const root=this.tasks.ownerWork.currentRoot(session,directory)
    let verifiedEngine=false,experts
    return rows.map(row=>{
      const {id,state,created,updated,card,base,candidate}=row
      const proof=this.get(id)
      const result={id,state,updated,created,card,base,candidate,proof,verified:false}
      const record=this.db.prepare('SELECT body FROM change_artifacts WHERE profile=? AND id=?').get(this.profile,id)
      if(!record||!proof)return result
      try{
        const data=JSON.parse(record.body)
        Object.assign(result,{environment:data.environment,policy:data.policy,revision:hash(row.revision),
          scope:data.dependencies?.length?'selected-dependencies':'selected-files',
          files:data.files.length,dependencies:data.dependencies?.length??0})
        if(state!=='done'||row.decision!=='approve-change'||proof.write!=='written'||proof.review!=='accepted'||
          proof.blocked||proof.syntax==='failed'||proof.tests==='regression'||
          policy.required&&!['passed','fixed'].includes(proof.tests))return result
        ensure(data.revision===row.revision&&(!card||row.approval===row.revision)&&
          data.project===project&&data.scope===scope&&data.base===base&&data.candidate===candidate&&
          data.service===!!core.service&&data.policy===hash(policy)&&proof.required===policy.required&&
          data.environment===hash([process.platform,process.arch,process.version,policy.runner])&&
          data.results===hash([proof.syntax,proof.tests,proof.required,proof.blocked,proof.reason]),stale)
        experts??=this.tasks.workbench.experts.list(directory)
        ensure(experts.some(e=>
          e.agentUid===data.reviewer[0]&&e.revision===data.reviewer[1]),stale)
        if(policy.runner&&proof.tests!=='not-run'&&!verifiedEngine){
          if(core.service)ensure(Number.isSafeInteger(policy.relay)&&activeRelay(this.executor,policy.relay),stale)
          const engine=this.engines.verify(policy.runner)
          checkedFile(engine,this.engines.workspace)
          checkedFile({kind:'client',entry:engine.docker,sha256:engine.clientSha256},this.engines.workspace)
          verifiedEngine=true
        }
        if(card&&data.git)verifyPublishedGit(root,data)
        for(const d of data.dependencies)checkPublished(root,d.file,d.digest,d.identity)
        for(const f of data.files)checkPublished(root,f.file,f.candidate,f.receipt)
        ensure(data.files.length,stale)
        result.verified=true
        result.receipt=hash([record.body,row.decision])
      }catch{result.stale=true}
      return result
    })
  }
  get(id){
    const row=this.db.prepare('SELECT body FROM change_proofs WHERE profile=? AND id=?').get(this.profile,id)
    if(!row)return
    const value=publicEvidence(JSON.parse(row.body))
    if(value?.restoreUntil&&!this.db.prepare("SELECT 1 FROM change_points WHERE profile=? AND id=? AND kind='undo'").get(this.profile,id))
      delete value.restoreUntil
    return value
  }
  save(id,data){
    this.db.prepare('INSERT OR REPLACE INTO change_proofs VALUES(?,?,?)').run(this.profile,id,JSON.stringify(publicEvidence(data)))
  }
  prune(){
    // Expiry never replays a reverse operation, even if a crash left an
    // incomplete journal. Discard its contents and flag manual inspection.
    const now=Date.now()
    for(const {id} of this.db.prepare("SELECT id FROM change_points WHERE profile=? AND expires<=? AND kind='undoing'").all(this.profile,now)){
      const proof=this.get(id)
      if(proof)this.save(id,{...proof,write:'conflict',restoreUntil:undefined})
    }
    this.db.prepare('DELETE FROM change_points WHERE profile=? AND expires<=?').run(this.profile,now)
  }
  drop(id){
    this.db.prepare('DELETE FROM change_points WHERE profile=? AND id=?').run(this.profile,id)
  }
  clear(){
    this.db.prepare('DELETE FROM change_points WHERE profile=?').run(this.profile)
  }
  remember(job,kind){
    if(!job.policy.retain)return
    this.prune()
    const {id,scope,project,stamp,spec,policy}=job
    const expires=kind==='pending'?job.expiresAt:Date.now()+7*86400000
    const data={stamp,spec,scope,policy:policy.version,entries:edits(job),
      revocations:job.revocations,receipts:job.receipts}
    const payload=this.tasks.plugins.vault.seal(data,JSON.stringify([this.profile,id,project,kind,expires]))
    this.db.prepare('INSERT OR REPLACE INTO change_points VALUES(?,?,?,?,?,?)').run(this.profile,id,project,kind,expires,payload)
    return expires
  }
  list(session,scope){
    this.prune()
    return this.db.prepare(`SELECT id,kind,expires,state FROM change_points JOIN project_changes USING(profile,id)
      WHERE profile=? AND session=? AND scope=? ORDER BY expires DESC LIMIT 100`).all(this.profile,session,scope)
  }
  point(core,id,scope,kind){
    this.prune()
    const row=this.db.prepare(`SELECT * FROM change_points JOIN project_changes USING(profile,id)
      WHERE profile=? AND id=? AND kind=?`).get(this.profile,id,kind)
    ensure(row&&row.scope===scope&&row.project===this.project(core,row.session),stale)
    const {project,expires}=row,policy=this.policy(project)
    const data=this.tasks.plugins.vault.open(row.payload,JSON.stringify([this.profile,id,project,kind,expires]))
    ensure(policy.retain&&data.policy===policy.version&&data.scope===scope&&data.spec.session===row.session,stale)
    return {row,data,project,policy}
  }
  // Each encrypted prefix records staged file identities before publication.
  // A crash may leave only part of an inverse on disk. Finish a fully
  // published inverse or conditionally roll the prefix back. Never retry it.
  recoverUndo(core,scopeFor){
    const rows=this.db.prepare("SELECT * FROM change_points JOIN project_changes USING(profile,id) WHERE profile=? AND kind='undoing'").all(this.profile)
    for(const {id,project,expires,payload,session,scope,state,decision} of rows){
      const proof=this.get(id)
      try{
        ensure(state==='done'&&decision==='approve-change'&&expires>Date.now()&&
          this.project(core,session)===project&&scopeFor(session)===scope,stale)
        const key=JSON.stringify([this.profile,id,project,'undoing',expires])
        const {inverse,receipts,origin,policy}=this.tasks.plugins.vault.open(payload,key)
        const current=this.policy(project)
        ensure(scope===origin&&current.retain&&current.version===policy,stale)
        const root=this.tasks.ownerWork.currentRoot(session,this.tasks.workbench.scope(session).directory)
        let complete=receipts.length===inverse.length
        if(complete){
          try{
            inverse.forEach((e,i)=>checkPublished(root,e.file,e.candidate.digest,receipts[i]))
          }catch{complete=false}
        }
        if(!complete)ensure(rollbackBatch(root,inverse,receipts).ok,stale)
        this.save(id,{...proof,write:complete?'rolled-back':'written',restoreUntil:undefined})
        this.drop(id)
      }catch{
        this.save(id,{...proof,write:'conflict',restoreUntil:undefined})
        this.db.prepare("UPDATE change_points SET kind='conflict' WHERE profile=? AND id=?").run(this.profile,id)
      }
    }
  }
  undo(core,id,scope,execute,ticket){
    const {row,data,policy}=this.point(core,id,scope,'undo')
    ensure(row.state==='done'&&row.decision==='approve-change',stale)
    const binding=this.tasks.workbench.scope(row.session)
    const root=this.tasks.ownerWork.currentRoot(row.session,binding.directory)
    const inverse=data.entries.map(({file,candidate,before},i)=>{
      const receipt=data.receipts[i]
      checkPublished(root,file,candidate.digest,receipt)
      const back=propose(candidate.text,before.text)
      ensure(back.digest===before.digest,stale)
      return {file,before:candidate,candidate:back,receipt}
    })
    const stamp=hash([row.payload,scope])
    if(!execute)return {
      files:inverse.map(({file,candidate})=>({file,diff:candidate.diff})),
      ...this.engines.issue('undo-change',id,{stamp})
    }
    ensure(this.engines.take(ticket,'undo-change',id).stamp===stamp&&row.expires>Date.now(),stale)
    // Enter an explicit in-progress state before any file operation. A crash
    // never grants permission to try the reverse action a second time.
    const proof=this.get(id)
    const expires=Date.now()+7*86400000
    const key=JSON.stringify([this.profile,id,row.project,'undoing',expires])
    const journal=receipts=>{
      const payload=this.tasks.plugins.vault.seal({inverse,receipts,origin:scope,policy:policy.version},key)
      const update=this.db.prepare("UPDATE change_points SET kind='undoing',expires=?,payload=? WHERE profile=? AND id=? AND kind=?")
      ensure(update.run(expires,payload,this.profile,id,receipts.length?'undoing':'undo').changes===1,stale)
    }
    journal([])
    try{
      applyBatch(root,inverse,journal)
      this.save(id,{...proof,write:'rolled-back',restoreUntil:undefined})
      this.drop(id)
      return {state:'rolled-back'}
    }catch(error){
      this.save(id,{...proof,write:'conflict',restoreUntil:undefined})
      this.db.prepare("UPDATE change_points SET kind='conflict' WHERE profile=? AND id=?").run(this.profile,id)
      throw error
    }
  }
}
