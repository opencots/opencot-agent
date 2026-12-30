// SPDX-License-Identifier: MIT
// Independent packages are signed data. No package receives credentials,
// runtime module access, workspace paths, or execution of its own JavaScript.
import {ClientManager} from './plugin-clients.mjs'
import {PairedAdapters} from './channel-adapter.mjs'
import {randomUUID} from 'node:crypto'
import {version} from './profile.mjs'
import {skill} from './skill.mjs'
import {official} from './plugin-store.mjs'
import {inspect,compareVersions,transform} from './plugin-bundle.mjs'
import {catalog,loadPackage,parseRef} from './plugin-source.mjs'
import {expandPackage,readiness,matchListing} from './plugin-compat.mjs'

const ensure=(ok,message='请核对插件状态并重新确认。')=>{if(!ok)throw Error(message)}
const reviewExpired='确认已过期或内容有变，请重新预览。'
const manifestOf=entry=>inspect(entry.bundle)
const pack=(row,field='current')=>{
  const data=JSON.parse(row[field])
  const meta=manifestOf(data)
  ensure(meta.author===row.author&&meta.id===row.id&&meta.repository===row.repository,'插件签名与固定的作者或来源不符。')
  return {meta,ref:data.ref,source:data.source}
}

export class PluginMarket{
  constructor(host,{fetcher=fetch,agent=version}={}){
    this.host=host
    this.db=host.tasks.db
    this.profile=host.tasks.profile
    this.fetcher=fetcher
    this.agent=agent
    this.catalog=catalog
    this.tokens=new Map()
    this.running=new Set()
    this.db.exec('CREATE TABLE IF NOT EXISTS external_packages('+
      'profile TEXT,id TEXT,repository TEXT,author TEXT,current TEXT,previous TEXT,enabled INTEGER,'+
      'generation TEXT,highest TEXT,digest TEXT,PRIMARY KEY(profile,id))')
    this.adapters=new PairedAdapters(this)
    this.clients=new ClientManager(this)
  }
  row(id){
    ensure(typeof id==='string'&&/^[a-z][a-z0-9-]{1,39}$/.test(id),'请输入正确的插件 ID。')
    return this.db.prepare('SELECT * FROM external_packages WHERE profile=? AND id=?').get(this.profile,id)
  }
  clientRow(row){return {...row,digest:pack(row).meta.digest}}
  rows(){
    return this.db.prepare('SELECT * FROM external_packages WHERE profile=? AND current IS NOT NULL ORDER BY id').all(this.profile)
  }
  show(row){
    const {meta,ref,source}=pack(row)
    const adapter=meta.kind==='adapter'?{...this.adapters.status(row),client:this.clients.health({...row,digest:meta.digest})}:{}
    let available=true,reason
    if(meta.kind==='adapter'){
      available=!!(adapter.bound&&adapter.online)
      reason='请绑定适配器并检查客户端连接。'
    }else if(meta.kind==='skill'){
      available=!!(this.host.studio&&this.host.current?.()&&!this.host.closed)
      reason='请检查模型和实例状态。'
    }else if(meta.kind==='channel'){
      const id=meta.requires.channel
      available=!!(this.host.workers?.get(id)?.state==='ready'&&this.host.destination?.(id))
      reason='请核对主人私聊绑定和渠道连接。'
    }
    const compatibility=readiness(meta,{installed:true,enabled:row.enabled,available,reason,validate:(...args)=>this.validate(...args)})
    return {...meta,ref,source,enabled:!!row.enabled,rollback:!!row.previous,compatibility,...adapter}
  }
  list(){
    return this.rows().map(row=>{
      try{return this.show(row)}
      catch{return {id:row.id,name:row.id,kind:'invalid',permissions:[],enabled:false,error:'包校验失败，已禁止执行。',
        compatibility:{state:'blocked',reason:'签名包校验失败。'}}}
    })
  }
  // Registry entries are discovery hints, not installable code. Never follow
  // links implicitly. Approval is over the signed bytes fetched at review.
  sync(rows){
    const next=new Map(catalog.map(item=>[item.id,item]))
    if(Array.isArray(rows))for(const item of rows.slice(0,100)){
      try{
        const {id,kind,ref,name,description,version,author,digest}=item
        const {repository}=parseRef(ref)
        if(typeof id!=='string'||!/^[a-z][a-z0-9-]{1,39}$/.test(id)||id==='constructor'||official.has(id)||
          !['tool','skill','channel','adapter'].includes(kind)||typeof name!=='string'||name.length>48||!name.trim()||
          typeof description!=='string'||!description.trim()||description.length>240||/[\x00-\x1f\u202a-\u202e\u2066-\u2069]/u.test(name+description)||
          ![author,digest].every(value=>typeof value==='string'&&/^[a-f0-9]{64}$/.test(value)))continue
        const old=next.get(id)
        if(old&&(old.repository!==repository||old.author!==author||old.kind!==kind))continue
        const comparison=compareVersions(version,old?.version||'0.0.0')
        if(comparison<=0||[...next.values()].some(row=>row.ref===ref&&row.id!==id))continue
        next.set(id,{id,repository,kind,ref,name,description,version,author,digest})
      }catch{/* Unsupported catalog item. Keep the embedded examples. */}
    }
    this.catalog=[...next.values()]
  }
  // Expand the declared graph into a bounded instruction sequence at review,
  // activation and every invocation. A dependency cannot request model/network.
  validate(meta,active=false){
    return expandPackage(meta,{agent:this.agent,active,resolve:id=>{
      const row=this.row(id)
      if(row?.current)return {meta:pack(row).meta,enabled:row.enabled}
    }})
  }
  check(entry){
    const meta=manifestOf(entry)
    const row=this.row(meta.id)
    ensure(!official.has(meta.id)&&!this.host.studio?.catalog.has(meta.id),'不能覆盖内置插件或官方技能。')
    if(row){
      ensure(meta.author===row.author&&meta.repository===row.repository,'作者公钥或签名仓库与本机固定记录不符。')
      const high=compareVersions(meta.version,row.highest)
      ensure(high>0||(high===0&&row.digest===meta.digest),'禁止低版本覆盖或同版本更换内容。')
      if(row.current){
        const previous=pack(row).meta
        ensure(meta.kind===previous.kind&&compareVersions(meta.version,previous.version)>0,'需要相同类型的更高版本。')
      }
    }
    ensure(row?.current||this.rows().length<40,'最多同时安装 40 个独立插件。')
    this.validate(meta)
    return {row,meta}
  }
  token(data){
    const now=Date.now()
    for(const [key,value] of this.tokens)if(value.expires<=now)this.tokens.delete(key)
    while(this.tokens.size>=40)this.tokens.delete(this.tokens.keys().next().value)
    const token=randomUUID()
    this.tokens.set(token,{...data,expires:now+300000})
    return token
  }
  consume(token,id,operation){
    const value=this.tokens.get(token)
    this.tokens.delete(token)
    ensure(value&&value.id===id&&value.operation===operation&&value.expires>Date.now()&&
      value.generation===this.row(id)?.generation,reviewExpired)
    return value
  }
  async review(options){
    const entry=await loadPackage(options,this.fetcher)
    return this.stage(entry)
  }
  stage(entry){
    const {row,meta}=this.check(entry)
    const listing=this.catalog.find(item=>item.ref===entry.source)
    if(listing)matchListing(meta,listing)
    const review=this.token({id:meta.id,operation:'install',generation:row?.generation,entry:structuredClone(entry)})
    return {...meta,ref:entry.ref,source:entry.source,upgrade:!!row?.current,pinned:!!row,compatibility:readiness(meta),
      previousVersion:row?.current?pack(row).meta.version:null,review}
  }
  mutable(id){
    ensure(!this.running.has(id),'请等待当前插件调用完成。')
    for(const row of this.rows()){
      if(!row.enabled||row.id===id)continue
      const consumer=pack(row).meta
      ensure(!Object.hasOwn(consumer.requires.plugins,id),'请先停用依赖此工具的 '+consumer.id+'。')
    }
  }
  install(id,options){
    const {entry}=this.consume(options.review,id,'install')
    const {meta}=this.check(entry)
    ensure(options.author===meta.author,'请独立核对并确认完整的作者公钥指纹。')
    this.mutable(id)
    if(meta.kind==='adapter')this.adapters.revoke(id)
    this.db.prepare('INSERT INTO external_packages(profile,id,repository,author,current,previous,enabled,generation,highest,digest) '+
      'VALUES(?,?,?,?,?,NULL,0,?,?,?) ON CONFLICT(profile,id) DO UPDATE SET previous=current,current=excluded.current,'+
      'enabled=0,generation=excluded.generation,highest=excluded.highest,digest=excluded.digest')
      .run(this.profile,id,meta.repository,meta.author,JSON.stringify(entry),randomUUID(),meta.version,meta.digest)
    if(meta.kind==='adapter')this.clients.changed(id,'update')
    return this.show(this.row(id))
  }
  change(action,row){
    const id=row.id
    if(action==='enable'){
      this.validate(pack(row).meta,true)
      this.db.prepare('UPDATE external_packages SET enabled=1,generation=? WHERE profile=? AND id=?').run(randomUUID(),this.profile,id)
    }else{
      this.mutable(id)
      if(action==='rollback'){
        ensure(row.previous,'没有可回退版本。')
        this.validate(pack(row,'previous').meta)
      }
      ensure(['disable','uninstall','rollback'].includes(action))
      if(this.adapters.find(id))this.adapters.revoke(id)
      const extra=action==='disable'?'':action==='rollback'?',current=previous,previous=NULL':',current=NULL,previous=NULL'
      this.db.prepare('UPDATE external_packages SET enabled=0,generation=?'+extra+' WHERE profile=? AND id=?').run(randomUUID(),this.profile,id)
    }
    this.clients.changed(id,action)
    if(action==='uninstall')return {id,installed:false,pinned:true}
    return this.show(this.row(id))
  }
  async run(row,text){
    const {meta}=pack(row)
    const steps=this.validate(meta,true)
    const {id,kind}=meta
    if(kind==='skill'){
      const core=this.host.current()
      ensure(core&&this.host.studio&&!this.host.closed,'模型技能当前不可用，请检查实例状态。')
      ensure(!this.running.has(id),'技能正在运行。')
      const {name,description,version,example}=meta
      const spec=skill({id,name,description,version,steps,example})
      this.running.add(id)
      try{return await this.host.studio.run(core,spec,text)}
      finally{this.running.delete(id)}
    }
    const result=transform(steps,text)
    if(kind==='tool')return {id,result}
    const channel=meta.requires.channel
    const dest=this.host.destination(channel)
    const available=!!(dest&&this.host.workers.get(channel)?.state==='ready'&&result.trim())
    const delivery=available?this.token({id,operation:'send',generation:row.generation,channel,
      binding:dest.binding,session:dest.session,run:dest.run,result}):undefined
    return {id,result,available,channel,delivery}
  }
  send(row,options){
    const {id}=row
    const token=this.consume(options.delivery,id,'send')
    const {meta}=pack(row)
    this.validate(meta,true)
    ensure(meta.kind==='channel'&&meta.requires.channel===token.channel)
    const channel=token.channel,dest=this.host.destination(channel)
    ensure(dest&&dest.binding===token.binding&&dest.session===token.session&&dest.run===token.run&&
      this.host.workers.get(channel)?.state==='ready','目标私聊或绑定已变化，请重新预览。')
    const dispatch='owner-'+randomUUID()
    ensure(this.host.push(dest.binding,dispatch,token.result),'未能加入收件人队列。')
    return {queued:true,dispatch,channel}
  }
  // Stage verified bytes, never a moving branch name. Pairing credentials live
  // outside this transaction, so adapters always require an individual review.
  async updates(batch=false){
    const installed=this.list().filter(p=>p.source?.startsWith('github:'))
    const updates=[]
    const signal=AbortSignal.timeout(20000)
    const check=async item=>{
      const {id,source,version}=item
      const output={id,source,version,available:null}
      try{
        const entry=await loadPackage({ref:source},this.fetcher,signal)
        const next=manifestOf(entry)
        ensure(next.id===id&&next.author===item.author&&next.repository===item.repository,'更新来源与已安装的签名不符。')
        if(next.digest!==item.digest){
          this.check(entry)
          output.available=next.version
          if(batch){
            if(next.kind==='adapter')output.error='独立渠道需要单独确认绑定变更。'
            else{
              this.mutable(id)
              ensure(pack(this.row(id)).source===source,reviewExpired)
              output.preview=this.stage(entry)
            }
          }
        }
      }catch{output.error='更新检查未通过，请手动预览该来源。'}
      return output
    }
    for(let i=0;i<installed.length;i+=3)updates.push(...await Promise.all(installed.slice(i,i+3).map(check)))
    if(!batch)return {updates}
    const packages=updates.filter(x=>x.preview).map(x=>x.preview)
    const skipped=updates.filter(x=>x.error)
    if(!packages.length)return {packages,skipped}
    const ticket=randomUUID(),expires=Math.min(...packages.map(x=>this.tokens.get(x.review)?.expires||0))
    ensure(expires>Date.now(),reviewExpired)
    this.batch={ticket,expires,items:packages.map(({review,id,author})=>({review,id,author}))}
    return {ticket,expires,packages:packages.map(({review,...item})=>item),skipped}
  }
  applyBatch(ticket){
    const batch=this.batch
    ensure(batch&&ticket===batch.ticket&&batch.expires>Date.now(),reviewExpired)
    this.batch=null
    this.db.exec('SAVEPOINT update_plugins')
    try{
      const packages=batch.items.map(item=>this.install(item.id,item))
      // Recheck dependencies after all writes, including those installed first.
      for(const item of packages)this.validate(item)
      this.db.exec('RELEASE update_plugins')
      return {packages}
    }catch(error){
      this.db.exec('ROLLBACK TO update_plugins; RELEASE update_plugins')
      throw error
    }finally{
      for(const item of batch.items)this.tokens.delete(item.review)
    }
  }
  async command(action,id,options={}){
    if(action==='list')return {packages:this.list()}
    if(action==='catalog')return {packages:this.catalog.map(item=>({...item,
      compatibility:readiness(item,{validate:(...args)=>this.validate(...args)})}))}
    if(action==='updates'||action==='batch-review')return this.updates(action==='batch-review')
    if(action==='review')return this.review(options)
    if(action.startsWith('client-')){
      const row=this.row(id)
      ensure(row?.current&&pack(row).meta.kind==='adapter','请先安装独立渠道声明。')
      return this.clients.command(action.slice(7),this.clientRow(row),options)
    }
    ensure(action==='queue'||options.confirm===true,'请先确认操作。')
    if(action==='batch-apply')return this.applyBatch(id)
    if(action==='install')return this.install(id,options)
    const row=this.row(id)
    ensure(row?.current,'请先安装独立插件。')
    if(action!=='uninstall'&&pack(row).meta.kind==='adapter'){
      if(this.clients.exists(id)){
        ensure(!['bind','enable'].includes(action),'请使用受管客户端入口，或移除受管客户端以后手动绑定。')
        if(action==='unbind'){
          ensure(!this.running.has(id),'正在启用渠道，请稍后再试。')
          this.clients.stop(id,'unbound')
        }
      }
      return this.adapters.command(action,row,options)
    }
    if(action==='run'||action==='send'){
      ensure(row.enabled,'请先启用插件。')
      return action==='run'?this.run(row,options.text):this.send(row,options)
    }
    return this.change(action,row)
  }
}
