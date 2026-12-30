// SPDX-License-Identifier: MIT
// No browser, access token, shell command or project path is accepted by the
// desktop worker. Each local instance has an independent controller lifetime.
import {execFile} from 'node:child_process'
import {createHash,randomBytes,randomUUID} from 'node:crypto'
import {existsSync,lstatSync,readFileSync,realpathSync} from 'node:fs'
import {mkdir,unlink} from 'node:fs/promises'
import {homedir} from 'node:os'
import {join,relative,resolve,dirname} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {fileURLToPath} from 'node:url'
import {promisify} from 'node:util'
import {request} from './ipc.mjs'
import {instanceRoot,localInstances} from './instances.mjs'
import {NativeDesktop} from './native-desktop.mjs'
import {CodexWorker} from './codex-executor.mjs'
import {CodexObserver} from './codex-observer.mjs'
import {TerminalObserver} from './project-terminals.mjs'
import {SuiteWorker} from './engine-runner.mjs'
import {directory,save,version} from './profile.mjs'
import {detachedRuntime} from './runtime-stage.mjs'
import {controllerToken,desktopChannel,executorFolder,jsonFile,rootKey} from './executor-channel.mjs'

const exec=promisify(execFile)
const app=dirname(dirname(fileURLToPath(import.meta.url)))
const launcher='OpenCoT User Executor.exe'
const runKey='HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run'
const hash=v=>createHash('sha256').update(v).digest('hex')
const uid=s=>typeof s==='string'&&/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i.test(s)
function check(value){if(!value)throw Error('用户执行器不可用，请检查登录会话和安装版本。')}
const native=(exe,args)=>exec(exe,args,{windowsHide:true,timeout:8000,env:{
  SystemRoot:process.env.SystemRoot,WINDIR:process.env.WINDIR,SystemDrive:process.env.SystemDrive,
  USERPROFILE:process.env.USERPROFILE,LOCALAPPDATA:process.env.LOCALAPPDATA,APPDATA:process.env.APPDATA,
  TEMP:process.env.TEMP,TMP:process.env.TMP,ProgramData:process.env.ProgramData,ProgramFiles:process.env.ProgramFiles,
  ...(args[0]==='--login'?{OPENCOT_HC_SOCKET:process.env.OPENCOT_HC_SOCKET,OPENCOT_HC_ID:process.env.OPENCOT_HC_ID}:{}),
}})

// Bind a worker only after discovery. Connecting is not a window grant:
// the daemon still checks the exact preview, owner consent and action ticket.
export async function runController(call,signal,{open=()=>new NativeDesktop(undefined,false,{detached:true}),
  attached=()=>{},current=()=>true,proposals=()=>new CodexWorker(),suiteWorker=()=>new SuiteWorker()}={}){
  const info=await call('discover')
  if(!info?.enabled||info.connected||!uid(info.agentUid)||signal.aborted)return
  const worker=open()
  let id,receipt
  const codex=proposals()
  const suite=info.projectSuite===1?suiteWorker():null
  const terminals=info.terminalObserver===1?new TerminalObserver():null
  const stop=()=>{terminals?.close();suite?.close();codex.close();worker.close()}
  signal.addEventListener('abort',stop,{once:true})
  try{
    const health=async()=>check((await worker.call('health'))?.ready===true)
    await health()
    if(signal.aborted||!current())return
    const observer=info.codexObserver===1?new CodexObserver():null
    const binding=await call('attach',undefined,{executor:true,agentUid:info.agentUid,
      ...(terminals?.identity?{terminalObserver:terminals.identity}:{}),
      ...(observer?{codexObserver:1}:{}),...(suite?{projectSuite:1}:{})})
    check(uid(binding?.id)&&binding.agentUid===info.agentUid)
    id=binding.id
    attached(true)
    let checked=Date.now()
    const dispatched=new Set()
    while(!signal.aborted&&!worker.closed){
      const {packet,closed}=await call('next',id,receipt)
      receipt=undefined
      if(closed||signal.aborted)break
      if(Date.now()-checked>8000||packet?.op==='act'){
        await health()
        checked=Date.now()
      }
      if(!packet)continue
      if(!current()||signal.aborted)break
      const {seq,op,args}=packet
      check(uid(seq)&&!dispatched.has(seq)&&dispatched.size<8192&&
        (['health','windows','observe','act','codex-proposal'].includes(op)||observer&&op==='codex-observe'||
          terminals?.identity&&op==='terminal-observe'||suite&&op==='project-suite'))
      dispatched.add(seq)
      try{receipt={seq,ok:true,data:op==='codex-proposal'?codex.exchange(args):
        op==='terminal-observe'?await terminals.exchange(args):
        op==='project-suite'?suite.exchange(args):op==='codex-observe'?observer.exchange(args):await worker.call(op,args)}}
      catch{receipt={seq,ok:false}}
    }
  }finally{
    attached(false)
    signal.removeEventListener('abort',stop)
    stop()
    if(id)try{await call('detach',id)}catch{/* The daemon may already be gone. */}
  }
}

