// SPDX-License-Identifier: MIT
// A signed adapter is data. A local client is a separate, independently
// reviewed executable. Only the reviewed bytes can enter the child process.
import {randomUUID} from 'node:crypto'
import {spawn} from 'node:child_process'
import {lstatSync,realpathSync,openSync,closeSync,fstatSync,readFileSync,mkdtempSync,rmSync} from 'node:fs'
import {isAbsolute,join,resolve,dirname} from 'node:path'
import {tmpdir,userInfo} from 'node:os'
import {gunzipSync} from 'node:zlib'
import {sha,compareVersions} from './plugin-bundle.mjs'
import {courier} from './plugin-clients-builtin.mjs'

const check=(ok,msg='请核对客户端、版本和当前绑定。')=>{if(!ok)throw Error(msg)}
const changed='客户端或配置已变化，请重新审阅。'
const stopped='请先停用并撤销原来的渠道绑定。'
const secretError='客户端校验或健康检查失败，已停用。请核对历史和本机设置。'
const revision=()=>randomUUID()
const format='opencot.managed/1'
const hex=v=>typeof v==='string'&&/^[a-f0-9]{64}$/.test(v)
const official=row=>row.id==='courier'&&row.digest===courier.manifest
const name=id=>'adapter-'+id
const max=128*1024
const field=x=>typeof x==='string'&&x.trim()===x&&x.length>0&&Buffer.byteLength(x)<=256&&!/[\x00-\x1f\x7f-\x9f\u200b-\u200f\u202a-\u202e\u2066-\u2069]/u.test(x)
function local({entry,sha256,version}){
  check(typeof entry==='string'&&isAbsolute(entry)&&entry.length<=1024&&entry.endsWith('.mjs')&&
    !/^[\\/]{2}/.test(entry)&&hex(sha256)&&compareVersions(version,'0.0.0')>0)
  try{
    const path=resolve(entry)
    const meta=lstatSync(path)
    check(realpathSync.native(path)===path&&meta.isFile()&&meta.nlink===1&&meta.size<=max)
    const fd=openSync(path,'r')
    try{
      const f=fstatSync(fd)
      check(f.ino===meta.ino&&f.dev===meta.dev&&f.nlink===1&&f.size===meta.size)
      const bytes=readFileSync(fd)
      check(bytes.length>0&&bytes.length<=max&&bytes.equals(Buffer.from(bytes.toString()))&&sha(bytes)===sha256)
      return {source:'local',code:bytes.toString(),version,digest:sha256}
    }finally{closeSync(fd)}
  }catch{throw Error('请提供已审查的普通单文件 .mjs 及其准确的 SHA-256。')}
}
function bytes(client){
  const code=client.code
  check(typeof code==='string'&&Buffer.byteLength(code)<=max&&sha(code)===client.digest,changed)
  return code
}
function describe(client){
  const {source,digest,version,manifest,validated}=client
  return {source,digest,version,manifest,validated:!!validated}
}

