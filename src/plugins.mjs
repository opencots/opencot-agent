// SPDX-License-Identifier: MIT
import {canSleep,ToolWorker} from './tool-worker.mjs'
import { Setup } from './setup.mjs'
import { Pairing,server } from './wechat.mjs'
import { prepareExtension } from './connections.mjs'
import { fork } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { join } from 'node:path'
import { lstatSync,mkdirSync,writeFileSync } from 'node:fs'
import { DatabaseSync } from 'node:sqlite'
import { once } from 'node:events'
import { setTimeout as wait } from 'node:timers/promises'
import { official, discover, location, stage, verify, vault } from './plugin-store.mjs'
import { prepareSession, selectModel, answer } from './core.mjs'
import {ownerReply} from './owner-reply.mjs'
import { control, descriptor, heads, notices, NotSubmitted, sendFailed, upgradeMail } from './channel-queue.mjs'
import { PluginMarket } from './plugin-market.mjs'

import {reserveAccount,accountBusy} from './instance-lease.mjs'
const nonce=()=>randomBytes(16).toString('hex')
const credentials={'adapter-telegram':['botToken'],feishu:['appId','appSecret'],wecom:['botId','secret'],wechat:['token'],dingtalk:['clientId','clientSecret']}
const valid=value=>typeof value==='string'&&value.length<=512&&value.trim()&&!/[\0-\x1f]/.test(value)
const required=(ok,msg='插件参数无效。')=>{if(!ok)throw Error(msg)}
const error='渠道进程不可用，请检查配置和网络。'

function checkedWorker(home,meta){
  const dir=location(home,meta)
  const path=join(dir,'plugin.mjs')
  verify(path,meta.sha256)
  verify(join(dir,'worker.mjs'),meta.worker)
  return {dir,path}
}

class Process {
  constructor(home,meta,config,cursor,notify,exited){
    const started=performance.now()
    const {dir,path}=checkedWorker(home,meta)
    const env={}
    for(const k of ['SystemRoot','TMP','TEMP','TMPDIR','ProgramFiles','ProgramFiles(x86)','LANG'])if(process.env[k])env[k]=process.env[k]
    this.child=fork(path,[],{cwd:dir,env,windowsHide:true,execArgv:meta.id==='browser'?[]:
      ['--permission','--allow-fs-read='+dir],stdio:['ignore','ignore','ignore','ipc']})
    this.state='starting'
    const pending=new Map()
    this.diagnostics={residency:meta.kind==='channel'?'channel':meta.id==='computer'?'controller':'unreviewed',
      lastWake:'activation',coldStartMs:null,get inFlight(){return pending.size},wakes:1}
    this.closed=once(this.child,'close').catch(()=>{})
    const deadline=setTimeout(()=>this.stop(),45000)
    this.ready=Promise.withResolvers()
    this.child.on('error',()=>this.stop())
    this.child.once('close',()=>{
      clearTimeout(deadline)
      this.state='offline'
      this.ready.resolve(false)
      for(const {fail} of pending.values())fail()
      exited(this)
    })
    this.child.on('message',async packet=>{
      try{
        if(packet.type==='ready'){
          this.diagnostics.coldStartMs??=Math.round(performance.now()-started)
          this.state='ready'
          clearTimeout(deadline)
          this.ready.resolve(true)
        }else if(packet.type==='inbound'||packet.type==='cursor'){
          await notify(packet)
          if(packet.type==='inbound'&&this.child.connected)this.child.send({type:'accepted',id:packet.id})
        }else if(packet.type==='result'||packet.type==='failure'){
          const op=pending.get(packet.id)
          if(op)packet.type==='result'?op.ok(packet.result):op.fail()
        }
      }catch{this.stop()}
    })
    this.request=async(type,value)=>{
      if(!await this.ready.promise||this.state!=='ready'||!this.child.connected)throw new NotSubmitted(error)
      return new Promise((resolve,reject)=>{
        const id=nonce()
        const finish=(fn,data)=>{clearTimeout(timer);pending.delete(id);fn(data)}
        const fail=()=>finish(reject,Error('插件没有确认操作，请复核网络和参数。'))
        const timer=setTimeout(fail,45000)
        pending.set(id,{ok:v=>finish(resolve,v),fail})
        this.child.send({type,id,value},e=>{if(e)fail()})
      })
    }
    this.child.send({type:'start',config,cursor})
  }
  stop(){this.state='stopping';this.child.kill();return this.closed}
}

