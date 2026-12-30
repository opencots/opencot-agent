// SPDX-License-Identifier: MIT
import {motionPattern} from './fleet-skills.mjs'
import {randomUUID} from 'node:crypto'
import {setTimeout as wait} from 'node:timers/promises'
import {ComputerRuntime,launchApp,focusApp} from './computer-runtime.mjs'
import {prepareAction,nextPrompt} from './computer-actions.mjs'
import {goalTools} from './goal-tools.mjs'
import {selectModel} from './core.mjs'
import {ensure} from './work-files.mjs'
import {digest} from './plugin-store.mjs'
import {approvedTool,bindRoles,checkRoles,invokeStage,executionView,validateChecks,modelChanged} from './execution.mjs'

const stale='窗口、授权或任务已变化，请重新观察。'
const unknown='执行结果不明。请检查实际状态，不会自动重试。'
const text=(s,max)=>typeof s==='string'&&s.trim().length&&s.length<=max&&!s.includes('\0')
const invalid='模型未按分工返回有效计划、步骤或可核对的依据，请检查当前状态。'
const stepBudget=r=>r.routing?3:2
const terminal=['completed','cancelled','exhausted']
const pin=s=>({name:s.name,model:s.model,providerId:s.providerId})
const vision=s=>/(?:gpt[-.]?(?:4[o.1]|[5-9])|vision|multimodal|(?:^|-)vl(?:-|$)|gemini|claude)/i.test(s.model)
const event=(r,what,details={})=>{
  r.events.push({at:Date.now(),what,...details})
  if(r.events.length>120)r.events.shift()
}
const label=r=>({id:r.id,title:r.requirements[0].slice(0,90),state:r.state,calls:r.calls,limit:r.limit,updated:r.updated})
const shareable=frame=>frame&&Date.now()-frame.time<120000
const onScreen=(a,b)=>a&&b&&a.id===b.id&&a.pid===b.pid&&a.app===b.app
const parse=s=>JSON.parse(s.trim().replace(/^\x60\x60\x60(?:json)?\s*|\s*\x60\x60\x60$/gu,''))
const protectedTarget=w=>/password|credential|密码|密钥|验证码|windows security|windows 安全|1password|keepass|bitwarden/i.test(w.app+' '+w.title)
export class Computer{
  constructor(studio,runtime=new ComputerRuntime(studio.plugins),service=false){
    this.service=service
    this.sequence=randomUUID()
    this.studio=studio
    this.runtime=runtime
    this.db=studio.db
    this.profile=studio.profile
    this.db.exec('CREATE TABLE IF NOT EXISTS computer_runs(id TEXT PRIMARY KEY,profile TEXT,state TEXT,updated INTEGER,body TEXT);'+
      'CREATE INDEX IF NOT EXISTS computer_history ON computer_runs(profile,updated)')
    this.db.prepare("UPDATE computer_runs SET state=CASE WHEN state='dispatch' THEN 'uncertain' ELSE 'paused' END "+
      "WHERE profile=? AND state IN ('thinking','approval','dispatch','receipt','review','observe')").run(this.profile)
  }
  get active(){return !!(this.job||this.lock)}
  get executorConnected(){return this.runtime.connection?.executor===true}
  get windowOnly(){return this.service||this.executorConnected}
  attachExecutor(){
    ensure(!this.active&&!this.current&&!this.preview&&!this.runtime.connection,'已有控制器或任务正在使用。')
    const worker=this.runtime.native(true,()=>this.stop(),false,true)
    this.sequence=randomUUID()
    this.windows=null
    return worker
  }
  detachExecutor(){
    if(this.executorConnected)this.runtime.nativeWorker.close()
  }
  save(r,state,message){
    r.state=state
    r.updated=Date.now()
    if(message)event(r,message)
    this.db.prepare('INSERT OR REPLACE INTO computer_runs VALUES(?,?,?,?,?)').run(r.id,this.profile,r.state,r.updated,JSON.stringify(r))
  }
  read(id){
    const row=this.db.prepare('SELECT state,body FROM computer_runs WHERE profile=? AND id=?').get(this.profile,id)
    ensure(row,'未找到电脑任务。')
    return {...JSON.parse(row.body),state:row.state}
  }
  list(){
    const runs=this.db.prepare('SELECT state,body FROM computer_runs WHERE profile=? ORDER BY updated DESC,rowid DESC LIMIT 24').all(this.profile)
    return {...this.runtime.info(),service:this.service,executorConnected:this.executorConnected,current:this.current?.id,busy:this.active,
      runs:runs.map(({body,state})=>label({...JSON.parse(body),state}))}
  }
  show(id){
    const r=this.read(id)
    const {tools,...record}=r
    const p=this.current?.id===id?this.pending:null
    const execution=executionView(r,r.plan.map((title,i)=>({id:i+1,title,
      state:r.state==='completed'?'completed':r.state==='review'?'review':r.step===i+1?r.state:'pending'})),r.assessed)
    return {...record,execution,hasTools:!!tools?.length,pending:p?{ticket:p.ticket,review:p.review,expires:p.expires}:undefined}
  }
  stop(cancel=false){
    this.sequence=randomUUID()
    this.job?.abort()
    clearTimeout(this.expiration)
    const r=this.current
    this.pending=this.preview=this.binding=this.frame=this.shared=this.windows=null
    this.current=null
    this.context=undefined
    // Never let a queued action escape after a takeover. A packet already
    // handed off to the worker is treated as uncertain and never replayed.
    if(this.executorConnected&&r?.state==='dispatch')this.detachExecutor()
    this.runtime.releasePreview?.()
    if(!r||terminal.includes(r.state))return
    const uncertain=r.state==='dispatch'||r.state==='uncertain'
    this.save(r,uncertain?'uncertain':cancel?'cancelled':'paused',uncertain?unknown:cancel?'已取消':'已接管，旧授权已失效')
  }
  async close(){
    this.stop()
    await this.finished?.catch(()=>{})
    await this.runtime.stop()
  }
  async localPrompt(prompt){
    const question=prompt.trim().replace(/[?？。！!]+$/u,'')
    if(/^(?:立即接管|停止电脑操作|\/computer stop)$/i.test(question)){
      this.stop()
      return {reply:'电脑任务已接管，待审批的动作已失效。已派发的操作请检查实际结果。'}
    }
    if(/^(?:(?:帮我)?(?:看看|查看)?(?:现在|当前)?(?:电脑上?)?(?:打开了|有哪些|打开的)(?:哪些|什么)?(?:软件|窗口|应用)|查看窗口列表|\/computer windows)$/iu.test(question)&&
      /电脑|窗口|\/computer/i.test(question)){
      if(!this.runtime.info().connected)return {reply:'请在「插件与渠道 → 电脑操作」连接本机控制器。'}
      const {windows}=await this.runtime.call('windows')
      return {reply:'窗口列表（仅本机）\n'+windows.map(w=>protectedTarget(w)?'受保护窗口':w.app+' · '+w.title).join('\n')}
    }
    const match=/^(?:\/computer(?:\s+|$)|(?:电脑任务|操作电脑)[：:]\s*)([\s\S]*)$/iu.exec(prompt.trim())
    if(match){
      ensure(match[1].length<=2600,'请缩短电脑任务要求。')
      return {draft:match[1],reply:'请在「插件与渠道 → 电脑操作」选择窗口、核对内容和接收模型，再确认开始。'}
    }
  }
  async models(){
    const models=this.studio.plugins.models
    await models.refresh()
    return models.profiles.filter(s=>models.supported(s)).map(s=>({...pin(s),vision:vision(s)}))
      .sort((a,b)=>Number(b.vision)-Number(a.vision))
  }
  async capture(target,lane,signal,pinTitle=this.binding?.granted){
    const seq=this.sequence
    const {windows}=await this.runtime.call('windows',{pid:target.pid})
    const w=windows.find(x=>onScreen(x,target))
    ensure(seq===this.sequence&&w&&!protectedTarget(w)&&w.lanes.includes(lane)&&(!pinTitle||w.title===target.title),stale)
    signal?.throwIfAborted()
    const time=Date.now()
    const frame=await this.runtime.call('observe',{root:w.id,lane})
    ensure(seq===this.sequence&&frame.root===w.id&&frame.lane===lane&&text(frame.state,512)&&/^[0-9a-f]{64}$/.test(frame.sha256),stale)
    return {...frame,target:structuredClone(w),time,id:randomUUID()}
  }
  async previewWindow(o){
    const target=this.windows?.find(w=>w.id===o.root)
    return this.takePreview(target,o.lane,false)
  }
  releasePreview(){
    if(this.current)return
    this.preview=null
    clearTimeout(this.expiration)
    this.runtime.releasePreview?.()
  }
  async refreshGrantedPreview(target,lane,worker){
    ensure(!this.active&&!this.current&&!this.preview&&this.executorConnected&&worker&&
      worker===this.runtime.nativeWorker&&Number.isSafeInteger(target?.pid)&&target.pid>0,stale)
    this.lock=true
    try{return await this.takePreview(target,lane,true)}finally{this.lock=false}
  }
  async takePreview(target,lane,granted){
    ensure(target&&['visual','semantic'].includes(lane)&&!this.current,stale)
    const seq=this.sequence,connection=this.runtime.connection,worker=this.runtime.worker()
    this.releasePreview()
    this.runtime.claimPreview?.()
    try{
      const frame=await this.capture(target,lane,undefined,granted)
      const models=await this.models()
      ensure(seq===this.sequence&&connection===this.runtime.connection&&worker===this.runtime.worker(),stale)
      this.preview={frame,models,connection,worker,granted}
      this.expiration=setTimeout(()=>this.releasePreview(),120000).unref()
      const {state,...visible}=frame
      return {...visible,models}
    }catch(error){
      this.releasePreview()
      throw error
    }
  }
  begin(core,id,o){
    const p=this.preview
    ensure(!this.current&&!this.job&&p&&o.confirm===true&&o.ticket===p.frame.id&&shareable(p.frame)&&
      p.connection===this.runtime.connection&&p.worker===this.runtime.worker(),stale)
    const {target,lane}=p.frame
    if(p.granted)ensure(!id&&!o.auto&&!o.automatic&&!o.tools&&!o.files,stale)
    const routing=o.roles===undefined?undefined:bindRoles(o.roles,p.models)
    if(routing)ensure(routing.executor.model===o.model&&routing.executor.providerId===o.providerId,
      '接收模型必须与执行模型一致。')
    let r
    if(id){
      r=this.read(id)
      ensure(JSON.stringify(r.routing)===JSON.stringify(routing),'请重新确认全部原角色模型，恢复时不可更改。')
      ensure(['paused','uncertain'].includes(r.state)&&r.calls+stepBudget(r)<=r.limit,'任务已结束或预算已用完。')
      ensure(r.state!=='uncertain'||o.checked===true,'请先人工检查上次动作是否生效。')
      ensure(r.lane===lane&&r.target.app===target.app&&r.model.providerId===o.providerId&&r.model.model===o.model,stale)
      r.files=!!r.files&&!this.windowOnly&&o.files===true
      if(this.windowOnly||o.tools!==true)r.tools=[]
      r.target=target
      r.feedback='主人已核对当前状态，重新规划。切勿重复已发生的操作。'
    }else{
      const model=routing?.executor||p.models.find(m=>m.providerId===o.providerId&&m.model===o.model)
      if(routing)ensure(o.limit>=3,'规划、执行和验收至少需要 3 次调用。')
      ensure(model&&text(o.goal,2600)&&Number.isInteger(o.limit)&&o.limit>=2&&o.limit<=24,'请核对目标、模型和 2 至 24 次调用上限。')
      const requirements=o.goal.split(/\r?\n/).map(s=>s.trim()).filter(Boolean)
      ensure(requirements.length>=1&&requirements.length<=8,'每行一条要求，最多 8 条。')
      r={id:randomUUID(),model:pin(model),target,lane,requirements,limit:o.limit,calls:0,plan:[],events:[],evidence:[],
        tools:o.tools===true?goalTools(this.studio,false).filter(t=>t.name!=='browser_flow'):[],files:o.files===true}
    }
    if(routing){
      r.routing=routing
      r.plan=[]
      r.attempts??=[]
      delete r.assessed
      delete r.step
    }
    r.windowOnly=this.windowOnly
    r.clipboard=!this.windowOnly&&process.platform==='win32'&&lane==='visual'
    r.auto=o.auto===true
    this.preview=null
    clearTimeout(this.expiration)
    this.current=r
    this.context=o.guidance?{steps:o.guidance,material:o.material}:undefined
    this.binding={worker:p.worker,connection:p.connection,granted:p.granted}
    this.shared=[]
    delete r.answer
    delete r.checks
    this.save(r,'thinking',id?'主人已确认恢复':'主人已选择目标窗口')
    this.remember(r,p.frame)
    this.run(core,r,p.frame)
    return label(r)
  }
  remember(r,frame){
    const item={id:frame.id,kind:frame.lane,sha256:frame.sha256}
    r.evidence.push(item)
    event(r,'已观察授权窗口',item)
    this.frame=frame
  }
  check(r,signal){
    signal.throwIfAborted()
    ensure(this.current===r&&this.binding.connection===this.runtime.connection&&this.binding.worker===this.runtime.worker(),stale)
  }
  async infer(core,r,frame,signal,result,stage=result?'assessor':'executor'){
    const check=()=>{
      this.check(r,signal)
      ensure(shareable(frame),stale)
    }
    check()
    const phase=stage==='planner'?'制定计划':stage==='assessor'?'逐项验收':r.routing?'执行计划':'根据当前状态规划'
    r.attempts??=Array.from({length:r.calls},()=>({status:'unknown'}))
    const save=()=>{if(this.current===r)this.save(r,'thinking')}
    return invokeStage({models:this.studio.plugins.models,core,stage,route:r.model,request:r,signal,check,save,
      reserve:r.routing?(stage==='planner'?2:stage==='executor'?1:0):0,
      unavailable:'模型调用失败。',reason:e=>e instanceof SyntaxError?invalid:'模型调用失败。',
      invoke:async source=>{
        const selection=await selectModel(core,source)
        check()
        this.save(r,'thinking',phase)
        const prompt=nextPrompt(r,frame,result,this.shared,this.context,r.routing&&stage)
        const reply=await core.call('computer.infer',{...selection,prompt,png:frame.png},70000)
        return parse(reply.text)
      }})
  }
  park(r,state,review,extra={}){
    clearTimeout(this.expiration)
    this.expiration=setTimeout(()=>{if(this.current===r&&this.pending)this.stop()},120000).unref()
    this.pending={...extra,review,ticket:randomUUID(),expires:Date.now()+120000}
    this.save(r,state)
  }
  pause(r,reason){
    this.pending=this.current=this.frame=this.binding=this.shared=this.context=null
    this.releasePreview()
    this.save(r,r.calls+stepBudget(r)>r.limit?'exhausted':'paused',reason)
  }
  run(core,r,frame,execute){
    ensure(!this.job)
    const controller=this.job=new AbortController()
    const {signal}=controller
    this.finished=Promise.resolve().then(async()=>{
      try{
        if(execute){
          frame=await this.dispatch(r,execute,signal)
          if(!frame)return
        }
        await this.plan(core,r,frame,signal)
      }catch(error){
        if(this.current!==r||signal.aborted)return
        if(r.state==='dispatch'){
          this.save(r,'uncertain',unknown)
          this.current=this.pending=this.frame=this.binding=this.shared=this.context=null
          this.releasePreview()
        }else this.pause(r,[modelChanged,invalid].includes(error.message)?error.message:'已暂停，请核对控制器、窗口、模型和已有记录后再继续。')
      }finally{this.job=null}
    })
  }
  async plan(core,r,frame,signal){
    let corrections=0
    if(r.routing&&!r.plan.length){
      const plan=await this.infer(core,r,frame,signal,undefined,'planner')
      this.check(r,signal)
      ensure(Array.isArray(plan?.plan)&&Object.keys(plan).length===1&&plan.plan.length&&plan.plan.length<=10&&
        plan.plan.every(s=>text(s,300)),invalid)
      r.plan=plan.plan
      this.save(r,'thinking','规划已通过结构检查，交由执行模型')
    }
    while(r.calls<r.limit){
      this.check(r,signal)
      if(!shareable(frame))return this.pause(r,'观察过期，请重新选择窗口。')
      let next
      try{next=await this.infer(core,r,frame,signal)}
      catch(e){if(e.message!==invalid||r.routing)throw e}
      this.check(r,signal)
      if(next&&text(next.answer,4000)&&Array.isArray(next.evidence)&&next.evidence.includes(frame.id)&&
        next.evidence.every(id=>r.evidence.some(e=>e.id===id))){
        if(r.calls>=r.limit)break
        const report=await this.infer(core,r,frame,signal,next.answer)
        const checks=report?.checks
        const visible=new Set([frame.id,...this.shared.map(x=>x.id)])
        let assessed
        try{
          assessed=validateChecks(r.requirements,checks,c=>
            next.evidence.includes(c.id)&&r.evidence.some(e=>e.id===c.id)&&(!r.routing||visible.has(c.id))&&c.id,invalid,500)
        }catch(error){
          if(r.routing)throw error
          // Legacy plans can correct an incomplete assessment in the next iteration.
        }
        if(r.routing)r.assessed=assessed
        if(assessed?.every(c=>c.pass)&&checks.some(c=>c.id===frame.id)){
          r.answer=next.answer
          r.checks=checks.map(({id,note},i)=>({id,note,requirement:r.requirements[i]}))
          event(r,'模型已提交验收依据，等待主人核对')
          return this.park(r,'review',r.checks)
        }
        r.feedback='验收未通过。逐项核对证据编号和最新状态，补做缺失步骤。'
      }else{
        try{
          if(r.routing)ensure(Number.isSafeInteger(next?.step)&&next.step>=1&&next.step<=r.plan.length&&
            Object.keys(next).every(k=>k==='action'||k==='step'),invalid)
          else ensure(next&&Array.isArray(next.plan)&&next.plan.length>0&&next.plan.length<=10&&next.plan.every(s=>text(s,300)))
          const op=next.action
          if(!frame.state&&!['read','create','browser','command','search','mcp'].includes(op?.kind)){
            if(r.routing)ensure(op?.kind==='observe'&&Object.keys(op).length===1,invalid)
            const fresh=await this.capture(r.target,r.lane,signal)
            this.check(r,signal)
            this.remember(r,fresh)
            return this.park(r,'receipt',{kind:'observation',sha256:fresh.sha256},{frame:fresh})
          }
          const prepared=prepareAction(this.studio,r,frame,op)
          if(r.calls+2>r.limit)break
          if(r.routing)r.step=next.step
          else r.plan=next.plan
          event(r,'申请操作',{kind:op.kind,plan:r.plan[(r.step||1)-1]})
          return this.park(r,'approval',{kind:op.kind,params:prepared.review},{op,prepared,frame})
        }catch{
          this.check(r,signal)
          if(r.routing)throw Error(invalid)
          r.feedback='动作不在授权范围、格式错误或证据不明。重新规划，禁止猜测证据。'}
      }
      event(r,'重新规划',{why:r.feedback})
      if(++corrections>=3)return this.pause(r,'多次规划无效，已停止自动重试。')
    }
    this.pause(r,'剩余预算不足以执行和验收，请核对已有结果。')
  }
  async dispatch(r,p,signal){
    const {op,prepared,frame}=p
    this.check(r,signal)
    if(r.routing){
      await this.studio.plugins.models.refresh()
      this.check(r,signal)
      checkRoles(this.studio.plugins.models,r.routing)
    }
    if(prepared.action){
      // Owner can return focus from the approval window before native preflight.
      if(this.runtime.connection?.backend!=='virtual'&&(frame.lane==='visual'||
        this.runtime.connection?.backend==='native'&&process.platform!=='win32'))await wait(3200,undefined,{signal})
      let live=await this.capture(r.target,r.lane,signal)
      this.check(r,signal)
      const matches=frame.sha256===live.sha256&&frame.target.title===live.target.title
      if(!matches||frame.lane==='visual'&&!live.target.focused){
        return this.pause(r,'窗口内容或焦点已变化，未派发动作。请核对窗口后重新规划。')
      }
      let action=prepared.action
      if(frame.lane==='semantic'){
        const idx=frame.controls.findIndex(n=>n.ref===op.ref)
        ensure(idx>=0&&live.controls[idx])
        action=prepareAction(this.studio,r,live,{...op,ref:live.controls[idx].ref}).action
      }
      const key=randomUUID()
      event(r,'开始派发',{kind:op.kind,key,paramsHash:digest(JSON.stringify(prepared.review))})
      this.save(r,'dispatch')
      if(prepared.clipboard){
        ensure(!this.windowOnly&&r.clipboard&&frame.lane==='visual')
        await this.runtime.clipboard(action.text,signal)
        this.check(r,signal)
        event(r,'已写入剪贴板，等待输入相同文本',{key})
        this.save(r,'dispatch')
        live=await this.capture(r.target,r.lane,signal)
        this.check(r,signal)
        ensure(live.target.focused&&live.target.title===frame.target.title&&live.sha256===frame.sha256,stale)
      }
      const receipt=await this.runtime.call('act',{state:live.state,action,key})
      this.check(r,signal)
      if(receipt?.status==='refused'){
        r.feedback=(prepared.clipboard?'已写入剪贴板，输入被控制器拒绝。':'操作被控制器明确拒绝，未执行。')+'请核对状态并换方案。'
        event(r,'控制器拒绝',{kind:op.kind})
      }else{
        ensure(receipt?.status==='dispatched')
        r.feedback='动作已派发，请检查新观察中是否真的生效。'
        event(r,'动作已派发，尚未验收',{kind:op.kind,key,pattern:motionPattern(action,live)})
      }
      this.save(r,'observe')
      await wait(400,undefined,{signal})
      const updated=await this.capture(r.target,r.lane,signal)
      this.check(r,signal)
      this.remember(r,updated)
      if(r.auto&&updated.target.title===frame.target.title)return updated
      this.park(r,'receipt',{kind:'observation',sha256:updated.sha256},{frame:updated})
      return
    }
    // Approval pins the complete command, file or adapter review until dispatch.
    const current=approvedTool(prepareAction(this.studio,r,frame,op),prepared.review)
    const {paramsHash,id:key}=current.trace
    this.check(r,signal)
    event(r,'开始执行工具',{kind:op.kind,key,paramsHash})
    this.save(r,'dispatch')
    const receipt=await current.run(signal)
    this.check(r,signal)
    this.save(r,'observe')
    if(receipt.verified===false)return this.pause(r,'工具返回失败，请核对实际状态。')
    const item={id:randomUUID(),kind:op.kind,sha256:current.trace.receiptHash}
    r.evidence.push(item)
    event(r,'已取得工具回执',item)
    this.park(r,'receipt',{kind:op.kind,receipt},{frame:{...item,time:Date.now(),receipt}})
  }
  async command(core,action,id,o={}){
    if(action==='list')return this.list()
    if(this.runtime.connection?.backend==='virtual')ensure(!o.tools&&!o.files&&action!=='open'&&action!=='focus','专用桌面只允许操作内置工作区。')
    if(this.windowOnly){
      ensure(!['virtual','launch','launch-noca','install','remove','open','focus'].includes(action),'请在登录用户会话中启动桌面桥接，应用请手动打开。')
      ensure(!o.tools&&!o.files,'系统服务或用户执行器连接仅允许指定窗口的操作。')
    }
    if(action==='linked')return {linked:!!this.runtime.connection&&!!id&&this.bridge===id}
    if(action==='show')return this.show(id)
    if(action==='stop'){
      this.stop()
      return {stopped:true}
    }
    if(action==='view'){
      ensure(this.current?.id===id&&this.frame,stale)
      const {state,...view}=this.frame
      return view
    }
    if(action==='cancel'){
      ensure(o.confirm===true)
      if(this.current?.id===id)this.stop(true)
      else{
        const r=this.read(id)
        ensure(r.state==='paused','仅可取消暂停中的任务。')
        this.save(r,'cancelled','主人已取消')
      }
      return this.show(id)
    }
    ensure(!this.lock&&(!this.job||action==='disconnect'),'正在处理上一步，请稍后再试。')
    this.lock=true
    try{
      if(action==='disconnect'){
        ensure(o.confirm===true&&(!id||id===this.bridge))
        this.bridge=undefined
        this.stop()
        await this.runtime.stop()
        return this.list()
      }
      if(['approve','share','accept','replan'].includes(action)){
        const r=this.current,p=this.pending
        ensure(r&&r.id===id&&p&&p.ticket===o.ticket&&o.confirm===true,stale)
        if(this.binding?.granted)ensure(!o.automatic,stale)
        if(p.expires<Date.now()){this.stop();throw Error('确认已过期。请重新选择目标窗口。')}
        this.check(r,new AbortController().signal)
        if(action==='accept'){
          ensure(r.state==='review')
          if(o.automatic===true)r.autoAccepted=true
          this.save(r,'completed',r.autoAccepted?'按预授权自动验收只读结果':'主人已验收')
          this.stop()
          return label(r)
        }
        if(action==='replan'){
          ensure(['approval','review'].includes(r.state)&&text(o.feedback,600)&&r.calls+stepBudget(r)<=r.limit,stale)
          this.pending=null
          r.feedback=o.feedback
          if(r.routing){r.plan=[];delete r.assessed;delete r.step}
          delete r.answer
          delete r.checks
          this.save(r,'thinking','主人要求重新规划')
          this.run(core,r,this.frame)
        }else{
          ensure(action==='approve'?r.state==='approval':r.state==='receipt')
          this.pending=null
          this.save(r,action==='approve'?'observe':'thinking',action==='approve'?(o.automatic===true?'按预授权操作唯一匹配的控件':'主人已批准本次动作'):'主人已确认分享回执')
          if(action==='share'){
            this.frame=p.frame
            if(p.frame.receipt){
              this.shared.push({id:p.frame.id,kind:p.frame.kind,receipt:p.frame.receipt})
              this.shared=this.shared.slice(-3)
            }
          }
          this.run(core,r,p.frame,action==='approve'?p:null)
        }
        return label(r)
      }
      ensure(!this.current,'请先接管或结束当前电脑任务。')
      if(action==='start'||action==='resume'){
        ensure(action==='start'?!id:!!id)
        return this.begin(core,id,o)
      }
      if(['install','remove','connect','virtual','launch','launch-noca','open'].includes(action)){
        ensure(o.confirm===true,'请确认本次操作。')
        this.preview=this.windows=null
        if(action==='open')await this.runtime.exclusive(()=>launchApp(o.app))
        else if(action==='launch'||action==='virtual')await this.runtime.launch(()=>this.stop(),action==='virtual')
        else if(action==='launch-noca')await this.runtime.start()
        else if(action==='connect'){
          const health=await this.runtime.connect(o)
          if(health?.ready===false){
            if(id)return health
            throw Error('桌面尚未就绪，请核对屏保、锁屏与控制器。')
          }
          this.bridge=id
        }else await this.runtime[action](o)
        return this.list()
      }
      if(action==='focus'){
        const target=this.windows?.find(w=>w.id===o.root)
        ensure(o.confirm===true&&target?.pid,stale)
        const windows=async()=> (await this.runtime.call('windows',{pid:target.pid})).windows
        const fresh=await windows()
        ensure(fresh.length===1&&onScreen(fresh[0],target)&&!protectedTarget(target),stale)
        await this.runtime.exclusive(()=>focusApp(target.pid))
        ensure((await windows()).some(w=>onScreen(w,target)&&w.focused),'请手动切换至所选窗口。')
        return {focused:true}
      }
      if(action==='windows'){
        const seq=this.sequence
        const result=await this.runtime.call('windows',{pid:o.pid})
        ensure(seq===this.sequence,stale)
        this.windows=result.windows
        return result
      }
      if(action==='preview')return await this.previewWindow(o)
      throw Error('未知电脑操作。')
    }finally{this.lock=false}
  }
}