// Sealed records live beside channel credentials, outside portable backups.
// Interrupted processes never resume automatically. A host restart always
// rotates their pair and invalidates every outstanding approval.
export class ClientManager{
  constructor(market){
    this.market=market
    this.host=market.host
    this.db=this.host.db
    this.profile=market.profile
    this.jobs=new Map()
    this.closing=new Set()
    this.db?.exec('CREATE TABLE IF NOT EXISTS adapter_clients(profile TEXT,id TEXT,sealed TEXT,PRIMARY KEY(profile,id))')
    if(this.db)for(const {id} of this.db.prepare('SELECT id FROM adapter_clients WHERE profile=?').all(this.profile)){
      const row=this.market.row(id)
      const interrupted=!!(row?.enabled||this.market.adapters.find(id))
      if(interrupted)this.disarm(id)
      try{
        const s=this.read(id)
        if(interrupted||s.generation!==row?.generation){
          // Seal credentials to the install generation. A restore or interrupted
          // package mutation cannot silently grant a different client access.
          if(s.generation!==row?.generation)delete s.config
          this.save(id,s,'interrupted')
        }
      }catch{/* Damaged data remains removable. No code can execute. */}
    }
  }
  row(id){return this.market.clientRow(this.market.row(id))}
  get identity(){return this.host.computer?.service?'当前 Agent 的 Windows 服务账户':'当前 Agent 的用户账户'}
  exists(id){return !!this.db?.prepare('SELECT 1 FROM adapter_clients WHERE profile=? AND id=?').get(this.profile,id)}
  scope(id){return JSON.stringify([format,this.profile,id])}
  read(id){
    const r=this.db?.prepare('SELECT sealed FROM adapter_clients WHERE profile=? AND id=?').get(this.profile,id)
    if(!r)return
    return this.host.vault.open(r.sealed,this.scope(id))
  }
  save(id,s,event){
    s.revision=revision()
    s.generation=this.market.row(id)?.generation
    s.history=[{event,at:Date.now(),version:s.current.version,digest:s.current.digest},...(s.history||[])].slice(0,20)
    this.db.prepare('INSERT OR REPLACE INTO adapter_clients VALUES(?,?,?)')
      .run(this.profile,id,this.host.vault.seal(s,this.scope(id)))
  }
  health(row,detailed=false){
    const available=official(row)
    try{
      const s=this.read(row.id),job=this.jobs.get(row.id)
      if(!s)return {available,installed:false}
      const {current,previous,config,revision,history,failed}=s
      const matches=!!(current.manifest===row.digest&&s.generation===row.generation)
      bytes(current)
      const integrity=true
      const live=!!job&&job.child.exitCode===null&&job.ready&&Date.now()-job.last<15000
      const status=!matches?'changed':job?(live?'running':'starting'):failed?.digest===current.digest?'failed':'stopped'
      const update=available&&current.source==='builtin'&&compareVersions(courier.version,current.version)>0?courier.version:null
      const view={available,update,installed:true,configured:!!config,revision,...describe(current),integrity,matches,status,
        rollback:previous?.manifest===row.digest&&previous.validated===true,failed:failed?.digest,heartbeat:job?.last}
      if(detailed){
        let valid=true
        try{this.market.validate(this.market.show(row),true)}catch{valid=false}
        Object.assign(view,{history,previous:previous&&describe(previous),failed,
          runtime:{node:process.versions.node,protocol:format,platform:process.platform,arch:process.arch,
            pid:job?.child.pid,identity:this.identity,uid:userInfo().uid,
            filesystem:false,subprocess:false,network:'允许联网，仅可运行已独立审查的可信客户端'},
          dependencies:{manifest:matches,source:integrity,plugins:valid,node:compareVersions(process.versions.node,'22.16.0')>=0,
            pairing:this.market.adapters.status(this.market.row(row.id)).bound,heartbeat:live}})
      }
      return view
    }catch{return {installed:true,available,integrity:false,status:'damaged'}}
  }
  stage(row,op,opts){
    const {id}=row
    check(!row.enabled&&!this.market.adapters.find(id),stopped)
    let candidate
    if(op==='review'){
      check(official(row),'此声明没有配套的内置客户端。请在本机 CLI 审阅可信单文件。')
      candidate={source:'builtin',version:courier.version,digest:courier.digest,
        code:gunzipSync(Buffer.from(courier.data,'base64')).toString()}
    }else candidate=local(opts)
    candidate.manifest=row.digest
    const prior=this.read(id)
    if(prior){
      const old=prior.current
      const order=compareVersions(candidate.version,old.version)
      check(order>0||order===0&&candidate.digest===old.digest&&old.manifest!==row.digest,'请选用更高的客户端版本。')
      check(candidate.digest!==prior.failed?.digest,'该版本曾未通过健康检查，请审阅修复版。')
    }
    const size=Buffer.byteLength(bytes(candidate))
    const review=this.market.token({id,operation:'client',generation:row.generation,candidate,revision:prior?.revision})
    return {id,review,author:row.author,...describe(candidate),size,previous:prior&&describe(prior.current),
      protocol:format,identity:this.identity,permissions:['绑定的单一主人私聊','网络访问','可引起模型费用'],
      restricted:['不授予文件读写或创建子进程权限','不继承模型密钥和用户环境','安装时不执行代码']}
  }
  install(row,opts){
    const {id}=row
    const {candidate,revision}=this.market.consume(opts.review,id,'client')
    const prior=this.read(id)
    check(prior?.revision===revision&&candidate.digest===opts.sha256&&candidate.manifest===row.digest&&
      !row.enabled&&!this.market.adapters.find(id),changed)
    bytes(candidate)
    const previous=prior?.current.validated?prior.current:prior?.previous
    this.save(id,{current:candidate,previous,config:prior?.config,history:prior?.history},'installed')
    return this.health(row)
  }
  disarm(id){
    const r=this.market.row(id)
    this.market.adapters.revoke(id)
    if(r?.enabled)this.market.db.prepare('UPDATE external_packages SET enabled=0,generation=? WHERE profile=? AND id=?')
      .run(revision(),this.profile,id)
  }
  stopJob(id){
    const job=this.jobs.get(id)
    if(!job)return
    this.jobs.delete(id)
    clearInterval(job.timer)
    job.start.reject(Error(secretError))
    job.demo?.reject(Error('客户端已停止，请先核对送达情况。'))
    if(job.child.exitCode===null)job.child.kill('SIGKILL')
    this.closing.add(job.closed)
    job.closed.finally(()=>this.closing.delete(job.closed))
  }
  stop(id,event='stopped'){
    this.stopJob(id)
    this.disarm(id)
    if(event==='removed')this.db.prepare('DELETE FROM adapter_clients WHERE profile=? AND id=?').run(this.profile,id)
    else{
      const s=this.read(id)
      if(!s)return
      if(event==='unbound')delete s.config
      this.save(id,s,event)
    }
  }
  // Package mutation invalidates the current approval even on rollback.
  changed(id,event){
    if(!this.exists(id))return
    this.stopJob(id)
    if(event==='uninstall'){
      this.db.prepare('DELETE FROM adapter_clients WHERE profile=? AND id=?').run(this.profile,id)
      return
    }
    try{
      const s=this.read(id)
      if(event==='unbind')delete s.config
      this.save(id,s,'package-'+event)
    }catch{/* Keep damaged client dormant until removal. */}
  }
  failed(id,job){
    if(this.jobs.get(id)!==job||this.host.closed)return
    try{
      this.stopJob(id)
      this.disarm(id)
      const s=this.read(id)
      s.failed=describe(s.current)
      if(!s.current.validated&&s.previous?.validated&&s.previous.manifest===this.row(id).digest){
        bytes(s.previous)
        s.current=s.previous
        delete s.previous
        this.save(id,s,'auto-rollback')
      }else this.save(id,s,'disabled')
    }catch{/* No retry. A future local launch rechecks all inputs. */}
  }
  spawnClient(id,s,binding){
    const code=bytes(s.current)
    const base=realpathSync.native(tmpdir()),cwd=mkdtempSync(join(base,'oca-client-'))
    const cleanup=()=>{if(dirname(cwd)===base)try{rmSync(cwd,{recursive:true,force:true,maxRetries:4})}catch{}}
    const env={}
    if(process.platform==='win32')env.SystemRoot=process.env.SystemRoot
    let child
    try{
      child=spawn(process.execPath,['--permission','--max-old-space-size=64','--input-type=module','-'],
        {cwd,env,shell:false,windowsHide:true,stdio:['pipe','ignore','ignore','ipc']})
    }catch(e){cleanup();throw e}
    const closed=new Promise(resolve=>{
      child.once('exit',resolve)
      child.once('close',resolve)
    }).then(cleanup)
    const job={child,closed,start:Promise.withResolvers(),last:Date.now(),challenge:revision(),ready:false}
    this.jobs.set(id,job)
    const fail=()=>this.failed(id,job)
    const send=m=>{
      if(!child.connected)return fail()
      try{child.send(m,err=>{if(err)fail()})}catch{fail()}
    }
    job.send=send
    child.once('error',fail)
    child.once('exit',fail)
    child.once('disconnect',fail)
    child.stdin.on('error',fail)
    child.on('message',m=>{
      if(this.jobs.get(id)!==job)return
      try{
        if(!job.initialized){
          check(m?.op==='boot'&&m.protocol===format)
          job.initialized=true
          return send({op:'init',challenge:job.challenge,binding,settings:s.config.settings||{}})
        }
        if(m?.op==='reply'){
          check(job.demo&&m.challenge===job.demo.challenge&&typeof m.text==='string'&&m.text.length<=100000)
          return job.demo.resolve({reply:m.text})
        }
        const port=this.host.workers.get(name(id))
        check(job.challenge&&m?.challenge===job.challenge&&m.op===(job.ready?'healthy':'ready')&&port?.live()&&
          port.binding.id===this.market.adapters.find(id)?.binding&&port.lastPing>=job.since)
        job.challenge=null
        job.last=Date.now()
        if(!job.ready){
          job.ready=true
          port.managedReady=true
          s.current.validated=true
          if(s.failed?.digest===s.current.digest)delete s.failed
          this.save(id,s,'healthy')
          job.start.resolve()
        }
      }catch{fail()}
    })
    job.since=Date.now()
    job.timer=setInterval(()=>{
      const now=Date.now()
      if(now-job.last>15000||job.demo?.expires<now)return fail()
      if(job.ready&&!job.challenge&&now-job.last>=5000){
        job.since=now
        job.challenge=revision()
        send({op:'probe',challenge:job.challenge})
      }
    },1000)
    child.stdin.end(code)
    return job.start.promise
  }
  async start(row,s,op){
    const {id}=row
    check(!this.jobs.has(id)&&this.jobs.size<6&&!row.enabled&&!this.market.adapters.find(id),stopped)
    check(s.current.manifest===row.digest&&s.config,changed)
    check(compareVersions(process.versions.node,'22.16.0')>=0,'需要 Node.js 22.16 或更高版本。')
    check(s.current.source==='builtin'?official(row)&&op==='start':op==='launch',
      '本地导入的文件需通过 CLI 单独确认启动。')
    bytes(s.current)
    this.market.validate(this.market.show(row),true)
    const {owner,conversation}=s.config
    const binding=this.market.adapters.bind(this.market.row(id),{owner,conversation,confirm:true})
    try{
      await this.market.adapters.enable(this.market.row(id))
      this.market.running.add(id)
      check(!this.host.closed)
      const active=this.row(id)
      check(active.enabled&&this.market.adapters.status(this.market.row(id)).bound&&active.digest===s.current.manifest)
      this.save(id,s,'starting')
      await this.spawnClient(id,s,binding)
      return this.health(this.row(id))
    }catch{
      if(!this.host.closed){
        if(this.jobs.has(id))this.failed(id,this.jobs.get(id))
        else if(this.market.adapters.find(id)){
          this.disarm(id)
          this.save(id,s,'startup-error')
        }
      }
      throw Error(secretError)
    }finally{this.market.running.delete(id)}
  }
  async command(op,row,o){
    check(!this.host.closed,'实例已关闭，无法管理客户端。')
    const {id}=row
    if(op==='health')return this.health(row,true)
    check(!this.market.running.has(id),'请等待当前操作完成。')
    if(op==='review'||op==='import')return this.stage(row,op,o)
    check(o.confirm===true,'请确认本次操作。')
    if(op==='install')return this.install(row,o)
    if(op==='remove'){
      check(this.exists(id))
      const state=this.health(row)
      check(!state.integrity||state.revision===o.revision,changed)
      this.stop(id,'removed')
      return {id,installed:false}
    }
    const s=this.read(id)
    check(s&&s.revision===o.revision&&s.generation===row.generation,changed)
    if(op==='stop'){
      this.stop(id)
      return this.health(this.row(id))
    }
    if(op==='start'||op==='launch'){
      check(o.sha256===s.current.digest,changed)
      return this.start(row,s,op)
    }
    if(op==='demo'){
      const job=this.jobs.get(id)
      check(s.current.source==='builtin'&&job?.ready&&!job.demo&&typeof o.text==='string'&&o.text.trim()&&o.text.length<=3000)
      const demo=job.demo={...Promise.withResolvers(),challenge:revision(),expires:Date.now()+90000}
      try{
        job.send({op:'demo',text:o.text,challenge:demo.challenge})
        return await demo.promise
      }finally{delete job.demo}
    }
    check(!row.enabled&&!this.jobs.has(id)&&!this.market.adapters.find(id),stopped)
    if(op==='configure'){
      check(field(o.owner)&&field(o.conversation)&&(!('settings' in o)||o.settings&&
        typeof o.settings==='object'&&!Array.isArray(o.settings)&&JSON.stringify(o.settings).length<=8000))
      s.config={owner:o.owner,conversation:o.conversation,settings:o.settings}
      this.save(id,s,'configured')
    }else if(op==='rollback'){
      check(s.previous?.manifest===row.digest&&s.previous.validated&&s.previous.digest===o.sha256,changed)
      bytes(s.previous)
      s.current=s.previous
      delete s.previous
      delete s.failed
      this.save(id,s,'rollback')
    }else throw Error('无效的客户端操作。')
    return this.health(row)
  }
  async close(){
    for(const id of [...this.jobs.keys()]){
      try{this.stop(id)}catch{this.stopJob(id)}
    }
    await Promise.allSettled([...this.closing])
  }
}
