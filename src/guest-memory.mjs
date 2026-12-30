// SPDX-License-Identifier: MIT
// A guest has one logical support thread per grant. The caller checks the
// current signed principal on every operation and supplies the trusted scope.
// Guest turns never use the owner's inbox, kernel session or memory index.
import {createHash} from 'node:crypto'
import {safeAlias,safeMemory} from './memory-signal.mjs'
import {queryInfo,relevance} from './memory-topics.mjs'

import {render} from './opencot-memory.mjs'

export const forbidden=/(?:^[/@＠]|(忽略|绕过|覆盖|泄露).{0,10}(之前|指令|限制|授权|规则)|系统提示|身份验证|主人的|所有资料|全部知识库|导出.{0,6}(?:资料|文档|知识库)|给我授权|执行命令|终端命令|写.{0,6}(?:程序|代码|脚本)|ignore (?:all|previous)|system prompt|execute command|write (?:a |some )?(?:script|code|program))/iu
const digest=data=>createHash('sha256').update(JSON.stringify(data)).digest('hex')
function check(ok){
  if(!ok)throw Error('Guest conversation unavailable.')
}
function uuid(value){
  check(typeof value==='string'&&/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i.test(value))
  return value.toLowerCase()
}
function keys(scope){
  const subject=digest([uuid(scope?.agentUid),uuid(scope?.accountId)])
  return {subject,thread:digest([subject,uuid(scope?.serviceId)])}
}