export class Plugins {
  constructor(home,tasks,models,current,telegram){
    this.home=home
    this.tasks=tasks
    this.models=models
    this.current=current
    this.telegram=telegram
    this.catalog=new Map(official)
    this.conflicts=new Set()
    this.workers=new Map()
    this.retries=new Map()
    this.locks=new Set()
    this.jobs=new Map()
    this.vault=vault(home)
    this.pairing=new Pairing()
    const db=this.db=new DatabaseSync(join(home,'channels.sqlite'))
    db.exec("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF;"+
      "CREATE TABLE IF NOT EXISTS installed(id TEXT PRIMARY KEY,meta TEXT,prior TEXT,enabled INTEGER DEFAULT 0,binding TEXT,config TEXT,cursor TEXT,profile TEXT);"+
      "CREATE TABLE IF NOT EXISTS mail(seq INTEGER PRIMARY KEY,binding TEXT,run TEXT UNIQUE,session TEXT,payload TEXT,route TEXT,state TEXT,body TEXT,receipt TEXT,started INTEGER,dispatch TEXT UNIQUE,part INTEGER DEFAULT 0,attachment INTEGER DEFAULT 0);"+
      "CREATE INDEX IF NOT EXISTS mail_state ON mail(binding,state,seq);"+
      "UPDATE mail SET state='uncertain' WHERE state='sending'")
    upgradeMail(db)
    this.setup=new Setup(this)
    this.market=new PluginMarket(this)
    this.market.adapters.resume()
    for(const row of db.prepare('SELECT id FROM installed WHERE enabled=1').all())this.launch(row.id)
    this.timer=setInterval(()=>this.tick(),300)
  }
  row(id){return this.db.prepare('SELECT * FROM installed WHERE id=?').get(id)}
  note(seq,channel){
    if(!this.tasks.dispatch)return
    const row=this.db.prepare('SELECT * FROM mail WHERE seq=?').get(seq)
    const id=this.tasks.dispatch.note(descriptor(row,channel))
    if(id!==row.tracker)this.db.prepare('UPDATE mail SET tracker=? WHERE seq=?').run(id,seq)
    this.tasks.dispatch.mark(id,row.state)
    this.settled(seq,row.state)
  }
  settled(seq,state){
    // Keep the tracker until the dispatch journal has seen the terminal
    // state, including after a crash between the two database commits.
    if(['sent','revoked','cancelled','uncertain'].includes(state))
      this.db.prepare('UPDATE mail SET tracker=NULL WHERE seq=?').run(seq)
  }
  cancelQueued(id){
    const row=this.db.prepare("SELECT seq FROM mail WHERE tracker=? AND state='queued' AND dispatch IS NULL").get(id)
    if(!row||[...this.jobs.values()].some(jobs=>jobs.has(row.seq)))return
    this.db.prepare("UPDATE mail SET state='cancelled' WHERE seq=?").run(row.seq)
    this.tasks.dispatch.mark(id,'cancelled')
    this.settled(row.seq,'cancelled')
  }
  get active(){return [...this.workers.values()].some(w=>w instanceof ToolWorker&&w.pending>0)||this.setup.busy||this.jobs.size>0||this.locks.size>0||!!this.db.prepare("SELECT 1 FROM mail WHERE state IN ('running','sending')").get()}
  summary(){
    return this.db.prepare('SELECT id,enabled,binding,profile FROM installed WHERE meta IS NOT NULL').all().map(r=>{
      const stats=this.db.prepare("SELECT count(*) AS pending,coalesce(sum(state='uncertain'),0) AS review FROM mail WHERE binding=? AND state IN ('queued','running','reply','sending','uncertain')").get(r.binding)
      const worker=this.workers.get(r.id)
      return {id:r.id,...(worker?.diagnostics?{diagnostics:worker.diagnostics}:{}),
        ...(worker instanceof ToolWorker?{activation:'on-demand',sleeping:worker.sleeping}:{}),state:!r.enabled?'disabled':r.profile!==this.tasks.profile||this.conflicts.has(r.id)?'blocked':this.workers.get(r.id)?.state??'offline',...stats}
    })
  }
  binding(id){
    if(official.get(id)?.kind!=='channel')return
    const row=this.row(id)
    return row?.meta&&row.profile===this.tasks.profile?row.binding:undefined
  }
  canNotify(id){
    return official.get(id)?.kind==='channel'&&!!this.row(id)?.enabled&&!this.conflicts.has(id)
  }
  destination(id){
    const binding=this.binding(id)
    if(!binding)return
    return this.db.prepare("SELECT * FROM mail WHERE binding=? AND dispatch IS NULL AND json_extract(payload,'$.conversationKind')='dm' ORDER BY seq DESC LIMIT 1").get(binding)
  }
  destinations(){
    return [...official.keys()].filter(id=>this.destination(id)).map(id=>[id,official.get(id).name])
  }
  receipt(dispatch){
    return this.db.prepare("SELECT receipt FROM mail WHERE dispatch=? AND state='sent'").get(dispatch)?.receipt
  }
  delivery(dispatch){
    return this.db.prepare('SELECT state FROM mail WHERE dispatch=?').get(dispatch)?.state
  }
  push(binding,dispatch,body){
    const id=this.db.prepare('SELECT id FROM installed WHERE binding=? AND enabled=1').get(binding)?.id
    if(!id)return false
    const dest=this.destination(id)
    if(!dest)return false
    const message={...JSON.parse(dest.payload),messageId:'notice-'+dispatch,text:'notice'}
    const route=this.vault.open(dest.route,binding)
    delete route.quoted
    delete route.replyTo
    delete route.resource
    const result=this.db.prepare("INSERT OR IGNORE INTO mail(binding,dispatch,run,payload,route,state,body) VALUES(?,?,?,?,?,'reply',?)")
      .run(binding,dispatch,'notice-'+dispatch,JSON.stringify(message),this.vault.seal(route,binding),body)
    if(result.changes)this.note(result.lastInsertRowid,id)
    return true
  }
  list(){
    const live=this.summary()
    return [...this.catalog.values()].map(meta=>{
      const row=this.row(meta.id)
      return {...meta,fields:credentials[meta.id]||[],installed:row?.meta?JSON.parse(row.meta).version:null,
        configured:!!row?.config,rollback:!!row?.prior,state:'available',...live.find(x=>x.id===meta.id)}
    })
  }
  query(text){
    if(!/^(?:\/plugins|(?:你|现在|目前|你现在)?(?:支持|能接入|有哪些|有什么|可以接入|能用)(?:哪些|什么|的)?(?:消息|聊天|通信)?(?:渠道|平台|插件|软件|通道|工具))(?:[？?！!。吗呢 ]*)$/i.test(text.trim()))return
    const label={disabled:'停用',blocked:'配置变化',offline:'离线',starting:'连接中',ready:'可用',available:'可安装'}
    return ['Telegram · '+(this.telegram()?'已绑定':'内置，待绑定'),...this.list().map(p=>p.name+' · '+(p.sleeping?'按需启动':label[p.state])),
      ...(this.studio?.list().map(s=>s.name+' · '+(s.enabled?'已启用技能':s.installed?'已停用技能':'可安装技能'))||[]),
      ...(this.market?.list().map(p=>p.name+' · '+(p.enabled?'已启用':'已停用')+(p.kind==='adapter'?' · 独立渠道':' · /plugin '+p.id))||[]),
      '在本机控制台的「插件与渠道」配置官方适配器，在「插件市场」安装独立插件。'].join('\n')
  }
  async toolPrompt(text){
    if(/^\/plugin(?:\s|$)/u.test(text.trim())){
      const plugin=/^\/plugin\s+([a-z][a-z0-9-]{1,39})\s+(.+)$/su.exec(text.trim())
      required(plugin,'用法为 /plugin 插件ID 输入文本')
      const response=await this.command('external-run',plugin[1],{text:plugin[2],confirm:true})
      if(response.channel)return '仅预览，未投递。请在本机插件页确认发送。\n'+response.result
      return response.result?.trim()?response.result:'（插件未返回文本）'
    }
    const found=/^\/(search|browser|tools)\s+(.+)$/s.exec(text.trim())
    if(found)return (await this.command('tool',found[1],{text:found[2]})).result
  }
  prepareExtension(action,args){return prepareExtension(this,action,args)}
  async command(action,id,options={}){
    if(typeof action==='string'&&action.startsWith('external-'))return this.market.command(action.slice(9),id,options)
    if(action==='list'||action==='search')return {plugins:this.list().filter(p=>!id||p.id.includes(id)||p.name.includes(id))}
    if(action==='refresh'){
      const next=await discover()
      this.studio.sync(next.skills)
      this.market.sync(next.packages)
      this.catalog=next
      return {plugins:this.list(),packages:this.market.catalog}
    }
    if(id==='wechat'&&['pair','poll','bind'].includes(action))return this.pairing.command(this,action,options)
    required(official.has(id),'未知插件，请先查看官方目录。')
    const row=this.row(id)
    const meta=this.catalog.get(id)
    const binding=row?.binding
    if(action==='queue')return {messages:this.db.prepare("SELECT seq,state,receipt,attachment,session,retries,nextRetry,substr(body,1,600) AS reply FROM mail WHERE binding=? ORDER BY seq DESC LIMIT 40").all(binding??null)}
    if(action==='attachment'){
      const worker=this.workers.get(id)
      required(id==='feishu'&&worker?.state==='ready'&&binding)
      const row=this.db.prepare('SELECT route FROM mail WHERE binding=? AND seq=? AND attachment=1').get(binding,Number(options.text))
      required(row,'未找到附件。')
      const bytes=Buffer.from(await worker.request('download',this.vault.open(row.route,binding)),'base64')
      required(bytes.length>0&&bytes.length<=8*1024*1024&&worker===this.workers.get(id))
      const dir=join(this.home,'attachments')
      mkdirSync(dir,{recursive:true,mode:0o700})
      required(lstatSync(dir).isDirectory())
      const file=join(dir,nonce()+'.bin')
      writeFileSync(file,bytes,{mode:0o600,flag:'wx'})
      return {file,size:bytes.length}
    }
    if(action==='retry'){
      required(this.db.prepare("UPDATE mail SET state='reply',retries=0,nextRetry=0 WHERE binding=? AND seq=? AND state='uncertain'").run(binding,Number(options.text)).changes,'没有待复核的投递。')
      this.note(Number(options.text),id)
      return {ok:true}
    }
    if(action==='tool'||action==='inject'||action==='probe'){
      const worker=this.workers.get(id)
      required(worker,error)
      if(action==='probe')return {connected:await worker.ready.promise&&worker.state==='ready'}
      if(action==='inject'){
        required(id==='loopback'&&options.text?.trim())
        await worker.request('inject',{messageId:options.messageId||nonce(),conversationId:options.conversationId||'demo',conversationKind:options.group?'group':'dm',
          senderId:options.senderId||'demo-user',topic:options.topic||'',text:options.text})
        return {ok:true}
      }
      required(id!=='computer','请使用电脑操作面板，逐次核对授权。')
      required(meta.kind==='tool'&&typeof options.text==='string'&&options.text.length<=8000)
      return {result:await worker.request('tool',options.text)}
    }
    required(!this.locks.has(id)&&!this.jobs.has(id),'正在处理插件操作。')
    this.locks.add(id)
    try{
      if(id==='computer'&&['disable','uninstall','update','rollback'].includes(action)){
        required(!this.computer?.lock,'正在配置控制器。')
        await this.computer?.close()
      }
      if(action==='install'||action==='update'||action==='rollback'){
        required(action==='install'?!row?.meta:!!row?.meta,'请核对插件安装状态。')
        const target=action==='rollback'?JSON.parse(row.prior||'null'):meta
        required(target,'没有可回退的版本。')
        if(action==='update'&&target.version.localeCompare(JSON.parse(row.meta).version,'en',{numeric:true})<=0)return {current:true}
        await stage(this.home,target)
        await this.stop(id)
        this.db.prepare('INSERT INTO installed(id,meta) VALUES(?,?) ON CONFLICT(id) DO UPDATE SET prior=installed.meta,meta=excluded.meta').run(id,JSON.stringify(target))
        if(row?.enabled){
          this.launch(id,true)
          const ok=await this.workers.get(id)?.ready.promise
          if(!ok){
            await this.stop(id)
            this.db.prepare('UPDATE installed SET meta=?,prior=? WHERE id=?').run(row.meta,row.prior,id)
            this.launch(id,true)
            throw Error('插件更新未通过启动检查，已恢复原版。')
          }
        }
      }else{
        required(row?.meta,'请先安装。')
        if(action==='configure'){
          required(meta.kind==='channel')
          const owner=options.owner??(id==='loopback'?'demo-user':null)
          const groups=options.groups??[]
          required(valid(owner)&&Array.isArray(groups)&&groups.length<=64&&groups.every(valid),'请填写本人平台 ID 和群白名单。')
          const config={owner,groups}
          if(id==='wechat'&&options.baseurl)config.baseurl=server(options.baseurl)
          for(const name of credentials[id]||[]){
            required(valid(options[name]),'缺少 '+name)
            config[name]=options[name].trim()
          }
          if(id==='adapter-telegram'){
            required(!groups.length&&/^[1-9]\d{0,15}$/.test(owner)&&/^[1-9]\d{0,15}:[A-Za-z0-9_-]{20,200}$/.test(config.botToken),'请使用数字本人 ID 和独立的机器人令牌。')
            config.since=Math.floor(Date.now()/1000)
          }
          const next=nonce(),sealed=this.vault.seal(config,next)
          await this.stop(id)
          this.db.exec('BEGIN IMMEDIATE')
          let revoked
          try{
            revoked=this.db.prepare("UPDATE mail SET state='revoked' WHERE binding=? AND state IN ('running','queued','sending','reply','uncertain') RETURNING seq").all(binding)
            this.db.prepare('UPDATE installed SET enabled=0,binding=?,config=?,cursor=NULL,profile=? WHERE id=?').run(next,sealed,this.tasks.profile,id)
            this.db.exec('COMMIT')
          }catch(e){this.db.exec('ROLLBACK');throw e}
          this.tasks.dispatch?.projects?.revokeChannel(id)
          for(const mail of revoked)this.note(mail.seq,id)
        }else if(action==='enable'){
          if(meta.kind==='channel')required(row.config&&row.profile===this.tasks.profile,'请先配置渠道并绑定主人。')
          this.db.prepare('UPDATE installed SET enabled=1,profile=? WHERE id=?').run(this.tasks.profile,id)
          this.launch(id,true)
          if(this.conflicts.has(id)){
            this.db.prepare('UPDATE installed SET enabled=0 WHERE id=?').run(id)
            throw Error(accountBusy)
          }
        }else if(action==='disable'||action==='uninstall'){
          await this.stop(id)
          this.db.prepare('UPDATE installed SET enabled=0 WHERE id=?').run(id)
          this.tasks.dispatch?.projects?.revokeChannel(id)
          if(action==='uninstall')this.db.prepare('UPDATE installed SET prior=NULL,meta=NULL WHERE id=?').run(id)
        }else throw Error('未知插件操作。')
      }
      return this.list().find(p=>p.id===id)
    }finally{this.locks.delete(id)}
  }

