// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {join,dirname} from 'node:path'
import {randomUUID} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {mkdir,readFile,writeFile} from 'node:fs/promises'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {remoteCall} from '../src/remote-peer.mjs'
import {request} from '../src/ipc.mjs'

test('the workbench and a paired phone share one scoped conversation and durable receipts', {timeout:60000},async t=>{
  const f=await sandbox(t)
  await f.run(f.init)
  await f.run(['start'])
  const call=(action,options)=>request(f.home,'workbench',{action,options})
  const mobile=(action,session,options)=>remoteCall(f.home,'beef123456781234',{action,...(session?{session}:{}),...options})
  const done=async read=>{
    for(let i=0;i<100;i++){
      const receipt=await read()
      if(receipt.state==='done')return
      assert.equal(receipt.state,'accepted')
      await wait(80)
    }
    throw Error('turn timed out')
  }
  await assert.rejects(request(f.home,'workbench',{action:'catalog',remote:true}))
  const path=join(dirname(f.home),'Demo')
  await request(f.home,'folders',{action:'create',options:{confirm:true,path}})
  const {folders,instance}=await call('catalog')
  const folder=folders.find(r=>r.path===path).id
  await assert.rejects(call('open',{folder,instance}))
  const scope=await call('open',{instance,folder,confirm:true})
  const base=await call('open',{instance,folder:'base'})
  assert.ok((await call('list',base)).sessions.some(r=>r.name==='main'))
  const role=(await request(f.home,'folders',{action:'agent-create',options:{
    id:folder,workspaceId:scope.workspaceId,confirm:true,name:'Reviewer',requestId:randomUUID()}})).agents[0]
  const doc=join(path,'.opencot','agents','agent.reviewer','AGENT.md')
  await writeFile(doc,(await readFile(doc,'utf8'))+'\nWORKBENCH_ROLE_X\n')
  const create={...scope,agentUid:role.agentUid,requestId:randomUUID(),title:'Phone test'}
  const {name:session}=await call('create',create)
  assert.equal((await call('create',create)).name,session)
  assert.ok((await mobile('list')).sessions.some(s=>s.name===session&&s.title.includes('Phone test')))
  assert.ok(!(await call('list',base)).sessions.some(s=>s.name===session))
  await assert.rejects(call('history',{...base,session}))
  await assert.rejects(call('history',{...scope,instance:randomUUID(),session}))
  await assert.rejects(call('create',{...base,requestId:randomUUID(),agentUid:role.agentUid}))
  const first={...scope,session,requestId:randomUUID(),prompt:'hold-this-turn'}
  assert.ok((await call('send',first)).accepted)
  await f.blocked.promise
  assert.ok((await mobile('history',session)).busy)
  assert.ok((await call('send',first)).accepted)
  await assert.rejects(mobile('send',session,{requestId:randomUUID(),prompt:'duplicate while busy'}))
  f.release.resolve()
  await done(()=>call('receipt',first))
  assert.equal(f.calls.filter(r=>r.messages.at(-1)?.content===first.prompt).length,1)
  assert.ok(JSON.stringify(f.calls).includes('WORKBENCH_ROLE_X'))
  const previous=await call('history',{...scope,session})
  const conditional={...scope,session,since:previous.revision}
  assert.match(previous.draftScope,/^[a-f0-9]{64}$/)
  assert.deepEqual(await call('history',conditional),{unchanged:true,draftScope:previous.draftScope})
  if(process.env.OPENCOT_TEST_RECOVERY==='1')assert.equal(previous.recovery?.version,1)
  if(previous.recovery){
    const {epoch,cursor,revision}=previous.recovery
    assert.equal(previous.recovery.phase,'idle')
    const draftScope=previous.draftScope
    const same=await call('history',{...conditional,draftScope,resume:{epoch,cursor,revision}})
    assert.ok(same.unchanged)
    assert.equal(same.draftScope,draftScope)
    const stale=await call('history',{...conditional,draftScope,resume:{epoch:randomUUID(),cursor,revision}})
    assert.deepEqual(stale.messages,previous.messages)
    const {currentDevice:desktop,revision:desktopRev,...shared}=previous.recovery
    const {currentDevice:paired,revision:pairedRev,...mobileShared}=(await mobile('history',session)).recovery
    assert.deepEqual(mobileShared,shared)
    assert.equal(desktop.channel,'desktop')
    assert.equal(paired.channel,'paired')
    assert.match(desktop.code,/^[A-F0-9]{8}$/)
    assert.match(paired.code,/^[A-F0-9]{8}$/)
    assert.notEqual(desktop.code,paired.code)
    assert.notEqual(desktopRev,pairedRev)
    const resume={epoch,cursor,revision:pairedRev}
    assert.ok((await mobile('history',session,{resume})).unchanged)
    const fromDesktop=await mobile('history',session,{resume:{epoch,cursor,revision:desktopRev}})
    assert.deepEqual(fromDesktop.messages,previous.messages)
    assert.deepEqual(fromDesktop.recovery.currentDevice,paired)
    const fromPhone=await call('history',{...conditional,draftScope,resume})
    assert.deepEqual(fromPhone.messages,previous.messages)
    assert.deepEqual(fromPhone.recovery.currentDevice,desktop)
    assert.equal(mobileShared.changeAudits,undefined)
    assert.equal((await call('receipt',{...first,draftScope})).state,'done')
  }
  await assert.rejects(call('send',{...first,draftScope:'stale'}))
  await assert.rejects(call('receipt',{...first,draftScope:'stale'}))
  await assert.rejects(call('history',{...base,session,since:previous.revision}))
  const second={requestId:randomUUID(),prompt:'from the phone'}
  assert.ok((await mobile('send',session,second)).accepted)
  await done(()=>mobile('receipt',session,{requestId:second.requestId}))
  const history=await call('history',conditional)
  assert.deepEqual(history.messages.map(m=>m.role),['user','assistant','user','assistant'])
  assert.deepEqual(history.messages,(await mobile('history',session)).messages)
  const last=f.calls.find(c=>c.messages.at(-1)?.content===second.prompt)
  assert.ok(last.messages.some(m=>m.content===first.prompt))
  await f.run(['stop'])
  await f.run(['start'])
  assert.equal((await call('catalog')).instance,instance)
  const afterRestart=await call('history',{...scope,session,since:history.revision})
  assert.deepEqual(afterRestart.messages,history.messages)
  assert.equal(afterRestart.draftScope,previous.draftScope)
  if(history.recovery){
    assert.notEqual(afterRestart.recovery.epoch,history.recovery.epoch)
    assert.deepEqual(afterRestart.recovery.currentDevice,history.recovery.currentDevice)
  }
  assert.equal((await call('receipt',first)).state,'done')
  await call('send',first)
  assert.equal(f.calls.filter(r=>r.messages.at(-1)?.content===first.prompt).length,1)
  const turn=await request(f.home,'thread',{session,action:'rotate'})
  assert.ok(turn.target.startsWith('agent-'+session+'-rot-'))
  const third={...scope,session,prompt:'after rotation',requestId:randomUUID()}
  await call('send',third)
  await done(()=>call('receipt',third))
  const rotated=await mobile('history',session)
  assert.equal(rotated.messages.at(-2).text,third.prompt)
  assert.deepEqual(rotated.messages,(await call('history',third)).messages)
  assert.ok(JSON.stringify(f.calls.at(-1)).includes('WORKBENCH_ROLE_X'))
})

