// SPDX-License-Identifier: MIT
// Private Windows executor cache, without login registration or host services.
import assert from 'node:assert/strict'
import {execFile} from 'node:child_process'
import {createHash} from 'node:crypto'
import {cp,mkdir,readFile,writeFile} from 'node:fs/promises'
import {dirname,join} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {fileURLToPath} from 'node:url'
import {promisify} from 'node:util'

const exec=promisify(execFile)
const source=fileURLToPath(new URL('../',import.meta.url))
const digest=v=>createHash('sha256').update(v).digest('hex')

export async function withWindowsExecutor(home,body){
  const temp=dirname(home),local=join(temp,'local'),app=join(temp,'app')
  const old=process.env.LOCALAPPDATA
  process.env.LOCALAPPDATA=local
  const name='OpenCoT User Executor.exe'
  const file=join(app,'src','user-executor.mjs')
  async function manage(action){
    const {stdout}=await exec(process.execPath,[file,action,'--home',home],{windowsHide:true})
    return JSON.parse(stdout)
  }
  try{
    await mkdir(app)
    for(const f of ['src','package.json','runtime/opencot-desktop.exe'])
      await cp(join(source,f),join(app,f),{recursive:true})
    await cp(process.execPath,join(app,'node.exe'))
    await exec(join(process.env.SystemRoot,'Microsoft.NET','Framework64','v4.0.30319','csc.exe'),
      ['/nologo','/platform:x64','/warnaserror+','/target:winexe','/out:'+join(app,name),
        join(source,'windows','UserExecutor.cs')],{windowsHide:true})
    await mkdir(join(app,'runtime'),{recursive:true})
    await writeFile(join(app,'runtime/opencot-host-core.exe'),'unused')
    const files={}
    for(const f of ['node.exe',name,'src/daemon.mjs','src/user-executor.mjs','src/executor-channel.mjs','src/codex-executor.mjs','src/codex-observer.mjs','src/project-terminals.mjs','src/engine-runner.mjs',
      'runtime/opencot-host-core.exe','runtime/opencot-desktop.exe','package.json'])
      files[f]=digest(await readFile(join(app,f)))
    // Stage directly into the isolated cache so imports can use all the
    // regular source dependencies without publishing an actual runtime.
    const raw=JSON.stringify({format:1,product:'opencot-agent',platform:'win32-x64',files})
    const stage=join(local,'OpenCoT','AgentRuntime',digest(raw).slice(0,32))
    await cp(app,stage,{recursive:true})
    await writeFile(join(stage,'.cache-manifest.json'),raw)
    await writeFile(join(app,'agent-runtime.json'),raw)
    assert.equal((await manage('start')).running,true)
    assert.equal((await manage('status')).enabled,false)
    return await body()
  }finally{
    await manage('disable').catch(()=>{})
    process.env.LOCALAPPDATA=old
    await wait(1800)
  }
}
