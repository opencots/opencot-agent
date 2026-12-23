// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import { join } from 'node:path'
import { readFile, writeFile } from 'node:fs/promises'
import { pathToFileURL } from 'node:url'
import { sandbox } from './fixture.mjs'
const root=process.env.TEST_AGENT_CLI?pathToFileURL(process.env.TEST_AGENT_CLI):new URL('../src/cli.mjs',import.meta.url)
const { Identity,loginAddress }=await import(new URL('cloud.mjs',root))
const { Models }=await import(new URL('models.mjs',root))
const { platformURL,checkKey,validateSource,load }=await import(new URL('profile.mjs',root))
const { selectModel }=await import(new URL('core.mjs',root))
const { credentials }=await import(new URL('windows.mjs',root))
const win=process.platform==='win32'
const token='oct_LOCAL_TEST_VALUE_NOT_A_CREDENTIAL'

test('P8: reject mixed credentials and model identity overrides before any request',async t=>{
  const base={model:'m',auth:'env',baseUrl:platformURL}
  checkKey(base,token)
  assert.throws(()=>checkKey(base,'third-party-key'))
  for(const baseUrl of [platformURL+'/other','https://other.invalid/v1','http://localhost:1234/v1']) {
    assert.throws(()=>checkKey({...base,baseUrl},token))
  }
  for (const bad of [{baseUrl:platformURL+'/foo'},{auth:'none'},{model:'opencot-account-foreign/x'},
    {baseUrl:'https://name@dev.opencot.ai/v1'},{baseUrl:'https://dev.opencot.ai./v1'},{baseUrl:'https://dev.opencot.ai:8443/v1'}]) {
    assert.throws(()=>validateSource({...base,...bad}))
  }
  const {run,init,calls}=await sandbox(t)
  await run(init)
  await run(['models','add','bad','--kind','token','--base-url',init[2],'--model','x'],{fail:true})
  await run(['models','add','bad','--kind','byok','--base-url',platformURL,'--model','x'],{fail:true})
  await run(['models','add','third','--base-url',init[2],'--model','x'])
  await run(['models','use','third'])
  await run(['start'],{key:token,fail:true})
  assert.equal(calls.length,0)
})

test('P8: upgrade old configs, add, persist, select, protect active profiles and remove BYOK',async t=>{
  const {home,run,init,calls}=await sandbox(t)
  await run(init)
  const file=join(home,'config.json')
  const old=JSON.parse(await readFile(file))
  delete old.catalog
  delete old.name
  await writeFile(file,JSON.stringify(old))
  const first=await run(['models','list'])
  assert.equal(first.active,'default')
  const key='private-test-key-550'
  const saved=await run(['models','add','studio','--model','second','--base-url',init[2],...(win?['--key-stdin']:[])],{input:win?key:''})
  assert.equal(saved.profiles.length,2)
  assert.equal(saved.active,'default')
  const manager=new Models(home)
  await assert.rejects(manager.command({action:'use',name:'studio',revision:first.revision}))
  await run(['models','use','studio'])
  await run(['models','remove','studio'],{fail:true})
  await run(['start'],{key:win?undefined:key})
  await run(['models','use','default'],{fail:true})
  await run(['chat','first prompt'])
  assert.equal(calls[0].auth,'Bearer '+key)
  assert.equal(calls[0].model,'second')
  assert.ok(!(await readFile(file,'utf8')).includes(key))
  assert.ok(!JSON.stringify(saved).includes(key))
  await run(['stop'])
  await run(['models','use','default'])
  assert.equal((await run(['models','remove','studio'])).profiles.length,1)
  await run(['start'])
  await run(['chat','second prompt'])
  assert.equal(calls.at(-1).model,'test-model')
})

