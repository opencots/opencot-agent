// SPDX-License-Identifier: MIT
// A service cannot capture an interactive desktop. Keep the controller under
// the logged-in user. Only the existing owner pipe receives its temporary token.
import {randomUUID} from 'node:crypto'
import {join} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {request} from './ipc.mjs'
import {NativeDesktop} from './native-desktop.mjs'
import {ComputerRuntime} from './computer-runtime.mjs'
import {ensure} from './work-files.mjs'

export async function bridge(home,legacy=false){
  ensure(process.platform==='win32'&&process.env.LOCALAPPDATA,'需要当前 Windows 用户会话。')
  if(!legacy)return nativeBridge(home)
  const id=randomUUID()
  const invoke=(action,options)=>request(home,'computer',{action,id,options})
  const info=await invoke('list')
  ensure(info.enabled&&!info.connected,'请启用电脑插件，并断开现有控制器。')
  const runtime=new ComputerRuntime({home:join(process.env.LOCALAPPDATA,'OpenCoT-Agent-Bridge')})
  const signal=new AbortController()
  const stop=()=>signal.abort()
  process.on('SIGINT',stop)
  process.on('SIGTERM',stop)
  try{
    console.log('准备 NVIDIA 电脑控制器。首次运行将下载并校验官方 Windows 包。')
    await runtime.install()
    signal.signal.throwIfAborted()
    await runtime.start(credentials=>invoke('connect',{...credentials,confirm:true}))
    console.log('本机桌面已连接。请保留此窗口，按 Ctrl+C 断开。')
    while(!signal.signal.aborted&&runtime.connection){
      await wait(1500,undefined,{signal:signal.signal}).catch(()=>{})
      if(!(await invoke('linked')).linked)break
    }
  }finally{
    await runtime.stop()
    await invoke('disconnect',{confirm:true}).catch(()=>{})
    process.off('SIGINT',stop)
    process.off('SIGTERM',stop)
  }
}

async function nativeBridge(home){
  const state=await request(home,'computer',{action:'list'})
  ensure(state.service&&!state.connected,'只有未连接的 Windows 系统服务需要桌面桥接。普通实例请使用 computer launch --confirm。')
  const worker=new NativeDesktop()
  let id,receipt,done=false
  const stop=()=>{done=true;worker.close()}
  process.once('SIGINT',stop)
  process.once('SIGTERM',stop)
  try{
    ensure((await worker.call('health')).ready===true,'当前没有可用的交互桌面。')
    ;({id}=await request(home,'desktop',{action:'attach',options:{confirm:true}}))
    console.log('已通过本机管道连接原生控制器，按 Ctrl+C 断开。')
    while(!done&&!worker.closed){
      const {packet,closed}=await request(home,'desktop',{action:'next',id,options:receipt})
      receipt=undefined
      if(closed||done)break
      if(!packet)continue
      const {seq,op,args}=packet
      try{receipt={seq,ok:true,data:await worker.call(op,args)}}
      catch{receipt={seq,ok:false}}
    }
  }finally{
    stop()
    process.off('SIGINT',stop)
    process.off('SIGTERM',stop)
    if(id)await request(home,'desktop',{action:'detach',id}).catch(()=>{})
  }
}
