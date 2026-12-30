// SPDX-License-Identifier: MIT
// herdr-core generation 1, plain JSON-RPC only. No command, attachment, screen,
// title, user-provided endpoint, or terminal-supplied instruction leaves this adapter.
import {createConnection} from 'node:net'
import {createHash} from 'node:crypto'
import {isAbsolute,normalize} from 'node:path'
import {lstatSync} from 'node:fs'

const token=v=>createHash('sha256').update(JSON.stringify(v)).digest('hex')
const windows=process.platform==='win32'
const projectKey=value=>{
  if(typeof value!=='string'||!isAbsolute(value))return
  let path=normalize(value)
  if(windows)path=path.replace(/^\\\\\?\\/,'').toLowerCase()
  return token(path.replace(/[\\/]$/,''))
}
const samePath=(a,b)=>!!projectKey(a)&&projectKey(a)===(typeof b==='string'?projectKey(b):b?.project)
const error=()=>Error('无法验证 herdr-core 终端。请核对本机端点、服务标识、目录及协议版本。')
const legacy=()=>Error('该端点使用旧版 Herdr pane 协议。请指定支持第一代 terminal.list 及 events.subscribe 的 herdr-core。')
const verify=value=>{if(!value)throw error()}
const allowed=['terminal.list','events.subscribe']
const digest=s=>typeof s==='string'&&/^[a-f0-9]{64}$/.test(s)
const states=['lost','finished','shell','live','unconfirmed']
const reports=['busy','done','blocked','error','idle','working','waiting','running']
const addressOK=v=>typeof v==='string'&&/^t[1-9]\d{0,15}$/.test(v)
function endpoint(connect=true){
  const socket=process.env.OPENCOT_HC_SOCKET
  verify(socket&&isAbsolute(socket)&&socket.length<=240)
  if(windows)verify(/^\\\\\.\\pipe\\herdr-core-[\w.-]+$/i.test(socket))
  else if(connect){
    const info=lstatSync(socket)
    verify(info.isSocket()&&info.uid===process.getuid()&&!(info.mode&0o077))
  }
  return socket
}
export function terminalIdentity(){
  const identity=process.env.OPENCOT_HC_ID
  if(!identity||identity.length>160||!process.env.OPENCOT_HC_SOCKET)return
  try{return token([endpoint(false),identity])}catch{return}
}
function observed(row,root,coreId){
  const {address,created_ms:born,pid,foreground:fg}=row
  if(!addressOK(address)||!Number.isSafeInteger(born)||!samePath(row.cwd,root)||
    fg?.cwd&&!samePath(fg.cwd,root)||!['live','finished'].includes(row.state))return
  const shell=/^(?:-?(?:ba|z|da|fi|k)?sh|cmd|powershell|pwsh)(?:\.exe)?$/i.test(fg?.name??'')
  const lost=['holder_lost','host_shutdown','stopped_by_restart','server_stop'].includes(row.reason)
  const state=lost?'lost':row.state==='finished'?'finished':row.reason||!Number.isSafeInteger(pid)||pid<=0?'lost':
    !Number.isSafeInteger(fg?.pid)||fg.pid<=0?'unconfirmed':shell?'shell':'live'
  const report=state==='live'&&reports.includes(row.status?.state)?row.status.state:undefined
  return {address,born,id:token([coreId,address,born]),root:token(pid??null),process:token([pid,fg?.pid]),state,report,at:Date.now()}
}

