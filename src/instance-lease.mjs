// SPDX-License-Identifier: MIT
import {createServer} from 'node:net'
import {createHash} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {instanceRoot} from './instances.mjs'

export const desktopBusy='其他实例正在使用本机桌面。请先断开它的控制器。'
export const accountBusy='同一机器人已在其他实例运行，请先停用原实例的渠道。'

// No stale PID files. The kernel releases the claim on process death. Pipe
// names contain neither the home path nor a bot token. No IPC is served here.
export function reserve(key,message){
  const digest=createHash('sha256').update(JSON.stringify(key)).digest('hex')
  if(process.platform==='win32'||process.platform==='linux'){
    const path=(process.platform==='win32'?'\\\\.\\pipe\\':'\0')+'opencot-exclusive-'+digest
    const server=createServer(socket=>socket.destroy())
    server.on('error',()=>{})
    try{server.listen({path,exclusive:true})}catch{throw Error(message)}
    if(!server.listening)throw Error(message)
    server.unref()
    return ()=>{if(server.listening)server.close()}
  }
  // macOS has no abstract local socket namespace. Use the system's private
  // per-user temp directory and SQLite's kernel-backed writer lock.
  let db
  try{
    db=new DatabaseSync(join(tmpdir(),'opencot-exclusive-'+digest+'.sqlite'))
    db.exec('BEGIN EXCLUSIVE')
    return ()=>{db?.close();db=null}
  }catch{db?.close();throw Error(message)}
}
export const reserveDesktop=()=>reserve(['physical-desktop'],desktopBusy)

export function reserveAccount(home,id,config){
  if(id==='adapter-telegram'&&config.botToken)return reserveAccount(home,'telegram',{botId:config.botToken.split(':')[0]})
  const key=({telegram:'botId',feishu:'appId',dingtalk:'clientId',wecom:'botId',wechat:'token'})[id]
  if(!key||!Object.hasOwn(config,key))return
  let root=instanceRoot(home)
  if(process.platform==='win32')root=root.toLowerCase()
  return reserve([root,id,String(config[key])],accountBusy)
}
