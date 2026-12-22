// SPDX-License-Identifier: MIT
// A signed adapter grants one external process one DM. The Agent never loads
// adapter code or gives the adapter its control pipe, model key, or history.
import {createServer} from 'node:net'
import {createHmac,randomBytes,randomUUID,timingSafeEqual} from 'node:crypto'
import {once} from 'node:events'
import {join} from 'node:path'
import {lstatSync,unlinkSync} from 'node:fs'
import {NotSubmitted} from './channel-queue.mjs'

const protocol='opencot.channel/1'
const nonce=()=>randomBytes(32).toString('hex')
const hex=s=>typeof s==='string'&&/^[a-f0-9]{64}$/.test(s)
const field=s=>typeof s==='string'&&s.trim()===s&&s.length>0&&Buffer.byteLength(s)<=256&&!/[\x00-\x1f\x7f-\x9f\u200b-\u200f\u202a-\u202e\u2066-\u2069]/u.test(s)
const keys=(obj,set)=>obj&&typeof obj==='object'&&!Array.isArray(obj)&&
  Object.keys(obj).length===set.split(' ').length&&set.split(' ').every(k=>Object.hasOwn(obj,k))
const ensure=(ok,msg='请检查独立渠道的绑定、权限和队列。')=>{if(!ok)throw Error(msg)}
const name=id=>'adapter-'+id
const sign=(token,...parts)=>createHmac('sha256',token).update(JSON.stringify([protocol,...parts])).digest('hex')
const failed=()=>new Error('适配器未确认投递，请在本机核对。')

