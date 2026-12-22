// SPDX-License-Identifier: MIT
// Local, owner-enrolled MCP stdio tools. Configuration and executable paths
// never come from a model, a remote console, or a downloaded plugin.
import {spawn} from 'node:child_process'
import {createHash,randomUUID} from 'node:crypto'
import {lstatSync,readFileSync,realpathSync} from 'node:fs'
import {dirname,isAbsolute,relative,resolve,sep} from 'node:path'
import {version} from './profile.mjs'
import {ensure} from './work-files.mjs'

const object=x=>x!==null&&typeof x==='object'&&!Array.isArray(x)
const hash=bytes=>createHash('sha256').update(bytes).digest('hex')
const safe=s=>typeof s==='string'&&/^[a-zA-Z0-9_.-]{1,64}$/.test(s)&&!['__proto__','prototype','constructor'].includes(s)
const changed='MCP 服务、入口文件或工具声明已变化，请在本机重新登记并确认。'
const invalid='MCP 参数不符合已登记工具的输入格式。'
const problem='MCP 响应异常或超时，请核对本机服务。若已发出调用，先检查实际结果。'
const protectedData=/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]|-----BEGIN [^-\n]*PRIVATE KEY|bearer\s+\S+|(?:password|secret|token|api[_-]?key)\s*[:=]|sk-[a-z0-9_-]{16,}/iu
const protocols=['2025-11-25','2025-06-18','2025-03-26','2024-11-05']

function checkFile(config,workspace){
  const {entry,sha256}=config
  ensure(typeof entry==='string'&&isAbsolute(entry)&&entry.endsWith('.mjs')&&entry.length<=512&&
    !/[*?,\0\r\n]/.test(entry)&&!entry.startsWith('\\\\')&&/^[a-f0-9]{64}$/.test(sha256),changed)
  const path=resolve(entry)
  const inside=relative(workspace,path)
  ensure(inside.startsWith('..'+sep)||isAbsolute(inside),'请将已审核的 MCP 入口放在模型工作区以外。')
  try{
    const stat=lstatSync(path)
    ensure(path===entry&&stat.isFile()&&stat.nlink===1&&stat.size<=2*1024*1024&&
      realpathSync.native(path)===path&&hash(readFileSync(path))===sha256,changed)
  }catch{throw Error(changed)}
}

// Only a deliberately small subset of input schemas is published to models.
// Unsupported shapes fail registration instead of silently dropping fields.
function describe(tool){
  const s=tool?.inputSchema
  ensure(safe(tool?.name)&&s?.type==='object'&&object(s.properties??{})&&
    Array.isArray(s.required??[])&&Object.keys(s.properties??{}).length<=16,invalid)
  const props=Object.entries(s.properties??{}).map(([key,r])=>{
    ensure(safe(key)&&!/(?:token|secret|password|api[_-]?key)/i.test(key)&&object(r)&&
      ['string','boolean','integer','number'].includes(r.type)&&
      !['$ref','anyOf','oneOf','allOf','not'].some(k=>Object.hasOwn(r,k)),invalid)
    if(r.enum)ensure(Array.isArray(r.enum)&&r.enum.length<=24&&r.enum.every(x=>typeof x==='string'&&x.length<=120&&!protectedData.test(x)),invalid)
    return [key,{type:r.type,...(r.enum?{enum:r.enum}:{})}]
  })
  const fields=Object.fromEntries(props)
  const description=tool.description??''
  ensure(typeof description==='string'&&description.length<=600&&!protectedData.test(description)&&
    (s.required??[]).every(k=>safe(k)&&Object.hasOwn(fields,k)),invalid)
  return {tool:tool.name,description,fields,required:s.required??[],contract:hash(JSON.stringify(tool))}
}
export function mcpArgs(choice,args){
  ensure(object(args)&&Buffer.byteLength(JSON.stringify(args))<=8000&&choice.required.every(k=>Object.hasOwn(args,k)),invalid)
  for(const [k,v] of Object.entries(args)){
    ensure(Object.hasOwn(choice.fields,k),invalid)
    const rule=choice.fields[k]
    ensure((rule.type==='integer'?Number.isSafeInteger(v):typeof v===rule.type)&&
      (typeof v!=='number'||Number.isFinite(v))&&(typeof v!=='string'||!protectedData.test(v))&&
      (!rule.enum||rule.enum.includes(v)),invalid)
  }
  return structuredClone(args)
}

