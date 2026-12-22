// SPDX-License-Identifier: MIT
import {spawn} from 'node:child_process'
import {randomUUID} from 'node:crypto'
import {lstatSync} from 'node:fs'
import {dirname} from 'node:path'
import {fileURLToPath} from 'node:url'
import {ensure} from './work-files.mjs'

const file=fileURLToPath(new URL('../runtime/opencot-desktop.exe',import.meta.url))
const stopped='原生控制器已断开。若动作已发出，请先人工核对，不能自动重试。'
const failed='窗口不可用，或控件、焦点、权限已变化。请重新预览。'
const valid=op=>['health','windows','observe','act'].includes(op)
export function nativeAvailable(){
  return process.platform==='win32'&&process.arch==='x64'&&lstatSync(file,{throwIfNoEntry:false})?.isFile()===true
}

// The binary path and arguments are fixed. One stdin/stdout pair belongs to
// this process only. A partial write or timeout is terminal, never a retry.
export class NativeDesktop{
  constructor(onClose){
    ensure(nativeAvailable(),'当前安装缺少 Windows 原生控制器，请安装完整的 Windows x64 版本。')
    const env={}
    for(const key of ['SystemRoot','WINDIR','TEMP','TMP','ProgramFiles','SystemDrive'])
      if(process.env[key])env[key]=process.env[key]
    this.child=spawn(file,[],{cwd:dirname(file),env,windowsHide:true,stdio:['pipe','pipe','ignore']})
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
    ensure(!this.closed&&valid(op)&&this.queue.length<8,stopped)
    return new Promise((resolve,reject)=>{
      const packet={seq:randomUUID(),op,args}
      this.queue.push({packet,resolve,reject,timer:setTimeout(()=>this.close(),26000)})
      this.wake?.()
    })
  }
  async poll(id,receipt){
    ensure(id===this.id&&!this.closed&&!this.wake,stopped)
    this.heartbeat()
    if(this.sent){
      ensure(this.sent.packet.seq===receipt?.seq,stopped)
      const item=this.sent
      this.sent=null
      clearTimeout(item.timer)
      if(receipt.ok===true&&receipt.data&&typeof receipt.data==='object')item.resolve(receipt.data)
      else item.reject(Error(failed))
    }else ensure(!receipt,stopped)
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
