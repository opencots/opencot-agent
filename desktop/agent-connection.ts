// SPDX-License-Identifier: MIT
import { app, BrowserWindow, dialog, ipcMain, Menu } from 'electron'
import { randomUUID } from 'node:crypto'
import { join } from 'node:path'
import { readFile, writeFile, rename } from 'node:fs/promises'
import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline'
import { localAddress, localCommand, parseProfile, type Profile } from './agent-profile.js'

const escape=(s:string)=>s.replaceAll('&','&amp;').replaceAll('"','&quot;').replaceAll('<','&lt;').replaceAll('>','&gt;')
const dataPage=(html:string)=>'data:text/html;charset=utf-8,'+encodeURIComponent(html)
const isolated=()=>({
  nodeIntegration:false, contextIsolation:true, sandbox:true, webSecurity:true,
  webviewTag:false, devTools:false, spellcheck:false, partition:'agent-'+randomUUID(),
})

function secure(win:BrowserWindow) {
  const wc=win.webContents
  wc.setWindowOpenHandler(()=>({action:'deny'}))
  wc.on('will-redirect',event=>event.preventDefault())
  wc.on('will-attach-webview',event=>event.preventDefault())
  wc.session.setPermissionCheckHandler(()=>false)
  wc.session.setPermissionRequestHandler((_wc,_name,respond)=>respond(false))
  wc.session.on('will-download',event=>event.preventDefault())
}

function picker(profile:Profile) {
  const home=profile.mode==='local'?profile.home:process.env.OPENCOT_AGENT_HOME||join(app.getPath('home'),'.opencot-agent')
  const origin=profile.mode==='remote'?profile.origin:''
  const choice=(mode:string,label:string,help:string,field='')=>`
    <label><input type="radio" name="mode" value="${mode}" ${profile.mode===mode?'checked':''}>
    <span><b>${label}</b><small>${help}</small>${field}</span></label>`
  return dataPage(`<!doctype html><meta charset="utf-8"><html lang="zh-CN">
    <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; form-action https://opencot-mode.invalid">
    <title>运行模式 · OpenCoT</title><style>
    *{box-sizing:border-box}body{font:14px/1.5 'Segoe UI','Microsoft YaHei UI',sans-serif;color:#162c42;background:#f5f8fb;margin:26px 30px}
    h1{font-size:23px;margin:0 0 6px}p,small{color:#576b82;font-size:13px;display:block;margin:3px 0 0}
    form{display:grid;gap:12px;margin-top:19px}label{display:flex;gap:12px;align-items:start;padding:15px;background:white;border:1px solid #dbe4ec;border-radius:12px;cursor:pointer}
    label:has(:checked){border-color:#06806a;box-shadow:0 0 0 1px #06806a;background:#f7fffc}span{flex:1}b{font-size:15px}
    input{accent-color:#07816b}input[type=text]{display:none;border:1px solid #c7d8dd;padding:9px 11px;font:13px 'Segoe UI',sans-serif;margin-top:12px;border-radius:6px;width:100%}
    :checked+span input{display:block}button{justify-self:end;background:#087e6b;border:0;color:white;border-radius:7px;padding:10px 20px;font-size:14px;cursor:pointer}
    button:hover{background:#056251}</style>
    <h1>选择运行模式</h1><p>切换会重启桌面端，请先保存当前工作。两边的数据分别保留。</p>
    <form action="https://opencot-mode.invalid/apply" method="get" autocomplete="off">
    ${choice('standalone','独立模式','使用桌面内核、项目、扩展和本地会话。')}
    ${choice('local','本机服务模式','连接本机智能体，关闭窗口后服务继续运行。',
    '<input type="text" aria-label="智能体数据目录" name="home" maxlength="1024" value="'+escape(home)+'">')}
    ${choice('remote','远程服务模式','连接受信任的 HTTPS 控制台，在登录页输入设备凭据。',
    '<input type="text" aria-label="服务地址" name="origin" maxlength="300" placeholder="https://agent.example.com:8443" value="'+escape(origin)+'">')}
    <button>保存并重启桌面</button></form>`)
}

