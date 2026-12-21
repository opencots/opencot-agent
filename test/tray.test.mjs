// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import test from 'node:test'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { createInterface } from 'node:readline'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { sandbox } from './fixture.mjs'

const cli = process.env.TEST_AGENT_CLI ? pathToFileURL(process.env.TEST_AGENT_CLI) : new URL('../src/cli.mjs',import.meta.url)
const helper = fileURLToPath(new URL('../windows/shell.mjs',cli))
const { openConsole } = await import(new URL('web.mjs',cli))
async function post(origin,route,credential,expected) {
  const result = await fetch(origin+'/api/'+route,{method:'POST',headers:{
    Origin:origin,Authorization:'Bearer '+credential,'Content-Type':'application/json',
  },body:'{}'})
  assert.equal(result.status,expected)
  return result.json()
}

test('tray: only the newest ticket opens a session and renewal does not extend a session',async t=>{
  const {home}=await sandbox(t)
  let now=Date.now()
  t.mock.method(Date,'now',()=>now)
  const app=await openConsole(home)
  t.after(app.close)
  const {origin,hash}=new URL(app.url)
  const ticket=new URL(app.renew()).hash.slice(1)
  await post(origin,'login',hash.slice(1),401)
  const {session}=await post(origin,'login',ticket,200)
  now+=8*3600000-1
  const next=new URL(app.renew()).hash.slice(1)
  await post(origin,'overview',session,200)
  now+=10
  await post(origin,'overview',session,401)
  await post(origin,'login',next,200)
  await post(origin,'login',next,401)
})

test('tray: private pipe reopens on the same local port, EOF only closes the console', {timeout:40000},async t=>{
  const {home,run}=await sandbox(t)
  await run(['init'])
  const {pid}=await run(['start'])
  const child=spawn(process.execPath,[helper,'console'],{env:{...process.env,OPENCOT_AGENT_HOME:home},windowsHide:true})
  const exit=once(child,'exit')
  t.after(()=>{if (child.exitCode===null) child.kill()})
  const lines=createInterface({input:child.stdout})
  async function link() {
    const reply=once(lines,'line')
    child.stdin.write('open\n')
    const url=new URL((await reply)[0])
    assert.equal(url.hostname,'127.0.0.1')
    assert.match(url.hash,/^#[a-f0-9]{64}$/)
    return url
  }
  const a=await link()
  const {session}=await post(a.origin,'login',a.hash.slice(1),200)
  const b=await link()
  assert.equal(b.origin,a.origin)
  await post(a.origin,'overview',session,200)
  await post(a.origin,'login',b.hash.slice(1),200)
  await post(a.origin,'overview',session,401)
  child.stdin.end()
  assert.equal((await exit)[0],0)
  await assert.rejects(fetch(a.origin))
  assert.equal((await run(['status'])).pid,pid)
})
