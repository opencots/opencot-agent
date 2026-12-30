// SPDX-License-Identifier: MIT
// Opt in with a locally built hc. Every executable, socket, terminal, state
// directory and process touched by the test belongs to this isolated session.
import test from 'node:test'
import assert from 'node:assert/strict'
import {execFile} from 'node:child_process'
import {createHash,randomBytes,randomUUID} from 'node:crypto'
import {copyFile,mkdir,mkdtemp,readFile,realpath,rm,writeFile} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {basename,dirname,isAbsolute,join,resolve} from 'node:path'
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as delay} from 'node:timers/promises'
import {promisify} from 'node:util'
import {fileURLToPath} from 'node:url'
import {terminalAction,terminalSnapshot,refreshTerminals,watchTerminals} from '../src/project-terminals.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {DesktopRelay} from '../src/native-desktop.mjs'
import {runController} from '../src/user-executor.mjs'
import {ExecutorAccess} from '../src/executor-access.mjs'
import {desktopDial} from '../src/executor-channel.mjs'
import {withWindowsExecutor} from './executor-fixture.mjs'

const run=promisify(execFile)
const source=process.env.OPENCOT_TEST_HERDR
const resume=process.env.OPENCOT_TEST_HERDR_RESUME==='1'
const worker=process.env.OPENCOT_TEST_EXECUTOR==='1'
const electron=process.env.OPENCOT_TEST_ELECTRON
async function closeWindow(root,opts,instance,address){
  assert.ok(isAbsolute(electron))
  const main=join(root,'viewer.cjs'),preload=join(root,'preload.cjs')
  const ipc=new URL('../src/ipc.mjs',import.meta.url).href
  await writeFile(preload,`
    const {ipcRenderer}=require('electron')
    addEventListener('DOMContentLoaded',async()=>{
      const text=await ipcRenderer.invoke('terminal-state')
      document.body.textContent=text
      ipcRenderer.send('rendered',document.body.textContent)
    })
  `)
  await writeFile(main,`
    const {app,BrowserWindow,ipcMain}=require('electron')
    app.disableHardwareAcceleration()
    app.whenReady().then(()=>{
      const win=new BrowserWindow({show:false,webPreferences:{
        preload:${JSON.stringify(preload)},sandbox:true,nodeIntegration:false,contextIsolation:true
      }})
      ipcMain.handle('terminal-state',async()=>{
        const {request}=await import(${JSON.stringify(ipc)})
        const {home,target}=${JSON.stringify(instance)}
        const result=await request(home,'workbench',{action:'board',options:{...target,op:'show'}})
        const row=result.execution.terminals.observations[0]
        return row.address+' '+row.state
      })
      ipcMain.once('rendered',(e,text)=>{
        if(e.sender!==win.webContents||text!==${JSON.stringify(address+' live')})return app.exit(3)
        win.once('closed',()=>app.exit(0))
        win.close()
      })
      win.loadURL('data:text/html,<body></body>')
    }).catch(()=>app.exit(4))
  `)
  const env={...opts.env}
  delete env.HC_SOCKET
  delete env.HC_SESSION
  await run(electron,['--user-data-dir='+join(root,'viewer-data'),'--disable-background-networking',main],{...opts,env})
}
// An elevated HC rejects user-level observers and disables application
// resume. Run the two server-launch commands with the same medium-integrity
// launcher as the worker. This fixture has no generic command interface.
async function launchUserCore(root,bin,opts,verb){
  assert.ok(['start','restart'].includes(verb))
  const dir=join(root,'launch'),launcher=join(dir,'OpenCoT User Executor.exe')
  if(verb==='start'){
    await mkdir(join(dir,'src'),{recursive:true})
    await copyFile(process.execPath,join(dir,'node.exe'))
    const cs=fileURLToPath(new URL('../windows/UserExecutor.cs',import.meta.url))
    await run(join(process.env.SystemRoot,'Microsoft.NET','Framework64','v4.0.30319','csc.exe'),
      ['/nologo','/platform:x64','/warnaserror+','/target:winexe','/out:'+launcher,cs],{windowsHide:true})
  }
  const result=join(dir,verb+'.json')
  await writeFile(join(dir,'src','user-executor.mjs'),`
    import {spawn} from 'node:child_process'
    import {writeFileSync} from 'node:fs'
    const cmd=spawn(${JSON.stringify(bin)},['server',${JSON.stringify(verb)}],{
      ...${JSON.stringify(opts)},detached:true,stdio:['ignore','ignore','pipe']
    })
    let error=''
    cmd.stderr.on('data',chunk=>error+=chunk)
    cmd.once('close',code=>writeFileSync(${JSON.stringify(result)},JSON.stringify({code,error})))
  `)
  await run(launcher,['--login',randomBytes(16).toString('hex')],{windowsHide:true})
  const data=await waitFor('medium-integrity core '+verb,()=>readFile(result,'utf8').then(JSON.parse).catch(()=>null),Boolean)
  assert.equal(data.code,0,data.error)
}
async function workerCheck(t,db,project,selected){
  const home=join(dirname(project),'worker','home')
  const token=randomBytes(32).toString('hex')
  await mkdir(home,{recursive:true})
  await writeFile(join(home,'config.json'),'{}')
  await writeFile(join(home,'control.json'),JSON.stringify({token}))
  await withWindowsExecutor(home,async()=>{
    const pc={
      db,runtime:{},
      get executorConnected(){return !!this.runtime.nativeWorker&&!this.runtime.nativeWorker.closed},
      attachExecutor(){
        const worker=new DesktopRelay(()=>{this.runtime={}})
        this.runtime={nativeWorker:worker,connection:worker.id}
        return worker
      },
      detachExecutor(){this.runtime.nativeWorker?.close()}
    }
    const agentUid=randomUUID(),x=new ExecutorAccess(pc,agentUid)
    const close=desktopDial(home,token,async({action,id,options:o})=>{
      if(action==='discover')return x.discover()
      if(action==='attach')return x.attach(o.agentUid,o.codexObserver,o.projectSuite,o.terminalObserver)
      if(action==='next')return pc.runtime.nativeWorker.poll(id,o)
      if(id===pc.runtime.connection)pc.detachExecutor()
      return {}
    })
    const board={cards:[{id:'observe'}]},ctx={scope:'worker',path:project,core:{service:true}}
    const b={db,terminalExecutor:x,data:()=>({board,stamp:'v'}),view:()=>terminalSnapshot(b,ctx,board)}
    try{
      await waitFor('medium-integrity observer available',b.view,v=>v.enabled)
      const {terminals}=await terminalAction(b,ctx,{op:'project-terminals'},()=>{})
      assert.ok(terminals.some(row=>row.id===selected.id&&row.state===selected.state))
      const view=await terminalAction(b,ctx,{op:'project-attach',id:'observe',externalId:selected.id,revision:'v'},()=>{})
      assert.equal(view.observations[0]?.state,selected.state)
      x.toggle(false)
      assert.deepEqual(b.view().observations,[])
      await assert.rejects(terminalAction(b,ctx,{op:'project-terminals'},()=>{}))
      x.toggle(true)
      await waitFor('medium-integrity observer reconnected',b.view,v=>v.enabled)
      assert.deepEqual(b.view().observations,[])
      assert.equal(new ExecutorAccess(pc,agentUid).revocations,1)
      t.diagnostic('Real Windows medium-integrity user executor observed the selected terminal ('+selected.state+'). Revocation survived reconnect.')
    }finally{close();pc.detachExecutor()}
  })
}
async function relayCheck(db,project,selected){
  const agentUid=randomUUID(),relay=new DesktopRelay(()=>{}),ready=Promise.withResolvers()
  const x={enabled:true,online:true,revocations:3,pc:{runtime:{nativeWorker:relay}}}
  const board={cards:[{id:'observe'}]},ctx={scope:'service',path:project,core:{service:true}}
  const b={db,terminalExecutor:x,data:()=>({board,stamp:'v'}),view:()=>terminalSnapshot(b,ctx,board)}
  const controller=runController(async(action,id,o)=>{
    if(action==='discover')return {agentUid,enabled:true,terminalObserver:1}
    if(action==='attach'){
      relay.terminalObserver=o.terminalObserver
      ready.resolve()
      return {agentUid,id:relay.id}
    }
    if(action==='next'){
      const result=await relay.poll(id,o)
      if(result.packet)assert.equal(result.packet.op,'terminal-observe')
      return result
    }
  },new AbortController().signal,{open:()=>({call:async()=>({ready:true}),close(){}})})
  try{
    await ready.promise
    const list=await terminalAction(b,ctx,{op:'project-terminals'},()=>{})
    assert.ok(list.terminals.some(r=>r.id===selected.id))
    const view=await terminalAction(b,ctx,{op:'project-attach',id:'observe',externalId:selected.id,revision:'v'},()=>{})
    assert.equal(view.observations[0]?.state,'live')
    x.online=false
    assert.equal(b.view().observations[0]?.state,'observer-offline')
    x.enabled=false
    x.revocations++
    assert.deepEqual(b.view().observations,[])
    x.enabled=x.online=true
    assert.deepEqual(b.view().observations,[])
  }finally{relay.close();await controller}
}
async function realBoard(t,projectRoot){
  const f=await sandbox(t)
  await f.run([...f.init,'--auth','none'])
  await f.run(['start'])
  const call=(action,options)=>request(f.home,'workbench',{action,options})
  const {instance,assistantUid}=await call('catalog')
  const projectId=randomUUID(),root=join(projectRoot,'.opencot')
  const experts=[]
  for(const name of ['Lead','Runner']){
    const id='agent.'+name.toLowerCase()
    const dir=join(root,'agents',id)
    const source='---\nname: '+name+'\nmodel: \npermission: ask\n---\n\nROLE_'+name
    await mkdir(dir,{recursive:true})
    await writeFile(join(dir,'AGENT.md'),source)
    experts.push({id,name,agentUid:randomUUID(),modelId:'',read:true,revision:createHash('sha256').update(source).digest('hex')})
  }
  await writeFile(join(root,'workspace.json'),JSON.stringify({id:projectId,registrationId:randomUUID(),rootPath:projectRoot}))
  const base={instance,folder:'base',workspaceId:'agent',agentUid:assistantUid,projectRoot,projectId}
  const {name:session}=await call('create-project',{...base,requestId:randomUUID()})
  const target={...base,session}
  await call('sync-experts',{...target,experts})
  const op=(op,extra={})=>call('board',{...target,op,...extra})
  const edit=async(opcode,args)=>op(opcode,{confirm:true,revision:(await op('show')).revision,...args})
  const [lead,uid]=experts.map(x=>x.agentUid)
  await edit('team',{team:{name:'验证',lead,members:[lead,uid],minutes:2,budget:4,objective:'只读跟踪'}})
  const {cards}=await edit('add',{uid,title:'只读观察'})
  const id=cards[0].id
  return {
    instance:{home:f.home,target},
    list:async()=>(await op('project-terminals')).terminals,
    attach:externalId=>edit('project-attach',{id,externalId,draft:true}),
    draft:externalId=>edit('project-draft',{id,externalId}),
    background:enabled=>edit('project-watch',{id,enabled}),
    attention:async()=>(await call('attention',{instance})).items.filter(r=>r.token===id&&r.state==='waiting'),
    detach:()=>edit('project-detach',{id}),
    restart:async()=>{await f.run(['stop']);await f.run(['start'])},
    show:async()=>(await op('show')).execution.terminals.observations,
    assertNoModel:()=>assert.equal(f.calls.length,0)
  }
}
async function waitFor(note,read,ok){
  const deadline=Date.now()+25000
  let value
  do{
    value=await read()
    if(ok(value))return value
    await delay(220)
  }while(Date.now()<deadline)
  assert.fail(note+' '+JSON.stringify(value))
}