// A new snapshot after reconnect is authoritative. Events only invalidate it,
// never assign privileges, synthesize approval or assert that work succeeded.
export function watchTerminals(root,selection,changed=()=>{}){
  const path=endpoint(),identity=process.env.OPENCOT_HC_ID
  verify(identity&&identity.length<=160)
  return new Promise((resolve,reject)=>{
    const socket=createConnection(path)
    let buffer='',id=0,ready=false,seq=-1
    const timer=setTimeout(stop,2500)
    function stop(){
      if(socket.destroyed&&ready)return
      clearTimeout(timer)
      socket.destroy()
      if(!ready)reject(error())
    }
    const send=(method,params={})=>socket.write(JSON.stringify({jsonrpc:'2.0',id:++id,method,params})+'\n')
    socket.setTimeout(22000,stop)
    socket.on('error',stop)
    socket.on('close',()=>{clearTimeout(timer);if(!ready)reject(error());else if(selection)changed()})
    socket.once('connect',()=>send('hello',{generation:1,framed:false}))
    socket.setEncoding('utf8')
    socket.on('data',chunk=>{
      try{
        buffer+=chunk
        verify(buffer.length<2*1024*1024)
        let end
        while((end=buffer.indexOf('\n'))>=0){
          const msg=JSON.parse(buffer.slice(0,end));buffer=buffer.slice(end+1)
          verify(msg.jsonrpc==='2.0')
          if(ready){
            if(Number.isSafeInteger(msg.params?.seq)){
              if(msg.params.seq<=seq&&msg.method!=='missed')continue
              seq=msg.params.seq
            }
            if(msg.method==='missed'||msg.method==='event'&&msg.params?.terminal===selection.address&&
              ['lost','removed','finished','restarted','status','turn','foreground','created'].includes(msg.params.type))return stop()
            continue
          }
          const r=msg.result
          verify(msg.id===id&&r)
          if(id===1){
            if(r.generation===0||r.methods?.includes?.('pane.list')&&!r.methods?.includes?.('terminal.list')){
              reject(legacy())
              return stop()
            }
            verify(r.generation===1&&r.core?.id===identity&&!r.framed&&Array.isArray(r.methods)&&allowed.every(m=>r.methods.includes(m)))
            // Without "on", hc also forwards a list to linked machines.
            send(selection?'events.subscribe':'terminal.list',selection?{terminal:selection.address}:{all:true,on:identity})
            continue
          }
          verify(Array.isArray(r.terminals)&&r.terminals.length<=5000)
          const list=r.terminals.map(x=>observed(x,root,identity)).filter(Boolean)
          if(selection)verify(list.length===1&&list[0].id===selection.id&&Number.isSafeInteger(r.seq))
          seq=r.seq
          clearTimeout(timer)
          ready=true
          resolve({list,stop})
          if(!selection)return stop()
        }
      }catch{stop()}
    })
  })
}

// The Windows service never connects to an interactive user's pipe. Its
// authorized user executor accepts a project digest and opaque selection only.
export class TerminalObserver{
  constructor(){
    this.identity=terminalIdentity()
    this.watches=new Map()
  }
  close(){
    this.identity=undefined
    for(const item of this.watches.values())item.close()
  }
  async exchange(args){
    const {project,watch,forget}=args??{}
    verify(this.identity&&this.identity===terminalIdentity()&&digest(project)&&
      Object.keys(args).every(k=>['project','watch','forget'].includes(k)))
    if(!watch){
      verify(forget===undefined)
      return {rows:(await watchTerminals({project})).list.slice(0,80)}
    }
    verify(Array.isArray(watch)&&watch.length<=12&&(forget===undefined||forget===true))
    const rows=await Promise.all(watch.map(async selection=>{
      verify(addressOK(selection?.address)&&digest(selection.id)&&Object.keys(selection).length===2)
      const key=project+':'+selection.id
      const old=this.watches.get(key)
      if(forget){old?.close();return}
      if(old){
        old.lease.refresh()
        await old.ready
        return this.watches.get(key)===old?old.row:undefined
      }
      verify(this.watches.size<48)
      const ready=Promise.withResolvers()
      const item={ready:ready.promise,close:()=>{
        if(this.watches.get(key)===item)this.watches.delete(key)
        clearTimeout(item.lease)
        item.stop?.()
      }}
      item.lease=setTimeout(item.close,20000).unref()
      this.watches.set(key,item)
      try{
        const {list,stop}=await watchTerminals({project},selection,item.close)
        if(this.watches.get(key)!==item||this.identity!==terminalIdentity()){stop();return}
        item.stop=stop
        return item.row=list[0]
      }catch{item.close()}finally{ready.resolve()}
    }))
    return {rows:rows.filter(Boolean)}
  }
}

