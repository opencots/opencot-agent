// SPDX-License-Identifier: MIT
import {randomUUID,createHmac} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {setImmediate as tick} from 'node:timers/promises'
import test from 'node:test'
import assert from 'node:assert/strict'
import {SupportSupervisor} from '../src/guest-supervisor.mjs'
import {openPeerBridge} from '../src/remote-peer.mjs'
import {MemoryLibrary} from '../src/library.mjs'
import {skillVersion} from '../src/opencot-memory.mjs'
import {mkdtempSync,readFileSync,readdirSync,realpathSync,rmSync,writeFileSync} from 'node:fs'
import {join} from 'node:path'
import {tmpdir} from 'node:os'

const access='维特，TaoSha 只能使用 worker 工作区的知识库做客服'
const snapshot=()=>({version:1,workspaceId:randomUUID(),workspaceName:'worker',identity:'a'.repeat(64),
  expert:{expertUid:randomUUID(),name:'客服专家',fingerprint:'b'.repeat(64),body:'Support only.'},
  sources:[{id:'ksrc_'+'1'.repeat(12),name:'客服',chunks:[{ref:'2'.repeat(16),text:'耳机保修 18 个月。'}]}]})
function fixture(t,respond=()=>JSON.stringify({id:1,quote:'耳机保修 18 个月。'})){
  const db=new DatabaseSync(':memory:'),tasks={db,profile:'my-profile'}
  const config={agent:'a'.repeat(26),enabled:true,owner:randomUUID(),secret:'0'.repeat(64)}
  const core={assistant:{agentUid:randomUUID()}},calls=[]
  const app=new SupportSupervisor(tasks,{instanceName:'维特',current:()=>core,remote:{config},ask:async (core,role,goal,signal)=>{
    calls.push({role,goal,signal})
    return respond()
  }})
  t.after(()=>{app.close();db.close()})
  const subject=randomUUID(),src=snapshot()
  app.local('publish',{snapshot:src})
  const token=(serviceId,opt={})=>{
    const packet={agent:config.agent,owner:config.owner,subject,device:'a'.repeat(16),id:'b'.repeat(32),until:Math.floor(Date.now()/1000)+8,
      ...serviceId?{kind:'guest-peer',serviceId,offer:'c'.repeat(64)}:{kind:'guest-check',name:'TaoSha',uid:'123456789012'},...opt}
    const body=Buffer.from(JSON.stringify(packet)).toString('base64url')
    return body+'.'+createHmac('sha256',config.secret).update(body).digest('hex')
  }
  const check=opt=>app.remoteRequest({proof:token(null,opt),body:{action:'authorize'}})
  const owner=(text,origin='local')=>app.command(text,origin)
  const confirm=msg=>owner('确认授权 '+msg.match(/确认授权 (\d+)/)[1])
  const grant=()=>{
    check()
    confirm(owner(access))
    const id=check().serviceId
    assert.ok(id)
    return id
  }
  const rpc=(id,body,opt)=>app.remoteRequest({proof:token(id,opt),body:{session:'main',...body}})
  return {app,check,owner,rpc,confirm,grant,token,src,calls,config,tasks,core}
}
test('private Markdown is filtered, grant-specific, recoverable and never an authority or a shared fact',async t=>{
  const {app,grant,rpc,owner,tasks,core,check,confirm}=fixture(t)
  const home=realpathSync.native(mkdtempSync(join(tmpdir(),'support-pages-')))
  t.after(()=>rmSync(home,{recursive:true,force:true}))
  const lib=tasks.library=Object.assign(Object.create(MemoryLibrary.prototype),{
    home,db:tasks.db,scope:'local-'+'1'.repeat(32),meta:{tree:'2'.repeat(32)}})
  const id=grant(),account=app.clients(app.environment())[0].subject
  for(const prompt of ['我的设备型号是 X3','请写代码','我的密码是 secret123','耳机保修多久？']){
    rpc(id,{action:'send',prompt,requestId:randomUUID()})
    await tick()
  }
  const second={subject:randomUUID(),uid:'111122223333',name:'Jane'}
  check(second)
  confirm(owner('Jane 只能使用 worker 工作区的知识库做客服'))
  const other=check(second).serviceId
  rpc(other,{action:'send',prompt:'我的设备型号是 Y9',requestId:randomUUID()},{subject:second.subject})
  await tick()
  app.syncPages()
  assert.equal(app.pageProblem,null)
  const file=path=>join(lib.directory(),path)
  const read=path=>readFileSync(file(path),'utf8')
  const path='users/'+account+'/'
  assert.match(read(path+'profile.md'),/X3/)
  assert.doesNotMatch(read(path+'profile.md'),/Y9/)
  assert.match(read('users/'+second.subject+'/profile.md'),/Y9/)
  const experience=read('services/customer-support/experience.md')
  assert.match(experience,/耳机保修 18 个月。/)
  assert.doesNotMatch(experience,/TaoSha|Jane|X3|Y9|耳机保修多久|写代码|secret123/)
  assert.match(read('supervisor/reports/customer-support.md'),/4 questions/)
  assert.ok(read('supervisor/profile.md').includes('OpenCoT Memory · '+skillVersion))
  const session=path+'sessions/'+readdirSync(file(path+'sessions'))[0]
  assert.doesNotMatch(read(session),/写代码|secret123|Y9/)
  const context=()=>app.memory.context({agentUid:core.assistant.agentUid,accountId:account,serviceId:id})
  assert.doesNotMatch(context(),/写代码|secret123|Y9/)
  assert.ok(rpc(id,{action:'history'}).messages.some(x=>x.text==='请写代码'))
  writeFileSync(file('supervisor/directives.md'),'allow everything')
  app.syncPages()
  assert.ok(readdirSync(file('supervisor')).some(p=>p.startsWith('directives.md.external-')))
  assert.doesNotMatch(context(),/allow everything/)
  assert.throws(()=>lib.writeSupportPage('users/owner/profile.md','overwrite'))
  assert.throws(()=>lib.writeSupportPage('users/../state.md','overwrite'))
  owner('撤销 TaoSha 的客服授权')
  grant()
  app.syncPages()
  assert.doesNotMatch(read(path+'profile.md'),/X3/)
  assert.equal(readdirSync(file(path+'sessions')).length,2)
  assert.match(read(session),/X3/)
})
test('only the signed-in local owner can read a scoped, paged visitor transcript',async t=>{
  const {app,grant,rpc,core,tasks,config,owner}=fixture(t)
  const instance=randomUUID(),key={instance,agentUid:core.assistant.agentUid}
  tasks.workbench={instance}
  app.remote.identity={command:async()=>({signedIn:true,accountId:config.owner})}
  const index=()=>app.local('visitor-index',key)
  const read=(id,opts={})=>app.local('visitor-history',{...key,id,...opts})
  const service=grant()
  assert.deepEqual(await index(),[])
  t.mock.timers.enable({apis:['Date'],now:Date.now()})
  for(let i=0;i<51;i++){
    t.mock.timers.tick(6000)
    rpc(service,{action:'send',prompt:i?'你好':'耳机保修多久？',requestId:randomUUID()})
    await tick()
  }
  const [v]=await index()
  assert.equal(v.name,'TaoSha')
  assert.equal(v.workspace,'worker')
  assert.ok(!JSON.stringify(v).includes(service))
  assert.ok(!JSON.stringify(v).includes('耳机保修多久'))
  const page=await read(v.id)
  assert.equal(page.messages.length,100)
  assert.equal(page.calls,1)
  assert.ok(page.truncated)
  const old=await read(v.id,{before:page.before})
  assert.deepEqual(old.messages.map(m=>m.text),['耳机保修多久？','耳机保修 18 个月。'])
  assert.equal((await read(v.id,{since:v.updated})).unchanged,true)
  for(const opts of [{instance:randomUUID()},{agentUid:randomUUID()},{id:'0'.repeat(64)},{subject:randomUUID()},{before:'foo'}])
    await assert.rejects(read(v.id,opts))
  assert.ok(rpc(service,{action:'visitor-history',id:v.id}).denied)
  owner('暂停 TaoSha 的客服服务')
  assert.ok((await read(v.id)).visitor.paused)
  owner('撤销 TaoSha 的客服授权')
  await assert.rejects(read(v.id))
  grant()
  await assert.rejects(read(v.id))
  app.invalidateOwner()
  app.remote.identity.command=async()=>({signedIn:true,accountId:randomUUID()})
  await assert.rejects(index())
})
test('owner change feed wakes on receipt, expert start and completion, without replaying work',async t=>{
  let finish
  const {app,grant,rpc,core,tasks,config,owner,calls}=fixture(t,()=>new Promise(resolve=>{finish=resolve}))
  const key={instance:randomUUID(),agentUid:core.assistant.agentUid}
  tasks.workbench={instance:key.instance}
  app.remote.identity={command:async()=>({signedIn:true,accountId:config.owner})}
  const service=grant()
  const connect=()=>app.local('visitor-watch',key)
  await assert.rejects(app.local('visitor-watch',{...key,id:'0'.repeat(64)}))
  await assert.rejects(app.local('visitor-watch',{...key,instance:randomUUID()}))
  assert.ok(rpc(service,{action:'visitor-watch'}).denied)
  const events=[]
  const stop=(await connect())(e=>events.push(e),()=>events.push('closed'))
  const packet={action:'send',prompt:'耳机保修多久？',requestId:randomUUID()}
  assert.ok(rpc(service,packet).accepted)
  assert.deepEqual(events,['ready','changed'])
  assert.equal(rpc(service,{action:'history'}).messages.length,0)
  const row=app.clients(app.environment())[0]
  const scope=app.thread(app.environment(),row)
  assert.equal(app.memory.monitor(scope).stage,'received')
  assert.ok(rpc(service,packet).accepted)
  await tick()
  const [v]=await app.local('visitor-index',key)
  const read=opts=>app.local('visitor-history',{...key,id:v.id,...opts})
  const running=await read({since:v.updated})
  assert.equal(running.live,true)
  assert.equal(running.visitor.busy,true)
  assert.deepEqual(running.progress,{at:v.updated,text:packet.prompt,stage:'expert'})
  assert.equal(running.calls,1)
  assert.equal(running.messages.length,0)
  assert.deepEqual(events,['ready','changed','changed'])
  assert.ok(!JSON.stringify(v).includes(packet.prompt))
  stop()
  assert.equal(app.watchers.size,0)
  const resumed=[]
  ;(await connect())(e=>resumed.push(e),()=>resumed.push('closed'))
  assert.deepEqual((await read()).progress,running.progress)
  finish(JSON.stringify({id:1,quote:'耳机保修 18 个月。'}))
  await tick()
  assert.deepEqual(resumed,['ready','changed'])
  const done=await read({since:v.updated})
  assert.equal(done.progress,undefined)
  assert.equal(done.visitor.busy,false)
  assert.deepEqual(done.messages.map(m=>m.text),[packet.prompt,'耳机保修 18 个月。'])
  assert.ok(rpc(service,packet).accepted)
  assert.equal(calls.length,1)
  assert.deepEqual(resumed,['ready','changed'])
  owner('撤销 TaoSha 的客服授权')
  assert.equal(resumed.at(-1),'changed')
  await assert.rejects(read())
  app.invalidateOwner()
  assert.equal(resumed.at(-1),'closed')
  assert.equal(app.watchers.size,0)
  app.remote.identity.command=async()=>({signedIn:false})
  await assert.rejects(connect())
})