test('real herdr-core, ConPTY and read-only owner observation across viewer, core and holder loss',
  {skip:!source||process.platform!=='win32',timeout:240000},async t=>{
  assert.ok(isAbsolute(source))
  const base=await mkdtemp(join(tmpdir(),'oc-hc-live-'))
  const root=await realpath(base),key='oc'+randomUUID().replaceAll('-','').slice(0,18)
  const socket='\\\\.\\pipe\\herdr-core-'+key+'.sock'
  const bin=join(root,'herdr-core.exe')
  const project=join(root,'project'),other=join(root,'private')
  const system=process.env.SystemRoot,cmd=join(system,'System32','cmd.exe')
  const powershell=join(system,'System32','WindowsPowerShell','v1.0','powershell.exe')
  const env={SystemRoot:system,WINDIR:system,ComSpec:cmd,SystemDrive:process.env.SystemDrive,
    PATH:[dirname(process.execPath),dirname(powershell),join(system,'System32'),system].join(';'),
    TEMP:root,TMP:root,USERPROFILE:root,HOME:root,LOCALAPPDATA:join(root,'local'),APPDATA:join(root,'roaming'),
    XDG_STATE_HOME:join(root,'state'),XDG_RUNTIME_DIR:join(root,'run'),XDG_CONFIG_HOME:join(root,'config'),
    HC_SOCKET:socket,HC_SESSION:key,HC_SETTLE_MS:'0',HC_TEST_ISOLATED:'1'}
  const opts={env,cwd:project,windowsHide:true,timeout:30000,maxBuffer:262144}
  const hc=async(...args)=>(await run(bin,args,opts)).stdout
  const launch=verb=>resume?launchUserCore(root,bin,opts,verb):hc('server',verb)
  const json=async(...args)=>JSON.parse(await hc(...args))
  const db=new DatabaseSync(':memory:')
  const before=[process.env.OPENCOT_HC_SOCKET,process.env.OPENCOT_HC_ID]
  const ctx={path:project,scope:'issuer',core:{}},board={cards:[{id:'task'},{id:'kept'}]}
  if(resume)board.cards.push({id:'app'})
  const b={db,data:()=>({board,stamp:'fresh'}),view:()=>terminalSnapshot(b,ctx,board)}
  const action=(op,id,externalId)=>terminalAction(b,ctx,{op,id,externalId,revision:'fresh'},()=>{})
  const refresh=async()=>{await refreshTerminals(b,ctx,board,()=>{});return b.view().observations}
  const state=(card,want)=>waitFor(card+' -> '+want,refresh,rows=>rows.some(r=>r.card===card&&r.state===want))
  let started=false
  t.after(async()=>{
    for(const {id} of board.cards)await action('project-detach',id).catch(()=>{})
    db.close()
    for(const [i,k] of ['OPENCOT_HC_SOCKET','OPENCOT_HC_ID'].entries()){
      if(before[i]===undefined)delete process.env[k]
      else process.env[k]=before[i]
    }
    if(started)await hc('server','stop')
    assert.equal(dirname(resolve(base)),resolve(tmpdir()))
    assert.ok(basename(base).startsWith('oc-hc-live-'))
    await rm(base,{recursive:true,force:true,maxRetries:20,retryDelay:200})
  })
  await copyFile(source,bin)
  for(const path of [project,other,env.LOCALAPPDATA,env.APPDATA,env.XDG_STATE_HOME,env.XDG_RUNTIME_DIR,join(env.XDG_CONFIG_HOME,'herdr-core')])
    await mkdir(path,{recursive:true})
  const shell=resume?['powershell.exe','-NoLogo','-NoProfile']:['cmd.exe','/d']
  await writeFile(join(env.XDG_CONFIG_HOME,'herdr-core','config.toml'),'shell = '+JSON.stringify(shell)+'\nrestore_screen = true\n')
  await writeFile(join(project,'task.cjs'),`
    const fs=require('node:fs'),id=process.argv[2]
    fs.appendFileSync(id+'.started',String(process.pid)+'\\n')
    process.stdout.write('secret-terminal-text\\r\\n')
    if(id==='resumable'){
      // The fixture itself opts into HC's OSC 7577 protocol. The application
      // receives its own token from HC. OpenCoT never sees a resume command.
      if(!process.env.OSC7577_TOKEN)throw Error('Run the resume check without elevation')
      const argv=['node.exe','task.cjs','resumed'].map(x=>Buffer.from(x).toString('base64')).join(',')
      const body='pid='+process.pid+':time='+Math.floor(Date.now()/1000)+':argv='+argv
      const mac=require('node:crypto').createHash('sha256').update(body+':'+process.env.OSC7577_TOKEN).digest('hex')
      process.stdout.write('\\x1b]7577;'+body+':mac='+mac+'\\x1b\\\\')
    }
    let last
    setInterval(()=>{
      if(fs.existsSync(id+'.exit'))process.exit(0)
      const word=fs.existsSync(id+'.done')?'done':fs.existsSync(id+'.wait')?'blocked':'working'
      if(last!==word)process.stdout.write('\\x1b]7501;state='+word+'\\x1b\\\\')
      last=word
    },100)
  `)
  await writeFile(join(project,'launch.cmd'),'@"'+process.execPath+'" task.cjs primary\r\n')
  started=true
  await launch('start')
  const initial=await json('server','status')
  assert.ok(initial.core?.id)
  process.env.OPENCOT_HC_SOCKET=socket
  process.env.OPENCOT_HC_ID=initial.core.id
  const first=await json('run','--bg',cmd,'/d','/k','launch.cmd')
  const second=await json('run','--bg','--keep',process.execPath,'task.cjs','secondary')
  const final=await json('run','--bg',process.execPath,'task.cjs','finite')
  const app=resume&&await json('run','--bg','--keep',process.execPath,'task.cjs','resumable')
  await run(bin,['run','--bg',cmd,'/d','/k'],{...opts,cwd:other})
  const list=async()=>(await action('project-terminals')).terminals
  const visible=await waitFor('same-project live programs',list,rows=>rows.length===(resume?4:3)&&rows.every(r=>r.state==='live'&&r.report==='working'))
  assert.doesNotMatch(JSON.stringify(visible),/secret|task.cjs|project|private|pid|argv|title/)
  const selected=visible.find(r=>r.address===first.address)
  const kept=visible.find(r=>r.address===second.address)
  await relayCheck(db,project,kept)
  if(worker&&resume)await workerCheck(t,db,project,kept)
  const owner=await realBoard(t,project)
  assert.deepEqual((await owner.list()).map(r=>r.id).sort(),visible.map(r=>r.id).sort())
  const draft=(await owner.draft(selected.id)).execution.terminals
  assert.equal(draft.observations.length,0)
  assert.equal(draft.drafts.length,1)
  assert.deepEqual((await owner.draft(selected.id)).execution.terminals.drafts,draft.drafts)
  await owner.attach(selected.id)
  await owner.background(true)
  assert.equal((await owner.show())[0].address,first.address)
  await action('project-attach','task',selected.id)
  await action('project-attach','kept',kept.id)
  if(resume)await action('project-attach','app',visible.find(r=>r.address===app.address).id)
  assert.equal(b.view().observations.find(r=>r.card==='task').address,first.address)
  const prior=(await json('get',first.address)).foreground.pid
  if(electron){
    await closeWindow(root,opts,owner.instance,first.address)
    assert.equal((await owner.show())[0].state,'live')
    assert.equal((await json('get',first.address)).foreground.pid,prior)
    t.diagnostic('An isolated Electron BrowserWindow rendered the owner board through Agent IPC and closed without stopping ConPTY.')
  }
  // Real observer process exits with a subscription open, as on GUI close.
  const observer=new URL('../src/project-terminals.mjs',import.meta.url).href
  await run(process.execPath,['--input-type=module','-e',
    'import {watchTerminals} from '+JSON.stringify(observer)+';'+
    'const {list}=await watchTerminals(process.cwd(),JSON.parse(process.argv[1]));process.exit(list.length===1?0:1)',
    JSON.stringify(selected)],{...opts,env:{...env,OPENCOT_HC_SOCKET:socket,OPENCOT_HC_ID:initial.core.id}})
  await owner.restart()
  assert.equal((await owner.show())[0].state,'live')
  assert.equal((await json('get',first.address)).foreground.pid,prior)
  // No show, list or board calls during or after the foreground lease.
  await delay(21500)
  await writeFile(join(project,'primary.wait'),'')
  await waitFor('background wait after all viewers left',owner.attention,rows=>rows.length===1)
  assert.equal((await owner.attention()).length,1)
  await owner.background(false)
  assert.equal((await owner.attention()).length,0)
  t.diagnostic('One owner item after 21.5s without a viewer. Disabling the per-card watch retired it.')
  const updated=Promise.withResolvers()
  const stream=await watchTerminals(project,selected,()=>updated.resolve(true))
  try{
    await writeFile(join(project,'primary.done'),'')
    assert.equal(await Promise.race([updated.promise,delay(15000,false,{ref:false})]),true)
    await waitFor('live event after OSC 7501',refresh,rows=>rows.some(r=>r.card==='task'&&r.report==='done'))
    assert.equal(b.view().observations.find(r=>r.card==='kept').report,'working')
  }finally{stream.stop()}
  await launch('restart')
  const restarted=await json('server','status')
  assert.equal(restarted.core.id,initial.core.id)
  assert.notEqual(restarted.pid,initial.pid)
  assert.equal((await json('get',first.address)).foreground.pid,prior)
  await state('task','live')
  await writeFile(join(project,'primary.exit'),'')
  await state('task','shell')
  await waitFor('project board follows return to shell',owner.show,r=>r[0]?.state==='shell')
  await owner.draft(kept.id)
  await owner.attach(kept.id)
  await writeFile(join(project,'finite.exit'),'')
  const history=await waitFor('finished history',list,rows=>rows.some(r=>r.address===final.address&&r.state==='finished'&&!r.report))
  const holder=(await json('server','status')).holder
  assert.ok(Number.isSafeInteger(holder?.pid)&&holder.pid>4)
  // Keep the process handle open across the image check and termination.
  // A stale PID or a binary outside this exact scratch directory is refused.
  await run(powershell,['-NoProfile','-NonInteractive','-Command',
    '$ErrorActionPreference="Stop"; $p=Get-Process -Id ([int]$env:TEST_HOLDER); $null=$p.Handle; '+
    'if ($p.MainModule.FileName -ne $env:TEST_IMAGE) {throw "Unexpected holder image"}; '+
    '$p.Kill(); if (!$p.WaitForExit(10000)) {throw "Test holder did not stop"}'],
    {...opts,env:{...env,TEST_IMAGE:bin,TEST_HOLDER:String(holder.pid)}})
  await state('kept','recovered-shell')
  await state('task','lost')
  if(resume){
    await state('app','recovered')
    await waitFor('resumed app',()=>readFile(join(project,'resumed.started'),'utf8').catch(()=>''),pid=>Number(pid)>0)
    t.diagnostic('HC independently restored the test app through its OSC 7577 opt-in, separate from the new shell.')
  }
  await waitFor('project board distinguishes new shell',owner.show,r=>r[0]?.state==='recovered-shell')
  await owner.detach()
  assert.deepEqual(await owner.show(),[])
  owner.assertNoModel()
  for(const id of ['primary','secondary','finite',...(resume?['resumable','resumed']:[])]){
    const starts=await readFile(join(project,id+'.started'),'utf8')
    assert.equal(starts.trim().split('\n').length,1,'must not repeat '+id)
  }
  process.env.OPENCOT_HC_ID='revoked'
  assert.deepEqual(b.view().observations,[])
  await assert.rejects(list)
  process.env.OPENCOT_HC_ID=initial.core.id
  await action('project-detach','kept')
  await action('project-detach','task')
  if(resume)await action('project-detach','app')
  assert.deepEqual(await refresh(),[])
  if(worker&&!resume){
    // A user-level executor must never access a running, elevated core.
    // Shut down the isolated core and verify its persisted history with a
    // fresh user-level core before exercising executor revocation.
    await hc('server','stop')
    await launchUserCore(root,bin,opts,'start')
    assert.equal((await json('server','status')).core.id,initial.core.id)
    await workerCheck(t,db,project,history.find(row=>row.address===final.address))
  }
  t.diagnostic('Real ConPTY programs observed without input. Core restart preserved the original PID. Holder loss recovered a fresh shell without replay.')
})
