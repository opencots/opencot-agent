// SPDX-License-Identifier: MIT
// Local, read-only observation. No process discovery, shell access, raw event,
// prompt, path or file name is sent to a client. A log is not proof of liveness.
import {closeSync,fstatSync,lstatSync,openSync,readSync,readdirSync,realpathSync} from 'node:fs'
import {homedir} from 'node:os'
import {join,relative,isAbsolute,resolve} from 'node:path'
import {createHash} from 'node:crypto'

const missing='Codex 会话不可用，请在项目目录中启动并重新选择。'
function check(ok){if(!ok)throw Error(missing)}
const pattern=/^(\d{4})\/(\d{2})\/(\d{2})\/rollout-\d{4}-\d\d-\d\dT\d\d-\d\d-\d\d-([a-f\d]{8}(?:-[a-f\d]{4}){3}-[a-f\d]{12})\.jsonl$/i
const validPath=path=>!relative(path,realpathSync.native(path))
const sameFile=(a,b)=>a.dev===b.dev&&a.ino===b.ino&&b.isFile()&&b.nlink===1
const recent=15*60_000
const maxBlock=192*1024
const digest=s=>createHash('sha256').update(s).digest('hex')
const uuid=/^[a-f\d]{8}(?:-[a-f\d]{4}){3}-[a-f\d]{12}$/i
const digestPath=p=>digest(process.platform==='win32'?resolve(p).toLowerCase():resolve(p))
function read(fd,start,size){
  const buffer=Buffer.allocUnsafe(size)
  const bytes=readSync(fd,buffer,0,size,start)
  return buffer.toString('utf8',0,bytes)
}
function stateFrom(text,updated,now){
  let state='unknown',question
  for(const line of text.split('\n')){
    let record
    try{record=JSON.parse(line)}catch{continue}
    const {type,payload:p}=record??{}
    if(type==='event_msg'){
      if(p?.type==='task_started'||p?.type==='turn_started'){state='running';question=null}
      if(p?.type==='task_complete'||p?.type==='turn_complete'||p?.type==='turn_aborted'){
        state='idle';question=null
      }
      if(p?.type==='request_user_input'){state='waiting';question=p.call_id}
    }
    if(type!=='response_item'||!p)continue
    if(p.type==='function_call'){
      question=p.name==='request_user_input'?p.call_id:null
      state=question?'waiting':'running'
    }
    if(p.type==='function_call_output'&&(!question||p.call_id===question)){
      state='running';question=null
    }
  }
  if(updated>now+60_000||(state!=='idle'&&updated<now-recent))return 'unknown'
  return state
}

export class CodexObserver {
  constructor(root=join(process.env.CODEX_HOME||join(homedir(),'.codex'),'sessions')){
    this.root=root
    this.last=new Map()
  }
  inspect(file,project,previous){
    const match=pattern.exec(file)
    check(match&&isAbsolute(this.root)&&(typeof project==='string'?isAbsolute(project):!!project?.digest))
    const path=join(this.root,file)
    const stat=lstatSync(path)
    check(stat.isFile()&&stat.nlink===1&&validPath(path))
    const fd=openSync(path,'r')
    try{
      const info=fstatSync(fd)
      const pin=[info.dev,info.ino,info.birthtimeMs].join('-')
      check(sameFile(stat,info)&&validPath(path)&&(!previous||previous.pin===pin))
      const key=JSON.stringify([project,file,pin,info.size,info.mtimeMs,info.ctimeMs])
      const cached=this.last.get(key)
      if(cached&&Date.now()-cached.at<2500)return cached.row
      const header=read(fd,0,Math.min(info.size,maxBlock)).split('\n',1)[0]
      const {type,payload}=JSON.parse(header)
      check(type==='session_meta'&&payload.id===match[4]&&typeof payload.cwd==='string'&&isAbsolute(payload.cwd))
      check(typeof project==='string'?!relative(project,payload.cwd):digestPath(payload.cwd)===project.digest)
      const start=Math.max(0,info.size-maxBlock)
      const tail=read(fd,start,info.size-start)
      const updated=Math.floor(info.mtimeMs)
      const state=stateFrom(start?tail.slice(tail.indexOf('\n')+1):tail,updated,Date.now())
      const row={file,pin,codexId:payload.id,state,updated}
      if(this.last.size>=128)this.last.delete(this.last.keys().next().value)
      this.last.set(key,{row,at:Date.now()})
      return row
    }finally{closeSync(fd)}
  }
  // No recursive walk of project content. Bound the number of day folders
  // and logs inspected, and never resolve a caller-supplied absolute path.
  recent(project,requested){
    const root=this.root
    const names=(path,mask)=>{
      try{
        check(isAbsolute(path)&&validPath(path)&&lstatSync(path).isDirectory())
        return readdirSync(path).filter(s=>mask.test(s)).sort().reverse()
      }catch{return []}
    }
    const rows=[]
    let days=0,opened=0
    for(const y of names(root,/^\d{4}$/).slice(0,3))
      for(const m of names(join(root,y),/^(0[1-9]|1[0-2])$/))
        for(const d of names(join(root,y,m),/^[0-3]\d$/)){
          if(++days>90)return rows
          for(const name of names(join(root,y,m,d),/^rollout-.*\.jsonl$/i)){
            const file=[y,m,d,name].join('/')
            const match=pattern.exec(file)
            if(!match||(requested&&!requested.includes(match[4])))continue
            if(++opened>64)return rows
            try{
              const row=this.inspect(file,project)
              rows.push(row)
              if(requested&&rows.length>=requested.length||rows.length>=24)return rows
            }catch{/* unrelated, malformed, unavailable or rotated */}
          }
        }
    return rows
  }
  discover(project){
    return this.recent(project).map(({codexId,state,updated})=>({codexId,state,updated})).sort((a,b)=>b.updated-a.updated)
  }
  bind(project,id){
    try{
      check(typeof id==='string'&&/^[\da-f-]{36}$/i.test(id))
      const row=this.recent(project,[id])[0]
      check(row?.codexId===id)
      return row
    }catch{throw Error(missing)}
  }
  status(project,binding){
    try{
      const {updated,state,codexId}=this.inspect(binding.file,project,binding)
      check(codexId===binding.codexId)
      return {updated,state}
    }catch{return {updated:binding.updated,state:'unknown'}}
  }
  // A service running under a different Windows identity sends a directory
  // digest and optional IDs only. No service-supplied path is ever opened.
  exchange(packet){
    const {project,ids}=packet??{}
    check(typeof project==='string'&&/^[a-f\d]{64}$/.test(project)&&Object.keys(packet).every(k=>['project','ids'].includes(k)))
    check(ids===undefined||Array.isArray(ids)&&ids.length>0&&ids.length<=8&&ids.every(x=>typeof x==='string'&&uuid.test(x)))
    return {rows:this.recent({digest:project},ids).map(({codexId,pin,state,updated})=>({codexId,pin:digest(pin),state,updated}))}
  }
}