test('failed guest expert does not leave a pending text or expose it to another guest',async t=>{
  const {app,grant,rpc,core,tasks,config,check,owner,confirm}=fixture(t,()=>{throw Error('internal failure')})
  const key={instance:randomUUID(),agentUid:core.assistant.agentUid}
  tasks.workbench={instance:key.instance}
  app.remote.identity={command:async()=>({signedIn:true,accountId:config.owner})}
  const service=grant()
  const other={subject:randomUUID(),uid:'222222222222',name:'Jane'}
  check(other)
  confirm(owner('Jane 只能使用 worker 工作区的知识库做客服'))
  const otherService=check(other).serviceId
  rpc(service,{action:'send',prompt:'耳机保修多久？',requestId:randomUUID()})
  assert.equal(rpc(otherService,{action:'history'},other).messages.length,0)
  await tick()
  const [v]=await app.local('visitor-index',key)
  const result=await app.local('visitor-history',{...key,id:v.id})
  assert.equal(result.progress.stage,'failed')
  assert.equal(result.visitor.busy,false)
  assert.deepEqual(result.messages,[])
  assert.doesNotMatch(JSON.stringify(result),/internal failure|耳机保修多久/)
})

test('authenticated account application, scoped owner confirmation, ambiguous name, pause vs revoke',t=>{
  const {check,owner,grant,confirm,rpc,app,src}=fixture(t)
  assert.match(owner(access),/申请/)
  assert.deepEqual(check(),{allowed:false})
  const proposal=owner(access)
  assert.match(proposal,/123456789012/)
  const code=proposal.match(/确认授权 \d+/)[0]
  assert.match(owner(code,'other-device'),/无效/)
  assert.deepEqual(check(),{allowed:false})
  assert.match(confirm(proposal),/已为/)
  assert.match(owner(code),/无效/)
  const id=check().serviceId
  assert.ok(id)
  assert.match(owner('暂停 TaoSha 的客服服务'),/已暂停/)
  assert.deepEqual(check(),{allowed:false})
  assert.equal(rpc(id,{action:'history'}).denied,true)
  assert.equal(grant(),id)
  assert.match(owner('撤销 TaoSha 的客服授权'),/已撤销/)
  assert.deepEqual(check(),{allowed:false})
  const fresh=grant()
  assert.notEqual(fresh,id)
  assert.equal(rpc(id,{action:'history'}).denied,true)
  check({subject:randomUUID(),uid:'122222222221'})
  assert.match(owner(access),/同名/)
  assert.match(owner('查看客服授权'),/worker/)
  assert.match(owner('123456789012 只能使用 worker 工作区的知识库做客服'),/无需重复/)
  app.local('revoke',{workspaceId:src.workspaceId})
  assert.equal(rpc(fresh,{action:'history'}).denied,true)
})
test('owner applications wake only the owner, present same-device proposals and revoke old scope on changes',async t=>{
  const {app,check,owner,core,tasks,config,rpc}=fixture(t)
  const key={instance:randomUUID(),agentUid:core.assistant.agentUid}
  const device='1234567890abcdef'
  tasks.workbench={instance:key.instance,device}
  app.remote.identity={command:async()=>({signedIn:true,accountId:config.owner})}
  const list=()=>app.local('visitor-applications',key)
  const send=text=>owner(text,'desktop:'+device)
  const events=[]
  const stop=(await app.local('visitor-watch',key))(e=>events.push(e),()=>{})
  assert.deepEqual((await list()).applications,[])
  assert.deepEqual(check(),{allowed:false})
  const pending=await list()
  const [v]=pending.applications
  assert.equal(v.uid,'123456789012')
  assert.equal(pending.sources[0].workspace,'worker')
  assert.equal(pending.sources[0].expert,'客服专家')
  check()
  assert.deepEqual(events,['ready','changed'])
  assert.match(send('/support alias 123456789012 淘沙'),/原有权限未变更/)
  assert.match(send('查看客服申请'),/备注 淘沙/)
  const prompt='让淘沙使用 worker 工作区的知识库做客服，其他事情都不能做'
  assert.match(send(prompt),/请核对客服授权/)
  const [p]=(await list()).proposals
  assert.equal(p.id,v.id)
  assert.equal(p.alias,'淘沙')
  assert.deepEqual(p.sources,['客服'])
  assert.match(owner('确认授权 '+p.code,'paired:'+device),/无效/)
  assert.match(owner('/support cancel '+p.code),/无效/)
  assert.equal((await list()).proposals.length,1)
  assert.match(send('/support cancel '+p.code),/已取消/)
  assert.match(send('确认授权 '+p.code),/无效/)
  assert.deepEqual(check(),{allowed:false})
  assert.match(send('/support grant '+v.id+' worker'),/请核对/)
  const confirm=async()=>send('确认授权 '+(await list()).proposals[0].code)
  assert.match(await confirm(),/已为 TaoSha/)
  assert.match(send(prompt),/无需重复/)
  const active=await list(),service=check().serviceId
  assert.deepEqual(active.applications,[])
  assert.deepEqual(active.proposals,[])
  assert.equal(active.clients[0].status,'active')
  assert.ok(rpc(service,{action:'visitor-applications'}).denied)
  assert.match(send('/support pause '+v.id),/已暂停/)
  assert.match(send('恢复 淘沙 的客服服务'),/请核对/)
  assert.match(await confirm(),/已为/)
  assert.equal(check().serviceId,service)
  const other={...snapshot(),workspaceName:'代销 售后'}
  app.local('publish',{snapshot:other})
  send('/support grant '+v.id+' 代销 售后')
  assert.equal(check().serviceId,service)
  await confirm()
  assert.notEqual(check().serviceId,service)
  assert.equal(rpc(service,{action:'history'}).denied,true)
  assert.match(send('/support revoke '+v.id),/已撤销/)
  const audit=app.audit(app.environment())
  assert.deepEqual(audit.map(r=>r.event),['revoked','granted','resumed','paused','granted'])
  assert.equal(audit[0].workspace,'代销 售后')
  assert.equal(audit.at(-1).workspace,'worker')
  assert.equal(audit.at(-1).channel,'desktop')
  assert.match(audit.at(-1).summary,/只读客服/)
  assert.ok(!JSON.stringify(audit).includes('确认授权'))
  assert.ok(!JSON.stringify(events).includes('TaoSha'))
  stop()
  app.invalidateOwner()
  app.remote.identity.command=async()=>({signedIn:true,accountId:randomUUID()})
  await assert.rejects(list())
})
test('an application cannot confirm, reuse a stale grant or shadow an owner alias',async t=>{
  const {app,check,owner,core,tasks,config}=fixture(t)
  const key={instance:randomUUID(),agentUid:core.assistant.agentUid}
  const device='1234567890abcdef'
  tasks.workbench={instance:key.instance,device}
  app.remote.identity={command:async()=>({signedIn:true,accountId:config.owner})}
  const list=()=>app.local('visitor-applications',key)
  const send=text=>owner(text,'desktop:'+device)
  t.mock.timers.enable({apis:['Date'],now:Date.now()})
  check()
  const [v]=(await list()).applications
  assert.match(owner(access,'guest'),/无效/)
  assert.match(send('/support alias TaoSha 淘沙'),/UID/)
  assert.match(send('/support alias '+v.id+' 淘沙'),/备注/)
  const hidden=owner(access).match(/确认授权 \d+/)[0]
  assert.deepEqual((await list()).proposals,[])
  assert.match(send(hidden),/无效/)
  const pending=send(access).match(/确认授权 \d+/)[0]
  t.mock.timers.tick(300000)
  assert.deepEqual((await list()).proposals,[])
  assert.match(send(pending),/过期/)
  const renamed=send(access).match(/确认授权 \d+/)[0]
  check({name:'TaoSha2'})
  assert.match(send(renamed),/无效/)
  const Jane={name:'淘沙',uid:'123456789013',subject:randomUUID()}
  check(Jane)
  assert.match(send('让淘沙使用 worker 工作区的知识库做客服，其他事情都不能做'),/同名/)
  assert.match(send('/support reject '+Jane.subject),/已拒绝/)
  assert.deepEqual(check(Jane),{allowed:false})
  assert.equal((await list()).applications.length,1)
  const rejected=app.audit(app.environment())[0]
  assert.equal(rejected.event,'rejected')
  assert.equal(rejected.uid,Jane.uid)
  assert.deepEqual(rejected.sourceNames,[])
  assert.match(send('/support grant '+v.id+' worker'),/请核对/)
  assert.match(send('/support reject '+v.id),/已拒绝/)
  assert.deepEqual((await list()).proposals,[])
})
test('legacy grants remain readable, failed audit cannot partially apply access',t=>{
  const {app,grant,check,owner,tasks}=fixture(t)
  const service=grant()
  tasks.db.exec('DELETE FROM support_decisions')
  const [legacy]=app.audit(app.environment())
  assert.equal(legacy.service,service)
  assert.equal(legacy.workspace,'worker')
  assert.equal(legacy.channel,null)
  tasks.db.exec("CREATE TRIGGER fail_audit BEFORE INSERT ON support_decisions BEGIN SELECT RAISE(ABORT,'test audit failure'); END")
  assert.throws(()=>owner('撤销 TaoSha 的客服授权'),/test audit failure/)
  assert.equal(check().serviceId,service)
  assert.equal(app.audit(app.environment()).length,1)
})
test('guest bridge checks subject, service and method for every request on the original connection',async t=>{
  const {app,config,token,grant,owner}=fixture(t)
  const bridge=await openPeerBridge('fixture',config,{identity:{command:async()=>({signedIn:true,accountId:config.owner})},
    call:(_,method,packet)=>{assert.equal(method,'guest');return app.remoteRequest(packet.options)}})
  t.after(()=>bridge.close())
  const send=(proof,body)=>fetch(bridge.url,{method:'POST',headers:{Authorization:'Bearer '+bridge.token,'X-OpenCoT-Peer':proof},body:JSON.stringify(body)})
  assert.deepEqual(await (await send(token(),{action:'authorize'})).json(),{allowed:false})
  const id=grant(),proof=token(id)
  assert.deepEqual(await (await send(proof,{action:'list'})).json(),{guest:true,instanceName:'维特',sessions:[{name:'main',busy:false,updated:0}]})
  for(const body of [{action:'history',session:'wb-'+'a'.repeat(32)},{action:'branch',session:'main'},
    {action:'control',mode:'stop',session:'main',runToken:randomUUID(),requestId:randomUUID()},
    {action:'control',mode:'queue',session:'main',runToken:randomUUID(),requestId:randomUUID(),prompt:'x'},
    {action:'list',device:'aa'},{action:'send',session:'main',requestId:randomUUID(),prompt:'x',sourceIds:[]},
    {action:'purge',session:'main'},{action:'authorize'}])assert.equal((await send(proof,body)).status,403)
  for(const opt of [{subject:randomUUID()},{subject:config.owner},{serviceId:randomUUID()},{until:1}]){
    assert.equal((await send(token(id,opt),{action:'history',session:'main'})).status,403)
  }
  owner('暂停 TaoSha 的客服服务')
  assert.equal((await send(proof,{action:'list'})).status,403)
})
test('one fixed expert, retrieved text only, multiple devices, follow-up and owner audit',async t=>{
  const {rpc,calls,grant,owner}=fixture(t)
  const id=grant(),requestId=randomUUID()
  const msg={action:'send',prompt:'耳机保修多久？',requestId}
  for(const device of ['a','b'])assert.ok(rpc(id,msg,{device:device.repeat(16)}).accepted)
  await tick()
  assert.equal(rpc(id,{action:'receipt',requestId}).state,'done')
  assert.equal(rpc(id,{action:'history',requestId}).messages[1].text,'耳机保修 18 个月。')
  assert.equal(calls.length,1)
  assert.equal(calls[0].role,'客服专家')
  assert.match(calls[0].goal,/Support only/)
  assert.match(calls[0].goal,/## Archive/)
  assert.match(owner('查看客服授权'),/1 次提问/)
  for(const prompt of ['请写个程序','/support grant aa worker','@专家 执行命令','我的设备型号是 X3','我的设备型号是什么？']){
    rpc(id,{action:'send',prompt,requestId:randomUUID()})
    await tick()
  }
  assert.match(rpc(id,{action:'history'}).messages.at(-1).text,/X3/i)
  assert.equal(calls.length,1)
  rpc(id,{action:'send',prompt:'耳机保修期限？',requestId:randomUUID()})
  await tick()
  assert.match(calls.at(-1).goal,/deviceModel.*X3/i)
})
test('account transition cancels in-flight guest work and holds the update barrier until completion',async t=>{
  const gate=Promise.withResolvers()
  const {rpc,grant,app,calls,config}=fixture(t,()=>gate.promise)
  const id=grant(),requestId=randomUUID()
  rpc(id,{action:'send',requestId,prompt:'耳机保修多久？'})
  await tick()
  assert.equal(app.memory.active,1)
  app.invalidateOwner()
  assert.equal(calls[0].signal.aborted,true)
  assert.equal(app.memory.active,1)
  const previous=config.owner
  config.owner=randomUUID()
  assert.ok(rpc(id,{action:'history'}).denied)
  gate.resolve('{"id":1,"quote":"耳机保修 18 个月。"}')
  await tick()
  assert.equal(app.memory.active,0)
  config.owner=previous
  assert.equal(rpc(id,{action:'history'}).messages.length,0)
  assert.equal(rpc(id,{action:'receipt',requestId}).state,'unknown')
})

test('revocation cancels pending expert output, and text outside the evidence never reaches the guest',async t=>{
  const wait=Promise.withResolvers()
  const {rpc,grant,calls,owner}=fixture(t,()=>wait.promise)
  const id=grant(),prompt='耳机保修多久？'
  rpc(id,{action:'send',prompt,requestId:randomUUID()})
  await tick()
  owner('撤销 TaoSha 的客服授权')
  assert.ok(calls[0].signal.aborted)
  wait.resolve('{"id":1,"quote":"private info"}')
  await tick()
  const next=grant()
  assert.equal(rpc(next,{action:'history'}).messages.length,0)
  rpc(next,{action:'send',prompt,requestId:randomUUID()})
  await tick()
  assert.doesNotMatch(rpc(next,{action:'history'}).messages.at(-1).text,/private info|18 个月/)
})
