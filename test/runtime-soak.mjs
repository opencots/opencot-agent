// SPDX-License-Identifier: MIT
// Opt in from a Windows build directory. Every run needs a NEW output directory.
// node <repo>/test/runtime-soak.mjs quick   ./final-payload ./quick
// node <repo>/test/runtime-soak.mjs observe ./final-payload ./day
// node <repo>/test/runtime-soak.mjs status  ./day
// quick accelerates the hourly schedule, not the daemon clock. Only observe
// can establish uninterrupted 24h uptime. Neither mode uses a real account.
import assert from 'node:assert/strict'
import {execFile} from 'node:child_process'
import {randomUUID} from 'node:crypto'
import {appendFile,mkdir,mkdtemp,readFile,realpath,rename,rm,stat,writeFile} from 'node:fs/promises'
import {dirname,join,resolve} from 'node:path'
import {performance} from 'node:perf_hooks'
import {setTimeout as wait} from 'node:timers/promises'
import {fileURLToPath,pathToFileURL} from 'node:url'
import {promisify} from 'node:util'

const MINUTE=60000,HOUR=60*MINUTE,DAY=24*HOUR,MAX_GAP=150000
const readJSON=async path=>JSON.parse(await readFile(path,'utf8'))
const localDay=ms=>new Date(ms).toDateString()
const live=pid=>{
  if(!Number.isSafeInteger(pid)||pid<=0)return false
  try{process.kill(pid,0);return true}catch{return false}
}

// A hard exit, sleep or suspended laptop cannot manufacture a passing report.
export function status(report,now=Date.now(),alive=live){
  if(!['initializing','observing'].includes(report.state))return report
  const age=now-report.last
  const reason=!alive(report.pid)?'process_exited':
    !Number.isFinite(age)||age<0||age>MAX_GAP?'heartbeat_gap':null
  return reason?{...report,state:'interrupted',reason}:report
}

export function interval(report,now,elapsed){
  const gap=Math.max(now-report.last,elapsed-report.elapsed)
  const wall=now-report.start
  if(now<report.last||gap>MAX_GAP||Math.abs(wall-elapsed)>MAX_GAP)
    throw Object.assign(Error('Incomplete observation interval'),{code:'heartbeat_gap'})
  const time=report.mode==='quick'?report.turns*HOUR:Math.min(wall,elapsed)
  const slot=Math.min(24,Math.floor(time/HOUR))
  if(slot>report.turns)throw Object.assign(Error('Missing hourly turn'),{code:'skipped_hour'})
  return {slot,gap,dayChanged:localDay(report.start)!==localDay(report.start+time)}
}

export function checkBudget(b,input,turn){
  assert.ok(Number.isSafeInteger(input)&&input>0)
  assert.equal(b.actualInput,input)
  assert.equal(b.cacheRead,100)
  assert.equal(b.policy,'auto')
  assert.ok(b.persisted&&b.sampleAccepted)
  assert.ok(b.samples>=turn&&b.samples<=64)
  assert.equal(b.minSamples,8)
  if(turn<=b.minSamples)assert.equal(b.mode,'observe')
  if(b.mode==='on'){
    assert.ok(b.calibrationReady)
    assert.equal(b.estimatedInput,b.calibratedInput)
  }else{
    assert.equal(b.mode,'observe')
    assert.equal(b.estimatedInput,b.baselineInput)
  }
  return {samples:b.samples,mode:b.mode,actualInput:b.actualInput,estimatedInput:b.estimatedInput,baselineInput:b.baselineInput,
    p95Error:b.p95Error,calibratedP95Error:b.calibratedP95Error}
}

// The provider's rolling p95 includes cold-start shadow predictions. For
// acceptance compare only estimates actually used, on the same requests.
export function activeErrors(records){
  const active=records.filter(b=>b.mode==='on')
  if(!active.length)return
  const p95=field=>active.map(b=>Math.abs(b[field]-b.actualInput)/b.actualInput)
    .sort((a,b)=>a-b)[Math.ceil(active.length*0.95)-1]
  return {count:active.length,baseline:p95('baselineInput'),calibrated:p95('estimatedInput')}
}

export function checkGain(gain,previous){
  assert.equal(gain.status,'saved')
  assert.ok(gain.at>(previous?.at??0),'missing or stale fold')
  assert.ok(gain.tokensBefore>gain.tokensAfter&&gain.tokensAfter>0)
  assert.equal(gain.savedTokens,gain.tokensBefore-gain.tokensAfter)
  return {at:gain.at,tokensBefore:gain.tokensBefore,tokensAfter:gain.tokensAfter,savedTokens:gain.savedTokens}
}