// Never trust relay replies as authority. Drop unrecognised data, require
// the same agent, controller and revocation version at both ends of a read.
export class ServiceObserver {
  constructor(executor){
    this.executor=executor
    this.latest=new Map()
    this.pending=new Map()
  }
  worker(){
    const x=this.executor,w=x.pc.runtime.nativeWorker
    return x.enabled&&x.online&&w?.codexObserver===true&&!w.closed?w:null
  }
  async read(path,ids){
    const worker=this.worker(),version=this.executor.revocations
    check(worker)
    const {rows}=await worker.observeCodex({project:digestPath(path),ids})
    check(this.worker()===worker&&this.executor.revocations===version&&Array.isArray(rows)&&rows.length<=(ids?.length??24))
    return rows.map(({codexId,pin,state,updated})=>{
      check(typeof codexId==='string'&&uuid.test(codexId)&&(!ids||ids.includes(codexId))&&
        typeof pin==='string'&&/^[a-f\d]{64}$/.test(pin)&&['running','waiting','idle','unknown'].includes(state)&&
        Number.isSafeInteger(updated)&&updated>0&&updated<=Date.now()+60_000)
      return {codexId,pin,state,updated,version}
    })
  }
  async discover(path){
    return (await this.read(path)).map(({codexId,state,updated})=>({codexId,state,updated}))
  }
  async bind(path,id){
    check(typeof id==='string'&&uuid.test(id))
    const [row]=await this.read(path,[id])
    check(row)
    return row
  }
  // The synchronous attention list never blocks the controller. Start a
  // bounded refresh on demand, with an explicit unknown status until proof.
  observe(scope,path,items){
    const worker=this.worker()
    const live=items.filter(x=>x.version===this.executor.revocations)
    const key=hashBindings(scope,live)
    const previous=this.latest.get(key)
    const age=worker&&previous?.worker===worker?Date.now()-previous.at:Infinity
    if(worker&&live.length&&age>5000&&!this.pending.has(key)&&this.pending.size<2){
      const pending=this.read(path,live.map(x=>x.codexId)).then(rows=>{
        if(this.latest.size>=64)this.latest.delete(this.latest.keys().next().value)
        this.latest.set(key,{worker,rows,at:Date.now()})
      }).catch(()=>{}).finally(()=>this.pending.delete(key))
      this.pending.set(key,pending)
    }
    return items.map(x=>{
      const status=age<12000&&previous.rows.find(r=>r.codexId===x.codexId&&r.pin===x.pin&&x.version===r.version)
      return {id:x.id,label:x.label,state:status?.state??'unknown',updated:status?.updated??x.updated}
    })
  }
  async refresh(scope,path,items){
    this.observe(scope,path,items)
    const key=hashBindings(scope,items.filter(x=>x.version===this.executor.revocations))
    await this.pending.get(key)
  }
}
const hashBindings=(scope,items)=>digest(JSON.stringify([scope,items.map(x=>[x.id,x.version])]))