function source(b,ctx){
  if(!ctx.core.service){
    const identity=terminalIdentity()
    return {enabled:!!identity,permit:identity}
  }
  const x=b.terminalExecutor
  if(!x?.enabled)return {enabled:false}
  const w=x.pc.runtime.nativeWorker
  const worker=x.online&&digest(w?.terminalObserver)&&!w.closed?w:undefined
  return {enabled:!!worker,worker,version:x.revocations,permit:worker&&token([worker.terminalObserver,x.revocations])}
}
const select=({address,id})=>({address,id})
async function readExecutor(b,ctx,access,watch,forget){
  const {worker,permit}=access
  verify(worker)
  const {rows}=await worker.observeTerminals({project:projectKey(ctx.path),
    ...(watch?{watch:watch.map(select)}:{}),...(forget?{forget:true}:{})})
  const live=source(b,ctx)
  verify(live.worker===worker&&live.permit===permit&&Array.isArray(rows)&&rows.length<=(watch?.length??80))
  return rows.map(({address,born,id,root,process,state,report,at})=>{
    verify(addressOK(address)&&Number.isSafeInteger(born)&&digest(id)&&digest(process)&&digest(root)&&
      states.includes(state)&&(report===undefined||reports.includes(report))&&Number.isSafeInteger(at)&&at>0&&at<=Date.now()+60000&&
      (!watch||watch.some(w=>w.id===id&&w.address===address)))
    return {address,born,id,root,process,state,report,at}
  })
}
const pools=new WeakMap()
const shared=new WeakMap()
// A card owns a lease, not a socket. Two cards observing the same verified
// terminal in one project must share both the handshake and invalidations.
async function subscribe(b,ctx,pin,remove){
  if(!shared.has(b))shared.set(b,new Map())
  const all=shared.get(b),key=ctx.scope+'/'+pin.id+'/'+pin.pin.permit
  let watch=all.get(key)
  if(!watch){
    watch={listeners:new Set()}
    all.set(key,watch)
    const clear=()=>{
      if(all.get(key)===watch)all.delete(key)
      for(const listener of watch.listeners)listener()
      watch.listeners.clear()
    }
    watch.ready=Promise.resolve().then(()=>watchTerminals(ctx.path,pin,clear)).catch(e=>{clear();throw e})
  }
  watch.listeners.add(remove)
  const {list,stop}=await watch.ready
  return {list,stop:()=>{
    watch.listeners.delete(remove)
    if(!watch.listeners.size){
      if(all.get(key)===watch)all.delete(key)
      stop()
    }
  }}
}
function pool(b){
  if(!pools.has(b)){
    b.db.exec(`CREATE TABLE IF NOT EXISTS board_terminals(scope TEXT,card TEXT,id TEXT,address TEXT,initial TEXT,checked INTEGER,PRIMARY KEY(scope,card));
      CREATE TABLE IF NOT EXISTS board_terminal_watch(scope TEXT,card TEXT,id TEXT,session TEXT,PRIMARY KEY(scope,card));
      CREATE TABLE IF NOT EXISTS board_terminal_drafts(scope TEXT,card TEXT,id TEXT,address TEXT,permit TEXT,expires INTEGER,subject TEXT,PRIMARY KEY(scope,card))`)
    if(!b.db.prepare('PRAGMA table_info(board_terminal_drafts)').all().some(c=>c.name==='subject'))
      b.db.exec('ALTER TABLE board_terminal_drafts ADD COLUMN subject TEXT')
    b.db.prepare('DELETE FROM board_terminal_drafts WHERE expires<=? OR subject IS NULL').run(Date.now())
    pools.set(b,new Map())
  }
  return pools.get(b)
}
function pinned(b,ctx,board){
  pool(b)
  const access=source(b,ctx)
  return b.db.prepare('SELECT t.*,w.session AS watching FROM board_terminals t LEFT JOIN board_terminal_watch w USING(scope,card,id) WHERE t.scope=? ORDER BY card').all(ctx.scope)
    .filter(r=>{
      if(!board.cards.some(c=>c.id===r.card))return false
      try{r.pin=JSON.parse(r.initial)}catch{return false}
      const allowed=digest(r.pin?.permit)&&((access.enabled&&access.permit===r.pin.permit)||
        (!access.enabled&&access.version!==undefined&&access.version===r.pin.version))
      if(!allowed)pool(b).get(ctx.scope+'/'+r.card)?.close()
      return allowed
    })
}
export function terminalSnapshot(b,ctx,board){
  const {enabled,worker,permit}=source(b,ctx)
  const rows=pinned(b,ctx,board)
  const drafts=enabled?b.db.prepare('SELECT card,id,address,expires FROM board_terminal_drafts WHERE scope=? AND permit=? AND expires>? ORDER BY card')
    .all(ctx.scope,permit,Date.now()).filter(r=>board.cards.some(c=>c.id===r.card)):[]
  const observations=rows.map(r=>{
    const item=pool(b).get(ctx.scope+'/'+r.card)
    const recent=enabled&&item?.worker===worker&&item?.id===r.id?item.row:undefined
    const state=!enabled?'observer-offline':!recent?'lost':recent.state==='shell'&&r.pin.root!==recent.root?'recovered-shell':
      recent.state==='live'&&r.pin.root!==recent.root?'recovered':
      recent.state==='live'&&r.pin.process!==recent.process?'changed':recent.state
    return {card:r.card,address:r.address,state,background:!!r.watching,report:state==='live'?recent.report:undefined,at:recent?.at??r.checked}
  })
  return {enabled,observations,drafts,version:token([enabled,rows.map(r=>[r.card,r.id,r.watching]),drafts])}
}
export async function refreshTerminals(b,ctx,board,recheck,background=false){
  const access=source(b,ctx)
  const watchers=pool(b)
  const pins=pinned(b,ctx,board).filter(r=>!background||r.watching===ctx.session).slice(0,12)
  if(!access.enabled||!pins.length)return
  if(access.worker){
    const rows=await readExecutor(b,ctx,access,[...new Map(pins.map(p=>[p.id,p])).values()]).catch(()=>[])
    recheck()
    const current=pinned(b,ctx,board)
    for(const r of pins){
      if(!current.some(p=>p.card===r.card&&p.id===r.id&&(!background||p.watching===ctx.session)))continue
      const key=ctx.scope+'/'+r.card
      watchers.get(key)?.close()
      const row=rows.find(x=>x.id===r.id)
      if(!row)continue
      const item={row,id:r.id,worker:access.worker,close:()=>{
        clearTimeout(item.lease)
        if(watchers.get(key)===item)watchers.delete(key)
      }}
      item.lease=setTimeout(item.close,20000).unref()
      watchers.set(key,item)
      b.db.prepare('UPDATE board_terminals SET checked=? WHERE scope=? AND card=? AND id=?').run(row.at,ctx.scope,r.card,r.id)
    }
    return
  }
  await Promise.all(pins.map(async r=>{
    const key=ctx.scope+'/'+r.card
    const existing=watchers.get(key)
    if(existing?.id===r.id){
      existing.lease.refresh()
      return existing.ready
    }
    existing?.close()
    const remove=()=>{
      if(watchers.get(key)===item)watchers.delete(key)
      clearTimeout(item.lease)
    }
    const ready=Promise.withResolvers()
    const item={id:r.id,ready:ready.promise,close:()=>{remove();item.stop?.()}}
    item.lease=setTimeout(item.close,20000).unref()
    watchers.set(key,item)
    try{
      const {list,stop}=await subscribe(b,ctx,r,remove)
      item.stop=stop
      recheck()
      if(watchers.get(key)!==item)return stop()
      item.row=list[0]
      b.db.prepare('UPDATE board_terminals SET checked=? WHERE scope=? AND card=? AND id=?').run(item.row.at,ctx.scope,r.card,r.id)
    }catch{item.close()}finally{ready.resolve()}
  }))
}
const monitoring=new WeakMap()
function backgroundGroups(b,core){
  const groups=[]
  if(!b?.context||!b.profile)return groups
  pool(b)
  const watching=b.db.prepare(`SELECT w.scope,w.card,w.id,w.session FROM board_terminal_watch w
    JOIN project_boards p ON w.scope=p.scope WHERE p.profile=? ORDER BY w.scope,w.session,w.card`).all(b.profile)
  const sessions=new Map()
  for(const row of watching){
    try{
      const key=row.scope+'/'+row.session
      let group=sessions.get(key)
      if(!group){
        const ctx=b.context(core,row.session)
        verify(ctx.scope===row.scope)
        const board=JSON.parse(b.row(row.scope).body)
        const pins=pinned(b,ctx,board)
        group={ctx,board,pins,cards:new Set()}
        sessions.set(key,group)
      }
      if(!group.board.cards.some(c=>c.id===row.card)){
        // Archiving a round retires its subscriptions. An offline
        // executor or temporary directory outage does not retire consent.
        for(const table of ['board_terminal_watch','board_terminal_drafts','board_terminals'])
          b.db.prepare('DELETE FROM '+table+' WHERE scope=? AND card=?').run(row.scope,row.card)
        pool(b).get(row.scope+'/'+row.card)?.close()
        continue
      }
      verify(group.pins.some(p=>p.card===row.card&&p.id===row.id&&p.watching===row.session))
      if(!group.cards.size)groups.push(group)
      group.cards.add(row.card)
    }catch{
      pool(b).get(row.scope+'/'+row.card)?.close()
    }
  }
  return groups
}
export function monitorTerminals(b,core,now=Date.now()){
  if(!b?.context||!b.profile)return
  let state=monitoring.get(b)
  if(!state){state={next:0,pending:new Set()};monitoring.set(b,state)}
  if(state.next>now)return
  state.next=now+4000
  const runs=[]
  for(const {ctx,board} of backgroundGroups(b,core)){
    const key=ctx.scope+'/'+ctx.session
    if(state.pending.has(key))continue
    state.pending.add(key)
    const check=()=>verify(monitoring.get(b)===state&&b.context(core,ctx.session).scope===ctx.scope)
    runs.push(refreshTerminals(b,ctx,board,check,true).finally(()=>state.pending.delete(key)))
  }
  return Promise.allSettled(runs)
}
export function closeTerminals(b){
  if(!b)return
  monitoring.delete(b)
  for(const item of pools.get(b)?.values()??[])item.close()
}
export function terminalWaiting(b,core){
  const out=[],seen=new Set()
  for(const {ctx,board,pins,cards} of backgroundGroups(b,core)){
    for(const item of terminalSnapshot(b,ctx,board).observations){
      if(!cards.has(item.card)||!['waiting','blocked'].includes(item.report))continue
      const ref=token([ctx.scope,pins.find(p=>p.card===item.card).id])
      if(seen.has(ref))continue
      seen.add(ref)
      const card=board.cards.find(c=>c.id===item.card)
      out.push({session:ctx.session,token:item.card,revision:ref,updated:item.at,state:'waiting',
        label:'请回终端核对 · '+String(card.title??'').slice(0,44)})
    }
  }
  return out
}
export async function terminalAction(b,ctx,o,recheck){
  recheck()
  pool(b)
  const key=ctx.scope+'/'+o.id
  const access=source(b,ctx)
  const discard=()=>b.db.prepare('DELETE FROM board_terminal_drafts WHERE scope=? AND card=?').run(ctx.scope,o.id)
  if(o.op==='project-forget-draft'){
    discard()
    return b.view(ctx)
  }
  if(o.op==='project-watch'){
    const {board,stamp}=b.data(ctx)
    const pin=pinned(b,ctx,board).find(p=>p.card===o.id)
    verify(stamp===o.revision&&pin&&typeof o.enabled==='boolean')
    if(o.enabled){
      verify(access.enabled&&ctx.session)
      b.db.prepare('INSERT OR REPLACE INTO board_terminal_watch VALUES(?,?,?,?)').run(ctx.scope,o.id,pin.id,ctx.session)
      await refreshTerminals(b,ctx,board,recheck,true)
    }else{
      b.db.prepare('DELETE FROM board_terminal_watch WHERE scope=? AND card=?').run(ctx.scope,o.id)
      pool(b).get(key)?.close()
      if(access.worker)await readExecutor(b,ctx,access,[pin],true).catch(()=>{})
    }
    recheck()
    return b.view(ctx)
  }
  if(o.op==='project-detach'){
    b.db.prepare('DELETE FROM board_terminal_watch WHERE scope=? AND card=?').run(ctx.scope,o.id)
    discard()
    pool(b).get(key)?.close()
    const row=b.db.prepare('DELETE FROM board_terminals WHERE scope=? AND card=? RETURNING address,id').get(ctx.scope,o.id)
    if(row&&access.worker)await readExecutor(b,ctx,access,[row],true).catch(()=>{})
    recheck()
    return b.view(ctx)
  }
  verify(access.enabled)
  const list=access.worker?await readExecutor(b,ctx,access):(await watchTerminals(ctx.path)).list
  recheck()
  verify(source(b,ctx).permit===access.permit)
  if(o.op==='project-terminals')return {...b.view(ctx),terminals:list.map(({process:_,root:__,...row})=>row).slice(0,80)}
  const {board,stamp}=b.data(ctx)
  const row=list.find(x=>x.id===o.externalId)
  verify(['project-draft','project-attach'].includes(o.op)&&row&&stamp===o.revision&&board.cards.some(c=>c.id===o.id)&&
    pinned(b,ctx,board).filter(x=>x.card!==o.id).length<12)
  const draft=b.db.prepare('SELECT * FROM board_terminal_drafts WHERE scope=? AND card=? AND permit=? AND expires>?')
    .get(ctx.scope,o.id,access.permit,Date.now())
  const subject=token([row.root,row.process])
  if(o.op==='project-draft'){
    if(draft?.id!==row.id||draft.subject!==subject)b.db.prepare('INSERT OR REPLACE INTO board_terminal_drafts VALUES(?,?,?,?,?,?,?)')
      .run(ctx.scope,o.id,row.id,row.address,access.permit,Date.now()+600000,subject)
    return b.view(ctx)
  }
  if(o.draft===true)verify(draft?.id===row.id&&draft.subject===subject)
  discard()
  const same=pinned(b,ctx,board).find(r=>r.card===o.id&&r.id===row.id)
  if(same&&(!o.draft||same.pin.root===row.root&&same.pin.process===row.process))return b.view(ctx)
  b.db.prepare('DELETE FROM board_terminal_watch WHERE scope=? AND card=?').run(ctx.scope,o.id)
  pool(b).get(key)?.close()
  const initial=JSON.stringify({permit:access.permit,version:access.version,root:row.root,process:row.process})
  b.db.prepare('INSERT OR REPLACE INTO board_terminals VALUES(?,?,?,?,?,?)').run(ctx.scope,o.id,row.id,row.address,initial,row.at)
  await refreshTerminals(b,ctx,board,recheck)
  recheck()
  return b.view(ctx)
}
