// SPDX-License-Identifier: MIT
import {spawn} from 'node:child_process'
import {createHash,randomUUID} from 'node:crypto'
import {lstatSync,readFileSync,realpathSync,openSync,readSync,closeSync} from 'node:fs'
import {mkdtemp,rm} from 'node:fs/promises'
import {tmpdir,homedir} from 'node:os'
import {isAbsolute,join,relative,resolve,sep} from 'node:path'
import {ensure} from './work-files.mjs'
import {engineUsage,classifyFailure} from './route-usage.mjs'

const failed='执行引擎未返回有效结果，可能已消耗费用。请核对程序、授权和运行环境。'
const changed='执行入口或文件摘要发生变化。请核对后重新登记。'
const sha=b=>createHash('sha256').update(b).digest('hex')
export function checkedFile({entry,sha256,kind},workspace){
  ensure(typeof entry==='string'&&isAbsolute(entry)&&entry===resolve(entry)&&!entry.startsWith('\\\\')&&
    !/[\0\n\r*?]/.test(entry)&&entry.length<=512&&typeof sha256==='string'&&/^[0-9a-f]{64}$/.test(sha256),changed)
  const rel=relative(workspace,entry)
  ensure(rel.startsWith('..'+sep)||isAbsolute(rel),'运行时入口必须位于工作区以外。')
  const script=kind==='docker'
  ensure(script?entry.endsWith('.mjs'):process.platform!=='win32'||/\.exe$/i.test(entry),changed)
  try{
    const stat=lstatSync(entry)
    ensure(stat.isFile()&&stat.nlink===1&&realpathSync.native(entry)===entry&&stat.size>0&&stat.size<=(script?65536:512*1024*1024),changed)
    if(script){
      const bytes=readFileSync(entry)
      ensure(sha(bytes)===sha256,changed)
      return new TextDecoder('utf-8',{fatal:true}).decode(bytes)
    }
    const hash=createHash('sha256'),buf=Buffer.allocUnsafe(1024*1024)
    const fd=openSync(entry,'r')
    try{
      let n,total=0
      while((n=readSync(fd,buf,0,buf.length,null))>0){
        total+=n
        ensure(total<=stat.size,changed)
        hash.update(buf.subarray(0,n))
      }
      ensure(total===stat.size&&hash.digest('hex')===sha256,changed)
    }finally{closeSync(fd)}
  }catch{throw Error(changed)}
}

// Preserve only a Docker process status across the relay. Spawn errors,
// timeouts and termination by signal have no confirmed numeric status.
export function suiteFailure(e){
  const code=e?.exitCode
  return Number.isSafeInteger(code)&&code>0&&code<=255?{exitCode:code}:{}
}

function child(exe,args,env,cwd,input,signal,timeout,detached=false,observe){
  signal.throwIfAborted()
  return new Promise((ok,fail)=>{
    const proc=spawn(exe,args,{env,cwd,windowsHide:true,detached,stdio:['pipe','pipe',observe?'pipe':'ignore']})
    let problem=''
    if(observe)proc.stderr.on('error',()=>{}).on('data',b=>{if(problem.length<8192)problem+=b.subarray(0,8192-problem.length).toString()})
    const stop=()=>{proc.kill();end(false)}
    let timedOut=false
    const timer=setTimeout(()=>{timedOut=true;stop()},timeout)
    const parts=[]
    let ended=false,size=0
    function end(success,exitCode){
      if(ended)return
      ended=true
      clearTimeout(timer)
      signal.removeEventListener('abort',stop)
      const output=Buffer.concat(parts).toString('utf8').trim()
      try{observe?.(output,success?undefined:signal.aborted||timedOut?'timeout':classifyFailure(problem))}
      catch{return fail(Error(failed))}
      if(success)ok(output)
      else fail(Object.assign(Error(failed),suiteFailure({exitCode})))
    }
    signal.addEventListener('abort',stop,{once:true})
    proc.once('error',()=>end(false))
    proc.stdin.once('error',stop)
    proc.stdout.once('error',stop).on('data',b=>{
      size+=b.length
      if(size>256000)stop()
      else parts.push(b)
    })
    proc.once('close',code=>end(code===0,code))
    proc.stdin.end(input)
  })
}

function environment(cwd){
  const env={HOME:cwd,USERPROFILE:cwd,APPDATA:cwd,LOCALAPPDATA:cwd,TMPDIR:cwd,TEMP:cwd,TMP:cwd,
    XDG_CONFIG_HOME:cwd,XDG_DATA_HOME:cwd,XDG_CACHE_HOME:cwd,NO_COLOR:'1',CI:'1'}
  for(const k of ['SystemRoot','SystemDrive','WINDIR','LANG'])if(process.env[k])env[k]=process.env[k]
  env.PATH=process.platform==='win32'?join(process.env.SystemRoot,'System32'):'/usr/bin:/bin'
  return env
}

