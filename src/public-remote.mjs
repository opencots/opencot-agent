// SPDX-License-Identifier: MIT
import {execFile,spawn} from 'node:child_process'
import {promisify} from 'node:util'
import {setTimeout as wait} from 'node:timers/promises'
import {createHash,randomBytes} from 'node:crypto'
import {access,open} from 'node:fs/promises'
import {join} from 'node:path'
import {createInterface} from 'node:readline'
import {fileURLToPath} from 'node:url'
import {save} from './profile.mjs'
import {openPeerBridge} from './remote-peer.mjs'

export const publicRemoteBinary=fileURLToPath(new URL('../runtime/opencot-remote'+(process.platform==='win32'?'.exe':''),import.meta.url))
const signalSite='https://dev.opencot.ai'
const digest=value=>createHash('sha256').update(value).digest('hex')
function newId(){
  const alphabet='abcdefghijklmnopqrstuvwxyz234567'
  const random=randomBytes(26)
  return Array.from(random,(n,i)=>alphabet[i===25?n&28:n&31]).join('')
}
const file=home=>join(home,'public-remote.json')

// The helper's read-only id command exercises the executable and its local
// protocol without signing in, binding a new device or contacting signaling.
export async function checkRemoteHelper(binary=publicRemoteBinary){
  const {stdout}=await promisify(execFile)(binary,['id'],{windowsHide:true,timeout:3500,maxBuffer:128})
  if(!/^[a-z2-7]{25}[aeimquy4]$/.test(stdout.trim()))throw Error('Invalid remote helper response.')
}

async function enrollment(home){
  let handle
  try{
    handle=await open(file(home),'r')
    const info=await handle.stat()
    if(!info.isFile()||info.nlink!==1||info.size>2048)throw Error('Invalid remote enrollment file.')
    const {agent,owner,secret,enabled}=JSON.parse(await handle.readFile('utf8'))
    if(!/^[a-z2-7]{25}[aeimquy4]$/.test(agent)||typeof owner!=='string'||!owner||owner.length>128||!/^[a-f0-9]{64}$/.test(secret)||typeof enabled!=='boolean')throw Error('Invalid remote enrollment.')
    return {agent,owner,secret,enabled}
  }catch(error){
    return error.code==='ENOENT'?null:{invalid:true}
  }finally{await handle?.close()}
}

export async function openManagedPeer(home,config,identity,report,signal){
  await access(publicRemoteBinary)
  signal.throwIfAborted()
  const bridge=await openPeerBridge(home,config,{identity,managed:true})
  try{
    signal.throwIfAborted()
    const child=spawn(publicRemoteBinary,['agent-managed'],{windowsHide:true,stdio:['pipe','pipe','ignore']})
    const done=new Promise(resolve=>child.once('close',resolve))
    child.once('error',()=>{})
    child.stdin.on('error',()=>{})
    child.stdout.on('error',()=>{})
    const lines=createInterface({input:child.stdout})
    lines.on('line',line=>{
      if(line.length>256)return
      try{
        const {online,direct,relay}=JSON.parse(line)
        if(typeof online==='boolean'&&[direct,relay].every(n=>Number.isSafeInteger(n)&&n>=0))report({online,direct,relay})
      }catch{/* An incomplete status message has no effect. */}
    })
    child.stdin.write(JSON.stringify({agent:config.agent,owner:config.owner,secret:config.secret,signal:signalSite,bridge:bridge.url,bridgeToken:bridge.token})+'\n')
    void done.then(bridge.close)
    return {done,disconnect(grant){
      if(child.stdin.writable)child.stdin.write(JSON.stringify({disconnect:grant})+'\n')
    },async close(){
      bridge.close()
      child.stdin.end()
      const kill=setTimeout(()=>child.kill(),1800).unref()
      try{await done}finally{clearTimeout(kill)}
    }}
  }catch(error){
    bridge.close()
    throw error
  }
}

export class PublicRemote {
  static async open(home,identity,launch=openManagedPeer){
    return new PublicRemote(home,identity,await enrollment(home),launch)
  }

  constructor(home,identity,config,launch){
    this.home=home
    this.identity=identity
    this.config=config
    this.launch=launch
    this.mutation=Promise.resolve()
  }

  view(){
    if(!this.config&&this.pending?.until>Date.now())return {state:'pending',code:this.pending.agent}
    if(!this.config)return {state:'unconfigured'}
    if(this.config.invalid)return {state:'invalid'}
    const {agent,enabled}=this.config
    const {direct=0,relay=0,online}=this.stats??{}
    let state='off'
    if(enabled)state=direct+relay?'connected':this.failure||(online===undefined?'starting':online?'waiting':'reconnecting')
    return {state,enabled,url:'https://agent.dev.opencot.ai/'+agent,direct,relay}
  }