// A small, authenticated, one-request local socket. Both peers prove possession
// before DM text is sent; neither sends the secret on the wire. No routing,
// command, session, tool, approval or callback fields may cross this protocol.
class Port {
  constructor(host,config,binding){
    this.host=host
    this.config=config
    this.binding=binding
    this.state='starting'
    this.clients=new Set()
    this.server=createServer(socket=>this.client(socket))
    this.server.maxConnections=8
    this.server.on('error',()=>{if(this.state==='ready')this.stop()})
  }
  async open(){
    const path=this.config.endpoint
    if(process.platform!=='win32'){
      const stale=lstatSync(path,{throwIfNoEntry:false})
      if(stale){ensure(stale.isSocket());unlinkSync(path)}
    }
    this.server.listen({path,exclusive:true})
    await once(this.server,'listening')
  }
  live(){
    return this.state==='ready'&&!this.host.closed&&this.host.workers.get(this.binding.channel)===this
  }
  client(socket){
    if(!this.live())return socket.destroy()
    this.clients.add(socket)
    const timer=setTimeout(()=>socket.destroy(),8000)
    socket.once('close',()=>{clearTimeout(timer);this.clients.delete(socket)})
    socket.on('error',()=>socket.destroy())
    let client,server,buffer=''
    const {token}=this.config
    socket.setEncoding('utf8')
    const read=chunk=>{
      try{
        buffer+=chunk
        ensure(buffer.length<=(client?65536:100))
        if(!buffer.includes('\n'))return
        ensure(buffer.indexOf('\n')===buffer.length-1)
        const packet=JSON.parse(buffer)
        buffer=''
        if(!client){
          ensure(hex(packet?.client))
          client=packet.client
          server=nonce()
          return socket.write(JSON.stringify({server,proof:sign(token,'host',client,server)})+'\n')
        }
        socket.off('data',read)
        socket.pause()
        ensure(this.live()&&keys(packet,'body proof')&&hex(packet.proof)&&
          timingSafeEqual(Buffer.from(packet.proof),Buffer.from(sign(token,'request',client,server,packet.body))))
        this.lastSeen=Date.now()
        const finish=result=>{
          if(!this.live()||socket.destroyed)return socket.destroy()
          socket.end(JSON.stringify({result,proof:sign(token,'response',client,server,result)})+'\n')
        }
        this.handle(packet.body).then(data=>finish({ok:true,data}),()=>finish({ok:false}))
      }catch{socket.destroy()}
    }
    socket.on('data',read)
  }
  async handle(body){
    if(body?.op==='ping'&&keys(body,'op')){this.lastPing=Date.now();return {protocol}}
    ensure(this.managedReady!==false)
    if(body?.op==='inbound')return this.inbound(body)
    const p=this.pending
    if(body?.op==='pull'&&keys(body,'op')){
      if(!p||p.taken)return {delivery:null}
      p.taken=true
      return {delivery:p.delivery}
    }
    ensure(body?.op==='ack'&&keys(body,'attempt deliveryId op status')&&p?.taken&&
      p.delivery.attempt===body.attempt&&p.delivery.deliveryId===body.deliveryId&&
      ['sent','not-submitted','unknown'].includes(body.status))
    p.finish(body.status)
    return {accepted:true}
  }
  async inbound(body){
    ensure(keys(body,'conversationId messageId op senderId text')&&field(body.messageId)&&
      body.senderId===this.binding.owner&&body.conversationId===this.binding.conversation&&
      typeof body.text==='string'&&body.text.trim()&&Buffer.byteLength(body.text)<=16000&&
      !/[\x00-\x08\x0b-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]/u.test(body.text))
    const message={messageId:body.messageId,conversationId:body.conversationId,conversationKind:'dm',
      senderId:body.senderId,text:body.text}
    const {host,binding}=this,core=host.current()
    ensure(core)
    const identity=await core.call('channel.inspect',{binding,message})
    ensure(this.live()&&host.current()===core&&identity.authorized)
    const {db}=host, payload=JSON.stringify(message)
    const old=db.prepare('SELECT binding,payload FROM mail WHERE run=?').get(identity.runId)
    if(old){
      ensure(old.binding===binding.id&&old.payload===payload)
      return {accepted:true,duplicate:true}
    }
    // Charge once per distinct message. Restarting the service does not reset
    // the quota. Only the local owner can rotate the binding.
    const now=Date.now(),minute=Math.floor(now/60000),day=Math.floor(now/86400000)
    const pending=db.prepare("SELECT count(*) AS n FROM mail WHERE binding=? AND state IN ('queued','running','reply','sending','uncertain')").get(binding.id)
    ensure(pending.n<10)
    const route=host.vault.seal({},binding.id)
    let seq
    db.exec('BEGIN IMMEDIATE')
    try{
      ensure(db.prepare('UPDATE paired_adapters SET minute=?,day=?,short=CASE WHEN minute=? THEN short+1 ELSE 1 END,'+
        'daily=CASE WHEN day=? THEN daily+1 ELSE 1 END WHERE binding=? AND enabled=1 AND (minute<>? OR short<20) AND (day<>? OR daily<200)')
        .run(minute,day,minute,day,binding.id,minute,day).changes)
      seq=db.prepare("INSERT INTO mail(binding,run,session,payload,route,state) VALUES(?,?,?,?,?,'queued')")
        .run(binding.id,identity.runId,identity.sessionId,payload,route).lastInsertRowid
      db.exec('COMMIT')
    }catch(e){db.exec('ROLLBACK');throw e}
    host.note(seq,binding.channel)
    return {accepted:true,duplicate:false}
  }
  request(type,{deliveryId,message}){
    if(!this.live()||this.pending||type!=='send'||message.conversationId!==this.binding.conversation)throw new NotSubmitted()
    return new Promise((resolve,reject)=>{
      const delivery={deliveryId,attempt:randomUUID(),...message}
      const finish=status=>{
        clearTimeout(timer)
        this.pending=null
        if(status==='sent')resolve(deliveryId)
        else reject(status==='not-submitted'?new NotSubmitted():failed())
      }
      const timer=setTimeout(()=>finish(this.pending?.taken?'unknown':'not-submitted'),15000)
      this.pending={finish,taken:false,delivery}
    })
  }
  async stop(){
    this.state='offline'
    this.pending?.finish('unknown')
    for(const socket of this.clients)socket.destroy()
    if(this.server.listening)await new Promise(resolve=>this.server.close(resolve))
  }
}

