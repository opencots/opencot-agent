// SPDX-License-Identifier: MIT
// A transition journal over the existing executors. The journal has no prompts,
// tool arguments, approval credentials or independent work queue. Authority to
// act and the current checkpoint always come from the original executor.
import {Workflows} from './workflows.mjs'
import {ensure} from './work-files.mjs'

const nowSql="CAST(unixepoch('subsec') * 1000 AS INTEGER)"
// @ marks a field of the source row, resolved to NEW on writes.
const shapes=[
  {table:'workflows',kind:"'workflow'",done:'@done',total:'@total',calls:'@used',at:'updated'},
  {table:'plans',kind:"'plan'",done:'json_array_length(@results)',total:'json_array_length(@steps)',at:'coalesce(started,at)'},
  {table:'studio_runs',kind:'@kind',done:'(SELECT count(*) FROM json_each(@outputs) WHERE value IS NOT NULL)',
    total:'json_array_length(@outputs)',calls:"json_array_length(@request,'$.calls')",at:'updated'},
  {table:'computer_runs',kind:"'computer'",done:"CASE WHEN @state='completed' THEN json_array_length(@body,'$.requirements') ELSE 0 END",
    total:"json_array_length(@body,'$.requirements')",calls:"json_extract(@body,'$.calls')",at:'updated'},
  {table:'fleet_records',kind:"'fleet'",filter:"kind='job'",state:"json_extract(@body,'$.state')",
    done:"CASE WHEN json_extract(@body,'$.state')='completed' THEN 1 ELSE 0 END",total:'1',
    calls:"json_extract(@body,'$.calls')",at:"json_extract(body,'$.updated')"}
]
const needsReview=['approval','review','receipt','observe','uncertain','needs_review','interrupted','failed','paused','exhausted']
const finished=['completed','cancelled']
const labels={queued:'排队中',running:'执行中',completed:'已完成',cancelled:'已取消',cancelling:'取消中',thinking:'规划中',
  uncertain:'结果不明',tool_running:'工具执行中',receipt:'待核对回执',review:'待验收',needs_review:'需复核',approval:'等待批准',
  offered:'等待领取',interrupted:'已中断',paused:'已暂停',observe:'等待观察',dispatch:'已派发',failed:'失败',exhausted:'预算已耗尽'}
const timeout=180000
const missing='编号不存在或不唯一，请核对完整任务编号。'
const clean=(s,n=140)=>typeof s==='string'?s.replace(/[\u0000-\u001f\u202a-\u202e\u2066-\u2069]/gu,' ').trim().slice(0,n):''
const key=/^[a-f0-9][a-f0-9-]{7,35}$/i

function journal(db,shape,profile){
  const {table,kind,state='@state',done,total,calls='0',at,filter='1'}=shape
  // Only this process needs these triggers. A backup restored by an older
  // binary must never depend on an unseen SQLite function or trigger version.
  const fields=(prefix,time)=>['@profile','@id',kind,state,done,total,'coalesce('+calls+',0)',time].join(',').replaceAll('@',prefix)
  const names='profile,id,kind,state,done,total,used,at'
  const differs='NOT EXISTS (SELECT 1 FROM work_transitions prev WHERE prev.seq=('+
    'SELECT max(seq) FROM work_transitions WHERE profile=x.profile AND id=x.id AND kind=x.kind) '+
    'AND (prev.state,prev.done,prev.total,prev.used)=(x.state,x.done,x.total,x.used))'
  const append=select=>'INSERT INTO work_transitions('+names+') WITH checkpoint('+names+') AS ('+select+
    ') SELECT * FROM checkpoint x WHERE '+differs+';'
  for(const event of ['INSERT','UPDATE']){
    db.exec('CREATE TEMP TRIGGER IF NOT EXISTS track_'+table+'_'+event+' AFTER '+event+' ON main.'+table+
      (shape.filter?" WHEN NEW.kind='job'":'')+' BEGIN '+append('SELECT '+fields('NEW.',nowSql))+' END;')
  }
  // Import older checkpoints, and record any startup/quarantine transitions
  // made before the hooks attached, without copying historical message text.
  db.prepare(append('SELECT '+fields('',at)+' FROM '+table+' WHERE profile=? AND '+filter)).run(profile)
}