  health(){
    const {state}=this.view()
    const remote=['off','pending','unconfigured'].includes(state)?'disabled':
      state==='reconnecting'?'offline':state
    return {status:['disabled','waiting','connected'].includes(remote)?'healthy':'degraded',remote}
  }

  async trial(check=checkRemoteHelper,timeout=5000){
    if(!this.config?.enabled)return
    await check()
    this.start()
    // A valid local heartbeat is emitted every two seconds even when the
    // signal server is offline. Owner verification may take longer than this
    // bounded trial. Let that finish in the background without re-enrollment.
    const deadline=Date.now()+timeout
    while(Date.now()<deadline){
      if(this.stats||this.failure)break
      await wait(50)
    }
    if(this.failure==='owner')return
    if(this.failure||this.closed||(this.peer&&!this.stats&&Date.now()-this.peerSince>=4000))
      throw Error('Remote helper failed its startup check.')
  }

  start(){
    if(this.closed||!this.config?.enabled||this.attempt||this.peer)return
    const attempt=this.attempt=new AbortController()
    this.failure=undefined
    void this.launch(this.home,this.config,this.identity,stats=>{
      if(this.attempt===attempt)this.stats=stats
    },attempt.signal).then(async peer=>{
      if(this.attempt!==attempt){await peer.close();return}
      this.peer=peer
      this.peerSince=Date.now()
      await peer.done
      if(this.attempt===attempt)this.retry('reconnecting')
    }).catch(error=>{
      if(this.attempt===attempt)this.retry(error.code==='EREMOTEOWNER'?'owner':error.code==='ENOENT'?'helper':'reconnecting')
    })
  }

  retry(failure){
    this.attempt=undefined
    this.peer=undefined
    this.stats=undefined
    this.failure=failure
    this.timer=setTimeout(()=>this.start(),failure==='owner'?15000:5000).unref()
  }

  async stop(){
    clearTimeout(this.timer)
    this.attempt?.abort()
    this.attempt=undefined
    const peer=this.peer
    this.peer=undefined
    this.stats=undefined
    this.failure=undefined
    await peer?.close()
  }

  set(enabled){
    const mutation=this.mutation.then(async()=>{
      if(this.closed)throw Error('实例正在停止。')
      if(!this.config||this.config.invalid)throw Error('此实例尚未配置公网远程会话。')
      if(this.config.enabled!==enabled){
        const config={...this.config,enabled}
        await save(file(this.home),config)
        this.config=config
      }
      if(enabled){clearTimeout(this.timer);this.start()}
      else await this.stop()
      return this.view()
    })
    this.mutation=mutation.catch(()=>{})
    return mutation
  }

  // Only the authenticated local control pipe can begin or complete a link.
  // The browser gets a short-lived challenge, never the instance credential.
  link(action,send=fetch){
    const mutation=this.mutation.then(async()=>{
      if(this.closed||this.config||!['prepare','finish'].includes(action))throw Error('当前入口不可重复绑定。')
      const identity=await this.identity.command('status')
      if(!identity.signedIn||!identity.accountId)throw Error('请先在此实例的「账号与模型」登录 OpenCoT ID。')
      const owner=identity.accountId
      if(action==='prepare'){
        if(!this.pending||this.pending.owner!==owner||this.pending.until<=Date.now()){
          this.pending={owner,agent:newId(),secret:randomBytes(32).toString('hex'),until:Date.now()+10*60_000}
        }
        const {agent,secret}=this.pending
        return {...this.view(),approvalUrl:signalSite+'/remote/link#'+agent+'.'+digest(secret)+'.'+digest(agent+'\n'+owner)}
      }
      if(this.pending?.owner!==owner||this.pending.until<=Date.now())throw Error('账号已变化或绑定请求已过期，请重新发起。')
      const {agent,secret}=this.pending
      const response=await send(signalSite+'/remote/link/finish',{
        method:'POST',redirect:'error',headers:{'Content-Type':'application/json'},
        body:JSON.stringify({agent,secret,owner}),signal:AbortSignal.timeout(8000)
      })
      if(response.status!==204)throw Error('请用此实例登录的账号在开发站确认绑定，然后重试。')
      const cfg={agent,secret,owner,enabled:true}
      if(await enrollment(this.home))throw Error('入口配置已变化，请重启本实例。')
      await save(file(this.home),cfg)
      this.config=cfg
      this.pending=undefined
      this.start()
      return this.view()
    })
    this.mutation=mutation.catch(()=>{})
    return mutation
  }

  async close(){
    this.closed=true
    await this.mutation
    await this.stop()
  }
}
