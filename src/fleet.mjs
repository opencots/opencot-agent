// SPDX-License-Identifier: MIT
import {randomBytes,timingSafeEqual} from 'node:crypto'
import {ensure,prepareFile} from './work-files.mjs'
import {readMaterials} from './goal-files.mjs'
import {checkAttachment} from './fleet-files.mjs'
import {digest} from './plugin-store.mjs'
import {desktopSkills} from './plugin-index.mjs'
import {localZone,nextCron} from './time.mjs'
import {keyOf,uid,sha,clean,validId,learn,recommendations,current,saveVersion,allowSkill,recipe} from './fleet-skills.mjs'
import {Runner,postNode,windowStates,finalStates,actions} from './fleet-worker.mjs'

const pad=recipe({id:'private-pad',name:'专用桌面填表',kind:'window',app:'opencot-pad',lane:'semantic',
  goal:'在 Note 填入已核对，点击 Apply 并核对结果。',limit:8})
const allowedState=['running',...windowStates,...finalStates]
const online=(node,now)=>!node.revoked&&node.expires>now&&node.at>now-18000
const n=(value,max)=>Number.isFinite(value)&&value>=0&&value<=max
const validTarget=t=>t==='auto'||t==='local'||/^[0-9a-f]{16}$/.test(t)
const denied='任务或授权已变化，请刷新后再试。'
const busy='请先完成或接管当前任务。'
const same=(a,b)=>a?.binding===b?.binding&&a?.session===b?.session&&a?.channel===b?.channel
const cap=()=>randomBytes(8).toString('hex')
const states={offered:'等待节点领取',running:'执行中',queued:'等待可用节点',approval:'等待操作审批',receipt:'等待分享观察',
  review:'等待验收',completed:'已完成',cancelled:'已取消',paused:'已暂停',uncertain:'结果不明',failed:'失败'}
