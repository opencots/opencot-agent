// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import test from 'node:test'
import { readFile, copyFile } from 'node:fs/promises'
import { join } from 'node:path'
import { request } from 'node:https'
import { randomUUID } from 'node:crypto'
import { setTimeout as wait } from 'node:timers/promises'
import { sandbox } from './fixture.mjs'
import { openConsole, certificate } from './web-tls.mjs'

async function remote(t, home, allow=false, fleet=false) {
  const tls=certificate(t,home)
  if (!tls) return
  const ca=await readFile(tls.cert)
  const app=await openConsole(home,'0',{...tls,'allow-workspace':allow,'allow-fleet':fleet})
  t.after(app.close)
  const {origin,hash,protocol}=new URL(app.url)
  assert.equal(protocol,'https:')
  assert.equal(hash,'')
  function post(path,body={},code=200,cookie='',headers={},signal) {
    return new Promise((resolve,reject)=>{
      const req=request(origin+'/api/'+path,{ca,agent:false,signal,method:'POST',headers:{
        Origin:origin,Cookie:cookie,'Content-Type':'application/json',...headers,
      }},res=>{
        let text=''
        res.on('data',chunk=>{ text+=chunk })
        res.on('end',()=>{
          try {
            assert.equal(res.statusCode,code,path+' returned '+res.statusCode)
            assert.equal(res.headers['cache-control'],'no-store')
            assert.equal(res.headers['access-control-allow-origin'],undefined)
            const set=res.headers['set-cookie']?.[0]
            if (set) {
              assert.match(set,/^__Host-oca-\d+=/)
              assert.match(set,/Path=\/; Max-Age=\d+; HttpOnly; Secure; SameSite=Strict/)
            }
            resolve({ data:JSON.parse(text), cookie:set?.split(';')[0] })
          } catch(e) {reject(e)}
        })
      })
      req.on('error',reject)
      req.end(JSON.stringify(body))
    })
  }
  async function login(credential) {
    const {data,cookie}=await post('login',{credential})
    assert.deepEqual(data,{authenticated:true})
    assert.ok(cookie)
    return cookie
  }
  return {post,login}
}

test('web CLI: scoped grants, one-time display, expiration bounds, persistence and audit pagination',async t=>{
  const {run,init,home}=await sandbox(t)
  await run(init)
  const args=['web','grant','--name','tablet']
  for (const flags of [['--role','admin'],['--days','0'],['--days','91'],['--days','0.5'],['--listen','127.0.0.1']]) {
    await run([...args,...flags],{fail:true})
  }
  const {id,credential,expires,role}=await run(args)
  assert.equal(role,'viewer')
  assert.ok(expires>Date.now())
  assert.match(credential,/^oca_[a-f0-9]{16}\.[a-f0-9]{64}$/)
  const devices=await run(['web','devices'])
  assert.equal(devices.devices[0].id,id)
  assert.equal(devices.devices[0].credential,undefined)
  assert.equal(devices.devices[0].fingerprint,undefined)
  assert.equal((await run(['web','revoke',id])).revoked,true)
  await run(['web','revoke',id],{fail:true})
  const audit=await run(['web','audit','--limit','2'])
  assert.equal(audit.events.length,2)
  assert.equal(audit.events[0].outcome,'failed')
  assert.equal(audit.events[1].outcome,'success')
  const older=await run(['web','audit','--before',String(audit.events[1].seq)])
  assert.ok(older.events.every(x=>x.seq<audit.events[1].seq))
  assert.ok(older.events.some(x=>x.operation==='grant' && x.target===id))
  assert.equal((await readFile(join(home,'web-access.sqlite'))).includes(Buffer.from(credential.split('.')[1])),false)
})

test('HTTPS: fail closed on missing TLS, wildcard or mismatched host and private key in workspace',async t=>{
  const {run,init,home}=await sandbox(t)
  const tls=certificate(t,home)
  if (!tls) return
  await assert.rejects(openConsole(home,'0',tls),/Initialize/)
  await run(init)
  await run(['web','--listen','127.0.0.1'],{fail:true})
  await run(['web','--remote','--listen','127.0.0.1'],{fail:true})
  await assert.rejects(openConsole(home,'0',{...tls,listen:'0.0.0.0'}),/single interface/)
  await assert.rejects(openConsole(home,'0',{...tls,hostname:'other.invalid'}),/Certificate/)
  const key=join(home,'workspace','unsafe.key')
  await copyFile(tls.key,key)
  await assert.rejects(openConsole(home,'0',{...tls,key}),/workspace/)
})

