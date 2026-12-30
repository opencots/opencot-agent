// SPDX-License-Identifier: MIT
import {randomUUID} from 'node:crypto'
import {ensure} from './work-files.mjs'
import {checkedFile,executeEngine,loggedInReview} from './engine-runner.mjs'
import {changeRoute,dialog} from './runtime-routing.mjs'
import {benchmark} from './evaluation.mjs'

const bad='请核对引擎类型、模型、可执行文件和完整 SHA-256。'
const unavailable='执行引擎未启用、已变更或尚未解锁，请在本机核对并重新预览。'
const view=({id,kind,model,sha256,image,clientSha256,grant,baseUrl})=>({id,kind,model,sha256,image,clientSha256,grant,...(baseUrl?{baseUrl}:{})})
// A custom Claude gateway is pinned to the executable grant and preview. Only
// the exact HTTPS endpoint or an explicit IPv4 loopback port is allowed.
export function claudeGateway(value){
  ensure(typeof value==='string'&&value.length<=256,bad)
  const url=new URL(value)
  ensure((url.protocol==='https:'||url.protocol==='http:'&&url.hostname==='127.0.0.1'&&url.port)&&
    !url.username&&!url.password&&!url.search&&!url.hash&&/^[/A-Za-z0-9._-]+$/.test(url.pathname)&&
    [url.href,url.href.replace(/\/$/,'')].includes(value),bad)
  return url.href.replace(/\/$/,'')
}