const title=j=>j.id+' · '+j.name+' · '+states[j.state]+' · '+(j.node||j.target)+' · 调用 '+j.calls+' 次'
const status=(j,p)=>{
  const lines=[title(j)]
  if(p&&windowStates.includes(j.state)){
    lines.push('核对以下内容，审批有效期至 '+new Date(p.expires).toISOString(),JSON.stringify({review:p.review,answer:p.answer}))
    lines.push('同意请发「电脑批准 '+j.id+' '+p.ticket+'」，拒绝请发「电脑停止 '+j.id+'」。')
  }
  return lines.join('\n')
}
export class Fleet{
  constructor(pc,getCore,send=postNode){
    this.pc=pc
    this.studio=pc.studio
    this.db=pc.db
    this.plugins=this.studio.plugins
    this.scope=pc.profile
    this.getCore=getCore
    this.send=send
    this.pending=new Map()
    this.frames=new Map()
    this.controls=new Map()
    this.live=new Map()
    this.runner=new Runner(this)
    this.db.exec('CREATE TABLE IF NOT EXISTS fleet_records(profile TEXT,kind TEXT,id TEXT,body TEXT,PRIMARY KEY(profile,kind,id))')
    this.db.exec('CREATE TABLE IF NOT EXISTS fleet_files(profile TEXT,id TEXT,sealed TEXT,PRIMARY KEY(profile,id))')
    this.identity=(this.get('config','identity')||this.put('config',{id:'identity',value:uid()})).value
    this.link=this.get('config','link')
    for(const j of this.open()){
      if(j.state==='offered')this.requeue(j)
      else if(j.state!=='queued')this.end(j,'uncertain','主控重启，请核对节点执行记录。')
    }
    this.timer=setInterval(()=>this.cycle().catch(()=>{this.problem='调度异常，请检查节点和存储。'}),1100).unref()
  }
  get active(){return !!(this.runner.job||this.working||this.open().some(j=>j.state!=='queued'))}
  atomic(write){
    this.db.exec('SAVEPOINT fleet_change')
    try{
      const result=write()
      this.db.exec('RELEASE fleet_change')
      return result
    }catch(e){this.db.exec('ROLLBACK TO fleet_change; RELEASE fleet_change');throw e}
  }
  rows(kind,limit=-1){
    return this.db.prepare('SELECT body FROM fleet_records WHERE profile=? AND kind=? ORDER BY rowid DESC LIMIT ?')
      .all(this.scope,kind,limit).map(row=>JSON.parse(row.body))
  }
  get(kind,id){
    if(!clean(id,160))return
    const row=this.db.prepare('SELECT body FROM fleet_records WHERE profile=? AND kind=? AND id=?').get(this.scope,kind,id)
    return row&&JSON.parse(row.body)
  }
  put(kind,row){
    this.db.prepare('INSERT INTO fleet_records VALUES(?,?,?,?) ON CONFLICT(profile,kind,id) DO UPDATE SET body=excluded.body')
      .run(this.scope,kind,row.id,JSON.stringify(row))
    return row
  }
  open(){
    return this.db.prepare("SELECT body FROM fleet_records WHERE profile=? AND kind='job' AND json_extract(body,'$.state') IN ('offered','queued','running','approval','receipt','review') ORDER BY rowid")
      .all(this.scope).map(r=>JSON.parse(r.body))
  }
  skill(key){
    const skill=this.get('skill',key?.split('@')[0])
    ensure(skill?.enabled&&keyOf(skill)===key,denied)
    return skill
  }
  route(skill){
    const {channel,binding,session}=skill.grant
    if(!channel)return
    ensure(this.plugins.binding(channel)===binding&&this.plugins.destination(channel)?.session===session,'渠道绑定已变化。')
    return {channel,binding,session}
  }
  authorized(j){
    try{
      const s=this.skill(j.key)
      return j.revision===s.revision&&(!j.route||same(j.route,this.route(s)))&&(!j.schedule||s.grant.schedule)
    }catch{return false}
  }
  node(id){
    return id==='local'?{id,name:'本机',kind:'local',expires:Number.MAX_SAFE_INTEGER}:this.get('node',id)
  }
  nodeList(){
    const run=this.open()
    return [this.node('local'),...this.rows('node')].map(({hash,...node})=>{
      const live=this.live.get(node.id)
      return {...node,stats:live?.stats,at:live?.at,online:!!live&&online({...node,...live},Date.now()),
        skills:live?.keys.map(key=>key.split('@')[0])||[],busy:run.find(j=>j.node===node.id)?.id}
    })
  }
  list(){
    const skills=this.rows('skill').map(s=>{
      const {spec,version}=current(s)
      return {id:s.id,name:spec.name,kind:spec.kind,version,hash:s.hash,enabled:s.enabled,uses:s.uses||0,target:s.grant?.target,
        grant:s.grant&&{local:s.grant.local,schedule:s.grant.schedule,peer:s.grant.peer,channel:s.grant.channel,moreInput:s.grant.moreInput}}
    })
    return {skills,examples:[...desktopSkills,{spec:pad,hash:sha(pad)}],home:this.identity,nodes:this.nodeList(),schedules:this.rows('schedule'),habits:recommendations(this.pc),
      jobs:this.rows('job',100).map(({input,output,lease,route,...j})=>j),results:this.rows('result',20).map(({id,at})=>({id,at})),
      channels:this.plugins.destinations(),problem:this.problem,linked:!!this.link,connected:!!this.link&&Date.now()-this.runner.last<18000,
      active:this.runner.job?.id,service:this.pc.service}
  }
  show(id){
    const j=this.get('job',id)
    ensure(j,denied)
    const {lease,route,input,...info}=j
    return {...info,channel:route?.channel,pending:this.pending.get(id),image:!!this.frames.get(id),inputHash:input?digest(input):undefined,
      delivery:j.notice?this.plugins.delivery(j.notice):undefined}
  }
  plan(options,route,schedule){
    const skill=this.get('skill',options.skill)
    ensure(skill?.enabled,denied)
    const {spec,hash}=current(skill)
    ensure(options.hash===hash,denied)
    const target=route?skill.grant.target:options.target||skill.grant.target
    const node=this.node(target)
    ensure(validTarget(target)&&(target==='auto'||node&&!node.revoked&&node.expires>Date.now()&&
      (target==='local'?skill.grant.local:node.allowed.includes(skill.id))),'目标设备未获准接收此技能。')
    if(route)ensure(same(route,this.route(skill)),denied)
    const dest=route||options.notify===true&&this.route(skill)||undefined
    if(options.notify)ensure(dest,'请先绑定通知渠道。')
    if(schedule)ensure(skill.grant.schedule,denied)
    let input=options.input||''
    if(options.file){
      ensure(!route&&!schedule&&!this.pc.service&&!input)
      const [f]=readMaterials(this.studio.tasks.config.workspace,[{path:options.file}])
      ensure(options.sha256===f.sha256,'文件已变化，请重新预览。')
      input=f.text
    }
    if(input)ensure(skill.grant.moreInput&&clean(input,12000)&&spec.kind!=='browser','未获准接收材料。')
    const at=Date.now()
    return {id:cap(),state:'queued',created:at,updated:at,key:keyOf(skill),revision:skill.revision,name:spec.name,kind:spec.kind,
      target,route:dest,input,calls:0,limit:spec.kind==='window'?spec.limit:spec.kind==='report'?1:0,attempts:0,schedule}
  }
  batch(items,route,schedule){
    ensure(Array.isArray(items)&&items.length>0&&items.length<=12&&!this.link,'节点模式下请从主控发起任务。')
    ensure(this.open().length+items.length<=80,'队列已满。')
    const group=cap()
    const jobs=items.map(item=>({...this.plan(item,route,schedule),group}))
    this.db.exec('SAVEPOINT fleet_batch')
    try{for(const j of jobs)this.put('job',j);this.db.exec('RELEASE fleet_batch')}
    catch(e){this.db.exec('ROLLBACK TO fleet_batch; RELEASE fleet_batch');throw e}
    return {group,ids:jobs.map(j=>j.id)}
  }
  clear(j){
    this.pending.delete(j.id)
    this.frames.delete(j.id)
    this.controls.delete(j.id)
  }
  end(j,state,reason,output){
    this.clear(j)
    j.state=state
    j.reason=reason
    j.updated=Date.now()
    if(output){j.output=output;j.sha256=digest(output)}
    this.put('job',j)
    if(j.node==='local'&&this.runner.job?.id===j.id)this.runner.halt(state)
    if(state==='completed'){
      const s=this.get('skill',j.key.split('@')[0])
      if(s&&s.revision===j.revision)this.put('skill',{...s,uses:(s.uses||0)+1})
    }
    this.notify(j)
  }
  requeue(j){
    this.clear(j)
    if(j.attempts>=4)return this.end(j,'failed','节点多次未领取。')
    j.excluded=j.node
    delete j.node
    delete j.lease
    this.put('job',{...j,state:'queued',updated:Date.now()})
  }
  cancel(j,state){
    ensure(j&&!finalStates.includes(j.state),denied)
    this.end(j,state,'已停止后续操作，请核对已派发的动作。')
  }
  decide(j,ticket){
    const p=this.pending.get(j.id)
    ensure(this.authorized(j)&&p&&p.ticket===ticket&&p.expires>Date.now()&&actions[j.state]&&!this.controls.has(j.id),denied)
    this.controls.set(j.id,{ticket,action:actions[j.state]})
    j.approved=Date.now()
    this.put('job',j)
    return {id:j.id,accepted:true}
  }
  assign(now){
    const jobs=this.open()
    const busy=new Set(jobs.map(j=>j.node))
    for(const j of jobs){
      if(!this.authorized(j)) {this.end(j,'cancelled',denied);continue}
      if(j.state!=='queued'){
        const late=now-j.last>20000
        if(late){
          if(j.state==='offered')this.requeue(j)
          else this.end(j,'uncertain','执行中断，请核对实际结果。')
        }else if(now-j.started>900000)this.end(j,'uncertain','超过执行时限。')
        continue
      }
      if(now-j.created>86400000){this.end(j,'failed','等待节点超时。');continue}
      const options=[]
      for(const [id,info] of this.live){
        const node=this.node(id)
        if(!node||!online({...node,...info},now)||busy.has(id)||info.busy||!info.keys.includes(j.key)||j.target!=='auto'&&j.target!==id)continue
        const score=(j.excluded===id?-500:0)+(node.kind==='vm'?5:0)+Math.min(info.stats.memory/1024,64)+Math.min(info.stats.cpus,32)-Math.min(info.stats.load,80)
        options.push({id,score})
      }
      options.sort((a,b)=>b.score-a.score)
      if(!options.length)continue
      const node=options[0].id
      busy.add(node)
      this.put('job',{...j,state:'offered',attempts:j.attempts+1,node,lease:uid(),last:now,started:now,updated:now})
    }
  }
  remote(credential,packet){
    ensure(typeof credential==='string'&&/^[a-f0-9]{16}\.[a-f0-9]{64}$/.test(credential))
    const node=this.get('node',credential.slice(0,16))
    ensure(node&&!node.revoked&&node.expires>Date.now()&&timingSafeEqual(Buffer.from(node.hash),Buffer.from(digest(credential))))
    ensure(packet?.instance!==this.identity&&clean(packet?.instance,50)&&(!node.instance||node.instance===packet.instance))
    ensure(Array.isArray(packet.keys)&&packet.keys.length<=128)
    const keys=packet.keys.filter(key=>typeof key==='string'&&node.allowed.includes(key.split('@')[0]))
    const reply=this.exchange(node.id,{...packet,keys})
    if(!node.instance)this.put('node',{...node,instance:packet.instance})
    return reply
  }
  exchange(id,packet,now=Date.now()){
    const {keys,stats,job}=packet
    ensure(packet.protocol===1&&Array.isArray(keys)&&keys.length<=128&&keys.every(k=>typeof k==='string'&&/^[a-z][a-z0-9_-]{1,39}@[a-f0-9]{64}$/.test(k)))
    ensure(n(stats.memory,1e9)&&n(stats.total,1e9)&&n(stats.cpus,65536)&&n(stats.load,1e6)&&clean(stats.platform,24))
    this.live.set(id,{at:now,keys,busy:!!job,stats:{memory:stats.memory,total:stats.total,cpus:stats.cpus,load:stats.load,platform:stats.platform}})
    const response={protocol:1}
    const j=this.open().find(r=>r.node===id)
    if(!job){
      if(j?.state==='offered'&&this.authorized(j)&&keys.includes(j.key))
        response.offer={id:j.id,lease:j.lease,key:j.key}
      return response
    }
    ensure(clean(job.lease,64))
    response.lease=job.lease
    const close={...response,close:true}
    if(!j||j.id!==job.id||j.lease!==job.lease||!this.authorized(j)||now-j.last>20000)return close
    if(job.state==='offered'){
      if(!keys.includes(j.key)||j.state!=='offered')return close
      this.put('job',{...j,state:'running',last:now,updated:now})
      const grant=this.skill(j.key).grant
      response.start={input:j.input,attachments:grant.attachments,screens:grant.screens}
      return response
    }
    ensure(j.state!=='offered'&&allowedState.includes(job.state)&&Number.isInteger(job.calls)&&job.calls>=j.calls&&job.calls<=j.limit)
    j.last=now
    j.calls=job.calls
    if(job.state!==j.state)j.updated=now
    j.state=job.state
    if(finalStates.includes(j.state)){
      if(j.state==='completed')ensure(clean(job.output,12000))
      if(j.state==='completed'&&job.attachment){
        ensure(this.skill(j.key).grant.attachments&&!this.pc.service)
        const file=checkAttachment(job.attachment)
        const sealed=this.plugins.vault.seal(file,this.scope+'-fleet-file-'+j.id)
        this.db.prepare('INSERT OR REPLACE INTO fleet_files VALUES(?,?,?)').run(this.scope,j.id,sealed)
        j.file={name:file.name,size:file.size,sha256:file.sha256}
      }
      this.end(j,j.state,j.state==='completed'?'节点已交付':'请检查执行节点。',j.state==='completed'?job.output:undefined)
      return close
    }
    if(windowStates.includes(j.state)){
      const p=job.pending
      ensure(j.kind==='window'&&clean(p?.ticket,64)&&/^[a-f0-9-]{36}$/.test(p.ticket)&&n(p.expires,now+150000)&&JSON.stringify(p).length<32000)
      const old=this.pending.get(j.id)
      if(old?.ticket!==p.ticket){
        this.clear(j)
        delete j.approved
        this.pending.set(j.id,structuredClone(p))
        this.notify(j)
      }else ensure(sha(old)===sha(p))
      if(job.frame&&this.skill(j.key).grant.screens){
        const {png,id:frameId}=job.frame
        ensure(typeof png==='string'&&png.length<5600000&&png.startsWith('iVBORw0KGgo')&&clean(frameId,64))
        const bytes=Buffer.from(png,'base64')
        ensure(bytes.toString('base64')===png&&digest(bytes)===p.frame)
        this.frames.set(j.id,{id:frameId,png})
        response.frame=frameId
      }
      if(p.expires<=now){this.end(j,'paused','审批已过期。');return close}
      response.control=this.controls.get(j.id)
    }else this.clear(j)
    this.put('job',j)
    return response
  }
  attachment(id){
    const row=this.db.prepare('SELECT sealed FROM fleet_files WHERE profile=? AND id=?').get(this.scope,id)
    const j=this.get('job',id)
    ensure(row&&j?.state==='completed'&&j.file)
    const file=checkAttachment(this.plugins.vault.open(row.sealed,this.scope+'-fleet-file-'+id))
    ensure(file.sha256===j.file.sha256)
    return file
  }
  mayDeliver(binding,dispatch){
    const j=this.get('job',dispatch.split('-')[1])
    if(!j||j.route?.binding!==binding||j.notice!==dispatch||!this.authorized(j))return false
    if(!windowStates.includes(j.state))return finalStates.includes(j.state)
    const p=this.pending.get(j.id)
    return !!p&&p.expires>Date.now()&&!this.controls.has(j.id)
  }
  notify(j){
    if(!j.route||!this.authorized(j))return
    const p=this.pending.get(j.id)
    const s=this.skill(j.key)
    const body=status(j,s.grant.returnText?p:null)+(j.output&&s.grant.returnText?'\n'+j.output:'')
    const dispatch='fleet-'+j.id+'-'+uid()
    if(this.plugins.push(j.route.binding,dispatch,body)){
      j.notice=dispatch
      this.put('job',j)
    }
  }
  localPrompt(text){
    const [op,id,...extra]=text.trim().split(/\s+/)
    if(!['电脑技能','电脑执行','电脑进度','电脑暂停','电脑停止'].includes(op))return
    if(op==='电脑技能')return this.rows('skill').filter(s=>s.enabled).map(s=>s.id+' · '+current(s).spec.name).join('\n')||'尚未启用电脑技能。'
    ensure(id&&!extra.length,'请指定一个技能或任务编号。')
    if(op==='电脑执行'){
      const s=this.get('skill',id)
      ensure(s?.enabled,denied)
      const {ids}=this.batch([{skill:id,hash:s.hash}])
      return '电脑任务已排队。查询请发「电脑进度 '+ids[0]+'」。'
    }
    const job=this.get('job',id)
    ensure(job,denied)
    if(op==='电脑进度')return title(job)+(job.output?'\n'+job.output:'\n请在电脑调度中核对任务。')
    this.cancel(job,op==='电脑暂停'?'paused':'cancelled')
    return '已停止后续派发，执行中的操作请核对实际结果。'
  }
  async chat(binding,session,text,run){
    const parts=text.trim().split(/\s+/)
    const [op,id,arg]=parts
    if(!['电脑技能','电脑执行','电脑进度','电脑批准','电脑停止','电脑暂停','电脑截图','电脑文件'].includes(op))return
    const route={binding:binding.id,channel:binding.channel,session}
    const own=s=>s?.enabled&&s.grant.channel&&same(route,this.route(s))
    try{
      if(op==='电脑技能')return this.rows('skill').filter(own).map(s=>s.id+' · '+current(s).spec.name).join('\n')||'当前私聊没有获授权的电脑技能。'
      if(op==='电脑执行'){
        ensure(parts.length===2)
        const skill=this.get('skill',id)
        ensure(own(skill))
        const receipt=this.get('inbox',run)
        if(receipt)return receipt.response
        ensure(clean(run,160))
        return this.atomic(()=>{
          const submitted=this.batch([{skill:id,hash:skill.hash}],route)
          const response='电脑任务已排队。查询请发「电脑进度 '+submitted.ids[0]+'」。'
          this.put('inbox',{id:run,response})
          return response
        })
      }
      const j=this.get('job',id)
      ensure(j&&same(route,j.route)&&own(this.skill(j.key))&&this.authorized(j))
      const grant=this.skill(j.key).grant
      if(op==='电脑进度')return status(j,grant.returnText?this.pending.get(id):null)
      if(op==='电脑批准'){
        ensure(grant.returnText&&parts.length===3)
        this.decide(j,arg)
        return '本次审批已提交。'
      }
      if(op==='电脑停止'||op==='电脑暂停'){
        this.cancel(j,op==='电脑暂停'?'paused':'cancelled')
        return '已停止后续派发，执行中的操作请核对实际结果。'
      }
      const image=op==='电脑截图'
      const p=this.pending.get(id)
      ensure(image?grant.screens&&p?.expires>Date.now()&&p.ticket===arg:grant.returnText&&j.state==='completed'&&j.output)
      if(!image&&binding.channel!=='feishu')return j.output
      if(binding.channel!=='feishu')return '截图只在已授权的飞书私聊或主人控制台查看。'
      const file=!image&&j.file?this.attachment(j.id):null
      const data=image?this.frames.get(id)?.png:file?.data||Buffer.from(j.output).toString('base64')
      ensure(data&&this.plugins.binding('feishu')===binding.id)
      const dest=this.plugins.destination('feishu')
      ensure(dest?.session===session)
      const receipt=await this.plugins.workers.get('feishu').request('office',{action:image?'send_image':'send_file',
        data,name:file?.name||'result-'+id+(image?'.png':'.txt'),deliveryId:sha([binding.id,run]).slice(0,32),conversationId:JSON.parse(dest.payload).conversationId})
      ensure(receipt)
      return '已回传。'
    }catch{return '未能确认操作。请检查任务编号、私聊绑定、权限与有效期，避免重复执行。'}
  }
  async schedules(core,now){
    for(const schedule of this.rows('schedule')){
      if(!schedule.enabled||schedule.next>now)continue
      try{
        const next=await nextCron(core,schedule.cron,schedule.zone,now)
        const fresh=this.get('schedule',schedule.id)
        if(this.closed||!fresh?.enabled||fresh.next!==schedule.next)continue
        const s=this.skill(schedule.key)
        ensure(s.revision===schedule.revision&&s.grant.schedule)
        const overlap=this.open().some(j=>j.schedule===schedule.id)
        this.db.exec('SAVEPOINT fleet_due')
        try{
          if(!overlap)this.batch([{skill:s.id,hash:s.hash,target:schedule.target,notify:schedule.notify}],null,schedule.id)
          this.put('schedule',{...schedule,next,last:now,reason:overlap?'上一轮未结束，已跳过':''})
          this.db.exec('RELEASE fleet_due')
        }catch(e){this.db.exec('ROLLBACK TO fleet_due; RELEASE fleet_due');throw e}
      }catch{if(!this.closed)this.put('schedule',{...schedule,enabled:false,reason:'请重新确认技能、渠道和时区。'})}
    }
  }
  async cycle(){
    if(this.working||this.closed)return
    const core=this.getCore()
    if(!core)return
    this.working=true
    try{
      const runner=this.runner
      const now=Date.now()
      const link=this.link
      if(link){
        const secret=this.plugins.vault.open(link.secret,'fleet-'+this.scope)
        const response=await this.send(secret,runner.packet(true))
        if(this.closed||link!==this.link)return
        await runner.receive(core,response,true)
      }else{
        await this.schedules(core,now)
        if(this.closed||this.link)return
        this.assign(now)
        const reply=this.exchange('local',runner.packet(false))
        await runner.receive(core,reply,false)
      }
      this.problem=undefined
    }catch(e){
      this.problem=this.link?'无法联系主控，请检查证书、节点授权和网络。':'调度暂停，请核对任务和授权。'
      if(e.denied||Date.now()-this.runner.last>=17000)this.runner.halt()
    }finally{this.working=false}
  }
  async close(){
    this.closed=true
    clearInterval(this.timer)
    this.runner.halt()
    await this.runner.task?.catch(()=>{})
    while(this.working)await new Promise(resolve=>setTimeout(resolve,30))
  }
  async command(core,action,id,o={},remote=false){
    if(remote)ensure(['list','show','frame','attachment','decide','pause','cancel','group'].includes(action),'请在本机设置技能和设备。')
    if(action==='list'){
      const info=this.list()
      if(remote)return {jobs:info.jobs,nodes:info.nodes,remote:true}
      return info
    }
    if(action==='show')return this.show(id)
    if(action==='group'){
      const jobs=this.db.prepare("SELECT body FROM fleet_records WHERE profile=? AND kind='job' AND json_extract(body,'$.group')=? ORDER BY rowid")
        .all(this.scope,id).map(r=>JSON.parse(r.body))
      ensure(jobs.length>0)
      return {id,completed:jobs.every(j=>j.state==='completed'),results:jobs.map(j=>({id:j.id,node:j.node,name:j.name,
        state:j.state,output:j.output,sha256:j.sha256})),calls:jobs.reduce((n,j)=>n+j.calls,0)}
    }
    if(action==='result'){
      const r=this.get('result',id)
      ensure(r)
      return r
    }
    if(action==='attachment')return this.attachment(id)
    if(action==='frame'){
      const p=this.pending.get(id)
      ensure(p&&p.ticket===o.ticket&&p.expires>Date.now()&&this.frames.has(id),denied)
      return this.frames.get(id)
    }
    if(action==='models')return this.pc.models()
    if(action==='material'){
      ensure(!this.pc.service)
      return readMaterials(this.studio.tasks.config.workspace,[{path:o.file}])[0]
    }
    if(action==='learn'){
      const skill=learn(this.pc,id,o.skill,o.name)
      return {spec:skill,hash:sha(skill)}
    }
    if(action==='history'){
      const s=this.get('skill',id)
      ensure(s)
      return s
    }
    if(action==='export'){
      const s=this.get('skill',id)
      ensure(s)
      const row=o.hash?s.history.find(h=>h.hash===o.hash):current(s)
      ensure(row)
      return {spec:row.spec,hash:row.hash}
    }
    ensure(o.confirm===true,'请确认本次操作。')
    if(action==='save'||action==='import'){
      const next=saveVersion(this.get('skill',o.spec?.id),o.spec,action==='import'?'import':'local')
      if(action==='import'||o.hash)ensure(next.hash===o.hash,'技能内容校验失败。')
      this.replace(next)
      return current(next)
    }
    if(['enable','disable','rollback'].includes(action)){
      const skill=this.get('skill',id)
      ensure(skill&&skill.hash===o.hash,denied)
      if(action==='enable'){
        const next=allowSkill(this.studio,skill,o)
        if(next.grant.virtual)ensure(!this.pc.service&&this.pc.runtime.info().virtualAvailable,
          '请在支持 Xvfb 专用桌面的 Linux 节点授权。主控可选择仅分配到其他节点。')
        const {spec}=current(skill)
        const target=next.grant.target
        const node=this.node(target)
        ensure(validTarget(target)&&(target==='auto'||node&&!node.revoked&&node.expires>Date.now()&&
          (target==='local'?next.grant.local:node.allowed.includes(skill.id))),'请选择已授权设备，或自动分配。')
        if(this.pc.service)ensure(!next.grant.attachments&&(!next.grant.local||spec.kind==='window'),'系统服务仅支持用户桌面桥接。')
        if(next.grant.file)readMaterials(this.studio.tasks.config.workspace,[{path:next.grant.file}])
        if(next.grant.model){
          const m=next.grant.model
          ensure((await this.pc.models()).some(p=>p.model===m.model&&p.providerId===m.providerId),'模型不可用。')
          ensure(sha(this.get('skill',id))===sha(skill),denied)
        }
        this.replace(next)
      }else{
        if(action==='rollback'){
          ensure(skill.history.some(h=>h.hash===o.version),denied)
          skill.hash=o.version
        }
        delete skill.grant
        delete skill.revision
        this.replace({...skill,enabled:false})
      }
      return {id,enabled:action==='enable'}
    }
    if(action==='run')return this.batch(o.items||[o])
    if(action==='decide')return this.decide(this.get('job',id),o.ticket)
    if(action==='pause'||action==='cancel'){
      this.cancel(this.get('job',id),action==='pause'?'paused':'cancelled')
      return {id}
    }
    if(action==='retry'){
      const j=this.get('job',id)
      ensure(j&&!j.retried&&['uncertain','paused','failed'].includes(j.state)&&o.checked===true&&this.authorized(j),denied)
      return this.atomic(()=>{
        const result=this.batch([{skill:j.key.split('@')[0],hash:j.key.split('@')[1],target:o.target||j.target,
          input:j.input,notify:!!j.route}])
        this.put('job',{...j,retried:result.ids[0]})
        return result
      })
    }
    if(action==='write'){
      const j=this.get('job',id)
      ensure(!this.pc.service&&j?.state==='completed'&&j.sha256===o.sha256&&/\.(txt|md)$/i.test(o.path))
      return prepareFile(this.studio.tasks.config.workspace,'work_create',{path:o.path,content:j.output}).run(new AbortController().signal)
    }
    if(action==='schedule'){
      const s=this.get('skill',o.skill)
      ensure(!this.link&&s?.enabled&&s.grant.schedule&&s.hash===o.hash&&clean(o.cron,128))
      const zone=o.zone||localZone()
      const next=await nextCron(core,o.cron,zone,Date.now())
      const j=this.plan(o,null,true)
      ensure(j.revision===s.revision&&!j.input&&this.rows('schedule').length<128,denied)
      return this.put('schedule',{id:cap(),key:j.key,revision:j.revision,cron:o.cron,zone,next,enabled:true,target:j.target,notify:!!j.route})
    }
    if(action==='unschedule'){
      ensure(this.get('schedule',id))
      this.db.prepare("DELETE FROM fleet_records WHERE kind='schedule' AND profile=? AND id=?").run(this.scope,id)
      return {id}
    }
    if(action==='grant'){
      ensure(!this.link&&clean(o.name,48)&&['pc','vm'].includes(o.kind)&&Number.isInteger(o.days)&&o.days>=1&&o.days<=180)
      ensure(Array.isArray(o.skills)&&o.skills.length>0&&o.skills.length<=128&&o.skills.every(validId),'请明确设备可接收的技能编号。')
      ensure(this.rows('node').filter(n=>!n.revoked&&n.expires>Date.now()).length<64,'已达设备授权上限。')
      const id=cap(),credential=id+'.'+randomBytes(32).toString('hex')
      const expires=Date.now()+o.days*86400000
      this.put('node',{id,name:o.name,kind:o.kind,allowed:[...new Set(o.skills)],expires,hash:digest(credential)})
      return {id,credential,expires}
    }
    if(action==='revoke'){
      const node=this.get('node',id)
      ensure(node)
      this.put('node',{...node,revoked:true})
      this.live.delete(id)
      for(const j of this.open().filter(j=>j.node===id)){
        if(j.state==='offered'&&j.target==='auto')this.requeue(j)
        else this.end(j,j.state==='offered'?'cancelled':'uncertain','已撤销节点，请核对已开始的操作。')
      }
      return {id}
    }
    if(action==='join'){
      ensure(!this.link&&!this.open().length&&!this.runner.job&&!this.rows('schedule').some(s=>s.enabled)&&
        !this.rows('node').some(n=>!n.revoked&&n.expires>Date.now()),busy)
      ensure(clean(o.url,480)&&/^https:\/\/[^/?#@]+\/?$/.test(o.url)&&/^[a-f0-9]{16}\.[a-f0-9]{64}$/.test(o.credential))
      ensure(!o.ca||clean(o.ca,20000)&&o.ca.startsWith('-----BEGIN CERTIFICATE-----')&&!o.ca.includes('PRIVATE KEY'))
      const info={url:new URL(o.url).origin,credential:o.credential,ca:o.ca}
      const secret=this.plugins.vault.seal(info,'fleet-'+this.scope)
      this.link=this.put('config',{id:'link',secret})
      this.live.clear()
      this.runner.last=0
      return {linked:true}
    }
    if(action==='leave'){
      ensure(this.link)
      this.runner.halt()
      this.runner.job=null
      this.db.prepare("DELETE FROM fleet_records WHERE kind='config' AND id='link' AND profile=?").run(this.scope)
      this.link=null
      return {linked:false}
    }
    throw Error('未知调度命令。')
  }
  replace(skill){
    this.put('skill',skill)
    if(this.runner.job?.key.split('@')[0]===skill.id)this.runner.halt()
    for(const j of this.open())if(j.key.split('@')[0]===skill.id)this.end(j,'cancelled','技能授权已变更。')
    for(const s of this.rows('schedule'))if(s.key.split('@')[0]===skill.id)this.put('schedule',{...s,enabled:false,reason:'技能授权已变更。'})
  }
}
