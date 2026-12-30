// SPDX-License-Identifier: MIT
import {createHash} from 'node:crypto'
import {projectAudit,projectDevice} from './change-audit.mjs'
import {publicEvidence} from './project-change-proof.mjs'

const count=n=>Number.isSafeInteger(n)&&n>=0?n:0
const hash=values=>createHash('sha256').update(JSON.stringify(values)).digest('hex')
const epochId=s=>typeof s==='string'&&/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i.test(s)
// Shared clients only receive a bounded vocabulary. Never forward a task,
// commitment, tool argument or model-generated label as a status string.
const categories=new Set(['read','search','write','execute','test','review','expert','knowledge','report','deploy','tool','task'])
const waits=new Set(['approval','owner','expert','tool','external'])
const workStates=new Set(['accepted','queued','running','waiting_tool','waiting_question','waiting_approval','completed','cancelled','failed','interrupted','historical'])
function projectWork(raw){
  if(!raw||!workStates.has(raw.status))return
  const value={status:raw.status,next:categories.has(raw.next)?raw.next:null,waitingFor:waits.has(raw.waitingFor)?raw.waitingFor:null}
  for(const field of ['completed','pending','blocked','unverified'])
    value[field]=Array.isArray(raw[field])?raw[field].slice(0,56).filter(x=>categories.has(x)):[]
  return value
}
export function validResume(value){
  return value&&epochId(value.epoch)&&Number.isSafeInteger(value.cursor)&&value.cursor>=0&&
    typeof value.revision==='string'&&/^[a-f0-9]{64}$/.test(value.revision)&&
    Object.keys(value).every(k=>['epoch','cursor','revision'].includes(k))
}