async function durableCounts(home,session,s){
  // Independent read-only evidence from this synthetic profile alone.
  const {DatabaseSync}=await import('node:sqlite')
  const db=new DatabaseSync(join(home,'runtime.sqlite'),{readOnly:true})
  try{
    db.exec('PRAGMA busy_timeout=2500')
    const id='agent-'+session
    const {runs}=db.prepare('SELECT COUNT(*) runs FROM runs WHERE session_id=?').get(id)
    const {folds,saved}=db.prepare('SELECT COUNT(*) folds, COALESCE(SUM(tokens_before-tokens_after),0) saved FROM session_context_folds WHERE session_id=?').get(id)
    const {samples}=db.prepare('SELECT MAX(n) samples FROM (SELECT COUNT(*) n FROM context_budget_samples GROUP BY route,kind)').get()
    assert.equal(runs,s.turns)
    assert.equal(folds,s.compactions)
    assert.equal(saved,s.savedTokens)
    assert.ok(samples>=s.turns&&samples<=64)
    return {runs,folds,saved,samples}
  }finally{db.close()}
}

async function resources({pid,kernelPid},home){
  assert.ok([pid,kernelPid].every(n=>Number.isSafeInteger(n)&&n>0))
  const ps=join(process.env.SystemRoot,'System32','WindowsPowerShell','v1.0','powershell.exe')
  const {stdout}=await promisify(execFile)(ps,['-NoProfile','-NonInteractive','-Command',
    '$ErrorActionPreference="Stop"; Get-Process -Id '+pid+','+kernelPid+
    ' | Select-Object Id,WorkingSet64,PrivateMemorySize64,HandleCount,CPU | ConvertTo-Json -Compress'
  ],{windowsHide:true,timeout:15000})
  const list=JSON.parse(stdout)
  const read=id=>{
    const item=list.find(row=>row.Id===id)
    assert.ok(item?.WorkingSet64>0&&item.PrivateMemorySize64>0&&item.HandleCount>0)
    return {pid:id,rss:item.WorkingSet64,privateBytes:item.PrivateMemorySize64,
      handles:item.HandleCount,cpuSeconds:item.CPU}
  }
  const db=join(home,'runtime.sqlite')
  const wal=await stat(db+'-wal').catch(error=>{if(error.code!=='ENOENT')throw error})
  return {daemon:read(pid),kernel:read(kernelPid),dbBytes:(await stat(db)).size+(wal?.size||0)}
}

async function isolate(area,payload){
  for(const key of Object.keys(process.env))
    if(/^(opencot|test_agent)|api_key|telegram_token|proxy$|^node_options$/i.test(key))delete process.env[key]
  for(const key of ['LOCALAPPDATA','APPDATA','ProgramFiles','TEMP','TMP','HOME','USERPROFILE','OPENCOT_AGENT_HOME']){
    process.env[key]=join(area,key)
    await mkdir(process.env[key])
  }
  process.env.NO_PROXY='127.0.0.1,localhost'
  const {detachedRuntime}=await load(payload,'runtime-stage')
  const runtime=await detachedRuntime()
  assert.ok(runtime?.dir.startsWith(join(area,'LOCALAPPDATA','OpenCoT','AgentRuntime')))
  process.env.TEST_AGENT_CLI=join(runtime.dir,'src','cli.mjs')
  return runtime.dir
}

const load=(dir,name)=>import(pathToFileURL(join(dir,'src',name+'.mjs')).href)
const prompt=slot=>'Acceptance round '+slot+' '+'sample '.repeat(160)+'\n- [ ] Review checklist'

