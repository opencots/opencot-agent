// SPDX-License-Identifier: MIT
import {DesktopRelay,NativeDesktop,nativeAvailable,virtualAvailable,desktopType,desktopHint} from './native-desktop.mjs'
import {spawn,execFile} from 'node:child_process'
import {once} from 'node:events'
import {randomBytes,randomUUID,createPrivateKey} from 'node:crypto'
import {createServer} from 'node:net'
import {join,dirname,resolve} from 'node:path'
import {fileURLToPath} from 'node:url'
import {promisify} from 'node:util'
import {setTimeout as wait} from 'node:timers/promises'
import {lstatSync,realpathSync} from 'node:fs'
import {writeFile,mkdtemp,mkdir,rm,rename,readFile,unlink} from 'node:fs/promises'
import {digest} from './plugin-store.mjs'
import {ensure} from './work-files.mjs'

const sha='a28ea8b74302e3c8bb3e8ecfc5b8b4ce4b81b47ebcf7926bd1fc136e9c2e03ac'
const release='https://github.com/NVIDIA/NOCA/releases/download/v0.0.1/noca-controllers-windows-v0.0.1.zip'
const script=fileURLToPath(new URL('../windows/Computer.ps1',import.meta.url))
const windows=()=>ensure(process.platform==='win32'&&process.arch==='x64','自动部署需要 Windows x64 的交互桌面。')
const privateDir=path=>ensure(lstatSync(path).isDirectory()&&realpathSync.native(path)===resolve(path),'控制器目录不可使用链接。')
const powershell=()=>join(process.env.SystemRoot,'System32','WindowsPowerShell','v1.0','powershell.exe')
const allowedEnv=()=>Object.fromEntries(['SystemRoot','TEMP','TMP','LOCALAPPDATA','APPDATA','USERPROFILE','ProgramData','ProgramFiles','WINDIR']
  .filter(k=>process.env[k]).map(k=>[k,process.env[k]]))

