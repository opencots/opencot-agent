// SPDX-License-Identifier: MIT
// Execute only locally built packages from the rehearsal pipeline. No account,
// feed, desktop, ambient model keys, machine-wide npm prefix or startup hook.
import {spawn,spawnSync} from 'node:child_process'
import {once} from 'node:events'
import {setTimeout as delay} from 'node:timers/promises'
import {lstat,readFile,realpath,writeFile,mkdir,mkdtemp,rename,unlink} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {join,resolve,dirname} from 'node:path'
import {pathToFileURL} from 'node:url'
import {randomUUID,createHash} from 'node:crypto'
import assert from 'node:assert/strict'
import {nativeTarget} from './release-build.mjs'

const target=process.platform+'-'+process.arch
const win=process.platform==='win32'
const digest=bytes=>createHash('sha256').update(bytes).digest('hex')
const json=async file=>JSON.parse(await readFile(file,'utf8'))
const node=process.execPath
const absent=async path=>lstat(path).then(()=>false,e=>{if(e.code==='ENOENT')return true;throw e})
export function scmAllowed(env){
  return win&&target==='win32-x64'&&env.GITHUB_ACTIONS==='true'&&env.RUNNER_ENVIRONMENT==='github-hosted'&&
    env.RUNNER_OS==='Windows'&&env.GITHUB_EVENT_NAME==='workflow_dispatch'&&!!env.RUNNER_TEMP
}
export async function validateArchive(dir){
  const build=await json(join(dir,'agent-build.json'))
  assert.equal(build.format,1)
  assert.equal(build.kind,'unsigned-rehearsal')
  assert.equal(build.platform,target,'Wrong target')
  assert.match(build.version,/^\d+\.\d+\.\d+$/)
  const file='opencot-agent-'+build.version+'.tgz'
  const pkg=join(dir,file)
  const stat=await lstat(pkg)
  assert.ok(stat.isFile()&&stat.size===build.files[file]?.size&&stat.size<512*1024*1024,'Missing or mismatched archive')
  assert.equal(digest(await readFile(pkg)),build.files[file].sha256)
  return {build,pkg,sha256:build.files[file].sha256}
}
function run(exe,args,options,success=true){
  const p=spawnSync(exe,args,{...options,stdio:['ignore','pipe','pipe'],encoding:'utf8',windowsHide:true,timeout:120000})
  if(p.error)throw p.error
  if(success&&p.status!==0)throw Error('Rehearsal '+args.slice(1,3).join(' ')+' failed: '+p.stderr.slice(-500))
  if(!success)assert.ok(Number.isInteger(p.status)&&p.status!==0,'Fault must prevent admission')
  return p.stdout.trim()
}
export async function rehearse(dir,{previous,scm=false}={}){
  if(scm)assert.ok(scmAllowed(process.env),'SCM requires an explicitly selected disposable Windows GitHub-hosted runner')
  const {build,pkg,sha256}=await validateArchive(dir)
  // On hosted Windows, RUNNER_TEMP may allow the Users group. The manager
  // requires a private profile and grants its service SID only that subtree.
  const base=await realpath(await mkdtemp(join(tmpdir(),'oc-inst-')))
  const home=join(base,'data'),workspace=scm?join(home,'workspace'):join(base,'files'),prefix=join(base,'app')
  for(const p of ['app','files','cache','config','temp'])await mkdir(join(base,p),{mode:0o700})
  const env={}
  for(const k of ['PATH','SystemRoot','WinDir','SystemDrive','ComSpec','PATHEXT','LANG','LC_ALL','TZ'])
    if(process.env[k])env[k]=process.env[k]
  Object.assign(env,{HOME:base,USERPROFILE:base,LOCALAPPDATA:join(base,'config'),APPDATA:join(base,'config'),
    XDG_CONFIG_HOME:join(base,'config'),XDG_CACHE_HOME:join(base,'cache'),OPENCOT_AGENT_HOME:home,
    TMP:join(base,'temp'),TEMP:join(base,'temp'),TMPDIR:join(base,'temp'),NODE_NO_WARNINGS:'1',
    npm_config_userconfig:join(base,'user.npmrc'),npm_config_globalconfig:join(base,'global.npmrc'),
    npm_config_cache:join(base,'cache'),npm_config_update_notifier:'false'})
  const opts={cwd:base,env}
  const npm=win?join(dirname(run('where.exe',['npm.cmd'],opts).split(/\r?\n/)[0]),'node_modules/npm/bin/npm-cli.js'):null
  const manage=(op,file)=>run(win?node:'npm',[...(win?[npm]:[]),op,'--prefix',prefix,'--offline','--ignore-scripts','--no-fund','--no-audit','--no-package-lock',file],opts)
  const app=join(prefix,'node_modules','opencot-agent')
  const cli=join(app,'src','cli.mjs')
  const common=['--home',home,'--json']
  const command=(...args)=>JSON.parse(run(node,[cli,...args,...common],opts))
  const report={format:1,product:'opencot-agent',kind:'isolated-npm',platform:target,version:build.version,sha256,
    scm:'untested',oldClient:'untested',interactiveLogout:'untested',machineReboot:'untested',desktopInstaller:'untested'}
  const start=async(callback)=>{
    const processHandle=spawn(node,[cli,'start','--foreground',...common],{...opts,windowsHide:true,stdio:['ignore','pipe','pipe']})
    const ended=once(processHandle,'exit')
    let error=''
    processHandle.stderr.on('data',part=>{error=(error+part).slice(-500)})
    processHandle.stdout.resume()
    try{
      for(let i=0;i<60;i++){
        await delay(200)
        if(processHandle.exitCode!==null)throw Error('Foreground launch failed: '+error)
        if(await absent(join(home,'control.json')))continue
        const s=command('status')
        if(s.state!=='ready')continue
        assert.equal(s.pid,processHandle.pid)
        await callback(s)
        return s.pid
      }
      throw Error('Foreground launch timeout')
    }finally{
      if(processHandle.exitCode===null){
        try{command('stop')}catch{processHandle.kill()}
        for(let i=0;i<100&&processHandle.exitCode===null&&processHandle.signalCode===null;i++)await delay(150)
        if(processHandle.exitCode===null&&processHandle.signalCode===null)processHandle.kill()
      }
      const [code]=await ended
      if(code!==0)throw Error('Foreground shutdown failed: '+error)
    }
  }
  const path=join(workspace,'private-note.txt'),note=randomUUID()
  const config=join(home,'config.json')
  const checkData=async()=>{
    assert.equal(await readFile(path,'utf8'),note)
    assert.equal((await json(config)).model,'isolated-release')
  }
  const verifyInstallation=async()=>{
    const meta=await json(join(app,'package.json'))
    assert.equal(meta.name,report.product)
    assert.equal(meta.version,build.version)
    assert.equal(run(node,[cli,'--version'],opts),build.version)
    for(const name of ['opencot-host-core','opencot-remote']){
      const file=name+(win?'.exe':'')
      const runtime=join(app,'runtime',file)
      assert.equal(await nativeTarget(runtime),target)
      assert.equal(digest(await readFile(runtime)),build.files[file].sha256)
    }
  }
  manage('install',pkg)
  await verifyInstallation()
  assert.equal(command('init','--auth','none','--workspace',workspace,'--model','isolated-release','--base-url','http://127.0.0.1:1/v1').state,'initialized')
  await writeFile(path,note,{flag:'wx'})
  report.installed=true
  const first=await start(async s=>{
    assert.equal(s.version,build.version)
    command('doctor')
    report.headless=true
    run(node,[cli,'start','--foreground',...common],opts,false)
    assert.equal(command('status').pid,s.pid)
    report.singleWriter=true
    if(previous){
      const legacy=join(resolve(previous),'src','cli.mjs')
      const version=run(node,[legacy,'--version'],opts)
      assert.match(version,/^\d+\.\d+\.\d+$/)
      assert.notEqual(version,build.version)
      const observed=JSON.parse(run(node,[legacy,'status',...common],opts))
      assert.equal(observed.state,'ready')
      assert.equal(observed.pid,s.pid)
      report.oldClient={version,observed:observed.version}
    }
  })
  assert.equal(command('status').state,'stopped')
  const binary=join(app,'runtime','opencot-host-core'+(win?'.exe':''))
  const held=binary+'.held'
  assert.ok(await absent(held))
  await rename(binary,held)
  try{
    run(node,[cli,'start','--foreground',...common],opts,false)
    assert.notEqual(command('status').state,'ready')
    await checkData()
  }finally{await rename(held,binary)}
  await verifyInstallation()
  const recovered=await start(checkData)
  assert.notEqual(recovered,first)
  report.missingKernelRestored=true
  if(scm){
    const service=action=>command('service',action)
    const before=service('status')
    assert.equal(before.installed,false)
    const preflight=service('preflight')
    assert.match(preflight.instance,/^OpenCoTAgent-[a-f0-9]{20}$/)
    assert.ok(preflight.canSwitch)
    try{
      const installed=service('install')
      assert.equal(installed.name,preflight.instance)
      const current=service('preflight')
      assert.equal(current.writer,'service')
      assert.equal(current.instance,preflight.instance)
      assert.ok(current.canSwitch)
      const restarted=service('restart')
      assert.notEqual(restarted.agent.pid,current.pid)
      service('stop')
      const pending=join(home,'restore.pending')
      await writeFile(pending,note,{flag:'wx'})
      try{
        assert.equal(service('preflight').reason,'restore-pending')
        run(node,[cli,'service','restart',...common],opts,false)
      }finally{
        assert.equal(await readFile(pending,'utf8'),note)
        await unlink(pending)
      }
      assert.equal(service('start').agent.state,'ready')
      await checkData()
      service('stop')
    }finally{
      const after=service('status')
      if(after.installed){
        assert.equal(after.name,preflight.instance)
        service('uninstall')
      }
    }
    for(let i=0;i<20&&service('status').installed;i++)await delay(300)
    assert.equal(service('status').installed,false)
    report.scm={installed:true,restarted:true,restoreFence:true,recovered:true,removed:true}
  }
  manage('uninstall',report.product)
  assert.ok(await absent(cli))
  await checkData()
  report.uninstallKeptData=true
  manage('install',pkg)
  await verifyInstallation()
  await start(checkData)
  manage('uninstall',report.product)
  await checkData()
  report.reinstalled=true
  return report
}
if(process.argv[1]&&pathToFileURL(process.argv[1]).href===import.meta.url){
  const [folder,output,previous,mode,...rest]=process.argv.slice(2)
  assert.ok(folder&&output&&!rest.length&&(!mode||mode==='--hosted-scm'),'release-install.mjs ARTIFACTS NEW_REPORT [PREVIOUS_APP|-] [--hosted-scm]')
  const report=await rehearse(resolve(folder),{previous:previous==='-'?undefined:previous,scm:mode==='--hosted-scm'})
  await writeFile(output,JSON.stringify(report,null,2)+'\n',{flag:'wx'})
  console.log(JSON.stringify(report))
}