async function checkRun(area,dir,out,s,record,signal){
  const {request}=await load(dir,'ipc')
  const {remoteCall}=await load(dir,'remote-peer')
  // The fixture captures TEST_AGENT_CLI on import. The per-request usage
  // values exercise the provider's streaming parser, not a real tokenizer.
  const {sandbox}=await import('./fixture.mjs')
  const measured=new Map()
  const usage={completion_tokens:4,prompt_tokens_details:{cached_tokens:100}}
  let close
  const f=await sandbox({after(fn){close=fn}},data=>{
    usage.prompt_tokens=Math.ceil(Buffer.byteLength(JSON.stringify(data))/3)
    usage.total_tokens=usage.prompt_tokens+usage.completion_tokens
    measured.set(data.messages.filter(m=>m.role==='user').at(-1)?.content,usage.prompt_tokens)
    return {role:'assistant',content:'Noted.'}
  },usage,join(dir,'node.exe'))
  try{
    assert.equal(dirname(dirname(f.home)),join(area,'TEMP'))
    await f.run([...f.init,'--auth','none'])
    const start=async()=>{
      await f.run(['start'])
      const result=await request(f.home,'status')
      assert.equal(result.version,s.version)
      s.daemonPid=result.pid
      s.kernelPid=result.kernelPid
    }
    await start()
    const call=(action,options)=>request(f.home,'workbench',{action,options})
    const {instance,assistantUid:agentUid}=await call('catalog')
    const projectRoot=join(dirname(f.home),'硬件'),projectId=randomUUID()
    await mkdir(join(projectRoot,'.opencot'),{recursive:true})
    await writeFile(join(projectRoot,'.opencot','workspace.json'),JSON.stringify({
      id:projectId,rootPath:projectRoot,registrationId:randomUUID()}))
    const scope={instance,workspaceId:'agent',folder:'base',agentUid,projectRoot,projectId}
    const {name:session}=await call('create-project',{...scope,requestId:randomUUID()})
    const phone=(action,data)=>remoteCall(f.home,'beef123456781234',{action,session,...data})
    const desktop=(action,data)=>call(action,{...scope,session,...data})
    const history=async()=>{
      const a=await desktop('history'),b=await phone('history')
      assert.equal(b.recovery?.version,1)
      assert.equal(a.messages.length,s.turns*2)
      assert.deepEqual(a.messages,b.messages)
      assert.deepEqual(a.recovery.budget,b.recovery.budget)
      assert.deepEqual(a.recovery.compaction,b.recovery.compaction)
      return b
    }

    const readings=[]
    const origin=performance.now()
    s.start=Date.now()
    s.last=s.start
    if(s.mode==='observe')s.end=s.start+DAY
    s.state='observing'
    await record()
    const tick=()=>interval(s,Date.now(),Math.floor(performance.now()-origin))
    for(;;){
      signal.throwIfAborted()
      const {slot,dayChanged}=tick()
      const current=await request(f.home,'status')
      assert.equal(current.kernelPid,s.kernelPid)
      assert.equal(current.pid,s.daemonPid)
      if(slot===s.turns&&slot<24){
        s.stage='submission'
        const send=slot%2?phone:desktop
        const args={requestId:randomUUID(),prompt:prompt(slot)}
        const receipt=()=>send('receipt',{requestId:args.requestId})
        await send('send',args)
        await send('send',args)
        for(let i=0;i<200;i++){
          const {state}=await receipt()
          if(state==='done')break
          assert.equal(state,'accepted')
          await wait(100)
        }
        assert.equal((await receipt()).state,'done')
        s.turns++
        s.replays++
        s.stage='budget'
        const page=await history()
        const b=page.recovery.budget
        const turns=f.calls.filter(c=>c.messages.filter(m=>m.role==='user').at(-1)?.content===args.prompt)
        assert.equal(turns.length,1)
        if(slot&&slot%6===0){
          const system=JSON.stringify(turns[0].messages.filter(m=>m.role==='system'))
          assert.ok(system.includes('ActiveWork')&&system.includes('Review checklist'))
          s.handoffs++
        }
        s.budget=checkBudget(b,measured.get(args.prompt),s.turns)
        readings.push(s.budget)
        s.activeP95=activeErrors(readings)
        s.calibrated=s.activeP95?.count??0
        if(s.turns>=12)assert.ok(s.calibrated>0,'stable usage did not enable calibration')
        if(s.calibrated>=4)assert.ok(s.activeP95.calibrated<s.activeP95.baseline)
        if(s.turns%6===0){
          s.stage='compaction'
          const fold=await request(f.home,'thread',{action:'compact',session})
          assert.equal(fold.target,'agent-'+session)
          const after=await history()
          assert.deepEqual(after.messages,page.messages)
          s.compaction=checkGain(after.recovery.compaction,s.compaction)
          s.savedTokens+=s.compaction.savedTokens
          s.compactions++
        }
        s.stage='database'
        s.durable=await durableCounts(f.home,session,s)
        s.stage='resources'
        s.resources=await resources(current,f.home)
        await appendFile(join(out,'samples.jsonl'),JSON.stringify({at:Date.now(),slot,
          budget:s.budget,savedTokens:s.savedTokens,fold:s.turns%6===0?s.compaction:undefined,...s.resources})+'\n')
        if(s.mode==='quick'&&s.turns===12){
          s.stage='restart'
          const before=await history()
          await f.run(['stop'])
          await start()
          assert.notEqual(current.pid,s.daemonPid)
          assert.notEqual(current.kernelPid,s.kernelPid)
          await send('send',args)
          assert.equal((await receipt()).state,'done')
          s.replays++
          const after=await history()
          assert.deepEqual(before.messages,after.messages)
          assert.deepEqual(before.recovery.compaction,after.recovery.compaction)
          s.restarts++
        }
      }
      s.stage='continuity'
      const page=await history()
      assert.equal(page.messages.at(-2).text,prompt(s.turns-1))
      const {gap}=tick()
      s.maxGapMs=Math.max(s.maxGapMs,gap)
      s.checks++
      s.dayChanged ||= dayChanged
      s.elapsed=Math.floor(performance.now()-origin)
      s.last=Date.now()
      await record()
      if(slot===24)break
      if(s.mode==='observe')await wait(MINUTE-(Math.min(s.elapsed,s.last-s.start)%MINUTE),undefined,{signal})
    }
    s.stage='verification'
    assert.equal(s.turns,24)
    assert.equal(s.compactions,4)
    assert.equal(s.handoffs,3)
    assert.equal(s.restarts,s.mode==='observe'?0:1)
    assert.equal(s.replays,s.turns+s.restarts)
    assert.ok(s.dayChanged)
    assert.ok(s.calibrated>=4)
    if(s.mode==='observe')assert.ok(s.elapsed>=DAY&&s.last>=s.end)
    for(let i=0;i<s.turns;i++)
      assert.equal(f.calls.filter(c=>c.messages.filter(m=>m.role==='user').at(-1)?.content===prompt(i)).length,1)
    s.durable=await durableCounts(f.home,session,s)
    s.stage='cleanup'
  }finally{
    const stopped=await close()
    assert.equal(stopped?.state,'stopped','isolated fixture shutdown was not confirmed')
    s.stopped=true
  }
}