export function cliOptions(kind,model){
  if(kind==='codex')return ['exec','--ephemeral','--skip-git-repo-check','--sandbox','read-only','--json',
    '-c','features.shell_tool=false','-c','web_search="disabled"','-c','features.multi_agent=false','--model',model,'-']
  return ['--print','--bare','--tools','','--strict-mcp-config','--no-session-persistence',
    '--permission-mode','dontAsk','--output-format','json','--model',model]
}

export function readReply(kind,output){
  try{
    if(kind==='claude'){
      const value=JSON.parse(output)
      if(value.type==='result'&&value.subtype==='success'&&!value.is_error)return value.result
    }else{
      const events=output.split('\n').map(s=>JSON.parse(s))
      const items=events.filter(e=>e.type==='item.completed'&&e.item?.type==='agent_message')
      if(events.at(-1)?.type==='turn.completed'&&items.length&&!events.some(e=>
        ['turn.failed','error'].includes(e.type)||e.item&&!['agent_message','reasoning'].includes(e.item.type)))
        return items.at(-1).item.text
    }
  }catch{}
  throw Error(failed)
}

// The owner CLI and signed-in user executor keep the CLI's native login in
// place. No copied credential, inherited API key, project cwd or user MCP config.
export async function loggedInReview({entry,sha256,model,input,onUsage},signal){
  ensure(typeof model==='string'&&/^[a-zA-Z0-9][a-zA-Z0-9._:-]{0,89}$/.test(model),failed)
  ensure(typeof input==='string'&&input.length<=64000,failed)
  const dir=await mkdtemp(join(tmpdir(),'oc-review-'))
  try{
    checkedFile({entry,sha256,kind:'codex'},dir)
    const env=environment(dir)
    env.CODEX_HOME=join(homedir(),'.codex')
    const args=['exec','--ephemeral','--ignore-user-config','--ignore-rules','--skip-git-repo-check',
      '--sandbox','read-only','--json','-c','features.shell_tool=false','-c','features.multi_agent=false',
      '-c','web_search="disabled"','-c','features.apps=false','-c','features.plugins=false',
      '-c','features.memories=false','-c','project_doc_max_bytes=0','-c','approval_policy="never"',
      ...(model==='default'?[]:['--model',model]),'-']
    // The Windows executor has no console to inherit. Keep the process handle
    // and pipes until completion so cancellation and timeouts still terminate it.
    const reply=readReply('codex',await child(entry,args,env,dir,input,signal,90000,process.platform==='win32',
      observeUsage(onUsage,'codex',model==='default'?undefined:model)))
    ensure(typeof reply==='string'&&reply.trim()&&reply.length<=10000,failed)
    return reply.trim()
  }finally{await rm(dir,{recursive:true,force:true,maxRetries:4,retryDelay:120})}
}

async function isolated(engine,src,input,env,cwd,signal){
  const name='opencot-task-'+randomUUID()
  const client=process.platform==='win32'?'npipe:////./pipe/docker_engine':'unix:///var/run/docker.sock'
  const call=(args,data,s,t)=>child(engine.docker,['--host',client,...args],env,cwd,data,s,t)
  const args=['run','--name',name,'--pull=never','--rm','-i','--network=none','--cap-drop=ALL',
    '--security-opt=no-new-privileges:true','--read-only','--tmpfs=/tmp:rw,nosuid,nodev,noexec,size=16m',
    '--memory=192m','--memory-swap=192m','--cpus=1','--pids-limit=48','--user=65534:65534',
    '--log-driver=none','--workdir=/tmp','--entrypoint=node',engine.image,'--input-type=module','-']
  try{
    return await call(args,'const input='+JSON.stringify(input)+';\n'+src,signal,24000)
  }catch(e){
    // Only this generated name can be removed. Never retry the program.
    await call(['rm','-f',name],'',new AbortController().signal,8000).catch(()=>{})
    throw e
  }
}

