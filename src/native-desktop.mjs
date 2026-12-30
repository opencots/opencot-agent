// SPDX-License-Identifier: MIT
import {spawn} from 'node:child_process'
import {randomUUID} from 'node:crypto'
import {lstatSync} from 'node:fs'
import {dirname} from 'node:path'
import {fileURLToPath} from 'node:url'
import {ensure} from './work-files.mjs'

const {platform,arch}=process
const file=fileURLToPath(new URL(platform==='linux'?'../portable/desktop-x11.py':
  platform==='darwin'?'../runtime/opencot-desktop-mac':'../runtime/opencot-desktop.exe',import.meta.url))
const lease=fileURLToPath(new URL('../portable/desktop-lease.py',import.meta.url))
const atspi=fileURLToPath(new URL('../portable/desktop-atspi.py',import.meta.url))
export function virtualAvailable(){
  return desktopType==='x11'&&!!process.getuid?.()&&[file,lease,atspi,python,'/usr/bin/Xvfb','/usr/bin/dbus-daemon',
    '/usr/lib/python3/dist-packages/gi','/usr/share/dbus-1/services/org.a11y.Bus.service']
    .every(path=>!!lstatSync(path,{throwIfNoEntry:false}))
}
const python='/usr/bin/python3'
export const desktopType=platform==='win32'&&arch==='x64'?'windows':platform==='darwin'&&arch==='arm64'?'mac':
  platform==='linux'&&['x64','arm64'].includes(arch)?'x11':null
const hints={
  windows:'请安装完整的 Windows x64 版本。',
  mac:'需要 macOS 15 或更新版本、Apple Silicon、已解锁的用户桌面、屏幕录制与辅助功能授权。',
  x11:'需要本机未锁定的 X11 桌面、系统 Python 3 和 X11 运行库，不支持 Wayland、SSH 或 root。'
}
export const desktopHint=hints[desktopType]||'当前平台未提供原生控制器。'
const stopped='原生控制器已断开。若动作已发出，请先人工核对，不能自动重试。'
const failed='窗口不可用，或控件、焦点、权限已变化。请重新预览。'
const valid=op=>['health','windows','observe','act'].includes(op)
export function nativeAvailable(){
  if(!desktopType||!lstatSync(file,{throwIfNoEntry:false})?.isFile())return false
  if(platform!=='win32'&&!process.getuid?.())return false
  return platform!=='linux'||!!(lstatSync(python,{throwIfNoEntry:false})&&
    /^:\d{1,4}(\.\d{1,2})?$/.test(process.env.DISPLAY)&&!process.env.WAYLAND_DISPLAY&&
    !process.env.SSH_CONNECTION&&(!process.env.XDG_SESSION_TYPE||process.env.XDG_SESSION_TYPE==='x11'))
}