test('P8: fixed platform tokens and explicit pre-dispatch fallback, including empty and unavailable wallets',async t=>{
  const {home,run,init}=await sandbox(t)
  await run(init)
  await run(['models','add','oct','--kind','token','--model','platform-model',...(win?['--key-stdin']:[])],{input:win?token:''})
  await run(['models','use','oct'])
  await run(['models','fallback','default'],{fail:true})
  await run(['models','fallback','default','--confirm'])
  const config=await load(home)
  assert.equal(config.baseUrl,platformURL)
  assert.ok(!(await readFile(join(home,'config.json'),'utf8')).includes(token))
  const core={config}
  for (const info of [null,{balance:{balance:'0.00000000'}},{models:['other']}]) {
    core.balance=async()=>{if (!info) throw new Error('offline');return info}
    assert.equal((await selectModel(core)).model,'test-model')
    assert.equal(core.lastSelection.fallback,true)
  }
  core.balance=async()=>({models:['platform-model'],balance:{balance:'1.00000000'}})
  assert.equal((await selectModel(core)).model,'platform-model')
  assert.equal(core.lastSelection.fallback,false)
  await run(['models','fallback','off'])
  await run(['start'],{key:win?undefined:token})
  assert.equal((await run(['status'])).source,'oct')
  await run(['stop'])
  await run(['models','use','default'])
  await run(['models','remove','oct'])
})

test('P8: native PKCE loopback, invalid state, isolated stores and cancellation', {skip:!win},async t=>{
  const {home,run,init}=await sandbox(t)
  const manager=new Models(home)
  t.after(()=>manager.close())
  assert.equal((await run(['account','status'])).signedIn,false)
  assert.equal((await run(['account','logout'])).signedIn,false)
  const {loginUrl,id}=await manager.account({action:'login'})
  const parsed=new URL(loginAddress(loginUrl))
  assert.equal(parsed.origin,'https://dev.opencot.ai')
  assert.equal(parsed.pathname,'/agent/authorize')
  assert.equal(parsed.search,'')
  parsed.search=parsed.hash.slice(1)
  assert.equal(parsed.searchParams.get('client_id'),'opencot-agent')
  assert.equal(parsed.searchParams.get('scope'),'openid profile offline_access')
  assert.throws(()=>loginAddress(loginUrl.replace('offline_access','other')))
  assert.equal(parsed.searchParams.get('code_challenge_method'),'S256')
  assert.ok(!parsed.searchParams.has('code_verifier'))
  assert.throws(()=>loginAddress(loginUrl.replace('dev.opencot.ai','fake.invalid')))
  assert.throws(()=>loginAddress(loginUrl.replace('opencot-agent','opencot-desktop')))
  assert.throws(()=>loginAddress(loginUrl+'&client_id=opencot-agent'))
  assert.throws(()=>loginAddress(loginUrl.replace('127.0.0.1','127.0.0.2')))
  assert.throws(()=>loginAddress(loginUrl.replace('S256','plain')))
  assert.equal(new URL(loginAddress(loginUrl.replace('dev.opencot.ai','opencot.ai'))).hostname,'opencot.ai')
  await assert.rejects(manager.account({action:'poll',id:'wrong'}))
  const req=await fetch(parsed.searchParams.get('redirect_uri')+'?state=wrong&code=invalid')
  assert.equal(req.status,400)
  assert.deepEqual(await manager.account({action:'poll',id}),{waiting:true})
  await manager.account({action:'cancel',id})
  const login=await manager.account({action:'login'})
  await manager.account({action:'cancel',id:login.id})
  const refused=await manager.account({action:'login'},54545)
  const args=new URLSearchParams(new URL(refused.loginUrl).hash.slice(1))
  const callback=new URL(args.get('redirect_uri'))
  callback.search=new URLSearchParams({iss:'https://id.opencot.ai/realms/opencot-dev',state:args.get('state'),error:'access_denied'})
  assert.equal((await fetch(callback,{redirect:'manual'})).status,400)
  callback.searchParams.set('iss','https://auth.opencot.ai/realms/opencot-dev')
  const reply=await fetch(callback,{redirect:'manual'})
  assert.equal(reply.status,303)
  assert.equal(reply.headers.get('location'),'http://127.0.0.1:54545/#account-return')
  assert.equal(reply.headers.get('referrer-policy'),'no-referrer')
  await new Promise(r=>setTimeout(r,300))
  assert.deepEqual(await manager.account({action:'poll',id:refused.id}),{signedIn:false,cancelled:true})
  await run(init)
  assert.equal((await run(['account','status'])).signedIn,false)
  await run(['account','status','--service'],{fail:true})
})