test('only an explicitly registered directory is used, revocation blocks both clients', {timeout:50000},async t=>{
  const f=await sandbox(t)
  await f.run(f.init)
  await f.run(['start'])
  const call=(action,options)=>request(f.home,'workbench',{action,options})
  const path=join(dirname(f.home),'Another')
  await mkdir(path)
  const {instance}=await call('catalog')
  await assert.rejects(call('register',{instance:randomUUID(),path}))
  assert.ok(!(await call('catalog')).folders.some(row=>row.path===path))
  const scope=await call('register',{instance,path})
  assert.equal((await call('register',{instance,path})).workspaceId,scope.workspaceId)
  await writeFile(join(path,'note.txt'),'ONLY_IN_HOSTED_DIRECTORY')
  const {name:session}=await call('create',{...scope,requestId:randomUUID()})
  const turn={...scope,session,requestId:randomUUID(),prompt:'Read the fixture'}
  await call('send',turn)
  for(let i=0;i<100&&(await call('receipt',turn)).state==='accepted';i++)await wait(100)
  const history=await call('history',turn)
  assert.match(history.messages.at(-1).text,/ONLY_IN_HOSTED_DIRECTORY/)
  await request(f.home,'folders',{action:'remove',options:{confirm:true,id:scope.folder}})
  const phone=(action,extra)=>remoteCall(f.home,'beef123456781234',{action,...extra})
  assert.ok(!(await phone('list')).sessions.some(s=>s.name===session))
  await assert.rejects(phone('history',{session}))
  await assert.rejects(call('history',{...turn,since:history.revision}))
  await assert.rejects(phone('send',{session,prompt:'after revoke',requestId:randomUUID()}))
})