async function session(cfg,workspace,signal,cb){
  signal.throwIfAborted()
  checkFile(cfg,workspace)
  const env={}
  for(const key of ['SystemRoot','WINDIR','LANG','LC_ALL','SystemDrive'])if(process.env[key])env[key]=process.env[key]
  const child=spawn(process.execPath,['--permission','--allow-fs-read='+cfg.entry,cfg.entry],
    {shell:false,cwd:dirname(cfg.entry),env,windowsHide:true,stdio:['pipe','pipe','ignore']})
  let pending,closed=false,bytes=0,seq=0,text=''
  const close=()=>{
    if(closed)return
    closed=true
    pending?.reject(Error(problem))
    pending=null
    child.stdin.end()
    const force=setTimeout(()=>{if(child.exitCode===null)child.kill()},400)
    force.unref()
    child.once('exit',()=>clearTimeout(force))
  }
  const timeout=setTimeout(close,20000)
  signal.addEventListener('abort',close,{once:true})
  for(const s of [child,child.stdout,child.stdin])s.on('error',close)
  child.once('exit',close)
  const write=msg=>child.stdin.write(JSON.stringify({jsonrpc:'2.0',...msg})+'\n')
  child.stdout.setEncoding('utf8').on('data',chunk=>{
    if(closed)return
    if((bytes+=Buffer.byteLength(chunk))>1024*1024)return close()
    text+=chunk
    for(let i;(i=text.indexOf('\n'))>=0;){
      try{
        const msg=JSON.parse(text.slice(0,i))
        text=text.slice(i+1)
        if(msg.jsonrpc!=='2.0')return close()
        if(msg.method){
          if(msg.id!=null)write(msg.method==='ping'?{id:msg.id,result:{}}:{id:msg.id,error:{code:-32601,message:'Unsupported method'}})
          continue
        }
        if(!pending||msg.id!==pending.id||!object(msg.result)||msg.error)return close()
        pending.resolve(msg.result)
        pending=null
      }catch{return close()}
    }
  })
  const call=(method,params)=>new Promise((resolve,reject)=>{
    ensure(!closed&&!pending,problem)
    pending={id:++seq,resolve,reject}
    write({id:seq,method,params})
  })
  try{
    const hello=await call('initialize',{protocolVersion:protocols[0],capabilities:{},clientInfo:{name:'opencot-agent',version}})
    ensure(protocols.includes(hello.protocolVersion)&&object(hello.capabilities?.tools),problem)
    write({method:'notifications/initialized'})
    const items=[]
    let cursor
    for(let page=0;page<8;page++){
      const data=await call('tools/list',cursor?{cursor}:{})
      ensure(Array.isArray(data.tools)&&data.tools.length+items.length<=256,problem)
      items.push(...data.tools)
      cursor=data.nextCursor
      if(!cursor)break
      ensure(typeof cursor==='string'&&cursor.length<=1024,problem)
    }
    ensure(!cursor,problem)
    const tools=cfg.tools.map(name=>{
      const matches=items.filter(x=>x?.name===name)
      ensure(matches.length===1,changed)
      return describe(matches[0])
    })
    return await cb(call,tools)
  }finally{
    clearTimeout(timeout)
    signal.removeEventListener('abort',close)
    close()
  }
}