test('HTTPS: enforce device roles on the server, hide sensitive fields and invalidate live sessions on revocation',async t=>{
  const {home,run,init}=await sandbox(t)
  await run(init)
  const client=await remote(t,home)
  if (!client) return
  const {post,login}=client
  const grant=role=>run(['web','grant','--name','unit-'+role,'--role',role])
  const viewer=await grant('viewer'), operator=await grant('operator'), admin=await grant('owner')
  await post('overview',{},401)
  await post('login',{credential:viewer.credential},403,'',{Origin:'https://other.invalid'})
  await post('login',{credential:viewer.credential},403,'',{Host:'localhost'})
  await post('login',{credential:viewer.credential},403,'',{'Sec-Fetch-Site':'cross-site'})
  await post('login',{credential:viewer.credential},415,'',{'Content-Type':'text/plain'})
  const a=await login(viewer.credential), b=await login(operator.credential), c=await login(admin.credential)
  await post('conversation',{action:'list'},403,c)
  await post('conversation',{action:'receipt',session:'main',requestId:randomUUID()},403,c)
  await post('notes',{action:'list'},403,c)
  for(const route of ['plugin','plan','fact','thread','fleet','library'])await post(route,{action:'list'},403,c)
  for(const cookie of [a,b,c])for(const action of ['support-index','support-show','support-search']){
    await post('library',{action},403,cookie)
  }
  await post('power',{action:'start'},200,c)
  await post('publicremote',{action:'enable'},403,c)
  await post('publicremote',{action:'prepare'},403,c)
  await post('publicremote',{action:'finish'},403,c)
  for(const action of ['devices','approve','revoke','reminders'])await post('publicremote',{action},403,c)
  for (const action of ['enable','disable','check','policy','select','online-enable','online-disable','local-apply','local-rollback']) {
    await post('update',{action},403,c)
  }
  assert.equal((await post('overview',{},200,c)).data.publicRemote,undefined)
  const prompt='confidential-unique-message'
  const {data:{id}}=await post('task',{action:'add',options:{message:prompt,every:'1h'}},200,c)
  for (const cookie of [a,b]) {
    const {data}=await post('overview',{},200,cookie)
    assert.equal(data.tasks[0].name,'#'+id)
    assert.equal(data.home,undefined)
    assert.doesNotMatch(JSON.stringify(data),/confidential-unique-message|test-model|baseUrl|workspace|providerId|revision/)
    for (const [route,body] of [['power',{action:'stop'}],['task',{action:'cancel',id}],['task',{action:'show',id}],
      ['task',{action:'add',options:{message:'x'}}],['task',{action:'history',id}],['memory',{}],['policies',{}],
      ['instance',{}],['audit',{}],['backup',{action:'create'}],['update',{action:'enable'}]]) {
      await post(route,body,403,cookie)
    }
  }
  for (const cookie of [a,b,c]) {
    for (const route of ['grant','revoke','devices','configure','ipc']) await post(route,{key:'never-log-this'},403,cookie)
    // Even a remote owner cannot enumerate or administer other local profiles.
    for (const action of ['list','detail','start','stop']) {
      await post('agent-center',{action,profile:'default'},403,cookie)
    }
  }
  await post('task',{action:'pause',id},403,a)
  await post('task',{action:'pause',id,role:'owner'},400,b)
  assert.deepEqual((await post('task',{action:'pause',id},200,b)).data,{id,state:'paused'})
  await post('task',{action:'resume',id},200,b)
  await post('task',{action:'run',id},200,b)
  assert.equal((await post('task',{action:'show',id},200,c)).data.message,prompt)
  await run(['web','revoke',operator.id])
  await post('overview',{},401,b)
  await post('login',{credential:operator.credential},401)
  await post('logout',{},200,a)
  await post('overview',{},401,a)
  const log=(await post('audit',{limit:150},200,c)).data
  assert.ok(log.events.some(x=>x.actor===operator.id&&x.operation==='task.pause'&&x.outcome==='success'&&x.target===id))
  assert.ok(log.events.some(x=>x.actor===viewer.id&&x.operation==='task.pause'&&x.status===403))
  assert.ok(log.events.some(x=>x.operation==='login'&&x.status===401))
  assert.ok(log.events.some(x=>x.operation==='revoke'&&x.target===operator.id))
  assert.doesNotMatch(JSON.stringify(log),/never-log-this|confidential-unique-message|oca_|__Host-/)
  for(const key of [viewer,operator,admin]) assert.equal(JSON.stringify(log).includes(key.credential.split('.')[1]),false)
})