// Only a digest-pinned, local Docker Desktop client is eligible. The relay
// cannot select a host program, cwd, environment, arguments or mounts.
function suiteInput(args){
  const {sha256,script,clientSha256,input,image}=args
  ensure(Object.keys(args).sort().join(',')==='clientSha256,id,image,input,script,sha256,step'&&
    typeof script==='string'&&script&&Buffer.byteLength(script)<=65536&&sha(script)===sha256&&
    typeof clientSha256==='string'&&/^[a-f0-9]{64}$/.test(clientSha256)&&
    typeof image==='string'&&/^sha256:[a-f0-9]{64}$/.test(image)&&
    typeof input==='string'&&input.length<=64000,changed)
  const data=JSON.parse(input)
  ensure(Object.keys(data).join(',')==='files'&&Array.isArray(data.files)&&data.files.length>=1&&data.files.length<=16&&
    data.files.every(x=>Object.keys(x).sort().join(',')==='file,text'&&typeof x.file==='string'&&typeof x.text==='string'),changed)
}
async function executeSuite({clientSha256,image,input,script},signal){
  ensure(process.platform==='win32'&&isAbsolute(process.env.ProgramFiles),failed)
  const docker=join(process.env.ProgramFiles,'Docker','Docker','resources','bin','docker.exe')
  signal.throwIfAborted()
  const dir=await mkdtemp(join(tmpdir(),'oc-suite-'))
  try{
    checkedFile({kind:'client',entry:docker,sha256:clientSha256},dir)
    return await isolated({docker,image},script,input,environment(dir),dir,signal)
  }finally{await rm(dir,{recursive:true,force:true,maxRetries:4,retryDelay:120})}
}

// The controller stays responsive to cancellation while the isolated
// container runs. A missing heartbeat also cancels it, with no replay.
export class SuiteWorker{
  constructor(run=executeSuite){
    this.run=run
    this.seen=new Set()
  }
  close(){
    clearTimeout(this.timer)
    this.current?.controller.abort()
    this.current=null
  }
  exchange(args){
    const {step,id}=args
    ensure(typeof id==='string'&&/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(id),failed)
    if(step==='start'){
      ensure(!this.current&&this.seen.size<2048&&!this.seen.has(id),failed)
      suiteInput(args)
      this.seen.add(id)
      const job=this.current={id,controller:new AbortController()}
      void (async()=>{
        const raw=await this.run(args,job.controller.signal)
        ensure(typeof raw==='string'&&/^\s*\{\s*"passed"\s*:\s*(true|false)\s*\}\s*$/.test(raw),failed)
        job.result={state:'done',passed:JSON.parse(raw).passed}
      })().catch(error=>{job.result={state:'failed',...suiteFailure(error)}})
    }
    ensure(id===this.current?.id&&['start','poll','cancel'].includes(step),failed)
    if(step==='cancel'){this.close();return {state:'cancelled'}}
    const result=this.current.result
    if(result){this.close();return result}
    clearTimeout(this.timer)
    this.timer=setTimeout(()=>this.close(),16000)
    this.timer.unref()
    return {state:'busy'}
  }
}

function observeUsage(onUsage,kind,model,secret){
  if(!onUsage)return
  return (text,failure)=>{
    const stat=engineUsage(kind,text,model,secret)
    if(failure&&!stat.failure)stat.failure=failure
    onUsage(stat)
  }
}

export async function executeEngine(engine,workspace,input,secret,signal,onUsage){
  ensure(typeof input==='string'&&input.trim()&&input.length<=64000,failed)
  signal.throwIfAborted()
  const dir=await mkdtemp(join(tmpdir(),'oc-task-'))
  try{
    const env=environment(dir)
    const src=checkedFile(engine,workspace)
    let value
    if(engine.kind==='docker'){
      checkedFile({kind:'client',entry:engine.docker,sha256:engine.clientSha256},workspace)
      value=await isolated(engine,src,input,env,dir,signal)
    }else{
      ensure(secret&&['codex','claude'].includes(engine.kind),failed)
      if(engine.kind==='codex')Object.assign(env,{CODEX_HOME:dir,CODEX_API_KEY:secret})
      else Object.assign(env,{CLAUDE_CONFIG_DIR:dir,ANTHROPIC_API_KEY:secret,DISABLE_AUTOUPDATER:'1',DISABLE_TELEMETRY:'1',
        CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC:'1',...(engine.baseUrl?{ANTHROPIC_BASE_URL:engine.baseUrl}:{})})
      const text=await child(engine.entry,cliOptions(engine.kind,engine.model),env,dir,input,signal,90000,false,
        observeUsage(onUsage,engine.kind,engine.model,secret))
      value=readReply(engine.kind,text)
    }
    ensure(typeof value==='string'&&value.trim()&&value.length<=10000&&!/[\0\u202a-\u202e\u2066-\u2069]/u.test(value)&&
      !(secret&&value.includes(secret)),failed)
    return value.trim()
  }catch(error){throw Object.assign(Error(failed),engine.kind==='docker'?suiteFailure(error):{})}
  finally{await rm(dir,{recursive:true,force:true,maxRetries:4,retryDelay:120})}
}