export class Engines{
  constructor(tasks){
    this.db=tasks.db
    this.profile=tasks.profile
    this.workspace=tasks.config.workspace
    this.secrets=new Map()
    this.projectLogins=new Set()
    this.canUseLogin=()=>!this.closed&&!!tasks.current?.()&&!tasks.current().service
    this.tickets=new Map()
    this.permits=new Map()
    this.controllers=new Set()
    this.dialogs=new Map()
    this.conversations=new Set()
    this.db.exec('CREATE TABLE IF NOT EXISTS execution_engines(profile TEXT,id TEXT,config TEXT,enabled INTEGER,PRIMARY KEY(profile,id));'+
      'CREATE TABLE IF NOT EXISTS execution_scores(profile TEXT,id TEXT,at INTEGER,score TEXT)')
  }
  rows(){
    return this.db.prepare('SELECT * FROM execution_engines WHERE profile=? ORDER BY id').all(this.profile)
      .map(r=>({...JSON.parse(r.config),id:r.id,enabled:!!r.enabled}))
  }
  pin(id){
    const e=this.rows().find(x=>x.id===id&&x.enabled)
    ensure(e&&(e.kind==='docker'||this.secrets.has(e.grant)),unavailable)
    return view(e)
  }
  pinProject(id){
    const e=this.rows().find(x=>x.id===id&&x.enabled)
    if(e?.auth!=='codex-project')return this.pin(id)
    ensure(e.kind==='codex'&&this.canUseLogin()&&this.projectLogins.has(e.grant),unavailable)
    return {...view(e),auth:e.auth}
  }
  invokeProject(ref,input,signal,onUsage){
    if(ref.auth!=='codex-project')return this.invoke(ref,input,signal,onUsage)
    return this.withLock(signal,async s=>{
      const pinned=this.pinProject(ref.id)
      ensure(JSON.stringify(ref)===JSON.stringify(pinned),unavailable)
      const e=this.rows().find(x=>x.grant===ref.grant)
      return loggedInReview({...e,input,onUsage},s)
    },true)
  }
  pinReview(id){
    const e=this.rows().find(x=>x.id===id&&x.enabled)
    return e?.auth==='codex-login'?{...view(e),auth:e.auth}:this.pin(id)
  }
  verify(ref){
    const e=this.rows().find(x=>x.id===ref.id)
    ensure(e&&JSON.stringify(this.pin(e.id))===JSON.stringify(ref),unavailable)
    return e
  }
  issue(type,id,data){
    const ticket=randomUUID(),expires=Date.now()+120000
    while(this.permits.size>=16)this.permits.delete(this.permits.keys().next().value)
    this.permits.set(ticket,{type,id,expires,data:structuredClone(data)})
    setTimeout(()=>this.permits.delete(ticket),120000).unref()
    return {ticket,expires}
  }
  take(ticket,type,id){
    const record=this.permits.get(ticket)
    this.permits.delete(ticket)
    ensure(record&&record.id===id&&record.type===type&&record.expires>Date.now(),'请重新预览。')
    return record.data
  }
  get busy(){return this.controllers.size>0}
  close(){
    this.closed=true
    for(const c of this.controllers)c.abort()
    this.projectLogins.clear()
    this.secrets.clear()
    this.tickets.clear()
    this.permits.clear()
    this.dialogs.clear()
  }
  async withLock(signal,action,parallel=false){
    ensure(!this.closed&&!this.exclusive&&(parallel?this.controllers.size<4:!this.busy),'执行引擎正在使用中。')
    const controller=new AbortController()
    if(!parallel)this.exclusive=true
    this.controllers.add(controller)
    try{return await action(signal?AbortSignal.any([signal,controller.signal]):controller.signal)}
    finally{this.controllers.delete(controller);if(!parallel)this.exclusive=false}
  }
  invoke(ref,input,signal,onUsage){
    return this.withLock(signal,async s=>{
      const e=this.verify(ref)
      return executeEngine(e,this.workspace,input,this.secrets.get(e.grant),s,onUsage)
    },true)
  }
  async command(action,id,o={},studio,core){
    if(['route','switch','pause'].includes(action))return changeRoute(this,studio,action,id,o)
    if(['dialog','turn'].includes(action))return dialog(this,studio,core,action,id,o)
    const rows=this.rows(),row=rows.find(r=>r.id===id)
    if(action==='list')return {stages:['planner','executor','assessor'],engines:rows.map(e=>({...view(e),network:e.kind!=='docker',tools:false,
      ...(e.auth?{auth:e.auth,reviewOnly:e.auth==='codex-login',projectOnly:e.auth==='codex-project'}:{}),isolation:e.kind==='docker'?'container':'temporary-directory',enabled:e.enabled,ready:e.enabled&&
      (e.kind==='docker'||this.secrets.has(e.grant)||this.projectLogins.has(e.grant)&&this.canUseLogin())})),native:studio?.plugins.models?.primary?.model}
    if(action==='scores')return {scores:this.db.prepare('SELECT score FROM execution_scores WHERE profile=? ORDER BY rowid DESC LIMIT 30').all(this.profile).map(r=>JSON.parse(r.score))}
    ensure(typeof id==='string'&&/^[a-z][a-z0-9-]{1,39}$/.test(id)&&(id!=='native'||action==='evaluate'),bad)
    if(action==='review'){
      const engine=this.pin(id)
      ensure(typeof o.input==='string'&&o.input.trim()&&o.input.length<=8000&&!o.input.includes('\0'),'请提供测试内容。')
      const ticket=randomUUID(),expires=Date.now()+120000
      while(this.tickets.size>=16)this.tickets.delete(this.tickets.keys().next().value)
      this.tickets.set(ticket,{engine,expires,input:o.input})
      return {ticket,engine,expires,input:o.input}
    }
    ensure(o.confirm===true&&!this.busy,'需要确认操作且执行器必须空闲。')
    if(action==='evaluate'){
      const ref=id==='native'?null:this.pin(id)
      const models=studio?.plugins.models,primary=models?.primary
      if(!ref)ensure(primary&&models.supported(primary),'请先配置可用的主模型。')
      const target=ref||{kind:'native',id,model:primary.model}
      const report=await this.withLock(null,s=>benchmark(target,async input=>{
        if(ref){
          const e=this.verify(ref)
          return executeEngine(e,this.workspace,input,this.secrets.get(e.grant),s)
        }
        ensure(models.primary.providerId===primary.providerId&&models.primary.model===primary.model,unavailable)
        const selected=await models.prepare(core,primary)
        ensure(selected,unavailable)
        return studio.ask(core,'固定样例评测',input,s,selected,false)
      },s))
      this.db.prepare('INSERT INTO execution_scores VALUES(?,?,?,?)').run(this.profile,id,report.at,JSON.stringify(report))
      this.db.prepare('DELETE FROM execution_scores WHERE profile=? AND rowid NOT IN (SELECT rowid FROM execution_scores WHERE profile=? ORDER BY rowid DESC LIMIT 30)').run(this.profile,this.profile)
      return report
    }
    if(action==='register'){
      const {kind,entry,sha256,model,image,docker,clientSha256}=o
      ensure(!row&&rows.length<8&&['docker','codex','claude'].includes(kind),bad)
      const cfg={kind,entry,sha256,grant:randomUUID()}
      if(o.baseUrl!==undefined){
        ensure(kind==='claude'&&o.auth===undefined,bad)
        cfg.baseUrl=claudeGateway(o.baseUrl)
      }
      if(o.auth!==undefined){
        ensure(kind==='codex'&&['codex-login','codex-project'].includes(o.auth)&&o.apiKey===undefined,bad)
        cfg.auth=o.auth
      }
      if(kind==='docker'){
        ensure(typeof image==='string'&&/^sha256:[0-9a-f]{64}$/.test(image),bad)
        checkedFile({kind:'client',entry:docker,sha256:clientSha256},this.workspace)
        Object.assign(cfg,{image,docker,clientSha256,model:'node · '+image.slice(7,19)})
      }else{
        ensure(typeof model==='string'&&/^[a-zA-Z0-9][a-zA-Z0-9._:-]{0,89}$/.test(model),bad)
        cfg.model=model
      }
      checkedFile(cfg,this.workspace)
      this.db.prepare('INSERT INTO execution_engines VALUES(?,?,?,0)').run(this.profile,id,JSON.stringify(cfg))
      return {id,enabled:false}
    }
    ensure(row,unavailable)
    if(action==='run'){
      const t=this.tickets.get(o.ticket)
      this.tickets.delete(o.ticket)
      ensure(t&&t.engine.id===id&&t.expires>Date.now(),'请重新预览。')
      return {output:await this.invoke(t.engine,t.input)}
    }
    this.tickets.clear()
    this.permits.clear()
    for(const key of this.dialogs.keys())if(key.startsWith(id+':'))this.dialogs.delete(key)
    if(action==='unlock'){
      if(row.auth==='codex-project'){
        ensure(this.canUseLogin()&&row.enabled&&o.auth===row.auth&&o.apiKey===undefined&&o.sha256===row.sha256,unavailable)
        checkedFile(row,this.workspace)
        this.projectLogins.add(row.grant)
        return {id,unlocked:true,projectOnly:true}
      }
      ensure(!row.auth,unavailable)
      if(row.baseUrl)ensure(o.baseUrl===row.baseUrl,'请在解锁时确认已登记的 Claude 网关。')
      ensure(row.enabled&&row.kind!=='docker'&&typeof o.apiKey==='string'&&/^[!-~]{12,4096}$/.test(o.apiKey),'请先启用并从标准输入提供专用 API Key。')
      checkedFile(row,this.workspace)
      // Switching credentials invalidates outstanding reviews, even for the same model ID.
      const grant=randomUUID()
      this.db.prepare("UPDATE execution_engines SET config=json_set(config,'$.grant',?) WHERE profile=? AND id=?")
        .run(grant,this.profile,id)
      this.secrets.delete(row.grant)
      this.secrets.set(grant,o.apiKey)
      return {id,unlocked:true}
    }
    ensure(['enable','disable','remove'].includes(action),bad)
    if(action==='enable')checkedFile(row,this.workspace)
    this.projectLogins.delete(row.grant)
    this.secrets.delete(row.grant)
    if(action==='remove')this.db.prepare('DELETE FROM execution_engines WHERE profile=? AND id=?').run(this.profile,id)
    else{
      this.db.prepare("UPDATE execution_engines SET enabled=?,config=json_set(config,'$.grant',?) WHERE profile=? AND id=?")
        .run(Number(action==='enable'),randomUUID(),this.profile,id)
    }
    return {id,enabled:action==='enable',removed:action==='remove'}
  }
}