export class PairedAdapters{
  constructor(market){
    this.market=market
    this.host=market.host
    this.db=this.host.db
    this.db?.exec('CREATE TABLE IF NOT EXISTS paired_adapters(profile TEXT,id TEXT,binding TEXT UNIQUE,generation TEXT,digest TEXT,'+
      'enabled INTEGER,sealed TEXT,minute INTEGER DEFAULT 0,day INTEGER DEFAULT 0,short INTEGER DEFAULT 0,daily INTEGER DEFAULT 0,PRIMARY KEY(profile,id))')
  }
  find(id){
    return this.db?.prepare('SELECT * FROM paired_adapters WHERE profile=? AND id=?').get(this.market.profile,id)
  }
  status(row){
    const saved=this.find(row.id),w=this.host.workers.get(name(row.id))
    return {bound:!!(saved&&saved.generation===row.generation&&row.enabled===saved.enabled&&row.digest===saved.digest),
      online:!!(w?.live()&&Date.now()-w.lastSeen<30000)}
  }
  resume(){
    for(const item of this.market.list()){
      if(item.kind!=='adapter'||!item.enabled)continue
      const row=this.market.row(item.id)
      this.enable(row,true).catch(()=>{
        if(!this.host.closed)this.market.db.prepare('UPDATE external_packages SET enabled=0 WHERE profile=? AND id=? AND generation=?')
          .run(row.profile,row.id,row.generation)
      })
    }
  }
  bind(row,options){
    const {owner,conversation}=options
    ensure(!row.enabled&&keys(options,'confirm conversation owner')&&field(owner)&&field(conversation),
      '请先停用，再确认绑定唯一主人和私聊 ID。')
    const binding=nonce().slice(0,32)
    const endpoint=process.platform==='win32'?'\\\\.\\pipe\\opencot-channel-'+binding:
      join(this.host.home,'ch-'+binding.slice(0,16))
    ensure(process.platform==='win32'||Buffer.byteLength(endpoint)<=100,'渠道套接字路径过长，请使用较短的数据目录。')
    const config={id:row.id,protocol,owner,conversation,token:nonce(),endpoint}
    const sealed=this.host.vault.seal(config,binding)
    this.revoke(row.id)
    this.db.prepare('INSERT INTO paired_adapters(profile,id,binding,generation,digest,enabled,sealed) VALUES(?,?,?,?,?,0,?)')
      .run(row.profile,row.id,binding,row.generation,row.digest,sealed)
    return config
  }
  revoke(id){
    const pair=this.find(id)
    if(!pair)return
    const worker=this.host.workers.get(name(id))
    this.host.workers.delete(name(id))
    worker?.stop().catch(()=>{})
    this.db.prepare('DELETE FROM paired_adapters WHERE binding=?').run(pair.binding)
    const rows=this.db.prepare("UPDATE mail SET state=CASE WHEN state='sending' THEN 'uncertain' ELSE 'revoked' END WHERE binding=? AND state IN ('queued','running','reply','sending') RETURNING seq").all(pair.binding)
    for(const {seq} of rows)this.host.note(seq,name(id))
  }
  async enable(row,resume=false){
    const {id}=row
    ensure(this.status(row).bound&&!!row.enabled===resume&&!this.market.running.has(id),'请先使用本机命令绑定独立渠道。')
    this.market.running.add(id)
    let worker
    try{
      const pair=this.find(id)
      const config=this.host.vault.open(pair.sealed,pair.binding)
      const binding={id:pair.binding,channel:name(id),owner:config.owner,conversation:config.conversation}
      worker=new Port(this.host,config,binding)
      worker.managedReady=!this.market.clients.exists(id)
      await worker.open()
      ensure(!this.host.closed&&this.find(id)?.binding===pair.binding&&this.market.row(id)?.generation===row.generation)
      if(!resume){
        const generation=randomUUID()
        this.db.prepare('UPDATE paired_adapters SET enabled=1,generation=? WHERE binding=?').run(generation,pair.binding)
        this.market.db.prepare('UPDATE external_packages SET enabled=1,generation=? WHERE profile=? AND id=?').run(generation,row.profile,id)
      }
      worker.state='ready'
      this.host.workers.set(binding.channel,worker)
      for(const mail of this.db.prepare("SELECT seq FROM mail WHERE binding=? AND (tracker IS NOT NULL OR state IN ('queued','running','reply','uncertain'))").all(pair.binding))
        this.host.note(mail.seq,binding.channel)
      return this.market.show(this.market.row(id))
    }catch{
      this.host.workers.delete(name(id))
      await worker?.stop()
      throw Error('独立渠道无法启动，请重新核对绑定并启用。')
    }finally{this.market.running.delete(id)}
  }
  command(action,row,options){
    const {id}=row
    ensure(!this.market.running.has(id),'正在启用渠道，请稍后再试。')
    if(action==='enable')return this.enable(row)
    if(action==='bind')return this.bind(row,options)
    if(action==='unbind'){
      this.revoke(id)
      return this.market.change('disable',row)
    }
    if(action==='queue'){
      const binding=this.find(id)?.binding
      return {messages:this.db.prepare('SELECT seq,state,part,retries,nextRetry FROM mail WHERE binding=? ORDER BY seq DESC LIMIT 40').all(binding??null)}
    }
    if(action==='retry'){
      ensure(row.enabled&&Number.isSafeInteger(options.seq)&&options.seq>0&&this.status(row).bound&&
        this.db.prepare("UPDATE mail SET state='reply',retries=0,nextRetry=0 WHERE binding=? AND seq=? AND state='uncertain'")
          .run(this.find(id).binding,options.seq).changes,'请先确认目标消息是否已经投递。')
      this.host.note(options.seq,name(id))
      return {ok:true}
    }
    ensure(['disable','rollback','uninstall'].includes(action),'请使用本机渠道 SDK 收发私聊。')
    return this.market.change(action,row)
  }
}