import {reserveDesktop} from './instance-lease.mjs'
export class ComputerRuntime{
  releaseDesktop(){
    this.release?.()
    this.release=null
  }
  async exclusive(action){
    const done=this.release?null:reserveDesktop()
    try{return await action()}finally{done?.()}
  }
  constructor(plugins){
    this.plugins=plugins
    this.base=join(plugins.home,'computer')
    this.archive=join(this.base,sha+'.zip')
  }
  native(relay=false,onClose,virtual=false,executor=false){
    if(relay)windows()
    ensure(!executor||relay&&!virtual)
    ensure(!this.connection&&!this.nativeWorker&&!this.child,'请先断开已有控制器。')
    const close=()=>{
      if(this.nativeWorker!==worker)return
      this.nativeWorker=null
      this.connection=null
      this.releaseDesktop()
      onClose?.()
    }
    // Logged-in executors may be attached to many agents at once. An
    // interactive lease starts at preview and ends with the task/preview.
    if(!virtual&&!executor)this.release=reserveDesktop()
    let worker
    try{worker=relay?new DesktopRelay(close):new NativeDesktop(close,virtual)}
    catch(e){this.releaseDesktop();throw e}
    this.nativeWorker=worker
    this.connection={backend:relay?'native-bridge':virtual?'virtual':'native',...(executor&&{executor:true})}
    return worker
  }
  claimPreview(){
    if(!this.connection?.executor)return
    ensure(!this.release,'已有窗口正在使用桌面。')
    this.release=reserveDesktop()
  }
  releasePreview(){
    if(this.connection?.executor)this.releaseDesktop()
  }
  async launch(onClose,virtual=false){
    const worker=this.native(false,onClose,virtual)
    try{
      ensure((await worker.call('health')).ready===true,virtual?'请检查 Xvfb、AT-SPI 与 GTK 安装。':'桌面尚未就绪。'+desktopHint)
      if(virtual){
        for(let i=0;i<20;i++){
          const {windows}=await worker.call('windows')
          if(windows.length===1&&windows[0].app==='opencot-pad'&&windows[0].lanes.includes('semantic'))return
          await wait(150)
        }
        throw Error('专用桌面未能确认控件访问权限。')
      }
    }catch(e){worker.close();throw e}
  }
  worker(){
    if(this.nativeWorker)return this.nativeWorker
    const w=this.plugins.workers.get('computer')
    ensure(w?.state==='ready','请先安装并启用电脑操作插件。')
    return w
  }
  info(){
    return {connected:!!this.connection,managed:!!this.child||!!this.nativeWorker,nativeAvailable:nativeAvailable(),
      virtualAvailable:virtualAvailable(),virtualExpires:this.nativeWorker?.expires,
      backend:this.connection?.backend||(this.connection?'noca':undefined),installed:!!lstatSync(this.archive,{throwIfNoEntry:false})?.isFile(),
      enabled:this.plugins.workers.get('computer')?.state==='ready',supported:!!desktopType,desktopType,desktopHint}
  }
  async call(op,args={}){
    const w=this.worker(),connection=this.connection
    ensure(connection,'请先连接电脑控制器。')
    if(connection.executor&&['observe','act'].includes(op))ensure(this.release,'请先确认目标窗口。')
    const result=w===this.nativeWorker?await w.call(op,args):await w.request('computer',{...args,op,connection})
    ensure(this.connection===connection&&w===this.worker(),'控制器连接已变化。')
    return result
  }
  async clipboard(text,signal){
    windows()
    ensure(typeof text==='string'&&text.length>0&&text.length<=2000&&!text.includes('\0'))
    signal.throwIfAborted()
    // NOCA v0.0.1 refuses clipboard_write_and_paste. Send the reviewed text by
    // stdin and never read back the clipboard or paste another app's content.
    const script="$ErrorActionPreference='Stop'; Add-Type -AssemblyName System.Windows.Forms; "+
      "[Console]::InputEncoding=[Text.UTF8Encoding]::new($false); "+
      "[Windows.Forms.Clipboard]::SetText([Console]::In.ReadToEnd())"
    const child=spawn(powershell(),['-NoProfile','-NonInteractive','-STA','-Command',script],
      {windowsHide:true,env:allowedEnv(),stdio:['pipe','ignore','ignore'],signal,timeout:6000})
    child.stdin.on('error',()=>{})
    const done=once(child,'close')
    child.stdin.end(text,'utf8')
    const [code]=await done
    ensure(code===0,'无法写入剪贴板。')
  }
  async install(){
    windows()
    ensure(!this.connection)
    await mkdir(this.base,{recursive:true,mode:0o700})
    privateDir(this.base)
    if(this.info().installed)return
    const res=await fetch(release,{signal:AbortSignal.timeout(170000)})
    ensure(res.ok,'下载 NVIDIA 控制器失败。')
    const chunks=[]
    let bytes=0
    for await(const chunk of res.body){
      ensure((bytes+=chunk.length)<=100*1024*1024)
      chunks.push(chunk)
    }
    const data=Buffer.concat(chunks)
    ensure(digest(data)===sha,'NVIDIA 控制器校验失败。')
    const temp=join(this.base,randomUUID()+'.part')
    await writeFile(temp,data,{flag:'wx',mode:0o600})
    await rename(temp,this.archive)
  }
  async remove(){
    ensure(!this.connection&&!this.child,'请先断开控制器。')
    privateDir(this.base)
    const stat=lstatSync(this.archive)
    ensure(stat.isFile()&&stat.size<=100*1024*1024&&digest(await readFile(this.archive))===sha)
    await unlink(this.archive)
  }
  async connect({port,ca,token}){
    ensure(!this.connection&&!this.child&&typeof ca==='string'&&ca.length<12000&&ca.startsWith('-----BEGIN CERTIFICATE-----')&&
      typeof token==='string'&&/^[!-~]{16,512}$/.test(token)&&Number.isInteger(port)&&port>=1024&&port<=65535)
    this.release=reserveDesktop()
    this.connection={port,ca,token}
    try{
      const health=await this.call('health')
      if(health?.ready!==true){
        this.connection=null
        this.releaseDesktop()
        return {ready:false}
      }
      return {ready:true}
    }catch{this.connection=null;this.releaseDesktop();throw Error('控制器未就绪，请检查本机证书、端口和访问凭据。')}
  }
  async start(attach){
    windows()
    if(!attach)this.worker()
    if(this.child&&!this.connection)await this.stop()
    ensure(!this.connection&&!this.child&&this.info().installed,'请先下载控制器或断开已有连接。')
    privateDir(this.base)
    const path=await mkdtemp(join(this.base,'run-'))
    this.path=path
    try{
      if(!attach)this.release=reserveDesktop()
      const {stdout}=await promisify(execFile)(powershell(),['-NoProfile','-NonInteractive','-File',script,
        '-Directory',path,'-Archive',this.archive],{windowsHide:true,timeout:90000,env:allowedEnv()})
      const {exe,cert,key}=JSON.parse(stdout)
      const ca='-----BEGIN CERTIFICATE-----\n'+cert.match(/.{1,64}/g).join('\n')+'\n-----END CERTIFICATE-----\n'
      const token=randomBytes(32).toString('hex')
      const env={...allowedEnv(),COMPUTER_INTERACTION_HOST:'127.0.0.1',COMPUTER_INTERACTION_LOG_LEVEL:'WARNING',NOCA_SERVICE_AUTH_PUBLIC_DOCS:'false'}
      for(const [name,bytes] of [['AUTH_TOKEN',token+'\tcomputer.observe.visual,computer.observe.semantic,computer.act.visual,computer.act.semantic\n'],
        ['TLS_CERT',ca],['TLS_KEY',createPrivateKey({key,format:'jwk'}).export({type:'pkcs8',format:'pem'})]]){
        const file=join(path,name+'.pem')
        await writeFile(file,bytes,{flag:'wx',mode:0o600})
        env['NOCA_SERVICE_'+name+'_FILE']=file
      }
      env.NOCA_SERVICE_TLS_CA_FILE=env.NOCA_SERVICE_TLS_CERT_FILE
      const srv=createServer()
      srv.listen(0,'127.0.0.1')
      await once(srv,'listening')
      const {port}=srv.address()
      await new Promise(done=>srv.close(done))
      env.COMPUTER_INTERACTION_PORT=String(port)
      env.TEMP=env.TMP=path
      const child=this.child=spawn(powershell(),['-NoProfile','-NonInteractive','-File',script,'-Directory',dirname(exe),'-Serve'],
        {cwd:dirname(exe),env,windowsHide:true,stdio:['pipe','ignore','ignore']})
      child.stdin.on('error',()=>{})
      const gone=()=>{if(this.child===child){this.connection=null;this.releaseDesktop()}}
      child.once('error',gone)
      child.once('exit',gone)
      this.connection={port,token,ca}
      const until=Date.now()+35000
      while(Date.now()<until&&this.connection){
        await wait(500)
        const healthy=attach?attach(this.connection):this.call('health')
        const result=await healthy.catch(()=>null)
        if(result?.ready===false)throw Error('desktop-unavailable')
        if(result?.connected||result?.ready===true)return
      }
      throw Error()
    }catch(error){
      await this.stop()
      if(error.message?.includes('其他实例'))throw error
      if(error.message==='desktop-unavailable')throw Error('桌面尚未就绪。请解除屏保或锁定，返回已登录的交互桌面后重试。')
      throw Error('控制器启动失败，请检查安装包、Windows 交互会话与权限。')
    }
  }
  async stop(){
    this.nativeWorker?.close()
    this.connection=null
    const child=this.child
    if(child?.pid&&child.exitCode===null&&child.signalCode===null){
      const closed=once(child,'close').catch(()=>{})
      child.kill()
      await closed
    }
    this.child=null
    this.releaseDesktop()
    const path=this.path
    if(path){
      privateDir(this.base)
      ensure(dirname(path)===this.base&&/^run-[a-zA-Z0-9]{6}$/.test(path.slice(this.base.length+1)))
      privateDir(path)
      await rm(path,{recursive:true,maxRetries:5,retryDelay:250})
      this.path=null
    }
  }
}