// Never transport a raw kernel snapshot. In particular tool parameters,
// child IDs, model/provider IDs, device receipts and paths stay in the host.
export function projectRecovery(raw,{target,busy=false,live,work,control,compaction,review,change,changeEvidence,changeAudits,currentDevice}={}){
  if(!raw)return
  if(!raw.available||!epochId(raw.epoch)||!Number.isSafeInteger(raw.cursor)||raw.cursor<0||
    !Array.isArray(raw.activeRuns)||!Array.isArray(raw.tasks)||!Array.isArray(raw.tools))
    throw Error('Session state is not yet available.')
  const activeRuns=raw.activeRuns.length,subtasks=raw.tasks.length
  const pendingCount=Math.max(count(raw.pendingCount),work?.pending?1:0)
  const phase=live?.stopping||work?.stop?'cancelling':
    pendingCount||raw.status==='waiting'?'approval':
    subtasks||work?.expert?'expert':
    raw.tools.length?'tool':
    live?.status==='streaming'?'streaming':
    live?.expert?'expert':
    busy||activeRuns||raw.status==='active'?'running':
    raw.status==='idle'?'idle':'recovering'
  const view={version:1,epoch:raw.epoch,cursor:raw.cursor,phase,activeRuns,subtasks,
    pendingCount,workRevision:count(raw.workRevision),tools:raw.tools.length,
    background:{queued:count(raw.background?.queued),running:count(raw.background?.running)}}
  const progress=projectWork(raw.work)
  if(progress)view.work=progress
  const device=projectDevice(currentDevice)
  if(device)view.currentDevice=device
  if(Array.isArray(changeAudits)&&changeAudits.length)
    view.changeAudits=changeAudits.slice(0,20).map(projectAudit).filter(Boolean)
  if(typeof review?.token==='string'&&/^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i.test(review.token)&&
     ['accepted','external','verifying','publishing','stopping','done','aborted','failed','unknown'].includes(review.state)){
    view.review={token:review.token,state:review.state,acknowledged:review.acknowledged===true}
    if(review.state==='stopping')view.phase='cancelling'
  }
  if(typeof change?.token==='string'&&/^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i.test(change.token)&&
     ['accepted','outbound','external','pending','applying','verifying','rolling-back','done','rejected','aborted','failed',
       'expired','conflict','rolled-back','rollback-conflict','unknown'].includes(change.state)){
    view.change={token:change.token,state:change.state,acknowledged:change.acknowledged===true}
    const evidence=publicEvidence(changeEvidence)
    if(evidence)view.changeEvidence=evidence
    const audit=projectAudit(change.audit)
    if(audit)view.change.audit=audit
    if(['outbound','pending'].includes(change.state)&&Array.isArray(change.files)&&change.files.length>0&&change.files.length<=6&&
       typeof change.instruction==='string'&&change.instruction.length<=1000&&typeof change.expert==='string'&&
       Number.isSafeInteger(change.expiresAt)&&typeof change.revision==='string'&&/^[a-f0-9]{64}$/.test(change.revision)){
      const {files,instruction,expert,expiresAt,revision}=change
      const field=change.state==='outbound'?'source':'diff'
      if(files.every(f=>typeof f?.file==='string'&&f.file.length<=240&&typeof f.sha256==='string'&&/^[a-f0-9]{64}$/.test(f.sha256)&&
        Number.isSafeInteger(f.bytes)&&f.bytes>0&&f.bytes<=32768&&typeof f[field]==='string'&&Buffer.byteLength(f[field])<=49152)){
        view.change={...view.change,instruction,expert,expiresAt,revision,
          files:files.map(f=>({file:f.file,sha256:f.sha256,bytes:f.bytes,[field]:f[field]}))}
        view.phase='approval'
      }
    }
    if(change.state==='pending'&&typeof change.file==='string'&&change.file.length<=240&&
       typeof change.instruction==='string'&&change.instruction.length<=1000&&
       typeof change.diff==='string'&&Buffer.byteLength(change.diff)<=49152&&
       Number.isSafeInteger(change.expiresAt)&&typeof change.revision==='string'&&/^[0-9a-f]{64}$/.test(change.revision)){
      const {file,instruction,diff,expiresAt,revision}=change
      Object.assign(view.change,{file,instruction,diff,expiresAt,revision})
      view.phase='approval'
    }
  }
  if(control&&epochId(control.runToken)){
    const queued=epochId(control.queueToken)
    view.control={runToken:control.runToken,stopping:control.stopping===true,queued,
      ...(queued?{queueToken:control.queueToken}:{})}
  }
  if(raw.budget){
    const b=raw.budget,budget={}
    for(const key of ['estimatedInput','baselineInput','actualInput','cacheRead','cacheWrite','outputReserve',
      'limit','samples','minSamples','calibratedInput','systemTokens','toolTokens','historyTokens','attachmentTokens','memoryBytes','knowledgeBytes']){
      if(Number.isSafeInteger(b[key])&&b[key]>=0)budget[key]=b[key]
    }
    for(const key of ['p95Error','calibratedP95Error','overLimitRate']){
      if(Number.isFinite(b[key])&&b[key]>=0)budget[key]=b[key]
    }
    if(['text','tools','image','attachment'].includes(b.inputType))budget.inputType=b.inputType
    if(['off','observe','on'].includes(b.mode))budget.mode=b.mode
    if(['auto','on','observe','off'].includes(b.policy))budget.policy=b.policy
    if(['warming','unstable','no_gain','ready','unavailable'].includes(b.calibrationStatus))budget.calibrationStatus=b.calibrationStatus
    if(['missing_usage','invalid_usage','outlier','no_group','storage_unavailable'].includes(b.rejectionReason))budget.rejectionReason=b.rejectionReason
    for(const key of ['calibrationReady','sampleAccepted','persisted']){
      if(typeof b[key]==='boolean')budget[key]=b[key]
    }
    view.budget=budget
  }
  // The kernel records applied folds. A newer service attempt can also be
  // deferred. Do not pass through summaries, internal paths or error strings.
  for(const item of [raw.compaction,compaction]){
    if(!['saved','no_gain','insufficient','incomplete','deferred','failed','oversized'].includes(item?.status)||
      !Number.isSafeInteger(item.at)||item.at<0||item.at<=(view.compaction?.at??-1))continue
    const result={status:item.status,at:item.at}
    for(const key of ['tokensBefore','tokensAfter','savedTokens','retryAt']){
      if(Number.isSafeInteger(item[key])&&item[key]>=0)result[key]=item[key]
    }
    if(Number.isFinite(item.savedPercent)&&item.savedPercent>=0&&item.savedPercent<=100)result.savedPercent=item.savedPercent
    view.compaction=result
  }
  view.revision=hash([target,view,raw.activeRuns,raw.tasks,raw.tools])
  return view
}

// A cursor is valid only for the exact projection/routing target. Incremental
// progress is accumulated by LiveChat; changed transcripts are replaced whole.
export function matchesResume(token,view){
  return !!(view&&validResume(token)&&token.epoch===view.epoch&&token.cursor===view.cursor&&token.revision===view.revision)
}

// Host events do not include all phone command replies or metadata updates.
// A matching native cursor alone cannot prove this transcript is unchanged.
export function identifyTranscript(page){
  if(page.recovery)page.recovery.revision=hash([page.recovery.revision,page.metadataRev,page.messages])
}

export async function currentRecovery(core,name,target,state){
  if(!core.sessionRecovery)return
  const workspaceId=core.workbench?.scope(name)?.workspace??'agent'
  try{
    const raw=await core.call('session.recovery',{workspaceId,sessionId:target},3500)
    return projectRecovery(raw,{...state(),target})
  }catch(error){
    // A named conversation can be selected before the first prompt exists.
    if(/^session\.recovery failed \((?:SESSION_NOT_FOUND|NOT_FOUND|-32004)\)\.$/.test(error.message))return
    throw error
  }
}
