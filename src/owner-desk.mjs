// SPDX-License-Identifier: MIT
// Local owner control plane. Cards never become conversational input.
import {createHash,randomUUID} from 'node:crypto'
import {ensure,prepareFile} from './work-files.mjs'
import {pathKey} from './workflows.mjs'
import {ownerReply,approvalMessage} from './owner-reply.mjs'

const fileTool=t=>t==='work_create'||t==='work_replace'
const stale='审批不存在、已处理、已过期或与当前会话不符。'
const hash=v=>createHash('sha256').update(JSON.stringify(v)).digest('hex')
const plain=s=>typeof s==='string'&&s.length<=32&&!/[\p{C}<>]/u.test(s)
const okForDm=v=>fileTool(v.tool)&&/\.(?:md|txt)$/i.test(v.details.path)&&
  !/(?:password|credential|private.key|passphrase|secret|token|api.key|bearer|sk-[a-z0-9]{12}|密钥|密码|验证码|口令)/iu.test(JSON.stringify(v.details))
const title={work_create:'新建文件',work_replace:'修改文件',work_extension:'扩展操作',work_command:'运行命令',work_search:'联网检索',work_browser:'访问网页',work_check:'校验文件'}
const status={pending:'等待审批',approved:'已批准，待核对执行结果',cancelled:'已取消',expired:'审批已过期',deferred:'待重新核对',denied:'已拒绝',verified:'已验证',completed:'已执行',uncertain:'结果待核对',failed:'未通过',interrupted:'已中断',replaced:'已重新申请'}
const active="('pending','deferred')"
export class OwnerDesk {
  constructor(work,label='默认'){
    this.boot=randomUUID()
    this.work=work
    this.tasks=work.tasks
    this.db=work.db
    this.plugins=work.plugins
    this.label=label
    this.scope=this.tasks.profile
    this.db.exec(`
      CREATE TABLE IF NOT EXISTS owner_profile(scope TEXT PRIMARY KEY,nickname TEXT,mode TEXT,channel TEXT,binding TEXT,dm TEXT);
      CREATE TABLE IF NOT EXISTS owner_review(id TEXT PRIMARY KEY,scope TEXT,session TEXT,run TEXT,tool TEXT,
        state TEXT,created INTEGER,expires INTEGER,view TEXT,digest TEXT,via TEXT,dispatch TEXT,route TEXT,updated INTEGER);
      CREATE INDEX IF NOT EXISTS review_state ON owner_review(scope,state,updated);
      CREATE INDEX IF NOT EXISTS review_runs ON owner_review(run);
      CREATE TABLE IF NOT EXISTS owner_events(seq INTEGER PRIMARY KEY,scope TEXT,id TEXT,at INTEGER,kind TEXT,via TEXT);
      CREATE INDEX IF NOT EXISTS review_trace ON owner_events(scope,id);
      CREATE TABLE IF NOT EXISTS owner_feed(scope TEXT,id TEXT PRIMARY KEY,at INTEGER,body TEXT,seen INTEGER DEFAULT 0);
      CREATE TABLE IF NOT EXISTS owner_notice(scope TEXT,dispatch TEXT PRIMARY KEY,binding TEXT,dm TEXT,expires INTEGER);
    `)
    // Nothing from a previous process can authorize an effect. Only a
    // never-started file operation can be staged again, with a fresh review challenge.
    for(const row of this.all("SELECT * FROM owner_review WHERE scope=? AND state IN ('pending','approved')")){
      const state=row.state==='approved'?'uncertain':row.expires<=Date.now()?'expired':
        fileTool(row.tool)&&!JSON.parse(row.view).expert?'deferred':'interrupted'
      this.transition(row,state,'restart')
      this.recordStep(row,state)
    }
    this.db.prepare("DELETE FROM owner_notice WHERE expires<=?").run(Date.now())
    this.expire()
  }
  all(sql,...args){return this.db.prepare(sql).all(this.scope,...args)}
  get(sql,...args){return this.db.prepare(sql).get(this.scope,...args)}
  row(id){return this.get('SELECT * FROM owner_review WHERE scope=? AND id=?',id)}
  audit(id,kind,via){
    this.db.prepare('INSERT INTO owner_events(scope,id,at,kind,via) VALUES(?,?,?,?,?)').run(this.scope,id,Date.now(),kind,via)
  }
  transition(row,state,via){
    const now=Date.now()
    const expires=state==='deferred'?now+86400000:row.expires
    this.db.exec('BEGIN IMMEDIATE')
    try{
      ensure(this.db.prepare('UPDATE owner_review SET state=?,updated=?,expires=?,via=? WHERE scope=? AND id=? AND state=?')
        .run(state,now,expires,via,this.scope,row.id,row.state).changes===1,stale)
      this.db.prepare('DELETE FROM owner_notice WHERE scope=? AND dispatch=?').run(this.scope,'owner-alert-'+row.id)
      this.audit(row.id,state,via)
      this.db.exec('COMMIT')
    }catch(e){this.db.exec('ROLLBACK');throw e}
    if(state!=='approved'&&status[state]&&via!=='restart'){
      const text='审批 '+row.id.slice(0,8)+' · '+(title[row.tool]||'工具操作')+' · '+status[state]
      if(row.route)this.notice(text,JSON.parse(row.route))
      else if(['verified','completed','uncertain','failed'].includes(state))this.notice(text)
    }
  }
  expire(){
    for(const row of this.all("SELECT * FROM owner_review WHERE scope=? AND state='deferred' AND expires<=?",Date.now()))
      {this.transition(row,'expired','clock');this.recordStep(row,'expired')}
  }
  destinations(){
    const channels=(this.plugins.destinations?.()||[]).filter(([id])=>!this.plugins.canNotify||this.plugins.canNotify(id))
    if(this.tasks.binding&&this.tasks.channel?.()?.snapshot().verified)channels.push(['telegram','Telegram'])
    return channels
  }
  dest(channel){
    if(channel==='telegram'){
      const tg=this.tasks.channel?.()
      if(this.tasks.binding&&tg?.snapshot().verified)return {binding:this.tasks.binding,dm:'telegram',push:(id,text)=>{tg.push(this.tasks.binding,id,text);return true}}
      return
    }
    if(this.plugins.canNotify&&!this.plugins.canNotify(channel))return
    const dest=this.plugins.destination?.(channel)
    if(!dest?.session||this.plugins.binding(channel)!==dest.binding)return
    return {binding:dest.binding,dm:dest.session,push:(id,text)=>this.plugins.push(dest.binding,id,text)}
  }
  profile(){
    // One profile per data directory. A route change must not implicitly
    // opt a new binding into automatic delivery.
    return this.db.prepare('SELECT * FROM owner_profile WHERE scope=?').get('instance')||{nickname:'',mode:'local',channel:''}
  }
  identity(){
    const p=this.profile()
    const account=this.tasks.accountName
    const names=this.tasks.personal?.names()
    return {instance:this.label,agent:names?.agent||this.label,owner:names?.owner||p.nickname||account||'本机主人',nickname:this.tasks.personal?.alias('主人称呼')||p.nickname,mode:p.mode,channel:p.channel,
      login:this.tasks.loginNeeded===true,offline:this.tasks.accountOffline===true,targets:this.destinations(),
      linked:p.mode==='local'||this.matches(p)}
  }
  who(text){
    const s=text.trim().replace(/^(?:请问|请告诉我|告诉我|那|所以|那么)[，, ]*/u,'').replace(/(?:呢|啊|呀|嘛)(?=[?？!！。]*$)/u,'').replace(/[?？!！。.,，\s]+/gu,'')
    if(/^(?:有哪些待审批|有待审批吗|查看待审批|待我确认|有哪些要我确认|有需要我确认的事吗)$/u.test(s)){
      const {pending}=this.list()
      return pending.length?'「'+this.label+'」有 '+pending.length+' 项待确认。请在主会话或桌宠里核对详情，或通过已转交的主人私聊逐项回复。':'「'+this.label+'」目前没有待确认的操作。'
    }
    if(!/^(?:你(?:有|知道|明白|懂)(?:没有)?[「“"]?主人[」”"]?(?:的|这个)?概念吗|你有没有主人|你有主人吗|我的身份是什么|你知道我是谁吗|你叫什么名字|你叫什么|你记得我叫什么吗|你还记得我是谁吗|我叫什么名字|我叫什么|怎么称呼我|我是不是你的主人|你的主人(?:是谁|叫什么|叫什么名字|是哪个)|谁是你(?:的)?主人|我是谁|我是你的主人吗|你认识你的主人吗|你知道(?:谁是你的主人|你的主人是谁)吗|你是谁|查看主人|主人是谁|whoisyour(?:owner|master))$/iu.test(s))return
    const {instance,agent,owner,mode,channel,linked}=this.identity()
    return (s.includes('概念')?'有，主人就是负责这个实例、可以确认操作的人。':'')+'我是 OpenCoT 智能体「'+agent+'」'+(agent===instance?'':'（实例「'+instance+'」）')+'。你是这个实例的主人'+(owner==='本机主人'?'。你可以告诉我希望怎么称呼你。':'，我称呼你为「'+owner+'」。')+
      '需要确认的操作会出现在主会话和桌宠里。'+(mode==='local'?'':linked?'首选主人私聊为 '+channel+'。':'原来的主人渠道不可用，请在本机重新选择。')
  }
  matches(p){
    const d=this.dest(p.channel)
    return !!d&&d.binding===p.binding&&d.dm===p.dm
  }
  configure({nickname,channel,mode,confirm}){
    ensure(confirm===true&&plain(nickname)&&['local','notice','files'].includes(mode),'请核对主人称呼和提醒范围。')
    const remote=mode!=='local'
    const d=remote&&this.dest(channel)
    ensure(!remote||d&&this.destinations().some(([id])=>id===channel),'请先绑定并通过主人私聊发送一条消息。')
    const unchangedAlias=nickname.trim()&&this.tasks.personal?.alias('主人称呼')===nickname.trim()
    this.db.prepare('INSERT OR REPLACE INTO owner_profile VALUES(?,?,?,?,?,?)').run('instance',unchangedAlias?this.profile().nickname:nickname.trim(),mode,remote?channel:'',d?.binding||'',d?.dm||'')
    this.audit('profile',mode,remote?channel:'local')
    this.tasks.personal?.profileChanged(nickname.trim())
    this.db.exec('DELETE FROM owner_notice')
    // Reconfiguration revokes outstanding forwards and queued notices.
    for(const r of this.all("SELECT * FROM owner_review WHERE scope=? AND state='pending' AND route IS NOT NULL")){
      this.db.prepare('UPDATE owner_review SET route=NULL,dispatch=NULL WHERE id=?').run(r.id)
      const p=this.work.live.get(r.session)?.pending
      if(p?.view.id===r.id){delete p.forward;delete p.view.forwarded}
      this.audit(r.id,'revoked','settings')
    }
    return this.identity()
  }
  memoryPending(){
    const body='记忆中心有新的待确认内容，请在本机查看来源后决定是否记住。'
    if(!this.get('SELECT 1 FROM owner_feed WHERE scope=? AND body=? AND seen=0',body))
      this.db.prepare('INSERT INTO owner_feed(scope,id,at,body) VALUES(?,?,?,?)').run(this.scope,randomUUID(),Date.now(),body)
  }
  system(text){
    const id=randomUUID()
    this.db.prepare('INSERT INTO owner_feed(scope,id,at,body) VALUES(?,?,?,?)').run(this.scope,id,Date.now(),text)
    this.notice(text,undefined,id)
  }
  read(id){
    this.db.prepare('DELETE FROM owner_notice WHERE scope=? AND dispatch=? AND EXISTS(SELECT 1 FROM owner_feed WHERE id=?)').run(this.scope,'owner-alert-'+id,id)
    ensure(this.db.prepare('UPDATE owner_feed SET seen=1 WHERE scope=? AND id=?').run(this.scope,id).changes)
    return {ok:true}
  }
  account(){
    if(this.tasks.accountOffline)return
    const required=this.tasks.loginNeeded
    const text='模型授权需要更新，请在本机「账号与模型」重新登录 OpenCoT ID。'
    if(required&&!this.get('SELECT 1 FROM owner_feed WHERE scope=? AND body=? AND seen=0',text))this.system(text)
    if(!required)for(const row of this.all('SELECT id FROM owner_feed WHERE scope=? AND body=? AND seen=0',text))this.read(row.id)
  }
  notice(text,source,id=randomUUID()){
    try{
      const p=this.profile()
      if(p.mode==='local'||!this.matches(p)||source&&(p.binding!==source.binding||p.dm!==source.dm))return
      const dispatch='owner-alert-'+id
      this.db.prepare('INSERT INTO owner_notice VALUES(?,?,?,?,?)').run(this.scope,dispatch,p.binding,p.dm,Date.now()+3600000)
      this.dest(p.channel).push(dispatch,'OpenCoT · '+this.label+'\n'+text)
    }catch{/* Main stays available independently of external delivery. */}
  }
  policy(dispatch,binding){
    if(dispatch.startsWith('owner-alert-')){
      const row=this.get('SELECT * FROM owner_notice WHERE scope=? AND dispatch=?',dispatch)
      const p=this.profile()
      return row&&row.binding===binding&&row.binding===p.binding&&row.dm===p.dm&&row.expires>Date.now()&&this.matches(p)
    }
    const r=this.get("SELECT * FROM owner_review WHERE scope=? AND dispatch=? AND state='pending'",dispatch)
    const route=r?.route&&JSON.parse(r.route)
    return !!(route&&r.expires>Date.now()&&route.binding===binding&&this.matches(route)&&this.work.live.get(r.session)?.pending?.view.id===r.id)
  }
  register(v){
    const body=JSON.stringify(v)
    this.db.prepare("INSERT INTO owner_review VALUES(?,?,?,?,?,'pending',?,?,?,?,?,NULL,NULL,?)")
      .run(v.id,this.scope,v.session,v.runId,v.tool,Date.now(),v.expires,body,hash(v),'local',Date.now())
    this.audit(v.id,'pending','local')
  }
  announce(p){
    const cfg=this.profile()
    if(cfg.mode==='local')return
    if(!this.matches(cfg)){this.audit(p.view.id,'unavailable','main');return}
    if(cfg.mode==='files'&&okForDm(p.view)){
      try{return this.forward(p,cfg.channel,true)}catch{this.audit(p.view.id,'fallback','main')}
    }
    this.notice('有一项操作需要你在本机核对，请查看主会话或桌宠。',undefined,p.view.id)
  }
  forward(p,channel,automatic=false){
    ensure(p&&!p.forward&&Date.now()<p.view.expires&&p.view.destinations.some(([k])=>k===channel),stale)
    const dest=this.dest(channel)
    ensure(dest,'主人私聊不可用。')
    const code=randomUUID(),dispatch='approval-'+randomUUID()
    const body=approvalMessage(this.label,p.view,code)
    ensure(body.length<=1200,'内容过长，请在本机审批。')
    const route={channel,binding:dest.binding,dm:dest.dm,automatic}
    const r=this.row(p.view.id)
    ensure(r?.state==='pending'&&hash(p.view)===r.digest,stale)
    this.db.prepare('UPDATE owner_review SET route=?,dispatch=? WHERE id=?').run(JSON.stringify(route),dispatch,p.view.id)
    try{ensure(dest.push(dispatch,body)!==false,'主人私聊暂时无法投递。')}
    catch(e){this.db.prepare('UPDATE owner_review SET route=NULL,dispatch=NULL WHERE id=?').run(p.view.id);throw e}
    p.forward={...route,code,dispatch}
    p.view.forwarded=channel
    this.audit(p.view.id,'forward',channel)
    return {queued:true}
  }
  delivery(route){
    if(route.channel==='telegram')return this.tasks.channel?.()?.delivery(route.dispatch)
    return this.plugins.delivery(route.dispatch)
  }
  answer(binding,session,text,replyTo){
    const parsed=ownerReply(text,replyTo)
    if(!parsed)return
    for(const t of this.work.live.values()){
      const p=t.pending,r=p?.forward
      if(!r||t.stop||binding!==r.binding||session!==r.dm||!this.policy(r.dispatch,binding)||this.delivery(r)!=='sent')continue
      const receipt=!replyTo?undefined:r.channel==='telegram'?this.tasks.channel()?.receipt(r.dispatch):this.plugins.receipt(r.dispatch)
      if(parsed.code?parsed.code!==r.code:!receipt||String(receipt)!==parsed.receipt)continue
      if(replyTo&&String(receipt)!==String(replyTo))continue
      const result=p.resolve(parsed.decision==='approve'?'approved':'denied',r.channel)
      return result==='approved'?'已批准本次操作。':result==='denied'?'已拒绝本次操作。':'审批已过期。'
    }
    return '审批未转交到此私聊、已结束或已过期。'
  }
  settle(id,state,via){
    const row=this.row(id)
    ensure(row?.state==='pending',stale)
    this.transition(row,state,via)
  }
  finish(id,state){
    if(!id)return
    const row=this.row(id)
    if(row?.state==='approved')this.transition(row,state==='cancelled'?'uncertain':state,row.via)
  }
  recordStep(row,state,result){
    const saved=this.get('SELECT events FROM work_log WHERE profile=? AND session=? AND id=?',row.session,row.run)
    if(!saved)return
    const events=JSON.parse(saved.events)
    const event=events.find(e=>e.approval===row.id)
    if(!event)return
    Object.assign(event,{status:state,finished:Date.now(),...result})
    this.db.prepare('UPDATE work_log SET events=?,state=? WHERE profile=? AND id=?').run(JSON.stringify(events),
      state==='verified'?'step_verified':state,this.scope,row.run)
  }
  list(){
    this.expire()
    const rows=this.all("SELECT id,session,run,state,expires,tool FROM owner_review WHERE scope=? AND state IN "+active+" ORDER BY state='pending' DESC,created DESC LIMIT 60")
    const pending=rows.map(r=>{
      const p=this.work.live.get(r.session)?.pending
      const route=p?.view.id===r.id&&p.forward
      return {id:r.id,taskId:r.run,session:r.session,state:r.state,expires:r.expires,title:title[r.tool]||'工具操作',
        channel:route?.channel||'',delivery:route?(this.matches(route)?this.delivery(route):'revoked'):'',recoverable:fileTool(r.tool)}
    })
    const recent=this.all('SELECT id,run,session,state,tool,updated,via FROM owner_review WHERE scope=? AND state NOT IN '+active+' ORDER BY updated DESC LIMIT 25')
      .map(r=>({...r,title:title[r.tool]||'工具操作',result:status[r.state]||r.state}))
    const messages=this.all('SELECT id,at,body FROM owner_feed WHERE scope=? AND seen=0 ORDER BY at DESC LIMIT 10')
    // Retain links to tasks interrupted in pre-v0.9.43 builds without
    // creating an approvable request from historical logs.
    const interrupted=this.all("SELECT id,session FROM work_log w WHERE profile=? AND state='interrupted' AND NOT EXISTS (SELECT 1 FROM owner_review r WHERE r.run=w.id) ORDER BY started DESC LIMIT 5")
    return {...this.identity(),pending,recent,messages,interrupted}
  }
  inspect(id,session){
    const row=this.row(id)
    ensure(row&&row.session===session,stale)
    const view=JSON.parse(row.view)
    ensure(hash(view)===row.digest,stale)
    const events=this.all('SELECT at,kind,via FROM owner_events WHERE scope=? AND id=? ORDER BY seq',id)
    return {...view,challenge:row.state==='deferred'?hash([this.boot,id,row.updated]):undefined,expires:row.expires,state:row.state,events,recoverable:fileTool(row.tool)}
  }
  // Detached file steps are resumed only after fresh local review. The old
  // tool invocation, model and any following steps are never replayed.
  async resume(session,id,action,via,challenge){
    const v=this.inspect(id,session),r=this.row(id)
    ensure(!v.expert&&v.state==='deferred'&&challenge===v.challenge&&v.expires>Date.now()&&fileTool(v.tool)&&!this.work.live.has(session),stale)
    if(action==='dismiss'){
      this.transition(r,'denied',via);this.recordStep(r,'denied',{decision:'denied'})
      return {ok:true}
    }
    ensure(action==='resume'&&v.workspace===(this.tasks.folders?.current(session)??this.tasks.config.workspace),stale)
    const {path,before,after,content,originalSha256}=v.details
    const plan=prepareFile(v.workspace,v.tool,v.tool==='work_create'?{path,content}:{path,before,after})
    ensure(plan.review.originalSha256===originalSha256&&plan.review.targetVersion===v.details.targetVersion,'原文件已变化，需重新发起任务。')
    this.transition(r,'approved',via)
    let result
    try{
      const run=()=>plan.run(new AbortController().signal)
      result=await (this.tasks.resources?this.tasks.resources.run([pathKey(path)],run):run())
      ensure(result.verified)
    }catch{
      this.finish(id,'uncertain');this.recordStep(r,'uncertain',{decision:'approved'})
      throw Error('未确认执行结果，请先核对文件。')
    }
    this.finish(id,'verified')
    this.recordStep(r,'verified',{decision:'approved',sha256:result.sha256,bytes:result.bytes})
    return {ok:true,verified:true,sha256:result.sha256}
  }
}