export async function focusApp(pid){
  windows()
  ensure(Number.isSafeInteger(pid)&&pid>0)
  const script='Add-Type -AssemblyName Microsoft.VisualBasic; [Microsoft.VisualBasic.Interaction]::AppActivate([int]$env:OPENCOT_TARGET_PID)'
  await promisify(execFile)(powershell(),['-NoProfile','-NonInteractive','-Command',script],
    {windowsHide:true,env:{...allowedEnv(),OPENCOT_TARGET_PID:String(pid)},timeout:5000})
}

export async function launchApp(name){
  windows()
  ensure(['notepad','calculator','paint','excel'].includes(name))
  const exe=({notepad:'notepad.exe',calculator:'calc.exe',paint:'mspaint.exe'})[name]
  let path=exe?join(process.env.SystemRoot,'System32',exe):null
  if(!path){
    path=[process.env.ProgramFiles,process.env['ProgramFiles(x86)']].filter(Boolean)
      .map(dir=>join(dir,'Microsoft Office','root','Office16','EXCEL.EXE')).find(p=>lstatSync(p,{throwIfNoEntry:false})?.isFile())
  }
  ensure(path&&lstatSync(path).isFile(),'未找到应用，请手动打开。')
  const child=spawn(path,[],{cwd:dirname(path),env:allowedEnv(),stdio:'ignore',detached:true,windowsHide:false})
  await once(child,'spawn')
  child.unref()
}
