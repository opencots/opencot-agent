// SPDX-License-Identifier: MIT
import {randomUUID} from 'node:crypto'
import {ensure} from './work-files.mjs'
import {compile} from './workflow-spec.mjs'
import {digestPattern,signature} from './workflow-proof.mjs'
import {compareShapes,sampleFor,strengthen} from './skill-fixture.mjs'

const stale='技能、来源或本次授权已变化。请刷新后重新核对。'
const invalid='需要三份同结构、通过验收的独立本机工作流。'
const horizon=45*86400000
const encode=JSON.stringify
const gated=op=>!['file','sum'].includes(op)
const same=(a,b)=>signature(a)===signature(b)
const specFor=r=>({title:r.title,steps:r.nodes.map(x=>x.spec),limit:r.limit})
const permission={
  file:'工作区只读与摘要核对',sum:'按来源重算',write:'批准后独占写入并回读',
  browser:'批准后同源下载并核对摘要',release:'批准后回查公开标签与附件',
  command:'批准后执行本机预设，检查退出码',notify:'批准后通知主人并检查投递回执'
}

// Construct a new allowlisted graph. No free-form source value, step ID,
// selector, path, URL, channel, expression, approval or binding is retained.
export function toolShape(spec){
  const {steps}=compile(spec)
  const index=new Map(steps.map((s,i)=>[s.id,i]))
  return steps.map(s=>{
    ensure(Object.hasOwn(permission,s.op),invalid)
    const v={op:s.op,after:s.after.map(id=>index.get(id))}
    switch(s.op){
      case 'file':Object.assign(v,{fields:s.fields?.length||0,contains:!!s.contains,hash:!!s.sha256});break
      case 'command':v.artifact=!!s.artifact;break
      case 'release':v.assets=s.assets.length;break
      case 'sum':Object.assign(v,{key:!!s.key,equals:!!s.equals,expected:!!s.expected});break
      case 'browser':{
        const [step]=s.args.steps
        ensure(!s.login&&!s.args.allowPost&&s.args.steps.length===1&&step.action==='download'&&
          Object.keys(step).every(k=>['action','value','sha256'].includes(k)),invalid)
        const url=new URL(s.args.url),download=new URL(step.value,url)
        ensure(url.origin===download.origin&&!url.username&&!url.password&&!download.username&&!download.password&&
          typeof step.value==='string'&&step.value&&!step.value.startsWith('//')&&
          (step.sha256===undefined||typeof step.sha256==='string'&&digestPattern.test(step.sha256)),invalid)
        v.hash=!!step.sha256
        break
      }
    }
    return v
  })
}
function verified(r){
  if(r.state!=='completed'||!r.nodes.length||r.used>r.limit||r.used<r.nodes.length)return false
  return r.nodes.every(n=>{
    const s=n.spec,t=n.trace,e=n.evidence
    if(!t?.id||!digestPattern.test(t.paramsHash)||(['file','sum','release'].includes(s.op)&&t.paramsHash!==signature(s))||n.state!=='completed'||!n.ended||!e||n.issue||
        gated(s.op)&&!n.approvedAt||t.receiptHash!==signature(s.op==='notify'?{queued:true}:e))return false
    switch(s.op){
      case 'file':return e.file===s.path&&digestPattern.test(e.sha256)&&(!s.sha256||e.sha256===s.sha256)
      case 'sum':return e.count>0&&/^-?\d+\.\d\d$/.test(e.sum)&&(!s.expected||e.sum===s.expected)
      case 'write':return e.verified&&digestPattern.test(e.sha256)&&e.sha256===n.expected&&e.bytes>0
      case 'command':return e.exitCode===0&&digestPattern.test(e.logHash)&&(!s.artifact||digestPattern.test(e.sha256))
      case 'notify':return e.status==='platform-accepted'&&e.dispatch===n.dispatch&&!!n.dispatch
      case 'browser':return e.status==='verified'&&digestPattern.test(e.receipt)&&digestPattern.test(e.sha256)&&e.bytes>0&&
        (!s.args.steps[0].sha256||e.sha256===s.args.steps[0].sha256)
      case 'release':return e.commit===s.commit&&e.assets===s.assets.length&&e.manifest===signature(s.assets)
      default:return false
    }
  })
}
const labels={file:'读文件',browser:'下载',sum:'汇总',release:'核对发布',notify:'通知',write:'写报告',command:'预设命令'}
const title=shape=>shape.map(n=>labels[n.op]).join(' → ')
export class ToolSkills{
  constructor(dispatch){
    this.host=dispatch
    this.tasks=dispatch.tasks
    this.db=dispatch.db
    this.profile=dispatch.profile
    this.pending=new Map()
    this.testing=new Set()
    this.db.exec('CREATE TABLE IF NOT EXISTS tool_learning(profile TEXT PRIMARY KEY,cutoff INTEGER);'+
      'CREATE TABLE IF NOT EXISTS tool_skills(profile TEXT,id TEXT,body TEXT,PRIMARY KEY(profile,id));'+
      'CREATE TABLE IF NOT EXISTS tool_skill_runs(profile TEXT,run TEXT PRIMARY KEY,skill TEXT,version INTEGER,pin TEXT);'+
      'CREATE INDEX IF NOT EXISTS tool_skill_history ON tool_skill_runs(profile,skill,version)')
  }
  get grant(){return this.db.prepare('SELECT cutoff FROM tool_learning WHERE profile=?').get(this.profile)}
  get flows(){return this.tasks.workflows}
  get(id){
    ensure(typeof id==='string'&&/^[a-f0-9]{16}$/.test(id),stale)
    const row=this.db.prepare('SELECT body FROM tool_skills WHERE profile=? AND id=?').get(this.profile,id)
    return row&&JSON.parse(row.body)
  }
  revoke(id){
    for(const [ticket,p] of this.pending)if(!id||p.id===id){
      clearTimeout(p.timer)
      this.pending.delete(ticket)
    }
  }
  save(item){
    this.revoke(item.id)
    item.revision=randomUUID()
    this.db.prepare('INSERT OR REPLACE INTO tool_skills VALUES(?,?,?)').run(this.profile,item.id,encode(item))
  }
  validSource(r){
    ensure(verified(r)&&r.created>Date.now()-horizon&&!r.changes?.length&&
      !this.db.prepare('SELECT 1 FROM tool_skill_runs WHERE run=?').get(r.id)&&
      !this.db.prepare('SELECT 1 FROM project_links WHERE profile=? AND task=?').get(this.profile,r.id),invalid)
    return toolShape(specFor(r))
  }
  confirmSource(item){
    if(item.active)return
    ensure(this.grant&&item.samples.length===3,invalid)
    for(const sample of item.samples){
      const r=this.flows.read(sample.run)
      ensure(same(this.validSource(r),item.shape)&&signature(r)===sample.pin,stale)
    }
  }
  observe(r){
    // Called after the durable completion. Optional learning can never
    // downgrade a successful workflow or rerun a tool.
    if(r.state!=='completed'||this.host.closed||this.flows?.closed)return
    try{
      const grant=this.grant
      if(!grant||!this.db.prepare('SELECT 1 FROM workflows WHERE profile=? AND id=? AND rowid>?')
          .get(this.profile,r.id,grant.cutoff))return
      r=this.flows.read(r.id)
      let shape
      try{shape=this.validSource(r)}catch{return}
      const id=signature(shape).slice(0,16)
      let item=this.get(id)
      if(item?.active||item?.samples.some(x=>x.run===r.id)||this.testing.has(id))return
      if(!item){
        const {n}=this.db.prepare('SELECT count(*) n FROM tool_skills WHERE profile=?').get(this.profile)
        if(n>=64)return
        item={id,shape,samples:[],versions:[],active:0}
      }
      item.samples=item.samples.filter(s=>s.at>Date.now()-horizon&&
        !this.db.prepare('SELECT 1 FROM project_links WHERE profile=? AND task=?').get(this.profile,s.run))
      item.samples=item.samples.filter(s=>{
        try{return signature(this.flows.read(s.run))===s.pin}catch{return false}
      })
      if(item.samples.length===3)return
      delete item.trial
      item.samples.push({run:r.id,at:r.created,pin:signature(r),limit:r.limit})
      item.limit=Math.min(...item.samples.map(x=>x.limit))
      this.save(item)
      if(item.samples.length===3){
        const job=this.test(item,'observed').catch(()=>{this.problem='自动试跑未完成，请核对样本后重测。'})
          .finally(()=>this.host.background.delete(job))
        this.host.background.add(job)
      }
    }catch{this.problem='未能收录本次工具技能。原工作流仍可查看。'}
  }
  async test(item,mode){
    ensure(!this.testing.has(item.id)&&['strict','observed'].includes(mode),stale)
    this.confirmSource(item)
    const base=item.versions.find(v=>v.version===item.active)
    const candidate=mode==='strict'?strengthen(item.shape):item.shape
    this.testing.add(item.id)
    try{
      let comparison,suggestion
      if(!base&&mode==='observed'&&!same(candidate,strengthen(candidate))){
        const pair=await compareShapes(strengthen(candidate),candidate,item.limit)
        const observed=pair.baseline
        comparison={suite:pair.suite,baseline:null,candidate:observed,regressions:[],
          passed:observed.results.every(r=>!r.required||r.passed)}
        if(pair.passed&&pair.candidate.passed>observed.passed){
          suggestion={passed:pair.candidate.passed,total:pair.candidate.total,
            added:pair.candidate.results.filter((r,i)=>r.passed&&!observed.results[i].passed).map(r=>r.kind)}
        }
      }else comparison=await compareShapes(candidate,base?.shape||item.shape,item.limit)
      ensure(!this.host.closed&&this.get(item.id)?.revision===item.revision,stale)
      this.confirmSource(item)
      const weaker=base?.shape.some((s,i)=>s.hash&&!candidate[i].hash||s.expected&&!candidate[i].expected)
      if(weaker){comparison.regressions.push('weaker-check');comparison.passed=false}
      const unchanged=!!base&&same(base.shape,candidate)
      item.trial={mode,comparison,suggestion,at:Date.now(),unchanged,shape:candidate,against:item.active}
      this.save(item)
      this.problem=undefined
    }finally{this.testing.delete(item.id)}
    return this.show(item)
  }
  stats(item){
    const stats=item.versions.map(v=>({version:v.version,passed:0,failed:0,review:0,cancelled:0,open:0,changed:0}))
    const recent=this.db.prepare('SELECT t.version,t.pin,w.* FROM tool_skill_runs t JOIN workflows w ON w.profile=t.profile AND w.id=t.run '+
      'WHERE t.profile=? AND t.skill=? ORDER BY t.rowid DESC LIMIT 100').all(this.profile,item.id)
    for(const row of recent){
      const s=stats.find(v=>v.version===row.version)
      if(!s)continue
      const r=this.flows.parse(row)
      if(r.changes?.length||signature(specFor(r))!==row.pin)s.changed++
      else if(r.state==='completed'&&verified(r))s.passed++
      else if(['failed','exhausted'].includes(r.state))s.failed++
      else if(r.state==='cancelled')s.cancelled++
      else if(['uncertain','needs_review','completed'].includes(r.state))s.review++
      else s.open++
    }
    for(const s of stats){
      s.assessed=s.passed+s.failed+s.review
      s.rate=s.assessed?s.passed/s.assessed:null
    }
    return stats
  }
  summary(item){
    const base=item.versions.find(v=>v.version===item.active)
    return {id:item.id,name:title(item.shape),revision:item.revision,observed:item.samples.length,active:item.active,
      testing:this.testing.has(item.id),tested:!!item.trial,canImprove:!!base&&!same(base.shape,strengthen(item.shape))}
  }
  list(){
    const rows=this.db.prepare('SELECT body FROM tool_skills WHERE profile=? ORDER BY rowid DESC').all(this.profile)
    return {enabled:!!this.grant,problem:this.problem,items:rows.map(r=>this.summary(JSON.parse(r.body)))}
  }
  show(item){
    const base=item.versions.find(v=>v.version===item.active)
    const shape=item.trial?.shape||base?.shape||item.shape
    const stats=this.stats(item)
    let canAdopt=!!item.trial?.comparison.passed&&!item.trial.unchanged&&item.trial.at>Date.now()-86400000
    if(canAdopt)try{this.confirmSource(item)}catch{canAdopt=false}
    const active=stats.find(v=>v.version===item.active),prior=stats.find(v=>v.version===item.previous)
    return {...this.summary(item),limit:item.limit,previous:item.previous,
      permissions:shape.map(n=>permission[n.op]),trial:item.trial,
      canAdopt,stats,
      rollbackSuggested:!!(prior?.assessed&&active?.assessed>=3&&active.rate<prior.rate),
      sample:sampleFor(shape,item.limit),template:base&&sampleFor(base.shape,item.limit)}
  }
  setEnabled(enabled){
    if(enabled){
      const {pos}=this.db.prepare('SELECT coalesce(max(rowid),0) pos FROM workflows').get()
      this.db.prepare('INSERT OR IGNORE INTO tool_learning VALUES(?,?)').run(this.profile,pos)
    }else{
      this.tasks.transaction(()=>{
        this.db.prepare('DELETE FROM tool_learning WHERE profile=?').run(this.profile)
        this.db.prepare("DELETE FROM tool_skills WHERE profile=? AND json_extract(body,'$.active')=0").run(this.profile)
      })
      this.revoke()
    }
    return this.list()
  }
  prepare(item,spec){
    const version=item.versions.find(v=>v.version===item.active)
    ensure(version,'请先采用通过试跑的版本。')
    const plan=compile(spec)
    ensure(plan.limit<=item.limit&&same(toolShape(plan),version.shape),
      '请保留模板中的步骤类型、依赖、检查条件，预算不能高于原值。')
    const example=sampleFor(version.shape,item.limit)
    for(const [i,s] of plan.steps.entries()){
      const template=example.steps[i]
      if(s.path)ensure(template.path!==s.path,'请为每个步骤填写实际文件名。')
      if(s.artifact)ensure(template.artifact!==s.artifact,'请填写实际产物路径。')
      if(s.op==='command')ensure(s.command!==template.command,'请选择实际预设命令。')
      if(s.op==='release')ensure(s.repo!==template.repo,'请核对实际发布版本和附件。')
      if(s.op==='notify')ensure(s.channel!==template.channel,'请填写已绑定的主人渠道。')
      if(s.op==='browser')ensure(!new URL(s.args.url).hostname.endsWith('.invalid'),'请填写真实网址。')
    }
    const ticket=randomUUID(),expires=Date.now()+300000
    this.revoke(item.id)
    const timer=setTimeout(()=>this.pending.delete(ticket),300000).unref()
    this.pending.set(ticket,{id:item.id,revision:item.revision,plan,expires,timer})
    return {plan,version:item.active,ticket,expires,approvals:plan.steps.filter(s=>gated(s.op)).map(s=>s.id)}
  }
  start(item,ticket){
    const permit=this.pending.get(ticket)
    clearTimeout(permit?.timer)
    this.pending.delete(ticket)
    ensure(permit&&permit.id===item.id&&permit.revision===item.revision&&permit.expires>Date.now(),stale)
    let result
    this.tasks.transaction(()=>{
      result=this.flows.create(permit.plan)
      this.db.prepare('INSERT INTO tool_skill_runs VALUES(?,?,?,?,?)').run(this.profile,result.id,item.id,
        item.active,signature(permit.plan))
    })
    return {...result,skill:item.id,version:item.active}
  }
  command(op,id,o={}){
    ensure(!this.host.closed&&this.flows&&!this.flows.closed,'工作流当前不可用，请检查实例状态。')
    if(op==='list')return this.list()
    if(op==='show'){
      const item=this.get(id)
      ensure(item,stale)
      return this.show(item)
    }
    ensure(o.confirm===true,'请先核对本次技能操作。')
    if(op==='enable'||op==='disable')return this.setEnabled(op==='enable')
    const item=this.get(id)
    ensure(item&&o.revision===item.revision,stale)
    if(op==='forget'){
      this.tasks.transaction(()=>{
        // Keep only an anonymous replay marker so finishing a previously
        // launched workflow cannot teach us the forgotten template again.
        this.db.prepare("UPDATE tool_skill_runs SET skill='',version=0,pin='' WHERE profile=? AND skill=?").run(this.profile,id)
        this.db.prepare('DELETE FROM tool_skills WHERE profile=? AND id=?').run(this.profile,id)
      })
      this.revoke(id)
      return {forgotten:true}
    }
    if(op==='test')return this.test(item,o.mode)
    if(op==='preview')return this.prepare(item,o.spec)
    if(op==='start')return this.start(item,o.ticket)
    if(op==='adopt'){
      const trial=item.trial
      ensure(trial?.comparison.passed&&!trial.unchanged&&trial.against===item.active&&trial.at>Date.now()-86400000,stale)
      this.confirmSource(item)
      const version=(item.versions.at(-1)?.version||0)+1
      ensure(version<=64,'该技能已达到版本上限。')
      item.versions.push({version,shape:trial.shape,at:Date.now(),passed:trial.comparison.candidate.passed})
      item.previous=item.active
      item.active=version
      item.samples=[]
    }else{
      ensure(op==='rollback'&&item.previous&&item.versions.some(v=>v.version===item.previous),stale)
      ;[item.active,item.previous]=[item.previous,item.active]
    }
    delete item.trial
    this.save(item)
    return this.show(item)
  }
}
