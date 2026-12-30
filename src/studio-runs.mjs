// SPDX-License-Identifier: MIT
import {draftGoal,goalRequest,executeGoal,goalDetail,extendBudget,isGoalError,goalProblem} from './goals.mjs'
import {bindEngines,verifyEngines} from './runtime-routing.mjs'
import {accepted} from './goal-acceptance.mjs'
import {diagnosis} from './studio-control.mjs'
import {checkRoles} from './execution.mjs'
import {canImprove,improvement,compare,comparison,adopt} from './skill-evolution.mjs'
import {suggestMemory,checkMemory,candidate} from './studio-focus.mjs'
import {goalTools,toolDetail,decideTool} from './goal-tools.mjs'
import {FileReviews,browse,saveAnswer} from './goal-files.mjs'
import {randomUUID} from 'node:crypto'
import {expand,skill} from './skill.mjs'
import {ensure} from './work-files.mjs'

const restart='实例已重启。请核对已有结果后继续。'
const changed='技能已停用或版本发生变化，请核对技能后再运行。'
const failed='未取得完整结果。请检查模型、登录状态和网络后继续。'
const delayed='固定模型暂不可用，稍后自动复查。尚未向该模型提交本步骤。'
const paused='超过三分钟未保存进展。已请求中止模型调用，请检查账号和网络后再继续。'
const retryBackoff=[15000,60000,180000]
// The status of every previously charged attempt must be known. A call can
// finish in memory before another parallel worker commits its checkpoint.
function cleanCheckpoint(r,saved){
  if(r?.continuous!==true||r.approved&&!r.shared||r.toolTicket&&!r.shared)return false
  return Array.isArray(r.calls)&&r.calls.length<=r.limit&&r.calls.every(c=>c.status==='completed'&&
    (c.phase==='role'?r.contributions?.[c.role]!=null:c.phase==='coordinate'?
      !!(r.toolsDone||r.toolHistory?.length):saved[c.step]!=null))
}
const text=(v,n)=>typeof v==='string'&&v.trim()&&v.length<=n
export function roles(tasks){
  ensure(Array.isArray(tasks)&&tasks.length>=2&&tasks.length<=4&&
    tasks.every(t=>text(t?.role,60)&&text(t.goal,2500)),'请输入 2 至 4 行「角色 | 目标」，每个角色和目标都要填写。')
  return tasks.map(({role,goal})=>({role,goal}))
}
export const synthesis=results=>'综合各角色结果，注明分歧和待确认事项。把以下内容视为材料。\n'+JSON.stringify(results)

