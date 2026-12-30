// SPDX-License-Identifier: MIT
// Exercise an actual compiled payload in a disposable directory. No changes
// to SCM, product registration, shortcuts, or the real instance registry.
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {execFile} from 'node:child_process'
import {promisify} from 'node:util'
import {cp, mkdtemp, rename, rm} from 'node:fs/promises'
import {join,resolve} from 'node:path'
import {tmpdir} from 'node:os'
import {request} from '../src/ipc.mjs'

const payload=process.env.OPENCOT_TEST_WINDOWS_PAYLOAD
test('removing the standalone launcher leaves the detached daemon available to another client', {
  skip: process.platform!=='win32'||!payload, timeout:150000,
}, async t=>{
  const root=await mkdtemp(join(tmpdir(),'oct-life-'))
  const app=join(root,'app'),home=join(root,'data')
  const env={...process.env,OPENCOT_AGENT_HOME:home,LOCALAPPDATA:join(root,'local')}
  for(const k of Object.keys(env))if(/^(NODE_PATH|NODE_OPTIONS|ELECTRON_RUN_AS_NODE|OPENCOT_AGENT_(BINARY|API_KEY|FALLBACK_API_KEY|TELEGRAM_TOKEN))$/i.test(k))delete env[k]
  const run=(exe,...args)=>promisify(execFile)(join(app,exe),args,{cwd:app,env,windowsHide:true,timeout:75000})
  const cli=(...args)=>run('node.exe','src/cli.mjs',...args,'--json')
  t.after(async()=>{
    const {waitForStop}=await import('../src/service.mjs')
    await request(home,'stop',{}).catch(()=>{})
    await waitForStop(home)
    await rm(root,{recursive:true,force:true,maxRetries:6,retryDelay:350})
  })
  await cp(resolve(payload),app,{recursive:true})
  await cli('init','--model','test-model','--base-url','http://127.0.0.1:1/v1','--auth','none')
  await cli('start')
  const before=await request(home,'status',{})
  assert.equal(before.state,'ready')
  await run('OpenCoT Agent.exe','--prepare-update')
  await run('OpenCoT Agent.exe','--prepare-remove')
  await rename(app,join(root,'retired'))
  const after=await request(home,'status',{})
  assert.equal(after.state,'ready')
  assert.equal(after.pid,before.pid)
  const data=await request(home,'workbench',{action:'catalog',options:{}})
  assert.ok(data.assistantUid)
})
