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
const source = cli ? pathToFileURL(cli) : new URL('../src/cli.mjs',import.meta.url)
const { openConsole } = await import(new URL('./web.mjs',source))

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
  await post('update',{action:'policy',target:'unsupported'},400)
  await post('update',{action:'policy',target:['manual']},400)
  await post('update',{action:'select',target:'../runtime'},400)
  await post('update',{action:'online-enable',url:'test'},400)
  await post('task',{action:'add',options:{telegram:'true'}},400)
  await post('power',{action:'install'},400)
  assert.equal((await post('overview')).config,null)
  await post('logout')
  await post('overview',{},401)
})

test('agent center reports direct and TURN counts, returning a phone URL only in local detail',async t=>{
  const {centerView}=await import(new URL('./agent-center.mjs',source))
  const {home}=await sandbox(t)
  const code='a'.repeat(25)+'4',url='https://agent.dev.opencot.ai/'+code
  const publicRemote={state:'connected',enabled:true,direct:1,relay:2,code,url,token:'private-secret'}
  const status={home,state:'ready',publicRemote}
  const read=action=>centerView({home,status,core:{},tasks:{},chatModels:{view:()=>({choices:[]})}},action)
  const summary=await read('summary')
  assert.equal(summary.direct,1)
  assert.equal(summary.relay,2)
  assert.equal(summary.remoteState,'connected')
  assert.equal(JSON.stringify(summary).includes(code),false)
  assert.doesNotMatch(JSON.stringify(summary),/private-secret|https:|oc-agent-/)
  const detail=await read('detail')
  assert.deepEqual(detail.remote,{state:'connected',enabled:true,direct:1,relay:2,code,url})
  assert.doesNotMatch(JSON.stringify(detail),/private-secret|oc-agent-/)
  for(const invalid of [url+'?secret',url+'#login','https://'+code+'.agent.dev.opencot.ai/']){
    publicRemote.url=invalid
    assert.equal((await read('detail')).remote.url,undefined)
  }
})

test('web: local agent center reads bounded summaries and manages one profile by stable ID', {timeout:60000},async t=>{
  const {request:agent}=await import('../src/ipc.mjs')
  const {run,home,init,calls}=await sandbox(t)
  await run([...init,'--auth','none'])
  const peer=await run(['instance','create','Blue 2','--confirm'])
  await run([...init,'--auth','none','--instance',peer.name])
  await run(['start'])
  const {post,login,ticket}=await client(t,home)
  await post('agent-center',{action:'list'},401,ticket)
  await login()
  const center=(action,profile,expected)=>post('agent-center',{action,profile},expected)
  const identity=async path=>(await agent(path,'workbench',{action:'catalog',options:{}})).assistantUid
  const uid=await identity(home)
  for(const action of ['summary','detail']){
    await assert.rejects(agent(home,'agent-center',{action,remote:true,channel:'paired',device:'a'.repeat(16)}))
  }
  await assert.rejects(agent(home,'agent-center',{action:'start'}))
  const {token}=JSON.parse(await readFile(join(home,'control.json'),'utf8'))
  const safe=view=>{
    const json=JSON.stringify(view)
    assert.equal(json.includes(token),false)
    assert.equal(json.includes(ticket),false)
    assert.doesNotMatch(json,/oc-agent-|private-center-note|https?:|"(?:(?:api)?key|token|baseUrl|home|sessions|credential|approvalUrl)"/i)
  }
  await post('notes',{action:'add',text:'private-center-note'})
  const list=await center('list')
  safe(list)
  assert.deepEqual(list.profiles.map(p=>p.profile).sort(),['default',peer.id].sort())
  assert.deepEqual(list.profiles.filter(p=>p.selected).map(p=>p.profile),['default'])
  assert.equal(list.profiles.find(p=>p.profile===peer.id).state,'stopped')
  const root=await center('detail','default')
  safe(root)
  assert.equal(root.agentUid,uid)
  assert.equal(root.state,'ready')
  assert.equal(root.model,'test-model')
  assert.equal(typeof root.memory.review,'boolean')
  assert.ok(Number.isInteger(root.memory.pages)&&Number.isInteger(root.memory.items))
  assert.ok(Array.isArray(root.experts))
  const registry=await readFile(join(home,'instances.json'))
  try{
    for(const profile of [undefined,['default'],peer.name,'../Blue 2','00000000-0000-4000-8000-000000000000']){
      await center('detail',profile,400)
      await center('start',profile,400)
    }
    await center('delete',peer.id,400)
    await center('start',peer.id)
    const detail=await center('detail',peer.id)
    safe(detail)
    assert.equal(detail.state,'ready')
    assert.equal(detail.agentUid,await identity(peer.home))
    assert.notEqual(detail.agentUid,uid)
    assert.notEqual(detail.pid,root.pid)
    const named=await client(t,peer.home)
    await named.login()
    const all=await named.post('agent-center',{action:'list'})
    assert.deepEqual(all.profiles.filter(p=>p.selected).map(p=>p.profile),[peer.id])
    assert.equal(all.profiles.find(p=>p.profile==='default').agentUid,uid)
    safe(all)
    await center('stop',peer.id)
    assert.equal((await center('detail',peer.id)).state,'stopped')
    assert.equal((await center('detail','default')).pid,root.pid)
    assert.deepEqual(await readFile(join(home,'instances.json')),registry)
    assert.match(JSON.stringify(await post('notes',{action:'list'})),/private-center-note/)
    assert.equal(calls.length,0)
  }finally{
    await run(['instance','stop',peer.name,'--confirm']).catch(()=>{})
  }
  await run(['instance','archive',peer.name,'--confirm'])
  assert.equal((await center('list')).profiles.some(p=>p.profile===peer.id),false)
  for(const action of ['detail','start','stop'])await center(action,peer.id,400)
  await post('logout')
  await center('list',undefined,401)
})

