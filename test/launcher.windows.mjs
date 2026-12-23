// SPDX-License-Identifier: MIT
// Windows-only integration check. Uses a temporary folder for .lnk files,
// never registers a shortcut or login item. No network and no user profile.
import test from 'node:test'
import assert from 'node:assert/strict'
import {execFile} from 'node:child_process'
import {copyFile,mkdir,mkdtemp,readdir,realpath,rm,writeFile} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {dirname,join,resolve} from 'node:path'
import {pathToFileURL} from 'node:url'
import {promisify} from 'node:util'

const exec=promisify(execFile)
test('Windows manager validates named homes, preserves pet preferences, scopes login and owns exact shortcuts',
  {skip:process.platform!=='win32',timeout:90000},async t=>{
    const dir=await realpath(await mkdtemp(join(tmpdir(),'oc-launcher-')))
    t.after(async()=>{
      if(dirname(dir)===await realpath(tmpdir()))await rm(dir,{recursive:true,force:true,maxRetries:6,retryDelay:200})
    })
    const app=process.env.TEST_AGENT_CLI?dirname(dirname(process.env.TEST_AGENT_CLI)):resolve('.')
    const compiler=join(process.env.SystemRoot,'Microsoft.NET','Framework64','v4.0.30319','csc.exe')
    const files=(await readdir('windows')).filter(s=>/^(Tray|Pet\w+|Instance\w+)\.cs$/.test(s)).map(s=>resolve('windows',s))
    const launcher=join(dir,'Launcher test.exe')
    const env={...process.env,OPENCOT_AGENT_HOME:join(dir,'test home')}
    for(const key of ['NODE_OPTIONS','NODE_PATH','OPENCOT_AGENT_API_KEY','OPENCOT_AGENT_FALLBACK_API_KEY','OPENCOT_AGENT_TELEGRAM_TOKEN'])delete env[key]
    const opts={windowsHide:true,env,cwd:dir,timeout:55000}
    await exec(compiler,['/nologo','/target:exe','/platform:x64','/utf8output','/warnaserror+','/codepage:65001',
      '/resource:'+resolve('windows/Ants.png')+',OpenCoT.Ants.png','/reference:System.Web.Extensions.dll','/reference:System.Xaml.dll',
      ...['WindowsBase','WindowsFormsIntegration','PresentationCore','PresentationFramework'].map(assembly=>'/reference:'+join(process.env.SystemRoot,'Microsoft.NET/Framework64/v4.0.30319/WPF',assembly+'.dll')),'/main:OpenCoT.LauncherTest','/out:'+launcher,
      resolve('test','launcher.windows.cs'),...files],opts)
    await copyFile(process.execPath,join(dir,'node.exe'))
    for(const file of ['src/cli.mjs','windows/pet.mjs','windows/shell.mjs']){
      await mkdir(dirname(join(dir,file)),{recursive:true})
      await writeFile(join(dir,file),'import '+JSON.stringify(pathToFileURL(join(app,file)).href)+'\n')
    }
    const run=await exec(launcher,[],opts)
    assert.match(run.stdout,/isolated launcher passed/)
    // The simulated update can only see this generated .exe and temp directory.
    // No installer, user registry keys, shortcuts or visible tray are touched.
    const cli=async(name,...args)=>{
      const a=await exec(join(dir,'node.exe'),['src/cli.mjs','--instance',name,...args,'--json'],opts)
      return JSON.parse(a.stdout)
    }
    const names=['小秘书','编程 助手']
    try{
      for(const name of names){
        await cli(name,'init','--auth','none','--base-url','http://127.0.0.1:1/v1','--model','fixture')
        assert.equal((await cli(name,'start')).state,'ready')
      }
      await exec(launcher,['--prepare-update'],opts)
      for(const name of names)assert.equal((await cli(name,'status')).state,'stopped')
    }finally{for(const name of names)await cli(name,'stop').catch(()=>{})}
  })