async function run(mode,payload,out){
  assert.equal(process.platform,'win32')
  await mkdir(out) // fail closed on a previously used directory
  out=await realpath(out)
  const s={mode,state:'initializing',pid:process.pid,stage:'staging',model:'loopback',
    last:Date.now(),elapsed:0,maxGapMs:0,checks:0,turns:0,replays:0,calibrated:0,
    compactions:0,savedTokens:0,handoffs:0,restarts:0,dayChanged:false}
  const record=async()=>{
    const file=join(out,'status.json')
    await writeFile(file+'.tmp',JSON.stringify(s)+'\n')
    await rename(file+'.tmp',file)
  }
  await record()
  const abort=new AbortController()
  const cancel=()=>abort.abort()
  process.once('SIGINT',cancel)
  process.once('SIGTERM',cancel)
  let area
  try{
    area=await mkdtemp(join(out,'isolated-'))
    const dir=await isolate(area,payload)
    s.version=(await readJSON(join(dir,'package.json'))).version
    s.stage='startup'
    await record()
    await checkRun(area,dir,out,s,record,abort.signal)
    s.state='passed'
    s.stage='complete'
  }catch(error){
    s.state=abort.signal.aborted||['heartbeat_gap','skipped_hour'].includes(error.code)?'interrupted':'failed'
    s.reason=error.code||error.name
    throw error
  }finally{
    process.off('SIGINT',cancel)
    process.off('SIGTERM',cancel)
    if(s.stopped){
      try{
        assert.equal(dirname(await realpath(area)),out)
        await rm(area,{recursive:true,force:true,maxRetries:8,retryDelay:200})
        s.cleaned=true
      }catch(error){s.cleaned=false;s.cleanupError=error.code||error.name}
    }
    await record()
    console.log(JSON.stringify(s))
  }
}

if(process.argv[1]&&resolve(process.argv[1])===fileURLToPath(import.meta.url)&&process.argv.length>2){
  const [mode,path,out]=process.argv.slice(2)
  if(mode==='status'){
    const report=status(await readJSON(join(path,'status.json')))
    console.log(JSON.stringify(report,null,2))
    if(['failed','interrupted'].includes(report.state))process.exitCode=1
  }else{
    assert.ok(['quick','observe'].includes(mode)&&path&&out,'Expected quick|observe <payload> <new-output-dir>')
    await run(mode,resolve(path),resolve(out))
  }
}