  launch(id,allowLocked=false){
    if(this.closed||this.workers.has(id)||(!allowLocked&&this.locks.has(id)))return
    const row=this.row(id)
    if(!row?.enabled||row.profile!==this.tasks.profile)return
    const retry=()=>{
      if(this.closed||this.locks.has(id))return
      clearTimeout(this.retries.get(id))
      this.retries.set(id,setTimeout(()=>this.launch(id),15000))
    }
    let release
    try{
      const meta=JSON.parse(row.meta)
      if(meta.id===id&&canSleep(meta,official.get(id))){
        checkedWorker(this.home,meta)
        this.conflicts.delete(id)
        const worker=new ToolWorker(exit=>new Process(this.home,meta,{},'',async()=>{throw Error('Invalid tool event')},exit))
        worker.binding={channel:id}
        this.workers.set(id,worker)
        return
      }
      const {owner,groups,...config}=row.config?this.vault.open(row.config,row.binding):{}
      release=reserveAccount(this.home,id,config)
      this.conflicts.delete(id)
      const binding={id:row.binding,channel:id,owner,groups}
      if(id==='adapter-telegram')binding.conversation=owner
      if(this.tasks.dispatch&&row.binding){
        for(const mail of this.db.prepare("SELECT seq FROM mail WHERE binding=? AND (tracker IS NOT NULL OR state IN ('queued','running','reply','uncertain')) ORDER BY seq").all(row.binding))
          this.note(mail.seq,id)
      }
      const worker=new Process(this.home,JSON.parse(row.meta),config,row.cursor||'',async packet=>{
        if(this.workers.get(id)!==worker||!this.current())throw Error('stopped')
        if(packet.type==='cursor'){
          required(typeof packet.cursor==='string'&&packet.cursor.length<=32768)
          this.db.prepare('UPDATE installed SET cursor=? WHERE binding=?').run(packet.cursor,row.binding)
          return
        }
        required(official.get(id).kind==='channel')
        const message=packet.message
        const identity=await this.current().call('channel.inspect',{binding,message})
        if(this.workers.get(id)!==worker)throw Error('stopped')
        if(!identity.authorized)return
        const result=this.db.prepare("INSERT OR IGNORE INTO mail(binding,run,session,payload,route,state,attachment,urgent) VALUES(?,?,?,?,?,'queued',?,?)")
          .run(row.binding,identity.runId,identity.sessionId,JSON.stringify(message),this.vault.seal(packet.route||{},row.binding),Number(!!packet.route?.resource),control(message)||Number(binding.channel==='feishu'&&!!ownerReply(message.text,packet.route?.quoted)))
        if(result.changes)this.note(result.lastInsertRowid,id)
      },child=>{
        release?.()
        if(this.workers.get(id)!==child)return
        this.workers.delete(id)
        retry()
      })
      worker.binding=binding
      this.workers.set(id,worker)
    }catch(error){
      release?.()
      if(error.message===accountBusy)this.conflicts.add(id)
      retry()
    }
  }
  async stop(id){
    clearTimeout(this.retries.get(id))
    const worker=this.workers.get(id)
    this.workers.delete(id)
    await worker?.stop()
  }
  tick(){
    const core=this.current()
    if(this.closed||!core)return
    for(const [id,worker] of this.workers){
      if(worker instanceof ToolWorker||worker.state!=='ready'||!worker.binding.id||this.locks.has(id))continue
      const jobs=this.jobs.get(id)||new Map()
      const now=Date.now(),binding=worker.binding.id
      let rows
      try{
        rows=[...notices(this.db,binding,this.tasks,now),...heads(this.db,binding,now)]
      }catch{worker.stop();continue}
      for(const row of rows){
        if(jobs.has(row.seq))continue
        const job=this.processRow(core,worker,row).catch(()=>{
          // Keep a failed inspection on its own lane. It must not take down
          // other sessions using the same plugin or start a second send.
          if(!this.closed&&worker===this.workers.get(id))
            try{this.db.prepare("UPDATE mail SET nextRetry=? WHERE seq=? AND state IN ('running','reply','queued')").run(Date.now()+3000,row.seq)}
            catch{worker.stop()}
        }).finally(()=>{
          jobs.delete(row.seq)
          if(!jobs.size)this.jobs.delete(id)
        })
        jobs.set(row.seq,job)
        this.jobs.set(id,jobs)
      }
    }
  }
  async processRow(core,worker,row){
    const step=async ticket=>{
      if(this.closed||this.current()!==core||this.workers.get(worker.binding.channel)!==worker)return
      try{
        await this.pump(core,worker,row,ticket)
      }finally{
        const state=this.db.prepare('SELECT state FROM mail WHERE seq=?').get(row.seq).state
        ticket?.mark(state)
        if(ticket)this.settled(row.seq,state)
      }
    }
    const dispatch=this.tasks.dispatch
    return dispatch?dispatch.run(descriptor(row,worker.binding.channel),step):step()
  }
  async pump(core,worker,row,ticket){
    const binding=worker.binding
    const adapter=binding.channel.startsWith('adapter-')
    row??=notices(this.db,binding.id,this.tasks,Date.now())[0]??heads(this.db,binding.id,Date.now())[0]
    if(!row)return
    const message=JSON.parse(row.payload)
    const finish=body=>this.db.prepare("UPDATE mail SET state='reply',body=? WHERE seq=? AND state IN ('running','queued')").run(body.slice(0,100000),row.seq)
    const identity=await core.call('channel.inspect',{binding,message})
    if(!identity.authorized||(!row.dispatch&&(identity.runId!==row.run||identity.sessionId!==row.session))){
      this.db.prepare("UPDATE mail SET state='revoked' WHERE seq=?").run(row.seq)
      return
    }
    if(this.closed||this.workers.get(binding.channel)!==worker)return
    const cancel=()=>this.db.prepare("UPDATE mail SET state='cancelled' WHERE seq=? AND state IN ('queued','running')").run(row.seq)
    if(row.state==='queued'&&await ticket?.stopRequested())return cancel()
    if(row.state==='reply'){
      if(row.dispatch?.startsWith('fleet-')){
        if(!this.fleet?.mayDeliver(binding.id,row.dispatch))return this.db.prepare("UPDATE mail SET state='revoked' WHERE seq=?").run(row.seq)
      }else if(row.dispatch?.startsWith('approval-')||row.dispatch?.startsWith('owner-alert-')){
        if(!this.work?.mayForward(binding.id,row.dispatch))return this.db.prepare("UPDATE mail SET state='revoked' WHERE seq=?").run(row.seq)
      }else if(row.dispatch&&!/^owner-[0-9a-f-]{36}$/.test(row.dispatch)){
        const policy=this.tasks.pushPolicy(row.dispatch)
        if(policy==='hold')return
        if(policy!=='send')return this.db.prepare("UPDATE mail SET state='revoked' WHERE seq=?").run(row.seq)
      }
      const chunks=row.body.match(/[\s\S]{1,1200}/gu)||['（空）']
      ticket?.mark('sending')
      this.db.prepare("UPDATE mail SET state='sending' WHERE seq=?").run(row.seq)
      try{
        const receipt=await worker.request('send',{deliveryId:row.run.slice(-24)+'-'+row.part,route:this.vault.open(row.route,binding.id),
          message:{conversationId:message.conversationId,text:chunks[row.part],...(adapter?{last:row.part+1>=chunks.length}:{})}})
        if(binding.channel==='feishu'&&receipt?.undelivered==='authorization'&&Object.keys(receipt).length===1)
          return sendFailed(this.db,row,true)
        required(valid(receipt))
        const state=row.part+1>=chunks.length?'sent':'reply'
        if(row.retries||row.nextRetry)this.db.prepare("UPDATE mail SET state=?,receipt=?,part=part+1,retries=0,nextRetry=0 WHERE seq=?").run(state,receipt,row.seq)
        else this.db.prepare("UPDATE mail SET state=?,receipt=?,part=part+1 WHERE seq=?").run(state,receipt,row.seq)
      }catch(e){sendFailed(this.db,row,e instanceof NotSubmitted)}
      return
    }
    const group=message.conversationKind==='group'
    if(row.state==='queued'){
      try{
        // Paired adapters only get one isolated model conversation. They cannot
        // issue local commands, inspect model configuration or approve actions.
        if(!group&&!adapter){
          const quoted=binding.channel==='feishu'?this.vault.open(row.route,binding.id)?.quoted:undefined
          if(!quoted&&!row.urgent)this.tasks.personal?.channelEvent(row.run,binding.channel,message.text)
          const folder=this.tasks.folders?.prompt(binding.channel,row.session,message.text)
          if(folder)return finish(folder)
          const answer=this.work?.answer(binding.id,row.session,message.text,quoted)||this.work?.desk?.who(message.text)||(!quoted&&!row.urgent&&this.tasks.personal?.handle(message.text,row.session,binding.channel))
          if(answer)return finish(answer)
          const project=this.tasks.dispatch?.projects?.inbound(binding.channel,binding.id,row.session,message.text,row.run)
          if(project){
            if(!project.dispatch)return finish(project.body)
            return this.db.prepare("UPDATE mail SET state='reply',body=?,dispatch=? WHERE seq=? AND state='queued'").run(project.body,project.dispatch,row.seq)
          }
          const response=await this.fleet?.chat(binding,row.session,message.text,row.run)
          if(response)return finish(response)
          if(row.urgent)return finish('操作已结束或未授权。')
          const local=this.query(message.text)||await this.models.handle(core,row.session,message.text,row.run)
          if(local)return finish(local)
        }
        await prepareSession(core,row.session,false,true)
        const selected=adapter?core.config:group?undefined:await this.models.route(core,row.session)
        const route=await selectModel(core,selected)
        const scope=binding.channel+':'+binding.id
        const injectedContext=adapter?undefined:[this.tasks.continuity.context(scope,group),!group&&this.tasks.dispatch?.handoff(scope)].filter(Boolean).join('\n')||undefined
        if(await ticket?.stopRequested())return cancel()
        if(this.closed||this.workers.get(binding.channel)!==worker||this.current()!==core)return
        const start=await core.call('channel.start',{binding,message,...route,injectedContext})
        required(start.id===row.run&&start.sessionId===row.session)
        this.db.prepare("UPDATE mail SET state='running',started=? WHERE seq=? AND state='queued'").run(Date.now(),row.seq)
      }catch{if(this.current()===core)finish('本轮未完成，请在本机检查模型或渠道配置。')}
      return
    }
    const state=await core.call('run.status',{runId:row.run})
    required(state.sessionId===row.session)
    if(state.status==='completed'){
      const text=await answer(core,row.session,row.run).catch(()=>null)
      if(!group&&!adapter&&text)this.tasks.continuity.capture(binding.channel+':'+binding.id,message.text)
      return finish(text||'本轮没有文本回复。')
    }
    if(['cancelled','failed','interrupted'].includes(state.status))return finish('任务已中断，请核对后重新发起。')
    if(await ticket?.stopRequested()){
      await core.call('run.cancel',{runId:row.run})
      return cancel()
    }
    if(state.status.startsWith('waiting')||Date.now()-row.started>300000){
      await core.call('run.cancel',{runId:row.run})
      finish('此渠道无法处理审批或任务已超时。')
    }
  }
  async close(){
    this.setup.close()
    this.closed=true
    clearInterval(this.timer)
    for(const timer of this.retries.values())clearTimeout(timer)
    await this.market.clients.close()
    const workers=[...this.workers.values()]
    this.workers.clear()
    await Promise.allSettled([...workers.map(w=>w.stop()),...[...this.jobs.values()].flatMap(jobs=>[...jobs.values()])])
    this.db.close()
  }
}
