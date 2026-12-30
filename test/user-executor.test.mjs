// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {execFile} from 'node:child_process'
import {randomBytes,randomUUID} from 'node:crypto'
import {cp,mkdir,mkdtemp,readFile,rm,writeFile} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {fileURLToPath} from 'node:url'
import {promisify} from 'node:util'
import {UserExecutor,runController} from '../src/user-executor.mjs'
import {desktopChannel,desktopDial,executorFolder,rootKey} from '../src/executor-channel.mjs'
import {request} from '../src/ipc.mjs'
import {sandbox} from './fixture.mjs'
import {withWindowsExecutor} from './executor-fixture.mjs'

const token=()=>randomBytes(32).toString('hex')
const json=(path,value)=>writeFile(path,JSON.stringify(value))
const exec=promisify(execFile)
const source=fileURLToPath(new URL('../',import.meta.url))

// Optional smoke test on a workstation with Store Codex installed. Use the
// actual medium-integrity launcher and no model, input files or credentials.
test('detached Windows executor locates Store Codex and reads its version without a console',{
  skip:process.platform!=='win32'||process.env.OPENCOT_TEST_CODEX_STORE!=='1',timeout:60000,
},async t=>{
  const app=await mkdtemp(join(tmpdir(),'oc-codex-discovery-'))
  t.after(()=>rm(app,{recursive:true,force:true,maxRetries:8,retryDelay:150}))
  const name=join(app,'OpenCoT User Executor.exe')
  await exec(join(process.env.SystemRoot,'Microsoft.NET','Framework64','v4.0.30319','csc.exe'),
    ['/nologo','/platform:x64','/warnaserror+','/target:winexe','/out:'+name,join(source,'windows','UserExecutor.cs')],{windowsHide:true})
  await cp(process.execPath,join(app,'node.exe'))
  await mkdir(join(app,'src'))
  for(const f of ['codex-executor.mjs','engine-runner.mjs','work-files.mjs'])
    await cp(join(source,'src',f),join(app,'src',f))
  await writeFile(join(app,'src','user-executor.mjs'),`
    import {installedCodex} from './codex-executor.mjs'
    import {checkedFile} from './engine-runner.mjs'
    import {spawn} from 'node:child_process'
    import {writeFileSync} from 'node:fs'
    try{
      const ref=await installedCodex()
      checkedFile({...ref,kind:'codex'},process.cwd())
      const child=spawn(ref.entry,['--version'],{detached:true,windowsHide:true,stdio:['ignore','pipe','ignore'],timeout:8000})
      let version=''
      child.stdout.on('data',data=>version+=data)
      child.on('error',()=>writeFileSync('state','failed'))
      child.on('close',code=>writeFileSync('state',code===0&&/codex/i.test(version)?'ok':'failed'))
    }catch{writeFileSync('state','failed')}
  `)
  await exec(name,['--login',token().slice(0,32)],{windowsHide:true})
  for(let i=0;i<150;i++){
    const result=await readFile(join(app,'state'),'utf8').catch(()=>'')
    if(result)return assert.equal(result,'ok')
    await wait(250)
  }
  assert.fail('No Codex discovery result')
})

test('executor only acts on a live, health-checked, agent-bound channel and never replays',async()=>{
  const agentUid=randomUUID(),id=randomUUID(),seq=randomUUID()
  const calls=[],events=[],packets=[]
  const worker={close(){},async call(op){calls.push(op);return {ready:true}}}
  const call=async(action,relay,options)=>{
    events.push(action)
    if(action==='discover')return {enabled:true,agentUid}
    if(action==='attach'){
      assert.deepEqual(options,{executor:true,agentUid})
      return {agentUid,id}
    }
    assert.equal(relay,id)
    if(action==='next'){packets.push(options);return {packet:{seq,op:'act'}}}
  }
  const signal=new AbortController().signal
  await assert.rejects(runController(call,signal,{open:()=>worker}))
  assert.deepEqual(events,['discover','attach','next','next','detach'])
  assert.deepEqual(packets,[undefined,{seq,ok:true,data:{ready:true}}])
  assert.deepEqual(calls.filter(s=>s==='act'),['act'])
  for(const info of [{enabled:false,agentUid},{enabled:true,agentUid,connected:true},{enabled:true}]){
    await runController(async()=>info,signal,{open:()=>assert.fail('should not start')})
  }
  events.length=0
  await runController(call,signal,{open:()=>worker,current:()=>false})
  assert.deepEqual(events,['discover'])
})