type Connect = { ready:Promise<string>, close:()=>void }

function gateway(home:string,onExit:()=>void):Connect {
  const {node,args}=localCommand(home)
  const child=spawn(node,args,{windowsHide:true,stdio:['pipe','pipe','ignore'],shell:false})
  const lines=createInterface({input:child.stdout})
  let closed=false, connected=false
  const close=()=>{
    if (closed) return
    closed=true
    child.stdin.end()
  }
  child.stdin.on('error',()=>{})
  const ready=new Promise<string>((resolve,reject)=>{
    const fail=()=>reject(Error('无法启动本机连接。请检查 Node.js 版本、智能体安装和数据目录权限。'))
    const timer=setTimeout(()=>{fail();close()},15000)
    child.once('error',()=>{clearTimeout(timer);fail()})
    child.once('exit',()=>{
      clearTimeout(timer)
      if (!connected) fail()
      else if (!closed) onExit()
    })
    lines.once('line',line=>{
      clearTimeout(timer)
      try {
        const url=localAddress(line)
        connected=true
        resolve(url)
      } catch { fail();close() }
    })
  })
  return {ready,close}
}

// Called before desktop protocols, the database, native kernel, plugins,
// background polling or tray are initialized. Connection failure stays here.
export async function openAgentMode(host:()=>BrowserWindow|null|undefined):Promise<boolean> {
  const root=app.getPath('userData')
  const file=join(root,'agent-connection.json')
  let profile:Profile={mode:'standalone'}
  let modal:BrowserWindow|undefined
  let client:BrowserWindow|undefined
  let bridge:Connect|undefined
  let quitting=false
  app.on('before-quit',()=>{quitting=true;bridge?.close()})

  function choose(parent?:BrowserWindow) {
    if (modal) {modal.focus();return}
    const win=modal=new BrowserWindow({parent,modal:!!parent,width:610,height:560,useContentSize:true,
      resizable:false,minimizable:false,show:false,webPreferences:isolated()})
    win.removeMenu()
    secure(win)
    win.once('closed',()=>{modal=undefined;if (!parent && !quitting) app.quit()})
    let saving=false
    win.webContents.on('will-navigate',async(event,url)=>{
      event.preventDefault()
      if (saving || !url.startsWith('https://opencot-mode.invalid/apply?')) return
      saving=true
      try {
        const next=parseProfile(Object.fromEntries(new URL(url).searchParams),root)
        const temp=file+'.'+randomUUID()
        await writeFile(temp,JSON.stringify(next),{flag:'wx',mode:0o600})
        await rename(temp,file)
        app.relaunch()
        app.quit()
      } catch(e) {
        saving=false
        await dialog.showMessageBox(win,{type:'warning',message:e instanceof Error?e.message:'无法保存配置'})
      }
    })
    // A native interception consumes the form. Never issue a network request.
    win.webContents.session.webRequest.onBeforeRequest({urls:['https://*/*','http://*/*']},(_d,done)=>done({cancel:true}))
    void win.loadURL(picker(profile)).then(()=>{if (!win.isDestroyed()) win.show()})
  }

  try { profile=parseProfile(JSON.parse(await readFile(file,'utf8')),root) }
  catch(e) {
    if ((e as NodeJS.ErrnoException).code!=='ENOENT') {choose();return true}
  }
  if (profile.mode==='standalone') {
    ipcMain.on('opencot/agent/choose',event=>{
      const win=host()
      if (win && event.sender===win.webContents && event.senderFrame===event.sender.mainFrame) choose(win)
    })
    app.on('browser-window-created',(_event,win)=>{
      win.webContents.on('before-input-event',(event,input)=>{
        if (win===host() && input.type==='keyDown' && input.control && input.alt && input.code==='KeyM') {
          event.preventDefault()
          choose(win)
        }
      })
    })
    return false
  }

  const target=profile
  const title=target.mode==='local'?'OpenCoT · 本机服务':'OpenCoT · 远程服务 · '+target.origin
  let attempt=0
  const connect=async()=>{
    const current=++attempt
    bridge?.close()
    const previous=client
    const win=client=new BrowserWindow({title,width:1280,height:860,minWidth:760,minHeight:560,
      show:false,backgroundColor:'#f4f7fa',webPreferences:isolated()})
    previous?.destroy()
    secure(win)
    const wc=win.webContents
    let failed=false
    function failure(message:string) {
      if (failed || quitting || current!==attempt || win.isDestroyed()) return
      failed=true
      bridge?.close()
      void win.loadURL(dataPage(`<!doctype html><meta charset="utf-8">
        <meta http-equiv="Content-Security-Policy" content="default-src 'none';style-src 'unsafe-inline'">
        <body style="font:15px/1.8 Segoe UI,sans-serif;color:#29405a;margin:12%">
        <h2>未能连接智能体</h2><p>${escape(message)}</p>
        <p>在「运行模式」菜单中重新连接，或按 Ctrl + Alt + M 更改设置。</p></body>`))
    }
    win.on('page-title-updated',event=>event.preventDefault())
    win.on('closed',()=>{
      if (current===attempt && !quitting) {bridge?.close();app.quit()}
    })
    wc.on('will-navigate',event=>event.preventDefault())
    wc.on('before-input-event',(event,input)=>{
      if (input.type==='keyDown' && input.control && input.alt && input.code==='KeyM') {
        event.preventDefault()
        choose(win)
      }
    })
    wc.on('render-process-gone',()=>failure('页面意外退出，请重新连接。'))
    const menu=Menu.buildFromTemplate([{label:'运行模式',submenu:[
      {label:target.mode==='local'?'当前为本机服务模式':'当前为远程服务模式',enabled:false},
      {label:'切换模式…',accelerator:'Ctrl+Alt+M',click:()=>choose(win)},
      {label:'重新连接',accelerator:'CmdOrCtrl+R',click:()=>void connect()},
      {type:'separator'},{label:'退出桌面端',click:()=>app.quit()},
    ]},{label:'编辑',submenu:[{role:'undo'},{role:'redo'},{role:'cut'},{role:'copy'},{role:'paste'},{role:'selectAll'}]}])
    if (process.platform==='darwin') Menu.setApplicationMenu(menu)
    else win.setMenu(menu)
    win.show()
    try {
      let address:string
      if (target.mode==='local') {
        bridge=gateway(target.home,()=>failure('本机连接已断开，请检查智能体状态。'))
        address=await bridge.ready
      } else address=target.origin+'/'
      if (current!==attempt || quitting || win.isDestroyed()) return
      const origin=new URL(address).origin
      const network=wc.session.webRequest
      network.onBeforeRequest((details,done)=>{
        const url=new URL(details.url)
        done({cancel:url.protocol!=='data:' && (url.origin!==origin || details.resourceType==='subFrame')})
      })
      network.onHeadersReceived((details,done)=>{
        if (details.resourceType!=='mainFrame' || details.url.startsWith('data:')) return done({})
        const valid=Object.entries(details.responseHeaders||{}).some(([name,values])=>
          name.toLowerCase()==='x-opencot-console' && values[0]==='1')
        done({cancel:!valid || details.statusCode!==200})
      })
      const timeout=setTimeout(()=>failure('连接超时，请检查服务地址和网络。'),20000)
      try { await win.loadURL(address) } finally { clearTimeout(timeout) }
    } catch (e) {
      failure(target.mode==='local' && e instanceof Error && !e.message.includes('://')?e.message:
        '请检查服务是否在线、HTTPS 证书是否受信任，并确认控制台已升级至 0.8.0 或更高版本。')
    }
  }
  void connect()
  return true
}
