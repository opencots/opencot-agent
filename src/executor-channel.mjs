// SPDX-License-Identifier: MIT
// An elevated daemon's control pipe is not accessible to medium-integrity
// clients. The daemon instead dials an executor-owned desktop-only pipe.
// Keep the owner management ACL intact. Both peers must have the current
// per-user login secret AND the current instance control file.
import {createConnection,createServer} from 'node:net'
import {createHash,createHmac,randomBytes,timingSafeEqual} from 'node:crypto'
import {readFileSync,lstatSync} from 'node:fs'
import {join,resolve,isAbsolute} from 'node:path'
import {instanceRoot} from './instances.mjs'

const hex=s=>typeof s==='string'&&/^[a-f0-9]{64}$/.test(s)
const fresh=()=>randomBytes(32).toString('hex')
const fail=()=>Error('用户执行器连接已断开。')
export const rootKey=home=>createHash('sha256').update(resolve(home).toLowerCase()).digest('hex').slice(0,32)
export function executorFolder(key){
  const local=process.env.LOCALAPPDATA
  if(!local||!isAbsolute(local)||!/^[a-f0-9]{32}$/.test(key))throw fail()
  return join(local,'OpenCoT','UserExecutor',key)
}
export function jsonFile(file){
  const st=lstatSync(file)
  if(!st.isFile()||st.nlink!==1||st.size>8192)throw fail()
  return JSON.parse(readFileSync(file,'utf8'))
}
export function controllerToken(home){
  const {token}=jsonFile(join(home,'control.json'))
  if(!hex(token))throw fail()
  return token
}
function channel(key,token){
  if(!hex(key)||!hex(token))throw fail()
  const sign=text=>createHmac('sha256',key).update(token).update(text).digest('hex')
  const verify=(text,tag)=>hex(tag)&&timingSafeEqual(Buffer.from(sign(text)),Buffer.from(tag))
  return {name:'\\\\.\\pipe\\opencot-desktop-'+sign('endpoint'),sign,verify}
}
function read(socket,receive){
  let buf=''
  socket.on('error',()=>socket.destroy())
  socket.setEncoding('utf8')
  socket.on('data',data=>{
    buf+=data
    if(buf.length>7*1024*1024)return socket.destroy()
    for(let i;(i=buf.indexOf('\n'))>=0;){
      try{receive(JSON.parse(buf.slice(0,i)))}catch{return socket.destroy()}
      buf=buf.slice(i+1)
    }
  })
}
function send(socket,body){
  if(!socket.destroyed)socket.write(JSON.stringify(body)+'\n')
}

// Only the local daemon runs this side. There is no generic IPC forwarding.
export function desktopDial(home,token,handle){
  const file=join(executorFolder(rootKey(instanceRoot(home))),'online.json')
  let socket,closed=false
  function connect(){
    if(socket||closed)return
    try {
      const {key}=jsonFile(file)
      const c=channel(key,token)
      const s=socket=createConnection(c.name)
      let hello=fresh(),running=false,relay
      s.on('close',()=>{
        if(relay)void handle({method:'desktop',action:'detach',id:relay}).catch(()=>{})
        socket=null
      })
      s.setTimeout(5000,()=>s.destroy())
      s.once('connect',()=>send(s,{hello}))
      read(s,m=>{
        if(hello){
          if(!hex(m.challenge)||!c.verify('user:'+hello+m.challenge,m.tag))return s.destroy()
          send(s,{ok:c.sign('daemon:'+m.challenge+hello)})
          hello=null
          s.setTimeout(32000)
          return
        }
        if(running||!['discover','attach','next','detach'].includes(m.action))return s.destroy()
        if(m.action==='attach'&&(relay||m.options?.executor!==true))return s.destroy()
        if(['next','detach'].includes(m.action)&&(!relay||m.id!==relay))return s.destroy()
        running=true
        const {action,id,options}=m
        void handle({method:'desktop',action,id,options}).then(result=>{
          if(action==='attach'){
            relay=result.id
            if(s.destroyed)void handle({method:'desktop',action:'detach',id:relay}).catch(()=>{})
          }
          running=false
          send(s,{result})
        }).catch(()=>s.destroy())
      })
    }catch{/* No executor for this user or the session is ending. */}
  }
  connect()
  const timer=setInterval(connect,2300)
  timer.unref()
  return ()=>{closed=true;clearInterval(timer);socket?.destroy()}
}

// The user process accepts exactly one mutually authenticated daemon for
// this profile. A lost reply closes the channel; no packet is ever replayed.
export async function desktopChannel(key,token,signal,run){
  const c=channel(key,token)
  const clients=new Set()
  let active
  await new Promise((done,failed)=>{
    const timeout=setTimeout(()=>close(),7000)
    const close=()=>{
      clearTimeout(timeout)
      for(const s of clients)s.destroy()
      server.close()
      signal.removeEventListener('abort',close)
      done()
    }
    const server=createServer(s=>{
      clients.add(s)
      s.setTimeout(5000,()=>s.destroy())
      let hello,challenge=fresh(),pending
      s.on('close',()=>{
        clients.delete(s)
        pending?.reject(fail())
        if(active===s)close()
      })
      read(s,m=>{
        if(!hello){
          if(!hex(m.hello))return s.destroy()
          hello=m.hello
          return send(s,{challenge,tag:c.sign('user:'+hello+challenge)})
        }
        if(challenge){
          if(active||!c.verify('daemon:'+challenge+hello,m.ok))return s.destroy()
          challenge=null
          clearTimeout(timeout)
          active=s
          s.setTimeout(32000)
          const call=(action,id,options)=>{
            if(pending||s.destroyed)throw fail()
            pending=Promise.withResolvers()
            send(s,{action,id,options})
            return pending.promise
          }
          void Promise.resolve().then(()=>run(call)).catch(()=>{}).finally(()=>s.destroy())
          return
        }
        if(!pending)return s.destroy()
        pending.resolve(m.result)
        pending=null
      })
    })
    server.maxConnections=4
    server.once('error',e=>{failed(e);close()})
    server.listen(c.name)
    signal.addEventListener('abort',close,{once:true})
    if(signal.aborted)close()
  })
}