test('web: local owner reads and updates one runtime policy with network checks opt-in', {
  skip:process.platform!=='win32'||process.arch!=='x64',
},async t=>{
  const {supervise}=await import('../src/maintenance.mjs')
  const {request:agent}=await import('../src/ipc.mjs')
  const {generateKeyPairSync}=await import('node:crypto')
  const {home,run,init}=await sandbox(t)
  await run(init)
  const ready=Promise.withResolvers()
  const done=supervise(home,ready.resolve,undefined,{cache:join(home,'cache'),
    feed:{dir:join(home,'empty-feed'),key:generateKeyPairSync('ed25519').publicKey}})
  done.catch(ready.reject)
  await ready.promise
  try {
    const {post,login}=await client(t,home)
    await login()
    const before=(await post('policies')).update
    assert.equal(before.policy,'recommended')
    assert.equal(before.online,false)
    for(const target of ['manual','stable','pinned','recommended']){
      await post('update',{action:'policy',target})
      const u=(await post('policies')).update
      assert.equal(u.policy,target)
      assert.equal(u.online,false)
      assert.equal(u.auto,u.follow)
      assert.equal(u.policy,(await agent(home,'update',{action:'status'})).policy)
      if(target==='pinned')assert.equal(u.pinned,before.current)
    }
    await post('update',{action:'online-disable'})
    assert.equal((await post('policies')).update.online,false)
    await post('update',{action:'policy',target:'manual',args:{}},400)
  }finally{await agent(home,'stop');await done}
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
  await second.post('agent-center',{action:'list'},401)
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
  const busy=await post('agent-center',{action:'detail',profile:'default'})
  assert.ok(busy.active>0)
  await post('agent-center',{action:'stop',profile:'default'},400)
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
  assert.equal(JSON.stringify(await post('agent-center',{action:'list'})).includes(key),false)
  const detail=await post('agent-center',{action:'detail',profile:'default'})
  assert.equal(detail.auth,'local')
  assert.equal(JSON.stringify(detail).includes(key),false)
  assert.equal((await readFile(join(home,'config.json'),'utf8')).includes(key),false)
})