test('HTTPS: failed login throttling, session expiration and expired device credentials',async t=>{
  const {home,run,init}=await sandbox(t)
  await run(init)
  const client=await remote(t,home)
  if (!client) return
  const {post,login}=client
  const {credential}=await run(['web','grant','--name','limited','--days','1'])
  let now=Date.now()
  t.mock.method(Date,'now',()=>now)
  for(let i=0;i<6;i++) await post('login',{credential:'incorrect'},401)
  await post('login',{credential},429)
  now+=61000
  const cookie=await login(credential)
  await post('overview',{},200,cookie)
  now+=8*3600000+1
  await post('overview',{},401,cookie)
  const second=await login(credential)
  now+=86400000
  await post('overview',{},401,second)
  await post('login',{credential},401)
})

test('HTTPS: fleet owner can review and pause with explicit access, without local administration',async t=>{
  const {home,run,init}=await sandbox(t)
  await run(init)
  await run(['start'])
  const client=await remote(t,home,false,true)
  if(!client)return
  const grant=async role=>client.login((await run(['web','grant','--name','remote-'+role,'--role',role])).credential)
  const owner=await grant('owner')
  await client.post('agent-center',{action:'list'},403,owner)
  const send=(action,code,id,cookie=owner)=>client.post('fleet',{action,id,options:{confirm:true}},code,cookie)
  await send('list',403,undefined,await grant('operator'))
  for(const action of ['grant','run','import','enable','join','material','result'])await send(action,403)
  const fleet=(action,options,id)=>run(['fleet',action,...id?[id]:[],'--confirm'],{input:JSON.stringify(options)})
  const {id}=await fleet('grant',{kind:'pc',days:1,name:'Test PC',skills:['weekly']})
  const {hash}=await fleet('save',{spec:{id:'weekly',name:'Weekly',kind:'transfer',goal:'collect'}})
  await fleet('enable',{local:false,hash,target:id},'weekly')
  const {ids:[job]}=await fleet('run',{hash,skill:'weekly'})
  const {data}=await send('list',200)
  assert.equal(data.remote,true)
  assert.equal(data.jobs[0].id,job)
  assert.doesNotMatch(JSON.stringify(data),/credential|workspace|secret|lease|examples/)
  await send('pause',200,job)
  assert.equal((await send('show',200,job)).data.state,'paused')
  const {events}=await run(['web','audit'])
  assert.ok(events.some(e=>e.operation==='fleet.pause'&&e.target===job&&e.outcome==='success'))
})

test('HTTPS: restoring an old snapshot never undoes revocation or audit events',async t=>{
  const {home,run,init}=await sandbox(t)
  await run(init)
  const client=await remote(t,home)
  if (!client) return
  const device=await run(['web','grant','--name','before-snapshot'])
  const snapshot=await run(['backup','create'])
  assert.equal(snapshot.files.includes('web-access.sqlite'),false)
  const cookie=await client.login(device.credential)
  await run(['web','revoke',device.id])
  await run(['backup','restore',snapshot.id,'--confirm'])
  await client.post('overview',{},401,cookie)
  await client.post('login',{credential:device.credential},401)
  const {events}=await run(['web','audit'])
  assert.ok(events.some(x=>x.operation==='revoke' && x.target===device.id && x.outcome==='success'))
})

test('HTTPS: a local profile change invalidates the running listener, even after switching back',async t=>{
  const {home,run,init}=await sandbox(t)
  await run(init)
  const client=await remote(t,home)
  if (!client) return
  const device=await run(['web','grant','--name','owner-laptop','--role','owner'])
  const cookie=await client.login(device.credential)
  await run(['init','--force','--model','different'])
  await client.post('overview',{},401,cookie)
  await run([...init,'--force'])
  await client.post('login',{credential:device.credential},401)
})