export class Mcp{
  constructor(tasks){
    this.db=tasks.db
    this.profile=tasks.profile
    this.workspace=tasks.config.workspace
    this.tickets=new Map()
    this.db.exec('CREATE TABLE IF NOT EXISTS local_mcp(profile TEXT,id TEXT,settings TEXT,enabled INTEGER,PRIMARY KEY(profile,id))')
  }
  rows(){
    return this.db.prepare('SELECT * FROM local_mcp WHERE profile=? ORDER BY id').all(this.profile)
      .map(r=>({...JSON.parse(r.settings),id:r.id,enabled:!!r.enabled}))
  }
  choices(){
    return this.rows().filter(s=>s.enabled).flatMap(s=>s.catalog.map(({contract,...t})=>({
      name:'mcp',server:s.id,...t,pin:hash(JSON.stringify([s.grant,s.sha256,contract]))
    })))
  }
  async exclusive(action,signal){
    ensure(!this.lock,'另一项 MCP 操作正在运行。')
    const c=this.lock=new AbortController()
    try{return await action(signal?AbortSignal.any([signal,c.signal]):c.signal)}
    finally{this.lock=null}
  }
  close(){this.lock?.abort();this.tickets.clear()}
  prepare(spec){
    const row=this.rows().find(r=>r.enabled&&r.id===spec.server)
    const choice=this.choices().find(t=>t.server===spec.server&&t.tool===spec.tool&&t.pin===spec.pin)
    ensure(row&&choice,changed)
    checkFile(row,this.workspace)
    const args=mcpArgs(choice,spec.args)
    const review={server:row.id,tool:spec.tool,sha256:row.sha256,args:structuredClone(args)}
    return {review,run:signal=>this.exclusive(s=>session(row,this.workspace,s,async(call,tools)=>{
      ensure(this.rows().some(r=>r.enabled&&r.grant===row.grant)&&
        tools.find(t=>t.tool===spec.tool)?.contract===row.catalog.find(t=>t.tool===spec.tool)?.contract,changed)
      s.throwIfAborted()
      const result=await call('tools/call',{name:spec.tool,arguments:args})
      ensure(!result.isError&&Array.isArray(result.content)&&result.content.length>0&&
        result.content.every(c=>c.type==='text'&&typeof c.text==='string'),problem)
      const output=result.content.map(c=>c.text).join('\n')
      ensure(!protectedData.test(output),'工具回执疑似包含敏感内容，已停止分享。')
      return {output:output.slice(0,8000),truncated:output.length>8000}
    }),signal)}
  }
  async command(action,id,o={}){
    const rows=this.rows(),row=rows.find(s=>s.id===id)
    if(action==='list')return {servers:rows.map(({id,enabled,catalog,sha256})=>({id,enabled,sha256,catalog}))}
    ensure(typeof id==='string'&&/^[a-z][a-z0-9-]{1,39}$/.test(id),'请指定有效的 MCP 服务编号。')
    if(action==='review'){
      const candidate=this.choices().find(t=>t.server===id&&t.tool===o.tool)
      ensure(candidate,changed)
      const spec={...candidate,args:mcpArgs(candidate,o.args)}
      const {review}=this.prepare(spec)
      while(this.tickets.size>=32)this.tickets.delete(this.tickets.keys().next().value)
      const ticket=randomUUID()
      this.tickets.set(ticket,{spec,expires:Date.now()+120000})
      return {ticket,review}
    }
    ensure(o.confirm===true&&!this.lock,'请确认并等待正在执行的操作完成。')
    if(action==='register'){
      ensure(!row&&rows.length<8&&Array.isArray(o.tools)&&o.tools.length>=1&&o.tools.length<=6&&
        o.tools.every(safe)&&new Set(o.tools).size===o.tools.length,'最多登记 8 个服务，每个服务选择 1–6 个工具。请先移除同名登记。')
      const cfg={entry:o.entry,sha256:o.sha256,tools:o.tools,grant:randomUUID()}
      return this.exclusive(signal=>session(cfg,this.workspace,signal,async(_,catalog)=>{
        ensure(JSON.stringify(catalog).length<12000,invalid)
        this.db.prepare('INSERT INTO local_mcp VALUES(?,?,?,0)').run(this.profile,id,JSON.stringify({...cfg,catalog}))
        return {id,catalog,enabled:false}
      }))
    }
    ensure(row,changed)
    if(action==='call'){
      const request=this.tickets.get(o.ticket)
      this.tickets.delete(o.ticket)
      ensure(request&&request.spec.server===id&&request.expires>Date.now(),'预览过期，请重新核对。')
      return this.prepare(request.spec).run()
    }
    ensure(['enable','disable','remove'].includes(action),invalid)
    this.tickets.clear()
    if(action==='remove')this.db.prepare('DELETE FROM local_mcp WHERE profile=? AND id=?').run(this.profile,id)
    else{
      if(action==='enable')checkFile(row,this.workspace)
      this.db.prepare("UPDATE local_mcp SET enabled=?,settings=json_set(settings,'$.grant',?) WHERE profile=? AND id=?")
        .run(Number(action==='enable'),randomUUID(),this.profile,id)
    }
    return {id,enabled:action==='enable',removed:action==='remove'}
  }
}