async function connect(home,token,key,signal,options){
  const run=call=>runController(call,signal,options)
  // Only a session-0 server owned by this profile's exact virtual service
  // account may use the direct pipe. No credential is sent during the probe.
  const service=await native(join(app,launcher),['--pipe','opencot-agent-'+hash(token),
    'OpenCoTAgent-'+hash(home.toLowerCase()).slice(0,20)]).then(()=>true,()=>false)
  if(signal.aborted)return
  if(service)return run((action,id,options)=>request(home,'desktop',{action,id,options},token))
  return desktopChannel(key,token,signal,run)
}

export class UserExecutor {
  constructor(root,key,dial=connect,live=()=>true){
    this.root=root
    this.key=key
    this.dial=dial
    this.live=live
    this.rows=new Map()
  }
  discover(){
    const active=new Map()
    try{
      check(!relative(realpathSync.native(this.root),this.root))
      for(const item of localInstances(this.root)){
        if(!item.configured)continue
        try{active.set(item.home,controllerToken(item.home))}catch{/* Stopped instance. */}
      }
    }catch{/* Registry missing or inconsistent, fail closed until it recovers. */}
    for(const [home,row] of this.rows){
      if(active.get(home)!==row.token){
        this.rows.delete(home)
        row.stop.abort()
      }
    }
    for(const [home,token] of active){
      if(this.rows.has(home))continue
      const row={token,stop:new AbortController(),connected:false}
      this.rows.set(home,row)
      const current=()=>this.rows.get(home)===row&&this.live()&&controllerToken(home)===token
      row.done=this.dial(home,token,this.key,row.stop.signal,{current,attached:on=>{row.connected=on}})
        .catch(()=>{}).finally(()=>{if(this.rows.get(home)===row)this.rows.delete(home)})
    }
    return [...this.rows.values()].filter(r=>r.connected).length
  }
  async close(){
    const rows=[...this.rows.values()]
    this.rows.clear()
    for(const row of rows)row.stop.abort()
    await Promise.all(rows.map(row=>row.done))
  }
}