test('empty root, new profile, rotation and archive are discovered without restart',async t=>{
  const root=await mkdtemp(join(tmpdir(),'executor-profile-'))
  t.after(()=>rm(root,{recursive:true,force:true}))
  const home=join(root,'agents')
  const calls=[],stops=[]
  const worker=new UserExecutor(home,token(),async(path,value,_,signal,options)=>{
    calls.push(path)
    options.attached(true)
    await new Promise(resolve=>signal.addEventListener('abort',resolve))
    stops.push(value)
  })
  assert.equal(worker.discover(),0)
  const name='新实例',id=randomUUID(),item=join(home,'instances',name)
  await mkdir(item,{recursive:true})
  const header={product:'opencot-agent',version:1}
  const marker=archived=>json(join(item,'instance.json'),{...header,name,id,archived})
  for(const path of [home,item]){
    await json(join(path,'config.json'),header)
    await json(join(path,'control.json'),{token:token()})
  }
  assert.equal(worker.discover(),1)
  await marker(false)
  await json(join(home,'instances.json'),{...header,instances:[{name,id}]})
  assert.equal(worker.discover(),2)
  assert.equal(worker.discover(),2)
  await json(join(item,'control.json'),{token:token()})
  assert.equal(worker.discover(),2)
  await marker(true)
  assert.equal(worker.discover(),1)
  await worker.close()
  assert.deepEqual(calls,[home,item,item])
  assert.equal(stops.length,3)
})

test('desktop-only channel rejects owner operations, foreign relay IDs and manual attachments',{
  skip:process.platform!=='win32',timeout:16000,
},async t=>{
  const home=await mkdtemp(join(tmpdir(),'executor-dial-'))
  const old=process.env.LOCALAPPDATA
  process.env.LOCALAPPDATA=home
  t.after(async()=>{
    process.env.LOCALAPPDATA=old
    await rm(home,{recursive:true,force:true})
  })
  const path=executorFolder(rootKey(home)),key=token()
  await mkdir(path,{recursive:true})
  await json(join(path,'online.json'),{key})
  for(const forbidden of [['stop'],['next',randomUUID()],['attach',undefined,{confirm:true}]]){
    const secret=token(),calls=[]
    const stop=new AbortController()
    const program=Promise.withResolvers()
    const server=desktopChannel(key,secret,stop.signal,async call=>{
      program.resolve((async()=>{
        assert.deepEqual(await call('discover'),{enabled:true})
        await assert.rejects(call(...forbidden))
      })())
      await program.promise
    })
    const close=desktopDial(home,secret,async packet=>{
      calls.push([packet.method,packet.action])
      return {enabled:true}
    })
    try{
      await server
      await program.promise
      assert.deepEqual(calls,[['desktop','discover']])
    }finally{stop.abort();close()}
  }
})

// Explicit opt-in. Uses a private appdata tree, no Run registration, no
// production profiles, and no action or window capture.
test('Windows medium-integrity worker attaches after first setup and daemon restart',{
  skip:process.platform!=='win32'||process.env.OPENCOT_TEST_EXECUTOR!=='1',timeout:85000,
},async t=>{
  const {home,run,init}=await sandbox(t)
  await withWindowsExecutor(home,async()=>{
    await run([...init,'--auth','none'])
    for(let i=0;i<2;i++){
      await run(['start'])
      let state
      for(let n=0;n<50;n++){
        state=await request(home,'desktop',{action:'discover'})
        if(state.connected)break
        await wait(300)
      }
      assert.equal(state.connected,true)
      await run(['stop'])
    }
  })
})