async function desktopProject(home,location,marker){
  const projectRoot=join(dirname(home),location,'硬件'),projectId=randomUUID()
  await mkdir(join(projectRoot,'.opencot'),{recursive:true})
  const metadata=join(projectRoot,'.opencot','workspace.json')
  await writeFile(metadata,JSON.stringify({id:projectId,registrationId:randomUUID(),rootPath:projectRoot}))
  await writeFile(join(projectRoot,'marker.txt'),marker)
  return {projectId,projectRoot}
}

test('a desktop project keeps one personal conversation and replay path without taking over the project', {timeout:60000},async t=>{
  const f=await sandbox(t)
  await f.run(f.init)
  await f.run(['start'])
  const call=(action,options)=>request(f.home,'workbench',{action,options})
  const mobile=(action,session,options)=>remoteCall(f.home,'beef123456781234',{action,...(session?{session}:{}),...options})
  const {instance,assistantUid,folders}=await call('catalog')
  const base={instance,folder:'base',workspaceId:'agent'}
  const personal=await call('personal',base)
  await call('personal-update',{...base,...personal,body:'PROJECT_USES_PERSONAL_ASSISTANT'})
  const create={...base,agentUid:assistantUid,...await desktopProject(f.home,'first','red-only'),title:'手机续聊',requestId:randomUUID()}
  await assert.rejects(call('create-project',{...create,agentUid:randomUUID()}))
  await assert.rejects(call('create-project',{...create,workspaceId:randomUUID()}))
  await assert.rejects(call('create-project',{...create,projectRoot:undefined}))
  await assert.rejects(call('create-project',{...create,projectRoot:f.home}))
  await assert.rejects(call('create-project',{...create,projectRoot:join(create.projectRoot,'..')}))
  const {name:session}=await call('create-project',create)
  assert.equal((await call('create-project',create)).name,session)
  await assert.rejects(call('create-project',{...create,projectId:randomUUID()}))
  await assert.rejects(call('create',create))
  const other={...create,...await desktopProject(f.home,'second','blue-only'),requestId:randomUUID()}
  const second=await call('create-project',other)
  const rows=(await call('list',base)).sessions
  assert.equal(rows.filter(s=>s.projectId===create.projectId).length,1)
  assert.equal(rows.find(s=>s.name===session).agentUid,assistantUid)
  assert.equal(rows.find(s=>s.name===second.name).projectId,other.projectId)
  assert.deepEqual((await call('catalog')).folders,folders)
  const phoneRow=(await mobile('list')).sessions.find(r=>r.name===session)
  assert.equal(phoneRow.title,'硬件 · 手机续聊')
  assert.ok(!JSON.stringify(phoneRow).includes(create.projectId))
  assert.ok(!JSON.stringify(phoneRow).includes(dirname(f.home)))
  await assert.rejects(mobile('send',session,{projectRoot:other.projectRoot,prompt:'change root',requestId:randomUUID()}))
  await assert.rejects(call('bind-project',{...other,session}))
  const turn={...base,session,prompt:'hold-this-turn',requestId:randomUUID()}
  await call('send',turn)
  await f.blocked.promise
  assert.ok((await mobile('history',session)).busy)
  await call('send',turn)
  f.release.resolve()
  for(let i=0;i<120&&(await call('receipt',turn)).state==='accepted';i++)await wait(75)
  assert.equal((await call('receipt',turn)).state,'done')
  assert.equal(f.calls.length,1)
  assert.ok(JSON.stringify(f.calls[0]).includes('PROJECT_USES_PERSONAL_ASSISTANT'))
  await f.run(['stop'])
  await f.run(['start'])
  assert.equal((await call('list',base)).sessions.find(r=>r.name===session).projectId,create.projectId)
  await mobile('send',session,{requestId:randomUUID(),prompt:'fast-two'})
  for(let i=0;i<120&&(await call('history',turn)).busy;i++)await wait(75)
  const after=await call('history',turn)
  assert.equal(after.messages.at(-1).text,'beta')
  assert.deepEqual((await mobile('history',session)).messages,after.messages)
  assert.equal(f.calls.length,2)
})