function read(file){
  try{return jsonFile(file)}catch(e){if(e.code!=='ENOENT')throw e}
}
function cached(path){
  const raw=readFileSync(join(path,'.cache-manifest.json'))
  const manifest=JSON.parse(raw)
  const id=hash(raw).slice(0,32)
  check(!relative(join(process.env.LOCALAPPDATA,'OpenCoT','AgentRuntime',id),path)&&
    !relative(realpathSync.native(path),path)&&manifest.product==='opencot-agent'&&manifest.format===1)
  for(const name of [launcher,'node.exe','src/user-executor.mjs','src/executor-channel.mjs','src/codex-executor.mjs','src/codex-observer.mjs','src/project-terminals.mjs','src/engine-runner.mjs','runtime/opencot-desktop.exe']){
    const file=join(path,name)
    check(lstatSync(file).isFile()&&hash(readFileSync(file))===manifest.files[name])
  }
  return id
}
async function work(id){
  const folder=executorFolder(id)
  const settings=join(folder,'settings.json'),online=join(folder,'online.json')
  await native(join(app,launcher),['--verify'])
  const runtime=cached(app)
  const {DatabaseSync}=await import('node:sqlite')
  const lock=new DatabaseSync(join(folder,'worker.sqlite'))
  try{
    // A new runtime waits for the previous worker to detach before starting.
    lock.exec('PRAGMA busy_timeout=12000;BEGIN EXCLUSIVE')
    const config=jsonFile(settings)
    if(!config.active||config.runtime!==runtime)return
    check(rootKey(config.root)===id)
    const key=randomBytes(32).toString('hex')
    const live=()=>jsonFile(settings).revision===config.revision
    const manager=new UserExecutor(config.root,key,connect,live)
    const beat=connected=>save(online,{runtime,key,pid:process.pid,time:Date.now(),connected,version})
    try{
      await beat(0)
      let last=0,count=-1
      while(live()){
        const next=manager.discover()
        if(next!==count||Date.now()-last>5000){
          await beat(next)
          count=next
          last=Date.now()
        }
        await wait(1500)
      }
    }finally{
      await manager.close()
      await unlink(online).catch(()=>{})
    }
  }finally{lock.close()}
}

export async function manageExecutor(home,action='status'){
  check(['ensure','enable','disable','status','start'].includes(action))
  if(process.platform!=='win32'||process.arch!=='x64')return {supported:false}
  const root=instanceRoot(resolve(home))
  const primary=!relative(root,join(homedir(),'.opencot-agent'))
  const id=rootKey(root),folder=executorFolder(id)
  const settings=join(folder,'settings.json'),online=join(folder,'online.json')
  const old=read(settings)
  const status=()=>{
    const config=read(settings),beat=read(online)
    const running=!!(config?.active&&beat&&beat.runtime===config.runtime&&Date.now()-beat.time<14000)
    return {supported:true,enabled:config?.enabled===true,running,connected:running?beat.connected:0,
      version:running?beat.version:undefined}
  }
  if(action==='status'||action==='ensure'&&(!primary||old?.enabled===false))return status()
  const entry='OpenCoT User Executor'+(primary?'':' '+id)
  const reg=(verb,args=[])=>native(join(process.env.SystemRoot,'System32','reg.exe'),
    [verb,runKey,'/v',entry,...args])
  await mkdir(folder,{recursive:true})
  check(lstatSync(folder).isDirectory()&&!relative(realpathSync.native(folder),folder))
  if(action==='disable'){
    await save(settings,{enabled:false,active:false,revision:randomUUID()})
    if(old?.enabled&&await reg('query').then(()=>true,()=>false))await reg('delete',['/f'])
    return status()
  }
  if(action==='ensure'&&old?.version&&version.localeCompare(old.version,'en',{numeric:true})<0)return status()
  const source=existsSync(join(app,'agent-runtime.json'))?(await detachedRuntime()).dir:app
  const runtime=cached(source),exe=join(source,launcher)
  const enabled=action!=='start'||old?.enabled===true
  const item='"'+exe+'" --login '+id
  check(item.length<260)
  if(enabled&&(action==='enable'||old?.runtime!==runtime||!old?.enabled))
    await reg('add',['/t','REG_SZ','/d',item,'/f'])
  if(old?.runtime!==runtime||old?.enabled!==enabled||!old?.active)
    await save(settings,{version,root,runtime,enabled,active:true,revision:randomUUID()})
  if(!status().running)await native(exe,['--login',id])
  for(let i=0;i<50&&!status().running;i++)await wait(200)
  const result=status()
  check(result.running)
  return result
}

if(process.argv[1]&&resolve(process.argv[1])===fileURLToPath(import.meta.url)){
  const [action,flag,path,...extra]=process.argv.slice(2)
  try{
    if(action==='--worker'&&!path)await work(flag)
    else{
      check(!extra.length&&(!flag||flag==='--home'&&!!path))
      console.log(JSON.stringify(await manageExecutor(directory(path),action)))
    }
  }catch{console.error('用户执行器未启动，请检查安装、登录身份和本机权限。');process.exitCode=1}
}