test('P8: account pinning, service isolation, revoked login and offline failover to real BYOK', {skip:!win},async t=>{
  const {home,run,init,calls}=await sandbox(t)
  const fake=async()=>({signedIn:true,offline:true,accountId:'fixtureA',displayName:'fixture',access:'private-access',refresh:'private-refresh',
    accountModels:['cloud-model'],accountBalance:{currency:'USD',balance:'1.00'},devices:[]})
  const identity=new Identity(home,false,fake)
  const account=await identity.command('status')
  assert.doesNotMatch(JSON.stringify(account),/private-/)
  assert.equal(account.offline,true)
  const manager=new Models(home,identity)
  await run(init)
  await assert.rejects(manager.command({action:'add',kind:'account',name:'id',model:'not-authorized'}))
  await manager.command({action:'add',kind:'account',name:'id',model:'cloud-model'})
  await manager.command({action:'use',name:'id'})
  const config=await load(home)
  assert.equal((await selectModel({config})).providerId,'opencot-account-fixtureA')
  assert.equal(credentials(config,{OPENCOT_AGENT_API_KEY:'unrelated'}).key,undefined)
  assert.doesNotMatch(await readFile(join(home,'config.json'),'utf8'),/private-/)
  await run(['start'])
  await run(['chat','requires account'],{fail:true})
  assert.equal(calls.length,0)
  await run(['stop'])
  await run(['models','fallback','default','--confirm'])
  await run(['start'])
  await run(['chat','explicit backup route'])
  assert.equal(calls.length,1)
  assert.equal(calls[0].model,'test-model')
  assert.equal((await run(['status'])).lastSelection.fallback,true)
})

test('P8: first profile persists a protected key and a snapshot excludes cloud login state',{skip:!win},async t=>{
  const {home,run,init,calls}=await sandbox(t)
  const key='first-model-secret-fixture'
  await run(['account','status'])
  const result=await run(['models','add','first','--kind','byok','--base-url',init[2],'--key-stdin','--model','first'],{input:key})
  assert.equal(result.active,'first')
  await run(['start'])
  await run(['chat','stored without init'])
  assert.equal(calls[0].auth,'Bearer '+key)
  assert.ok(!(await readFile(join(home,'runtime.sqlite'))).includes(Buffer.from(key)))
  const backup=await run(['backup','create'])
  assert.ok(!backup.files.some(s=>s.includes('agent-id')||s.includes('agent-service')))
  await run(['balance','--account'],{fail:true})
})

test('P8: account status, invalid input and token validation do not leak credentials to audit',async t=>{
  const {home,run,init}=await sandbox(t)
  const {openConsole}=await import(new URL('web.mjs',root))
  await run(init)
  const app=await openConsole(home)
  t.after(app.close)
  const {origin,hash}=new URL(app.url)
  let secret=hash.slice(1)
  const send=async(route,body,code=200)=>{
    const res=await fetch(origin+'/api/'+route,{method:'POST',headers:{Origin:origin,Authorization:'Bearer '+secret,
      'Content-Type':'application/json'},body:JSON.stringify(body)})
    assert.equal(res.status,code)
    return res.json()
  }
  secret=(await send('login',{})).session
  const list=await send('models',{action:'list'})
  const {revision}=list
  assert.equal(list.profiles[0].kind,'byok')
  await send('models',{action:'discover',key:'third-party-fixture'},400)
  await send('models',{action:'add',kind:'byok',baseUrl:init[2],model:'m',auth:'stored',name:'test',key:token,revision},400)
  await send('models',{action:'add',kind:'account',accountId:'spoof',name:'id',model:'m',revision},400)
  await send('cloud',{action:'status',issuer:'http://untrusted.invalid'},400)
  await send('models',{action:'wallet',before:'x&y',name:'default'},400)
  const audit=await send('audit',{})
  assert.ok(audit.events.some(e=>e.operation==='models.discover' && e.outcome==='failed'))
  assert.doesNotMatch(JSON.stringify(audit),/LOCAL_TEST_VALUE|third-party-fixture|untrusted\.invalid/)
})