test('same-name desktop roots stay pinned on both devices, restart and upgrade without widening tool access', {timeout:60000},async t=>{
  const f=await sandbox(t,data=>{
    const last=data.messages.at(-1)
    if(last.role==='tool'){
      const text=JSON.stringify(last.content)
      return {role:'assistant',content:['red-only','blue-only','red-updated'].find(s=>text.includes(s))||'no-marker'}
    }
    return {role:'assistant',tool_calls:[{index:0,id:'read-'+randomUUID(),type:'function',function:{
      name:'work_text',arguments:JSON.stringify({input:'read marker.txt'})}}]}
  })
  await f.run(f.init)
  await f.run(['start'])
  const cmd=(action,options)=>request(f.home,'workbench',{action,options})
  const {instance,assistantUid,folders}=await cmd('catalog')
  const base={instance,folder:'base',workspaceId:'agent',agentUid:assistantUid}
  const create=async dir=>({...base,...dir,session:(await cmd('create-project',{...base,...dir,requestId:randomUUID()})).name})
  const a=await create(await desktopProject(f.home,'first','red-only'))
  const b=await create(await desktopProject(f.home,'second','blue-only'))
  const phone=(action,session,extra)=>remoteCall(f.home,'beef123456781234',{action,session,...extra})
  const read=async ({session},web=false)=>{
    const message={requestId:randomUUID(),prompt:'read the marker for this project'}
    if(web)await phone('send',session,message)
    else await cmd('send',{...base,session,...message})
    for(let i=0;i<150;i++){
      const view=await phone('history',session)
      if(!view.busy&&view.messages.at(-1)?.role==='assistant')return view.messages.at(-1).text
      await wait(75)
    }
    throw Error('no reply')
  }
  assert.deepEqual(await Promise.all([read(a),read(b,true)]),['red-only','blue-only'])
  assert.deepEqual((await cmd('catalog')).folders,folders)
  assert.equal((await request(f.home,'conversation',{session:a.session,action:'history'})).folder,'硬件')
  assert.equal((await request(f.home,'conversation',{session:'main',action:'history'})).folderBound,false)
  await f.run(['stop'])
  // Simulate an existing grouping-only session from the previous preview.
  const db=new DatabaseSync(join(f.home,'tasks.sqlite'))
  try{db.prepare('DELETE FROM workbench_thread_roots WHERE thread=?').run(a.session)}finally{db.close()}
  await f.run(['start'])
  await assert.rejects(cmd('bind-project',{...b,session:a.session}))
  await assert.rejects(cmd('bind-project',{...a,session:'main'}))
  await cmd('bind-project',a)
  await cmd('bind-project',a)
  await writeFile(join(a.projectRoot,'marker.txt'),'red-updated')
  assert.deepEqual(await Promise.all([read(a,true),read(b)]),['red-updated','blue-only'])
  assert.ok(f.calls.some(c=>c.tools.includes('work_text')))
  for(const c of f.calls)assert.ok(!c.tools.some(tool=>['work_create','work_replace','work_command','read','read_file','list_dir','create_file'].includes(tool)))
  assert.deepEqual((await cmd('catalog')).folders,folders)
  const metadata=join(b.projectRoot,'.opencot','workspace.json')
  const before=await readFile(metadata,'utf8')
  await writeFile(metadata,JSON.stringify({...JSON.parse(before),registrationId:randomUUID()}))
  const count=f.calls.length
  await assert.rejects(phone('send',b.session,{prompt:'do not use the default',requestId:randomUUID()}))
  assert.equal(f.calls.length,count)
  assert.equal((await phone('history',b.session)).messages.at(-1).text,'blue-only')
})
