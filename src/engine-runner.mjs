// SPDX-License-Identifier: MIT
import {spawn} from 'node:child_process'
import {createHash,randomUUID} from 'node:crypto'
import {lstatSync,readFileSync,realpathSync,openSync,readSync,closeSync} from 'node:fs'
import {mkdtemp,rm} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {isAbsolute,join,relative,resolve,sep} from 'node:path'
import {ensure} from './work-files.mjs'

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

function child(exe,args,env,cwd,input,signal,timeout){
  signal.throwIfAborted()
  return new Promise((ok,fail)=>{
    const proc=spawn(exe,args,{env,cwd,windowsHide:true,stdio:['pipe','pipe','ignore']})
    const stop=()=>{proc.kill();end(false)}
    const timer=setTimeout(stop,timeout)
    const parts=[]
    let ended=false,size=0
    function end(success){
      if(ended)return
      ended=true
      clearTimeout(timer)
      signal.removeEventListener('abort',stop)
      if(success)ok(Buffer.concat(parts).toString('utf8').trim())
      else fail(Error(failed))
    }
    signal.addEventListener('abort',stop,{once:true})
    proc.once('error',()=>end(false))
    proc.stdin.once('error',stop)
    proc.stdout.once('error',stop).on('data',b=>{
      size+=b.length
      if(size>256000)stop()
      else parts.push(b)
    })
    proc.once('close',code=>end(code===0))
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

export async function executeEngine(engine,workspace,input,secret,signal){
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
      else Object.assign(env,{CLAUDE_CONFIG_DIR:dir,ANTHROPIC_API_KEY:secret,DISABLE_AUTOUPDATER:'1',DISABLE_TELEMETRY:'1'})
      const text=await child(engine.entry,cliOptions(engine.kind,engine.model),env,dir,input,signal,90000)
      value=readReply(engine.kind,text)
    }
    ensure(typeof value==='string'&&value.trim()&&value.length<=10000&&!/[\0\u202a-\u202e\u2066-\u2069]/u.test(value)&&
      !(secret&&value.includes(secret)),failed)
    return value.trim()
  }catch{throw Error(failed)}
  finally{await rm(dir,{recursive:true,force:true,maxRetries:4,retryDelay:120})}
}