// The binary path and arguments are fixed. One stdin/stdout pair belongs to
// this process only. A partial write or timeout is terminal, never a retry.
export class NativeDesktop{
  constructor(onClose,virtual=false,{detached=false}={}){
    ensure(virtual?virtualAvailable():nativeAvailable(),virtual?'专用桌面需要非 root Linux 节点和 Xvfb、GTK、AT-SPI。':desktopHint)
    this.virtual=virtual
    if(virtual)this.expires=Date.now()+900000
    const env={}
    const allowed=virtual?[]:platform==='win32'?['SystemRoot','WINDIR','TEMP','TMP','ProgramFiles','SystemDrive']:
      platform==='linux'?['DISPLAY','XAUTHORITY']:[]
    for(const key of allowed)
      if(process.env[key])env[key]=process.env[key]
    if(!virtual&&platform==='linux'&&process.env.DBUS_SESSION_BUS_ADDRESS==='unix:path=/run/user/'+process.getuid()+'/bus')
      env.DBUS_SESSION_BUS_ADDRESS=process.env.DBUS_SESSION_BUS_ADDRESS
    if(!virtual&&platform==='linux'&&!env.XAUTHORITY&&process.env.HOME)env.XAUTHORITY=process.env.HOME+'/.Xauthority'
    this.child=spawn(platform==='linux'?python:file,platform==='linux'?['-I','-S','-B',virtual?lease:file]:[],
      {cwd:dirname(file),env,windowsHide:true,detached:platform==='win32'&&detached,stdio:['pipe','pipe','ignore']})
    this.onClose=onClose
    this.seq=0
    this.pending=new Map()
    let buf=''
    this.child.stdout.setEncoding('utf8').on('data',text=>{
      buf+=text
      if(buf.length>7*1024*1024)return this.close()
      for(let i;(i=buf.indexOf('\n'))>=0;){
        try{
          const row=JSON.parse(buf.slice(0,i))
          buf=buf.slice(i+1)
          const p=this.pending.get(row.id)
          if(!p||typeof row.ok!=='boolean')return this.close()
          this.pending.delete(row.id)
          clearTimeout(p.timer)
          if(row.ok&&row.data&&typeof row.data==='object')p.resolve(row.data)
          else p.reject(Error(failed))
        }catch{return this.close()}
      }
    })
    for(const s of [this.child,this.child.stdin,this.child.stdout])s.once('error',()=>this.close())
    this.child.once('exit',()=>this.close())
  }
  async call(op,args={}){
    ensure(!this.closed&&valid(op)&&this.pending.size<8,stopped)
    const id=++this.seq,packet=JSON.stringify({...args,id,op})+'\n'
    ensure(Buffer.byteLength(packet)<=65536,'控制器请求过大。')
    return new Promise((resolve,reject)=>{
      this.pending.set(id,{resolve,reject,timer:setTimeout(()=>this.close(),21000)})
      this.child.stdin.write(packet)
    })
  }
  close(){
    if(this.closed)return
    this.closed=true
    for(const p of this.pending.values()){clearTimeout(p.timer);p.reject(Error(stopped))}
    this.pending.clear()
    this.child.stdin.end()
    const child=this.child
    const timer=setTimeout(()=>{if(child.exitCode==null)child.kill()},800)
    timer.unref()
    child.once('exit',()=>clearTimeout(timer))
    this.onClose?.()
  }
}

// Session 0 cannot access the signed-in desktop. The interactive bridge
// polls over the existing authenticated local IPC. Never reissue a packet
// after handoff, even if the bridge disappears mid-action.
export class DesktopRelay{
  constructor(onClose){
    this.onClose=onClose
    this.id=randomUUID()
    this.queue=[]
    this.heartbeat()
  }
  heartbeat(){
    clearTimeout(this.expiry)
    this.expiry=setTimeout(()=>this.close(),30000)
    this.expiry.unref()
  }
  async call(op,args={}){
    ensure(valid(op),stopped)
    return this.#enqueue(op,args)
  }
  async proposal(args){return this.#enqueue('codex-proposal',args)}
  async checkCandidate(args){
    ensure(this.projectSuite===true,stopped)
    return this.#enqueue('project-suite',args)
  }
  async observeCodex(args){
    ensure(this.codexObserver===true,stopped)
    return this.#enqueue('codex-observe',args)
  }
  async observeTerminals(args){
    ensure(!!this.terminalObserver,stopped)
    return this.#enqueue('terminal-observe',args)
  }
  #enqueue(op,args){
    ensure(!this.closed&&this.queue.length<8,stopped)
    return new Promise((resolve,reject)=>{
      const packet={seq:randomUUID(),op,args}
      this.queue.push({packet,resolve,reject,timer:setTimeout(()=>this.close(),26000)})
      this.wake?.()
    })
  }
  async poll(id,receipt){
    ensure(id===this.id&&!this.closed&&!this.wake,stopped)
    if(this.sent){
      ensure(this.sent.packet.seq===receipt?.seq,stopped)
      const item=this.sent
      this.sent=null
      clearTimeout(item.timer)
      if(receipt.ok===true&&receipt.data&&typeof receipt.data==='object')item.resolve(receipt.data)
      else item.reject(Error(failed))
    }else ensure(!receipt,stopped)
    this.heartbeat()
    if(!this.queue.length)await new Promise(resolve=>{
      const timer=setTimeout(()=>this.wake?.(),1400)
      this.wake=()=>{clearTimeout(timer);this.wake=null;resolve()}
    })
    if(this.closed)return {closed:true}
    this.sent=this.queue.shift()
    return {packet:this.sent?.packet}
  }
  close(){
    if(this.closed)return
    this.closed=true
    clearTimeout(this.expiry)
    this.wake?.()
    for(const p of [this.sent,...this.queue])if(p){clearTimeout(p.timer);p.reject(Error(stopped))}
    this.queue.length=0
    this.onClose?.()
  }
}