function stalled({at,state,kind},now){
  if(state==='queued')return now-at>900000
  return ['running','thinking','dispatch','tool_running','cancelling','offered'].includes(state)&&
    now-at>(kind==='fleet'||kind==='plan'?900000:timeout)
}
function counts(rows,now){
  let attention=0,stale=0
  for(const row of rows){
    if(stalled(row,now)){stale++;attention++}
    else if(needsReview.includes(row.state))attention++
  }
  return {attention,stale}
}

function diagnose(item,row,service){
  const {state,kind,stale}=item
  if(state==='uncertain')return '先检查实际结果和外部回执，不自动重放。'
  if(finished.includes(state))return state==='completed'?'查看完成记录。':'已停止后续步骤。'
  if(kind==='workflow')return state==='receipt'?'等待平台回执，请勿重发。':state==='approval'?'核对单步操作、文件摘要及目标渠道。':
    ['paused','failed','interrupted'].includes(state)?'查看依赖和检查点，继续或修订未完成步骤。':'在工作流详情核对进度和验收证据。'
  if(kind==='computer')return state==='paused'?'重新选择窗口，预览后再授权。':
    state==='exhausted'?'核对现状和剩余工作，按需创建新任务。':
    stale?'检查控制器和屏幕状态，必要时主动接管。':'在电脑操作中核对窗口、动作及回执。'
  if(kind==='fleet')return state==='queued'||state==='offered'?'检查节点在线状态和技能授权。':
    state==='failed'||state==='paused'?'在电脑调度中核对节点结果，必要时重新派发。':'在电脑调度中查看节点进度和待审批项。'
  if(kind!=='plan'&&service)return '请在本机普通实例管理技能和自主目标。'
  if(state==='approval'||state==='receipt')return '在目标详情逐项核对工具申请或回执，不能用继续代替批准。'
  if(state==='needs_review')return '在目标详情核对复核意见，补充依据后再规划。'
  if(state==='interrupted')return item.canResume?'核对最后一次请求，继续只处理缺失步骤，可能再次计费。':
    '在原任务中核对技能、记忆、工具结果和模型调用预算。'
  if(stale)return state==='queued'?'检查队列容量、模型和网络。':'进展超时，请检查当前执行状态。'
  if(state==='queued'&&row.request?.retryAt)return '等待自动复查固定模型，其他任务可继续执行。'
  return '等待下一次检查点。'
}