test('desktop: explicit workspace access, same CLI state, owner checks and redacted audit',async t=>{
  const {home,run,init}=await sandbox(t)
  await run(init)
  const client=await remote(t,home,true)
  if (!client) return
  const {post,login}=client
  await run(['start'])
  const grant=role=>run(['web','grant','--name','device','--role',role])
  const admin=await grant('owner')
  const session='shared', prompt='never-log-this'
  for (const role of ['viewer','operator']) {
    const cookie=await login((await grant(role)).credential)
    await post('conversation',{action:'list'},403,cookie)
    await post('conversation',{action:'history',session},403,cookie)
    await post('conversation',{action:'send',session,prompt},403,cookie)
    await post('notes',{action:'add',text:prompt},403,cookie)
    await post('notes',{action:'list'},403,cookie)
  }
  const cookie=await login(admin.credential)
  await post('agent-center',{action:'detail',profile:'default'},403,cookie)
  for (const action of ['login','status','logout','revoke','bind','poll','cancel','wallet']) await post('cloud',{action},403,cookie)
  for (const action of ['list','add','wallet','use','remove','fallback','discover']) await post('models',{action},403,cookie)
  const use=async (action,body={},code=200)=>(await post('conversation',{action,...body},code,cookie)).data
  assert.equal((await post('overview',{},200,cookie)).data.access.workspace,true)
  await use('history',{session:'probe-1'},400)
  await use('history',{session:'../task'},400)
  await use('send',{session,prompt,method:'stop'},400)
  await use('send',{session,prompt:'切换到 sol'},400)
  await use('send',{session,prompt:'/model',remote:false},400)
  assert.equal((await use('history',{session})).chatModel,undefined)
  await post('notes',{action:'list',telegram:true},400,cookie)
  await post('notes',{action:'forget'},403,cookie)
  assert.deepEqual((await use('history',{session})).messages,[])
  await run(['chat','--session',session,'cli-prompt'])
  assert.ok((await use('list')).sessions.some(s=>s.name===session))
  const {reply}=await use('send',{session,prompt})
  const {messages}=await use('history',{session})
  assert.deepEqual(messages.map(m=>[m.role,m.text]),[['user','cli-prompt'],['assistant',reply],['user',prompt],['assistant',reply]])
  assert.ok(messages.every(m=>Object.keys(m).sort().join()==='at,role,text'))
  await post('notes',{action:'add',text:prompt},200,cookie)
  const {data:{items}}=await post('notes',{action:'list'},200,cookie)
  assert.deepEqual(items,[{content:prompt}])
  assert.equal((await run(['memory','list'])).items.length,1)
  await run(['stop'])
  await run(['start'])
  assert.deepEqual((await use('history',{session})).messages,messages)
  await run(['web','revoke',admin.id])
  await use('history',{session},401)
  const {events}=await run(['web','audit'])
  assert.ok(events.some(e=>e.operation==='conversation.send' && e.outcome==='success'))
  assert.doesNotMatch(JSON.stringify(events),/never-log-this|cli-prompt|本地回答/)
})

test('HTTPS: a lost send response can rejoin the same live turn by device and request ID',{timeout:30000},async t=>{
  const started=Promise.withResolvers(),finish=Promise.withResolvers()
  t.after(finish.resolve)
  const x=await sandbox(t,()=> (async function*(){
    yield {role:'assistant',content:'原运行的第一段'}
    started.resolve()
    await finish.promise
    yield {content:'和最终回复'}
  })())
  await x.run(x.init)
  await x.run(['start'])
  const client=await remote(t,x.home,true)
  if(!client)return
  const grant=async(role,name)=>client.login((await x.run(['web','grant','--name',name,'--role',role])).credential)
  const owner=await grant('owner','phone'),other=await grant('owner','laptop'),operator=await grant('operator','operator')
  const ids={session:'rejoin',requestId:randomUUID()}
  const prompt='mobile test'
  const post=(action,body={},code=200,cookie=owner)=>client.post('conversation',{action,...ids,...body},code,cookie).then(x=>x.data)
  const connection=new AbortController()
  const original=client.post('conversation',{action:'send',...ids,prompt},200,owner,{},connection.signal)
  const sent=original.catch(error=>{assert.equal(error.code,'ABORT_ERR')})
  await started.promise
  connection.abort()
  await sent
  assert.deepEqual(await post('send',{prompt}),{accepted:true})
  await post('send',{prompt:'different prompt'},400)
  await post('receipt',{},403,operator)
  await post('cancel',{},403)
  assert.deepEqual(await post('receipt',{},200,other),{state:'missing'})
  assert.equal((await post('receipt',{session:'different'})).state,'unknown')
  let receipt
  for(let i=0;i<45;i++){
    receipt=await post('receipt')
    if(receipt.progress?.text)break
    await wait(100)
  }
  assert.equal(receipt.state,'accepted')
  assert.equal(receipt.progress.text,'原运行的第一段')
  assert.equal(x.calls.length,1)
  finish.resolve()
  for(let i=0;i<45;i++){
    receipt=await post('receipt')
    if(receipt.state==='done')break
    await wait(100)
  }
  assert.deepEqual(receipt,{state:'done'})
  const {messages}=await post('history',{requestId:undefined})
  assert.deepEqual(messages.map(m=>m.text),[prompt,'原运行的第一段和最终回复'])
  await x.run(['stop'])
  await x.run(['start'])
  assert.deepEqual(await post('send',{prompt}),{accepted:true})
  assert.deepEqual(await post('receipt'),{state:'done'})
  assert.equal(x.calls.length,1)
  await post('history',{},400,other)
  await x.run(['chat','--session',ids.session,'later CLI turn'])
  assert.equal(x.calls.length,2)
  await x.run(['thread','rotate','--session',ids.session])
  const callsBeforeRestore=x.calls.length
  const restored=await post('history')
  assert.deepEqual(restored.messages,messages)
  assert.equal(x.calls.length,callsBeforeRestore)
})