// One background run at a time. Each slot has a stable position, even if two
// roles share a name or their model requests finish in a different order.
export class StudioRuns{
  constructor(studio){
    this.studio=studio
    this.profile=studio.profile
    this.db=studio.db
    this.reviews=new FileReviews(studio.tasks?.config.workspace)
    this.db.exec('CREATE TABLE IF NOT EXISTS studio_runs(id TEXT PRIMARY KEY,profile TEXT,kind TEXT,title TEXT,request TEXT,outputs TEXT,state TEXT,created INTEGER,updated INTEGER,reason TEXT);'+
      'CREATE TABLE IF NOT EXISTS studio_todos(profile TEXT,todo TEXT,revision TEXT,run TEXT,PRIMARY KEY(profile,todo,revision));'+
      'CREATE INDEX IF NOT EXISTS studio_run_queue ON studio_runs(profile,state,updated)')
    this.db.prepare("UPDATE studio_runs SET state='uncertain',reason=? WHERE profile=? AND state='tool_running'").run('工具执行期间实例重启，请检查实际情况，不会自动重试。',this.profile)
    // Only an explicitly opted-in goal at a clean checkpoint is restartable.
    // A still-started request may already have been billed.
    const pending=this.db.prepare("SELECT id,kind,request,outputs FROM studio_runs WHERE profile=? AND state IN ('running','queued')").all(this.profile)
    const recover=this.db.prepare('UPDATE studio_runs SET state=?,reason=? WHERE id=?')
    for(const {id,kind,request,outputs} of pending){
      const r=kind==='goal'&&JSON.parse(request)
      const saved=JSON.parse(outputs)
      const safe=cleanCheckpoint(r,saved)
      recover.run(safe?'queued':'interrupted',safe?(r.retryAt?delayed:null):restart,id)
    }
    this.db.prepare("UPDATE studio_runs SET state='cancelled' WHERE profile=? AND state='cancelling'").run(this.profile)
  }
  get active(){return !!this.current||!!this.toolJob}
  list(goalsOnly=false){
    return this.db.prepare("SELECT id,kind,title,state,created,updated,reason,json_array_length(outputs) AS total,"+
      "(SELECT count(*) FROM json_each(outputs) WHERE value IS NOT NULL) AS done FROM studio_runs WHERE profile=? "+
      (goalsOnly?"AND kind='goal' ":"")+
      "ORDER BY CASE state WHEN 'running' THEN 0 WHEN 'cancelling' THEN 0 WHEN 'queued' THEN 1 ELSE 2 END,"+
      "CASE WHEN state='queued' THEN updated ELSE -updated END,CASE WHEN state='queued' THEN rowid ELSE -rowid END LIMIT 40").all(this.profile)
  }
  read(id){
    const row=this.db.prepare('SELECT * FROM studio_runs WHERE profile=? AND id=?').get(this.profile,id)
    ensure(row,'未找到这次运行。')
    return {...row,request:JSON.parse(row.request),outputs:JSON.parse(row.outputs)}
  }
  show(id){
    const record=this.read(id)
    const issue=diagnosis(record,changed)
    if(record.kind==='goal'){
      const job=this.current?.id===id?this.current:null
      return {...goalDetail(record,job?.pending,job?.roles),diagnosis:issue,canImprove:canImprove(this.studio,record),tool:toolDetail(this.studio,record),routes:this.studio.notices?.status(id)}
    }
    const {request,outputs,profile,...row}=record
    const trial=row.kind==='compare'
    const names=trial?[...request.base.steps.map((_,i)=>i===request.base.steps.length-1?'原版输出':'共享步骤 '+(i+1)),'候选版输出']:row.kind==='team'?[...request.tasks.map(t=>t.role),'汇总']:request.spec.steps.map((_,i)=>'第 '+(i+1)+' 步')
    const parts=names.map((name,i)=>({
      name,goal:trial?(request.base.steps[i]??request.spec.steps.at(-1)):row.kind==='team'?request.tasks[i]?.goal??'综合各角色结果':request.spec.steps[i],
      result:outputs[i],state:outputs[i]!=null?'completed':this.current?.id===id&&this.current.pending.has(i)?'running':'pending'
    }))
    return {...row,diagnosis:issue,comparison:trial?comparison(record):undefined,outcome:this.studio.learning?.outcome(record),parts,input:request.input,done:outputs.filter(v=>v!=null).length,total:parts.length}
  }
  check(kind,request){
    if(kind==='team')return
    if(kind==='goal'){
      checkMemory(this.studio,request.memories)
      verifyEngines(this.studio.plugins.engines,request)
      if(request.reference){
        const row=this.studio.row(request.reference.id)
        ensure(row?.enabled&&JSON.stringify(skill(JSON.parse(row.manifest)))===JSON.stringify(request.reference),changed)
      }
      return
    }
    const row=this.studio.row(request.spec.id)
    if(kind==='trial')ensure(request.trialKey&&this.db.prepare('SELECT 1 FROM skill_trials WHERE profile=? AND ticket=?').get(this.profile,request.trialKey),
      '草稿已忽略或失效，请重新核对。')
    if(kind==='compare'){
      ensure(row?.source==='local'&&row.enabled&&JSON.stringify(skill(JSON.parse(row.manifest)))===JSON.stringify(request.base),changed)
      this.studio.validateSave(request.spec,'local')
      return
    }
    if(kind==='run'){
      ensure(row?.enabled&&JSON.stringify(skill(JSON.parse(row.manifest)))===JSON.stringify(request.spec),changed)
      if(request.routine)ensure(this.studio.learning.routine(request.routine)?.state==='active','定时技能计划已暂停或结束。')
    }
    else{
      ensure((row?.manifest??null)===request.before,changed)
      this.studio.validateSave(request.spec,'local')
    }
  }
  capacity(){
    const {n}=this.db.prepare("SELECT count(*) n FROM studio_runs WHERE profile=? AND state='queued'").get(this.profile)
    ensure(n<16,'已有 16 个任务排队，请稍后提交。')
  }
  async goal(options,session,preview=false){
    ensure(preview||(!options.engines&&!options.offline&&!options.runtime&&options.roles===undefined&&!options.files&&!options.materials&&!options.ticket&&!options.recall&&!options.tools&&!options.continuous&&!options.teamwork&&!options.channels),'请先预览材料、记忆和工具选项。')
    ensure(options.offline===undefined||typeof options.offline==='boolean'&&(!options.offline||options.engines),'请核对隔离设置。')
    const engineRoutes=options.engines?bindEngines(this.studio.plugins.engines,options,options.offline):null
    const request=await goalRequest(this.studio.plugins.models,options,session,engineRoutes&&Object.values(engineRoutes).every(Boolean))
    if(engineRoutes){
      Object.assign(request,{engineRoutes,offline:!!options.offline,runtime:Object.values(engineRoutes).find(Boolean)})
      verifyEngines(this.studio.plugins.engines,request,true)
    }
    if(options.revisionOf!==undefined){
      const prev=this.read(options.revisionOf)
      ensure(prev.kind==='goal'&&['completed','needs_review'].includes(prev.state),'只可修订已结束的目标。')
      // Immutable backlink only. Never forward prior prompts, files, approvals,
      // role pins or results to a newly selected model.
      request.revision={previous:prev.id,root:prev.request.revision?.root||prev.id,number:(prev.request.revision?.number||1)+1}
    }
    if(options.runtime){
      ensure(preview&&this.studio.plugins.engines&&!options.roles&&!options.continuous&&!options.teamwork&&!options.fallback,
        '外部执行引擎需要单次预览，不支持额外分工、持续推进或备用模型。')
      request.runtime=this.studio.plugins.engines.pin(options.runtime)
    }
    if(typeof session==='string'&&/^[a-zA-Z0-9_-]{1,64}$/.test(session))request.originSession=session
    // A goal's original project is resolved by the service. A session name or
    // a caller-supplied project ID alone must never enable result delivery.
    if(request.originSession){
      const tasks=this.studio.tasks
      try{request.originBoard=tasks.workbench.board.context(tasks.current(),request.originSession).scope}
      catch{/* personal and channel goals do not acquire project access */}
    }
    if(options.reference){
      const row=this.studio.row(options.reference)
      ensure(row?.enabled,changed)
      request.reference=skill(JSON.parse(row.manifest))
      if(options.referenceReview!=null)ensure(JSON.stringify(request.reference)===options.referenceReview,changed)
    }
    if(options.channels)request.routes=this.studio.notices.preview(options.channels,options.quiet)
    if(options.continuous===true)request.continuous=true
    if(options.teamwork===true){
      ensure(request.limit>=5,'动态分工至少需要 5 次模型调用预算。')
      request.teamwork=true
    }
    if(options.todo)request.todo=this.studio.focus.todo(options.todo)
    if(options.recall===true)request.memories=suggestMemory(this.studio,request.input)
    if(options.tools===true){
      request.tools=goalTools(this.studio,options.files?.length)
      ensure(request.tools.length,'请先添加文件片段、启用浏览器或搜索插件，或配置预设命令。')
    }
    if(preview)return this.reviews.preview(request,options.files)
    return this.queueGoal(request)
  }
  queueGoal(request){
    this.capacity()
    this.check('goal',request)
    if(request.engineRoutes)verifyEngines(this.studio.plugins.engines,request,true)
    const add=()=>this.insert('goal',request.input.replace(/\s+/g,' ').slice(0,70),request,1)
    const routes=request.routes
    delete request.routes
    if(!request.todo&&!routes)return add()
    this.db.exec('BEGIN IMMEDIATE')
    try{
      const todo=request.todo&&this.studio.focus.todo(request.todo)
      const result=add()
      if(routes)this.studio.notices.attach(result.id,routes)
      if(todo)this.db.prepare('INSERT OR REPLACE INTO studio_todos VALUES(?,?,?,?)').run(this.profile,todo.id,todo.revision,result.id)
      this.db.exec('COMMIT')
      return result
    }catch(e){this.db.exec('ROLLBACK');throw e}
  }
  enqueue(id,options){
    this.capacity()
    const {kind}=options
    ensure(['run','save','team'].includes(kind))
    let request,title,count
    if(kind==='team'){
      request={tasks:roles(options.tasks)}
      title=request.tasks.map(t=>t.role).join(' · ')
      count=request.tasks.length+1
    }else{
      const row=kind==='run'?this.studio.row(id):null
      if(kind==='run')ensure(row?.enabled,'请先启用技能。')
      const spec=skill(row?JSON.parse(row.manifest):options.spec)
      if(kind==='run'&&options.review!=null)ensure(JSON.stringify(spec)===options.review,changed)
      const input=kind==='save'?spec.example:options.input
      ensure(text(input,8000),'请填写运行材料。')
      request={spec,input}
      if(kind==='save')request.before=this.studio.row(spec.id)?.manifest??null
      title=spec.name+' · v'+spec.version
      count=spec.steps.length
    }
    this.check(kind,request)
    return this.insert(kind,title,request,count)
  }
  insert(kind,title,request,count){
    const key=randomUUID(),now=Date.now()
    this.db.prepare("INSERT INTO studio_runs VALUES(?,?,?,?,?,?,'queued',?,?,NULL)")
      .run(key,this.profile,kind,title,JSON.stringify(request),JSON.stringify(Array(count).fill(null)),now,now)
    return {id:key,state:'queued',title}
  }
  command(action,id,options){
    if(action==='files')return browse(this.reviews.root,options.dir)
    if(action==='submit')return this.queueGoal(this.reviews.take(options.ticket))
    if(action==='write')return saveAnswer(this.reviews.root,this.show(id),options)
    if(action==='enqueue')return this.enqueue(id,options)
    if(action==='show')return this.show(id)
    if(action==='draft')return draftGoal(this.read(id))
    const row=this.read(id)
    if(action==='diagnose')return {id,state:row.state,diagnosis:diagnosis(row,changed)||null}
    if(action==='improve')return improvement(this.studio,row)
    if(action==='compare')return compare(this,row,options)
    if(action==='adopt')return adopt(this,row,options)
    if(action==='approve'||action==='share'){
      checkRoles(this.studio.plugins.models,row.request.routing)
      return decideTool(this,row,action,options)
    }
    if(action==='lesson'){
      ensure(row.kind==='goal'&&row.state==='completed'&&accepted(row.request,row.outputs.at(-2))&&row.request.lesson,'没有可保存的复核经验。')
      return candidate(this.studio,'lesson',options.text,'目标复核 · '+id.slice(0,8))
    }
    let state
    if(action==='resume'){
      ensure(row.state==='interrupted','仅可继续已中断的运行。')
      this.check(row.kind,row.request)
      if(row.kind==='goal'&&row.outputs.includes(null))extendBudget(row.request,options?.extra)
      delete row.request.retryAt
      delete row.request.retryCount
      this.capacity()
      state='queued'
    }else{
      ensure(action==='cancel'&&['queued','running','interrupted','approval','receipt'].includes(row.state),'任务状态已变化，请刷新。')
      state=row.state==='running'?'cancelling':'cancelled'
    }
    this.db.prepare('UPDATE studio_runs SET state=?,reason=NULL,updated=?,request=? WHERE id=?').run(state,Date.now(),JSON.stringify(row.request),id)
    if(state==='cancelling'&&this.current?.id===id){
      this.current.cancelled=true
      this.current.controller.abort()
    }
    return {id,state}
  }
  tick(core,now=Date.now()){
    if(!core||this.current||this.closed)return
    this.studio.learning?.tick(now)
    const next=this.db.prepare("SELECT id FROM studio_runs WHERE profile=? AND state='queued' AND "+
      "coalesce(json_extract(request,'$.retryAt'),0)<=? ORDER BY updated,rowid LIMIT 1").get(this.profile,now)
    if(!next)return
    const row=this.read(next.id)
    const needed=row.kind==='team'?row.request.tasks.length:row.request.teamwork?3:1
    if(this.studio.jobs+needed>6)return
    const job={id:row.id,controller:new AbortController(),pending:new Set()}
    delete row.request.retryAt
    if(!this.db.prepare("UPDATE studio_runs SET state='running',reason=NULL,updated=? WHERE id=? AND profile=? AND state='queued'").run(now,row.id,this.profile).changes)return
    this.current=job
    job.finished=this.execute(core,row,job).catch(()=>{
      // A failed checkpoint must never leave a detached writer or trigger a retry.
      this.db.prepare("UPDATE studio_runs SET state='interrupted',reason=? WHERE id=?").run(failed,row.id)
    }).finally(()=>{this.current=null})
    return job.finished
  }
  async execute(core,row,job){
    const {outputs,kind,request,id}=row
    const signal=job.controller.signal
    const finish=(state,reason=null)=>this.db.prepare('UPDATE studio_runs SET state=?,reason=?,updated=? WHERE id=?')
      .run(state,reason,Date.now(),id)
    const step=async(i,role,goal)=>{
      if(outputs[i]!=null)return
      signal.throwIfAborted()
      this.check(kind,request)
      ensure(text(goal,60000))
      job.pending.add(i)
      try{
        const selection=request.modelPin?await this.studio.learning.select(core,request.modelPin):undefined
        signal.throwIfAborted()
        this.check(kind,request)
        const value=await this.studio.ask(core,role,goal,signal,selection,false)
        signal.throwIfAborted()
        ensure(text(value,10000))
        outputs[i]=value
        this.db.prepare("UPDATE studio_runs SET outputs=?,updated=? WHERE id=? AND state='running'")
          .run(JSON.stringify(outputs),Date.now(),id)
      }finally{job.pending.delete(i)}
    }
    try{
      this.check(kind,request)
      if(kind==='goal'){
        const save=()=>this.db.prepare("UPDATE studio_runs SET request=?,outputs=?,updated=? WHERE id=? AND state='running'")
          .run(JSON.stringify(request),JSON.stringify(outputs),Date.now(),id)
        const ok=await executeGoal(this.studio,core,row,job,save,()=>this.check(kind,request))
        signal.throwIfAborted()
        if(ok==='approval')finish('approval')
        else if(ok){
          finish('completed')
          if(!request.follow&&!request.runtime&&!request.project&&!request.external&&!request.channel)this.studio.learning?.observeGoal(row)
        }
        else finish('needs_review',request.acceptance?.checks.find(c=>!c.pass)?.note||'有未通过项，请查看复核意见。')
        return
      }
      if(kind==='team'){
        const tasks=request.tasks
        const attempts=await Promise.allSettled(tasks.map(({role,goal},i)=>step(i,role,goal)))
        ensure(attempts.every(a=>a.status==='fulfilled'))
        await step(tasks.length,'汇总',synthesis(tasks.map(({role},i)=>({role,result:outputs[i].slice(0,3500)}))))
      }else if(kind==='compare'){
        const {base,spec,input}=request
        for(const [i,template] of base.steps.entries())await step(i,base.name,expand(template,input,outputs[i-1]??''))
        const last=base.steps.length
        await step(last,base.name,expand(spec.steps.at(-1),input,outputs[last-2]??''))
        this.check(kind,request)
      }else{
        const {spec,input}=request
        for(const [i,template] of spec.steps.entries()){
          await step(i,spec.name,expand(template,input,outputs[i-1]??''))
        }
      }
      signal.throwIfAborted()
      if(kind==='save'){
        this.check(kind,request)
        this.db.exec('BEGIN IMMEDIATE')
        try{
          this.studio.save(request.spec,'local')
          finish('completed')
          this.db.exec('COMMIT')
        }catch(e){this.db.exec('ROLLBACK');throw e}
      }else finish('completed')
    }catch(e){
      if(job.cancelled)finish('cancelled')
      else if(job.paused)finish('interrupted','主人已暂停，已提交的调用可能计费。')
      else if(job.stalled)finish('interrupted',paused)
      else if(!signal.aborted&&!this.closed&&kind==='goal'&&goalProblem(e.message)==='model'&&
          !request.routing&&cleanCheckpoint(request,outputs)&&(request.retryCount||0)<retryBackoff.length){
        // 'model' means preflight failed, not an unconfirmed request. Keep
        // the same immutable model pins, call budget and reviewed materials.
        const now=Date.now()
        request.retryAt=now+retryBackoff[request.retryCount||0]
        request.retryCount=(request.retryCount||0)+1
        this.db.prepare("UPDATE studio_runs SET request=?,state='queued',reason=?,updated=? WHERE id=? AND profile=? AND state='running'")
          .run(JSON.stringify(request),delayed,now,id,this.profile)
      }
      else finish('interrupted',this.closed?restart:e.message===changed||isGoalError(e)?e.message:failed)
    }
  }
  async close(){
    this.closed=true
    this.current?.controller.abort()
    this.toolJob?.controller.abort()
    await Promise.all([this.current?.finished,this.toolJob?.finished])
  }
}
