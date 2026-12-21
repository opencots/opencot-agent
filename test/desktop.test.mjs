// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { stripTypeScriptTypes } from 'node:module'
import { once } from 'node:events'
import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline'
import { join } from 'node:path'
import { homedir } from 'node:os'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { sandbox } from './fixture.mjs'

const cli=process.env.TEST_AGENT_CLI||fileURLToPath(new URL('../src/cli.mjs',import.meta.url))
const source=await readFile(new URL('../desktop/agent-profile.ts',pathToFileURL(cli)),'utf8')
const {parseProfile,localAddress}=await import('data:text/javascript,'+encodeURIComponent(stripTypeScriptTypes(source)))

test('desktop preferences: HTTPS only, no embedded credentials, executable override or shared profile',()=>{
  const root=join(homedir(),'sample-desktop')
  const profile=(mode,fields)=>parseProfile({mode,...fields},root)
  assert.deepEqual(profile('standalone',{token:'secret'}),{mode:'standalone'})
  const home=join(homedir(),'sample-agent')
  assert.deepEqual(profile('local',{home,cli:'invalid',credential:'secret'}),{mode:'local',home})
  for (const path of [root,join(root,'data'),'relative']) assert.throws(()=>profile('local',{home:path}))
  for (const origin of ['https://user:pw@host','http://host','file:///x','https://a/b','https://a?key=1',
    'https://a/#key','https://a\\@host','https://a:98765','javascript:alert(1)']) {
    assert.throws(()=>profile('remote',{origin}))
  }
  assert.deepEqual(profile('remote',{origin:'https://SERVER.example:8443/',credential:'secret'}),
    {mode:'remote',origin:'https://server.example:8443'})
  assert.throws(()=>profile('unknown',{}))
  assert.throws(()=>localAddress(JSON.stringify({url:'http://localhost:1234/#'+'a'.repeat(64)})))
})

test('desktop pipe: ephemeral gateway on EOF, one worker and independent sessions', {timeout:45000},async t=>{
  const {home,init,run,blocked,release}=await sandbox(t)
  await run(init)
  const {kernelPid}=await run(['start'])
  for(const flags of [['--desktop','--remote'],['--desktop','--port','8080'],['--allow-workspace']]) {
    await run(['web',...flags],{fail:true})
  }
  const child=spawn(process.execPath,[cli,'web','--desktop','--json','--home',home],{windowsHide:true})
  t.after(()=>child.kill())
  const [line]=await once(createInterface({input:child.stdout}),'line')
  const {origin,hash}=new URL(localAddress(line))
  assert.equal((await fetch(origin)).headers.get('x-opencot-console'),'1')
  let bearer=hash.slice(1)
  async function call(route,body={},code=200) {
    const response=await fetch(origin+'/api/'+route,{method:'POST',body:JSON.stringify(body),
      headers:{Origin:origin,Authorization:'Bearer '+bearer,'Content-Type':'application/json'}})
    assert.equal(response.status,code)
    return response.json()
  }
  bearer=(await call('login')).session
  const turn=call('conversation',{action:'send',session:'main',prompt:'hold-this-turn'})
  try {
    await blocked.promise
    await call('conversation',{action:'send',session:'main',prompt:'duplicate'},400)
    assert.equal((await call('conversation',{action:'history',session:'main'})).busy,true)
    await call('task',{action:'add',options:{every:'2h',message:'still available'}})
    const other=await call('conversation',{action:'send',session:'other',prompt:'fast-two'})
    assert.equal(other.reply,'beta')
  } finally {release.resolve()}
  assert.ok((await turn).reply)
  const exit=once(child,'exit')
  child.stdin.end()
  assert.equal((await exit)[0],0)
  await assert.rejects(fetch(origin))
  assert.equal((await run(['status'])).kernelPid,kernelPid)
})