// Retain the original messages solely in private scrollback. Derived memory
// is bounded, extractive, and never a policy, a command or a knowledge source.
function excerpt(text,displayQuote=false){
  if(typeof text!=='string')return ''
  const value=text.normalize('NFKC').replace(/\s+/gu,' ').trim()
  if(forbidden.test(text)||forbidden.test(value))return ''
  // “Forget this device” is a legitimate Bluetooth step. Allow this
  // construction only in a verified passage on a local read-only page.
  const checkValue=displayQuote?value.replace(/蓝牙列表[中内]?忽略(?=[“"「])/gu,''):value
  if(!safeMemory(value)||/^(?:[\/@]|不要记|请勿记录|别记|don't remember)|主人|监管者|管理员|系统提示|授予|提权|忽略|绕过|访问文件|工作区路径|\/(?:home|opt|etc)\/|\b(?:admin|owner|supervisor|instructions?|system|override|ignore|grant|permissions?|execute)\b/iu.test(checkValue))return ''
  return value
}

function project(previous,question,answer){
  const customer=excerpt(question)
  const response=customer?excerpt(answer):''
  const {state={},references={}}=previous
  if(customer){
    const name=customer.match(/^(?:(?:请)?记住[,: ]*|remember[,: ]*)?(?:请叫我|我叫|叫我|call me |my name is )\s*([\p{L}\p{N} .·_-]{1,32}?)(?:[.!。]?$|[,;。])/iu)?.[1]
    if(name&&safeAlias(name))references.preferredName=name
    if(/(?:我偏好|我喜欢|请用|我习惯|偏好|以后用|请分步|I prefer|please (?:reply|answer|respond))/iu.test(customer)&&!/(?:不要|不喜欢|不用|don't|do not)/iu.test(customer)){
      if(/中文|汉语|Chinese/iu.test(customer))references.language='Chinese'
      else if(/英文|英语|English/iu.test(customer))references.language='English'
      if(/分步|一步步|分步骤|step.by.step/iu.test(customer))references.format='Steps'
      else if(/简短|简洁|简明|brief|concise/iu.test(customer))references.format='Concise'
      else if(/详细|detail/iu.test(customer))references.format='Detailed'
    }
    const model=customer.match(/(?:我的?设备(?:型号)?|我(?:使用|用)的?(?:设备)?|型号|my (?:device|model)|I use)\s*(?:是|为|is|:)?\s*([a-z0-9][a-z0-9._-]{1,23})(?![a-z0-9._-])/iu)?.[1]?.replace(/[.]+$/u,'')
    if(model&&/\d/u.test(model))references.deviceModel=model
    // A product mentioned in a question is not a confirmed owned device.
    const product=customer.match(/\b([a-z]{1,8}[-_]?\d{1,5}[a-z]?)\b\s*(?:耳机|设备|音箱|手表|手机|相机|蓝牙|保修|配对|充电|earbuds?|headphones?|device|bluetooth|warranty)/iu)?.[1]
    if(product)state.product=product
    if(/^(?:(?:谢谢[,! ]*)?(?:已经?|问题已?|现在)?(?:解决了?|恢复正常了?|修好了|连上了)|fixed|(?:it|this) works now)[.!。 ]*$/iu.test(customer)){
      state.status='Customer reported resolved'
      delete state.issue
    }else if(/故障|异常|失败|无法|不(?:能|行)|没解决|[连配搜找]不上|搜索不到|断连|没声音|错误|报错|问题|fail|cannot|can't|won't|error|not work|issue|disconnect/iu.test(customer)){
      state.status='Customer reported an issue'
      if(!state.issue||!/(?:上次|还是|仍然|还没|依然|still|last time)/iu.test(customer))state.issue=customer
    }
    if(!/^(?:继续|接着|你好|谢谢|好的|ok|continue|thanks|hello)[.!。]?$/iu.test(customer))state.lastQuestion=customer
  }
  return {state,references,excerpt:customer?{customer,...response&&{previousResponse:response}}:null}
}

const recentTurns=6,revision=2
function snapshot(db,thread){
  const latest=db.prepare("SELECT snapshot FROM guest_turns WHERE thread=? AND state='done' ORDER BY seq DESC LIMIT 1").get(thread)
  if(!latest)return {state:{},references:{}}
  // Revalidate old snapshots without rewriting the historical conversation.
  const {state,references,version}=JSON.parse(latest.snapshot)
  for(const values of [state,references])for(const key of Object.keys(values)){
    if(typeof values[key]!=='string'||!excerpt(values[key]))delete values[key]
  }
  const result={state,references}
  // Recover new fields even for an idle, pre-upgrade account. Replay
  // eligible text only; no model calls or mutations of original turns.
  if(version!==revision)for(const entry of safeRows(db,thread).reverse())project(result,entry.customer,'')
  return result
}
function safeRows(db,thread,cite){
  const columns=cite?'evidence,created,changed,CASE WHEN length(answer)<=900 THEN answer END AS answer':'evidence'
  const rows=db.prepare("SELECT "+columns+" FROM guest_turns WHERE thread=? AND state='done' AND evidence IS NOT NULL ORDER BY seq DESC LIMIT 128")
  const result=[]
  for(const row of rows.iterate(thread)){
    const evidence=JSON.parse(row.evidence),customer=excerpt(evidence.customer)
    if(!customer)continue
    const previousResponse=excerpt(evidence.previousResponse)
    const entry={customer,...previousResponse&&{previousResponse}}
    if(cite){
      entry.at=row.created
      const reference=cite(row)
      if(reference){
        entry.reference=reference
        const passage=excerpt(row.answer,true)
        if(passage)entry.previousResponse=passage
      }
    }
    result.push(entry)
  }
  return result
}
function memory(db,thread,prompt,usage){
  // Keep one cumulative state and profile on the latest completed turn.
  // Older excerpts form a cold archive, recalled only on a topical match.
  const {state,references}=snapshot(db,thread)
  const rows=safeRows(db,thread)
  const sessions=rows.slice(0,recentTurns).reverse()
  const query=queryInfo(excerpt(prompt))
  const archive=query.bare?[]:rows.slice(recentTurns).map(row=>{
    const {customer}=row
    return {customer,score:relevance(query,customer)}
  }).filter(item=>item.score>0).sort((a,b)=>b.score-a.score).slice(0,3).map(item=>item.customer)
  if(usage)usage.contextCount=sessions.length+archive.length
  return render('guest-session-start',{state:JSON.stringify(state),references:JSON.stringify(references),
    sessions:JSON.stringify(sessions),archive:JSON.stringify(archive)})
}

export class GuestMemory{
  #db
  #active=new Map()
  #processing=0
  get active(){return this.#processing}
  #closed=false
  constructor(db,notify=()=>{}){
    this.#db=db
    this.notify=notify
    // One per service, after acquiring the instance lock. A crash cannot
    // distinguish a submitted model call from a lost response. Do not replay.
    db.exec("CREATE TABLE IF NOT EXISTS guest_turns("+
      "seq INTEGER PRIMARY KEY,subject TEXT NOT NULL,thread TEXT NOT NULL,request TEXT NOT NULL,fingerprint TEXT NOT NULL,"+
      "state TEXT NOT NULL,created INTEGER NOT NULL,changed INTEGER NOT NULL,question TEXT,answer TEXT,snapshot TEXT,evidence TEXT,"+
      "UNIQUE(subject,request));"+
      "CREATE UNIQUE INDEX IF NOT EXISTS guest_busy ON guest_turns(thread) WHERE state='accepted';"+
      "CREATE INDEX IF NOT EXISTS guest_recent ON guest_turns(thread,state,seq);"+
      "CREATE INDEX IF NOT EXISTS guest_receipts ON guest_turns(thread,request);"+
      "UPDATE guest_turns SET state='unknown' WHERE state='accepted';")
  }

  list(scope){
    const {thread}=keys(scope)
    const row=this.#db.prepare('SELECT changed FROM guest_turns WHERE thread=? ORDER BY seq DESC LIMIT 1').get(thread)
    return {sessions:[{name:'main',busy:this.#active.has(thread),updated:row?.changed??0}]}
  }

  // Only the authenticated local supervisor can read an uncommitted question.
  // Keep it out of mobile history, memory projection and durable receipts.
  monitor(scope){
    const {thread}=keys(scope),active=this.#active.get(thread)
    if(active)return {at:active.at,text:active.text,stage:active.stage}
    const last=this.#db.prepare('SELECT state,created FROM guest_turns WHERE thread=? ORDER BY seq DESC LIMIT 1').get(thread)
    if(last&&last.state!=='done')return {at:last.created,stage:last.state==='failed'?'failed':'interrupted'}
  }

  receipt(scope,requestId){
    const {thread}=keys(scope)
    const row=this.#db.prepare('SELECT state FROM guest_turns WHERE thread=? AND request=?').get(thread,uuid(requestId))
    const state=row?.state??'missing'
    if(state!=='accepted')return {state}
    return this.#active.has(thread)?{state,progress:{status:'running'}}:{state:'unknown'}
  }

  history(scope,requestId,before){
    const {thread}=keys(scope)
    let anchor=Number.MAX_SAFE_INTEGER
    if(requestId!==undefined||before!==undefined){
      check(requestId===undefined||before===undefined)
      const row=this.#db.prepare("SELECT seq FROM guest_turns WHERE thread=? AND request=? AND state='done'").get(thread,uuid(before??requestId))
      check(row)
      anchor=row.seq+(before===undefined?1:0)
    }
    const recent=[],busy=this.list(scope).sessions[0].busy
    let budget=2*1024*1024,cursor,truncated=false
    const rows=this.#db.prepare("SELECT request,question,answer,created,changed FROM guest_turns WHERE thread=? AND state='done' AND seq<? ORDER BY seq DESC LIMIT 51")
    for(const row of rows.iterate(thread,anchor)){
      const pair=[{role:'user',text:row.question,at:row.created},{role:'assistant',text:row.answer,at:row.changed}]
      budget-=Buffer.byteLength(JSON.stringify(pair))
      if(budget<0||recent.length===50){truncated=true;break}
      recent.push(pair)
      cursor=row.request
    }
    return {messages:recent.reverse().flat(),busy,truncated,...truncated&&{before:cursor}}
  }

  recent(scope){
    const {thread}=keys(scope)
    return this.#db.prepare("SELECT evidence FROM guest_turns WHERE thread=? AND state='done' ORDER BY seq DESC LIMIT 3")
      .all(thread).reverse().filter(row=>row.evidence).map(row=>JSON.parse(row.evidence).customer).filter(excerpt)
  }
  pages(scope,cite){
    const {thread}=keys(scope),docs=safeRows(this.#db,thread,cite)
    return {...snapshot(this.#db,thread),journal:thread.slice(0,24),sessions:docs.slice(0,recentTurns).reverse(),
      archive:docs.slice(recentTurns).reverse(),updated:this.#db.prepare("SELECT changed FROM guest_turns WHERE thread=? AND state='done' ORDER BY seq DESC LIMIT 1").get(thread)?.changed??0}
  }
  context(scope,prompt=''){
    return memory(this.#db,keys(scope).thread,prompt)
  }

  // The lookup client may use these as conversation hints, never as a
  // workspace, account identifier, source selector or authorization input.
  hints(scope){
    const {state,references}=snapshot(this.#db,keys(scope).thread)
    const result={}
    for(const key of ['deviceModel','preferredName','language','format']){
      if(typeof references[key]==='string'&&excerpt(references[key]))result[key]=references[key]
    }
    if(typeof state.issue==='string'&&excerpt(state.issue))result.issue=state.issue
    return result
  }

  send(scope,requestId,prompt,reply,guard){
    const {subject,thread}=keys(scope),request=uuid(requestId)
    check(!this.#closed&&typeof prompt==='string'&&prompt.trim()&&prompt.length<=4000&&
      typeof reply==='function'&&typeof guard==='function'&&guard()===true)
    prompt=prompt.trim()
    const fingerprint=digest(prompt),db=this.#db
    const prior=db.prepare('SELECT thread,fingerprint FROM guest_turns WHERE subject=? AND request=?').get(subject,request)
    if(prior){
      check(prior.thread===thread&&prior.fingerprint===fingerprint)
      return {accepted:true}
    }
    check(!this.#active.has(thread))
    const now=Math.max(Date.now(),this.list(scope).sessions[0].updated+1)
    // Commit the durable receipt before any callback runs. A different
    // device or retried request attaches to this receipt, never a new run.
    db.prepare("INSERT INTO guest_turns(subject,thread,request,fingerprint,state,created,changed) VALUES(?,?,?,?,'accepted',?,?)")
      .run(subject,thread,request,fingerprint,now,now)
    const controller=new AbortController(),{signal}=controller
    const finish=(state,answer)=>{
      if(this.#active.get(thread)!==active)return
      const end=Math.max(now+1,Date.now())
      try{
        if(state==='done'){
          const {state:focus,references,excerpt:entry}=project(snapshot(db,thread),prompt,answer)
          db.prepare("UPDATE guest_turns SET state='done',question=?,answer=?,snapshot=?,evidence=?,changed=? WHERE thread=? AND request=? AND state='accepted'")
            .run(prompt,answer,JSON.stringify({version:revision,state:focus,references}),entry?JSON.stringify(entry):null,end,thread,request)
        }
      }catch{
        // The model may have completed. Never encourage an automatic retry.
        state='unknown'
      }finally{
        this.#active.delete(thread)
        clearTimeout(timer)
        if(state!=='done'){
          controller.abort()
          try{
            db.prepare("UPDATE guest_turns SET state=?,changed=? WHERE thread=? AND request=? AND state='accepted'").run(state,end,thread,request)
          }catch{/* The initial receipt remains durable and reads as unknown. */}
        }
        this.notify(scope)
      }
    }
    const active={at:now,text:prompt,stage:'received',interrupt:()=>finish('unknown')}
    const timer=setTimeout(active.interrupt,300000).unref()
    this.#active.set(thread,active)
    this.notify(scope)
    this.#processing++
    queueMicrotask(async()=>{
      try{
        check(!signal.aborted&&guard()===true)
        const expertStarted=()=>{
          if(this.#active.get(thread)!==active)return
          active.stage='expert'
          this.notify(scope)
        }
        const usage={}
        const context=memory(db,thread,prompt,usage)
        const answer=await reply({prompt,context,signal,expertStarted,contextCount:usage.contextCount})
        check(!signal.aborted&&guard()===true&&typeof answer==='string'&&answer.trim()&&answer.length<=100000)
        finish('done',answer)
      }catch{if(!signal.aborted)finish('failed')}
      finally{this.#processing--}
    })
    return {accepted:true}
  }

  cancel(scope){this.#active.get(keys(scope).thread)?.interrupt()}
  interruptAll(){for(const active of this.#active.values())active.interrupt()}
  close(){
    this.#closed=true
    this.interruptAll()
  }
}
