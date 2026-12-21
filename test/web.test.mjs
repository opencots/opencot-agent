// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { request } from 'node:http'
import { setTimeout as wait } from 'node:timers/promises'
import { sandbox } from './fixture.mjs'

const cli = process.env.TEST_AGENT_CLI
const { openConsole } = await import(new URL('./web.mjs', cli ? pathToFileURL(cli) : new URL('../src/cli.mjs',import.meta.url)))

async function client(t, home) {
  const app = await openConsole(home)
  t.after(app.close)
  const { origin, hash, hostname } = new URL(app.url)
  assert.equal(hostname, '127.0.0.1')
  assert.match(hash, /^#[a-f0-9]{64}$/)
  const ticket = hash.slice(1)
  let session
  async function post(path, body = {}, expected = 200, bearer = session, headers = {}) {
    const r = await fetch(origin+'/api/'+path, {method:'POST', headers: {
      'Content-Type':'application/json', Origin:origin, Authorization:'Bearer '+bearer, ...headers,
    },body: JSON.stringify(body) })
    assert.equal(r.headers.get('cache-control'),'no-store')
    assert.equal(r.headers.has('access-control-allow-origin'),false)
    const result = await r.json()
    assert.equal(r.status,expected,path+' returned '+r.status+' '+(result.error ?? ''))
    return result
  }
  async function login() {
    const data = await post('login',{},200,ticket)
    assert.match(data.session,/^[0-9a-f]{64}$/)
    assert.notEqual(data.session,ticket)
    session = data.session
  }
  return { post, login, ticket, origin }
}

test('web: one-use login, same-origin session, explicit operations, logout', async t=>{
  const {home,run} = await sandbox(t)
  assert.match(await run(['web','--port','65536'],{fail:true}),/65535/)
  const {origin,post,login,ticket} = await client(t,home)
  const index = await fetch(origin)
  assert.match(index.headers.get('content-security-policy'),/frame-ancestors 'none'/)
  assert.equal((await index.text()).includes(ticket),false)
  for (const path of ['/config.json','/api/overview','/src/web.mjs','/?secret=123']) {
    assert.equal((await fetch(origin+path)).status,404)
  }
  const status = await new Promise((resolve,reject)=>{
    request(origin,{headers:{Host:'unexpected.invalid'}},res=>{res.resume();resolve(res.statusCode)}).on('error',reject).end()
  })
  assert.equal(status,403)
  await post('overview',{},401,ticket)
  await post('login',{},403,ticket,{Origin:'https://example.org'})
  await post('login',{},403,ticket,{'Sec-Fetch-Site':'cross-site'})
  await post('login',{},415,ticket,{'Content-Type':'text/plain'})
  await post('login',{},401,'0'.repeat(64))
  await login()
  await post('login',{},401,ticket)
  await post('overview',{},401,ticket)
  await post('overview',{value:'x'.repeat(80000)},413)
  for (const route of ['chat','ipc','telegram','shell']) await post(route,{},404)
  await post('backup',{action:'restore'},400)
  await post('update',{action:'apply'},400)
  await post('task',{action:'add',options:{telegram:'true'}},400)
  await post('power',{action:'install'},400)
  assert.equal((await post('overview')).config,null)
  await post('logout')
  await post('overview',{},401)
})

test('web: tickets and sessions expire separately',async t=>{
  const {home} = await sandbox(t)
  const now=Date.now()
  let time=now
  t.mock.method(Date,'now',()=>time)
  const first=await client(t,home)
  time+=600001
  await first.post('login',{},401,first.ticket)
  const second=await client(t,home)
  await second.login()
  time+=8*3600000
  await second.post('overview',{},401)
})

test('web: guarded config changes, monitoring, busy edits, task history and backups', async t=>{
  const {home,init,blocked,release,run} = await sandbox(t)
  const {login,post} = await client(t, home)
  await login()
  const config = {baseUrl:init[2], model:'test-model',auth:'none',revision:null}
  await post('configure',{...config,baseUrl:'http://remote.invalid/v1'},400)
  await post('configure',{...config,workspace:'../outside'},400)
  await post('configure',{...config,key:'not-accepted'},400)
  await post('configure',config)
  await post('configure',config,409)
  const saved = (await post('overview')).config
  await post('configure',{...config,model:'test-model-2',revision:saved.revision})
  await post('configure',{...config,revision:saved.revision},409)
  await post('power',{action:'start'})
  const live=await post('overview')
  assert.equal(live.instance.state,'ready')
  assert.ok(live.now.workerRss>0)
  assert.ok(Number.isFinite(live.now.pingMs))
  const control=JSON.parse(await readFile(join(home,'control.json'),'utf8'))
  assert.equal(JSON.stringify(live).includes(control.token),false)
  await post('configure',{...config,revision:live.config.revision},409)
  await post('memory',{clock:'04:20',zone:'UTC'})
  assert.equal((await post('overview')).instance.memory.clock,'04:20')
  const options = {name:'日报',every:'1h'}
  const {id} = await post('task',{action:'add',options,prompt:'hold-this-turn'})
  const task = action=>post('task',{id,action})
  const original = await task('show')
  const change = {action:'edit',id,revision:original.revision,options:{name:'新计划',cron:'0 9 * * *',message:'提醒'}}
  await task('run')
  await Promise.race([blocked.promise,wait(10000,undefined,{ref:false}).then(()=>assert.fail('Task did not run'))])
  await post('power',{action:'stop'},409)
  await post('task',change,400)
  release.resolve()
  for(let i=0;i<60 && (await task('history')).runs[0].state!=='completed';i++) await wait(150)
  const before=await task('history')
  assert.equal(before.runs[0].state,'completed')
  await task('pause')
  const edited=await post('task',change)
  assert.equal(edited.state,'paused')
  assert.equal(edited.name,'新计划')
  assert.deepEqual(await task('history'),before)
  await post('task',change,400)
  await task('resume')
  assert.equal((await post('overview')).tasks[0].id,id)
  const backup=await post('backup',{action:'create'})
  assert.equal((await post('policies')).backups[0].id,backup.id)
  assert.equal((await post('verify',{id:backup.id})).verified,backup.id)
  await post('verify',{id:'../outside'},400)
  await post('power',{action:'stop'})
  assert.equal((await post('overview')).instance.state,'stopped')
  await post('power',{action:'start'})
  assert.equal((await task('show')).message,'提醒')
  assert.equal((await task('cancel')).state,'cancelled')
  await post('power',{action:'stop'})
  await run(['telegram','bind','--owner','987654321','--bot','876543210'])
  const bound = await post('overview')
  assert.equal(bound.config.bound,true)
  assert.doesNotMatch(JSON.stringify(bound),/987654321|876543210/)
  await post('configure',{...config,revision:bound.config.revision},400)
})

test('web: Windows credentials are write-only and available to a new instance', {skip:process.platform!=='win32'},async t=>{
  const {home,init,calls,run}=await sandbox(t)
  const {login,post}=await client(t,home)
  await login()
  const key='fixture-secret-value'
  const result=await post('configure',{baseUrl:init[2],model:init[4],revision:null,auth:'stored',key})
  assert.equal(JSON.stringify(result).includes(key),false)
  await post('power',{action:'start'})
  await run(['chat','test stored credential'])
  assert.equal(calls[0].auth,'Bearer '+key)
  assert.equal(JSON.stringify(await post('overview')).includes(key),false)
  assert.equal((await readFile(join(home,'config.json'),'utf8')).includes(key),false)
})