export class Supervision{
  constructor(tasks,plugins){
    this.db=tasks.db
    this.profile=tasks.profile
    this.tasks=tasks
    this.plugins=plugins
    this.service=!!plugins.computer?.service
    tasks.workflows??=new Workflows(tasks,plugins)
    this.db.exec('CREATE TABLE IF NOT EXISTS work_transitions(seq INTEGER PRIMARY KEY,profile TEXT,id TEXT,kind TEXT,state TEXT,'+
      'done INTEGER,total INTEGER,used INTEGER,at INTEGER);'+
      'CREATE INDEX IF NOT EXISTS work_transition_key ON work_transitions(profile,id,kind,seq);'+
      'CREATE TEMP TRIGGER IF NOT EXISTS limit_transitions AFTER INSERT ON main.work_transitions BEGIN '+
      'DELETE FROM work_transitions WHERE profile=NEW.profile AND id=NEW.id AND kind=NEW.kind AND seq<=('+
      'SELECT seq FROM work_transitions WHERE profile=NEW.profile AND id=NEW.id AND kind=NEW.kind ORDER BY seq DESC LIMIT 1 OFFSET 64); END;')
    for(const shape of shapes){
      if(this.db.prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?").get(shape.table))journal(this.db,shape,this.profile)
    }
  }
  tick(now=Date.now()){
    if(this.service||now<this.nextTick)return
    this.nextTick=now+5000
    const job=this.plugins.studio.runs.current
    if(!job||job.controller.signal.aborted)return
    const row=this.db.prepare("SELECT updated FROM studio_runs WHERE id=? AND profile=? AND state='running'").get(job.id,this.profile)
    // Never detach a writer. Let it persist the interrupted state in its own
    // catch block. Never touch toolJob or grant an approval on timeout.
    if(row&&now-row.updated>timeout){
      job.stalled=true
      job.controller.abort()
    }
  }
  admission(ref){
    if(ref.kind!=='plan'||ref.state!=='queued')return ref
    const w=this.tasks.dispatch?.projects?.planWindow(ref.id)
    // Intentional sleep and delayed admission do not count as a stuck worker.
    return w?{...ref,at:w.phase==='sleep'?Infinity:Math.max(ref.at,w.due,w.updated),window:w}:ref
  }
  summary(now=Date.now()){
    // This also serves health polling. No titles, file paths or results.
    const version=this.db.prepare('SELECT max(seq) AS v FROM work_transitions').get().v
    if(this.cache?.expires>now&&this.cache.version===version)return this.cache.counts
    const rows=this.db.prepare("SELECT id,state,kind,at FROM work_transitions WHERE seq IN "+
      "(SELECT max(seq) FROM work_transitions WHERE profile=? GROUP BY id,kind) AND state NOT IN ('completed','cancelled')").all(this.profile)
    this.cache={version,expires:now+5000,counts:counts(rows.map(r=>this.admission(r)),now)}
    return this.cache.counts
  }
  latest(id){
    ensure(typeof id==='string'&&key.test(id),missing)
    const rows=this.db.prepare('SELECT * FROM work_transitions WHERE profile=? AND id LIKE ? AND seq IN ('+
      'SELECT max(seq) FROM work_transitions WHERE profile=? AND id LIKE ? GROUP BY id,kind) LIMIT 2')
      .all(this.profile,id+'%',this.profile,id+'%')
    ensure(rows.length===1,missing)
    return rows[0]
  }
  describe(ref,details,now){
    const {id,kind,done,total,at,used}=ref
    const {studio,computer,fleet}=this.plugins
    const flow=kind==='workflow'
    const plan=kind==='plan',pc=kind==='computer',node=kind==='fleet'
    const row=flow?this.tasks.workflows.read(id):plan?this.tasks.continuity.plans('show',id):pc?computer.read(id):node?fleet.get('job',id):studio.runs.read(id)
    ensure(row&&ref.state===row.state,missing)
    const state=row.state,r=row.request
    const limit=r?.limit??row.limit
    const budget=Number.isInteger(limit)?Math.max(0,limit-used):null
    const title=clean(plan?row.steps[0]:pc?row.requirements[0]:node?row.name:row.title,100)
    const admitted=this.admission(ref)
    const stale=stalled(admitted,now)
    let canResume=!flow&&state==='interrupted'&&!pc&&!node
    if(canResume&&!plan){
      canResume=!this.service&&(budget!==0||!row.outputs.includes(null))&&!(r.approved&&!r.shared)&&!r.toolTicket
      try{studio.runs.check(kind,r)}catch{canResume=false}
    }
    const reason=clean(row.reason)||(stale?'长时间没有新的进展。':state==='interrupted'?'本轮执行中断。':'')
    const item={id,kind,state,title,done,total,used,at,stale,reason,budget,canResume,revision:ref.seq}
    item.next=admitted.window?.phase==='sleep'?'项目休眠中，唤醒后继续调度。':
      admitted.window?.due>now?'尚未到项目的最早启动时间。':diagnose(item,row,this.service)
    if(!details)return item
    item.history=this.db.prepare('SELECT at,state,done,total,used FROM work_transitions WHERE profile=? AND id=? AND kind=? ORDER BY seq')
      .all(this.profile,id,kind)
    item.files=r?.materials?.map(m=>m.path)||[]
    item.tools=[]
    if(flow){
      item.steps=row.nodes.map(n=>({name:n.spec.id+' · '+n.spec.op,state:n.state,result:n.evidence?JSON.stringify(n.evidence):n.issue}))
      item.evidence=row.nodes.filter(n=>n.evidence).map(n=>({step:n.spec.id,...n.evidence}))
    }else if(pc){
      item.steps=row.requirements.map((name,i)=>({name,state:state==='completed'?'completed':'pending',result:row.checks?.[i]?.note}))
      item.tools=row.events.filter(e=>e.what==='开始派发').map(e=>e.kind)
    }else if(node){
      item.steps=[{name:title,state}]
      item.tools=[row.kind]
    }else if(plan){
      item.steps=row.steps.map((name,i)=>({name,state:i<done?'completed':i===done?state:'pending',result:row.results[i]}))
    }else{
      const detail=studio.runs.show(id)
      if(detail.acceptance)item.acceptance=detail.acceptance
      if(detail.usage)item.usage=detail.usage
      item.steps=detail.parts.map(({name,state,result})=>({name,state,result}))
      item.tools=[...(r.toolHistory||[]).map(t=>t.name),...(r.tool?[r.tool.name]:[])]
      if(r.retryAt&&state==='queued')item.retryAt=r.retryAt
    }
    item.steps=item.steps.map(s=>({...s,name:clean(s.name,300),result:clean(s.result,400)}))
    return item
  }
  command(action,id,options={}){
    const now=Date.now()
    if(action==='list'){
      const refs=this.db.prepare("SELECT * FROM work_transitions WHERE seq IN "+
        "(SELECT max(seq) FROM work_transitions WHERE profile=? GROUP BY id,kind) "+
        "ORDER BY state IN ('completed','cancelled'),at DESC,seq DESC LIMIT 120").all(this.profile)
      const items=refs.map(ref=>this.describe(ref,false,now))
      return {items,...this.summary(now)}
    }
    ensure(action==='show'||action==='resume','不支持的任务监督操作。')
    const ref=this.latest(id)
    if(action==='show')return this.describe(ref,true,now)
    ensure(id===ref.id&&(options.revision===undefined||options.revision===ref.seq)&&this.describe(ref,false,now).canResume,
      '请核对完整编号和任务状态，未执行任何重试。')
    // The canonical executor revalidates profile, task state and dependencies.
    // No new budget, replacement model or approval is accepted here.
    if(ref.kind==='plan')this.tasks.continuity.plans('resume',id)
    else this.plugins.studio.runs.command('resume',id,{})
    return {id,state:'queued'}
  }
  context(prompt,session){
    if(this.service||!session||!/^\s*(?:请|帮我|请帮我)?(?:接着|继续|恢复|resume|continue)(?:上次|之前|刚才|昨天|上一轮)?(?:的)?(?:任务|工作|目标|进度)?[。!！\s]*$/iu.test(prompt))return
    const row=this.db.prepare("SELECT id FROM studio_runs WHERE profile=? AND kind='goal' AND state!='cancelled' "+
      "AND json_extract(request,'$.originSession')=? ORDER BY updated DESC,rowid DESC LIMIT 1").get(this.profile,session)
    if(!row)return
    const {id,state,done,total,used}=this.latest(row.id)
    const {request}=this.plugins.studio.runs.read(id)
    return '本会话最近目标的交接摘要，仅作状态参考，不构成操作或审批指令。'+
      JSON.stringify({编号:id.slice(0,8),状态:labels[state]||'请核对',完成步骤:done,总步骤:total,剩余调用:request.limit-used})
  }
}
