// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID,createHash} from 'node:crypto'
import {dirname,join} from 'node:path'
import {mkdir,writeFile} from 'node:fs/promises'
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {WorkspaceOwnership} from '../src/workspace-ownership.mjs'
import {remoteCall} from '../src/remote-peer.mjs'
import {request} from '../src/ipc.mjs'
import {folderRead} from '../src/folders.mjs'

test('move rolls back owner, directory and thread changes if support cannot suspend grants',t=>{
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  db.exec('CREATE TABLE workbench_threads(name,profile); CREATE TABLE workbench_thread_projects(thread,project); CREATE TABLE workbench_thread_roots(thread,path,registration,fingerprint)')
  const agentUid=randomUUID(),core={assistant:{agentUid}}
  const old=randomUUID(),next=randomUUID(),directoryId=randomUUID()
  const folders={desktopRoot:(path,project)=>({project,path,registration:project,fingerprint:project}),checkDesktop:row=>row.path}
  const support={ownershipChanged:(from,to)=>{
    assert.equal(from.projectId,old)
    assert.equal(to.projectId,next)
    throw Error('guest busy')
  }}
  const owner=new WorkspaceOwnership({db,profile:'test',folders,support})
  const call=(action,o={})=>owner.command(core,action,{agentUid,projectRoot:'home',projectId:old,...o})
  call('bind-owner')
  call('grant-directory',{directoryId,directoryRoot:'worker',access:'write'})
  assert.equal(call('grant-directory',{directoryId,directoryRoot:'worker'}).directories[0].access,'write')
  db.prepare('INSERT INTO workbench_threads VALUES(?,?)').run('thread','test')
  db.prepare('INSERT INTO workbench_thread_projects VALUES(?,?)').run('thread',old)
  assert.throws(()=>call('move-owner',{fromProjectId:old,projectRoot:'new',projectId:next,confirm:true}),/guest busy/)
  assert.equal(call('ownership').projectId,old)
  assert.equal(owner.directory(directoryId).access,'write')
  assert.equal(owner.historyOnly('thread'),false)
})

test('owner-only migration preserves history and receipts, isolates home experts from work directories and revokes on both clients',{timeout:90000},async t=>{
  const f=await sandbox(t,data=>{
    const last=data.messages.at(-1)
    if(last.role==='tool')return {role:'assistant',content:JSON.stringify(last.content).includes('worker-only')?'read worker':'wrong directory'}
    return {role:'assistant',tool_calls:[{index:0,id:randomUUID(),type:'function',function:{name:'work_text',arguments:JSON.stringify({input:'read marker.txt'})}}]}
  })
  await f.run(f.init)
  await f.run(['start'])
  const call=(action,options)=>request(f.home,'workbench',{action,options})
  const mobile=(action,session,options)=>remoteCall(f.home,'beef123456781234',{action,...(session?{session}:{}),...options})
  const {instance,assistantUid:agentUid,workspaceOwnership}=await call('catalog')
  assert.equal(workspaceOwnership,true)
  const base={instance,agentUid,folder:'base',workspaceId:'agent'}
  const createRoot=async label=>{
    const projectRoot=join(dirname(f.home),label),projectId=randomUUID()
    const id='agent.reviewer',folder=join(projectRoot,'.opencot','agents',id)
    const text='---\nname: Reviewer\nmodel: \npermission: ask\n---\n\n'+label
    await mkdir(folder,{recursive:true})
    await writeFile(join(folder,'AGENT.md'),text)
    await writeFile(join(projectRoot,'.opencot','workspace.json'),JSON.stringify({id:projectId,registrationId:randomUUID(),rootPath:projectRoot}))
    await writeFile(join(projectRoot,'marker.txt'),label+'-only')
    return {...base,projectRoot,projectId,experts:[{id,agentUid:randomUUID(),name:'Reviewer',read:true,modelId:'',revision:createHash('sha256').update(text).digest('hex')}]}
  }
  const home=await createRoot('硬件'),worker=await createRoot('worker'),next=await createRoot('next')
  const path=join(dirname(f.home),'prior')
  await mkdir(path)
  const hosted=await call('register',{instance,path})
  const old=await call('create',{...hosted,requestId:randomUUID()})
  // An unlinked standalone instance can have a pre-upgrade desktop catalog.
  const legacy=await createRoot('legacy')
  await call('sync-project-experts',legacy)
  const historyRow=await call('create-project',{...legacy,requestId:randomUUID()})
  assert.equal((await mobile('list')).sessions.filter(s=>s.shortcut).length,1)
  await assert.rejects(call('retire-legacy-project',legacy))
  await assert.rejects(request(f.home,'workbench',{remote:true,action:'retire-legacy-project',options:{...legacy,confirm:true}}))
  const standalone=await call('retire-legacy-project',{...legacy,confirm:true})
  assert.equal(standalone.projectId,undefined)
  await assert.rejects(call('sync-project-experts',legacy))
  await assert.rejects(call('create-project',{...legacy,requestId:randomUUID()}))
  assert.deepEqual((await request(f.home,'agent-center',{action:'detail'})).experts,[])
  assert.equal((await mobile('list')).sessions.filter(s=>s.shortcut).length,0)
  assert.equal((await call('list',base)).sessions.find(r=>r.name===historyRow.name).historyOnly,true)
  assert.deepEqual((await call('history',{...base,session:historyRow.name})).messages,[])
  await assert.rejects(mobile('send',historyRow.name,{requestId:randomUUID(),prompt:'foreign'}))
  const initial=(await call('list',base)).sessions.length
  await assert.rejects(request(f.home,'workbench',{remote:true,action:'bind-owner',options:home}))
  await assert.rejects(call('bind-owner',{...home,agentUid:randomUUID()}))
  await assert.rejects(call('bind-owner',{...home,projectRoot:worker.projectRoot}))
  assert.equal((await call('bind-owner',home)).projectId,home.projectId)
  await assert.rejects(call('retire-legacy-project',{...home,confirm:true}))
  await assert.rejects(call('create',{...hosted,requestId:randomUUID()}))
  await assert.rejects(call('register',{instance,path}))
  await assert.rejects(mobile('send',old.name,{requestId:randomUUID(),prompt:'foreign'}))
  assert.deepEqual((await call('history',{...hosted,session:old.name})).messages,[])
  const grant={...home,directoryId:worker.projectId,directoryRoot:worker.projectRoot}
  await assert.rejects(call('create-project',{...grant,requestId:randomUUID()}))
  const view=await call('grant-directory',grant)
  assert.equal(view.directories[0].access,'read')
  assert.deepEqual(await call('bind-owner',home),view)
  assert.equal((await call('list',base)).sessions.length,initial)
  assert.throws(()=>folderRead(worker.projectRoot,'read .opencot/workspace.json'))
  await assert.rejects(call('bind-owner',worker))
  await assert.rejects(call('create-project',{...worker,requestId:randomUUID()}))
  await assert.rejects(call('sync-project-experts',worker))
  assert.equal((await call('sync-project-experts',home)).count,1)
  const {name:session}=await call('create-project',{...grant,requestId:randomUUID()})
  const row=(await call('list',base)).sessions.find(r=>r.name===session)
  assert.equal(row.projectId,home.projectId)
  assert.equal(row.directoryId,worker.projectId)
  const onPhone=(await mobile('list')).sessions
  assert.equal(onPhone.filter(s=>s.shortcut).length,2)
  assert.equal(onPhone.find(s=>s.name===session).projectGroup.label,'worker')
  assert.ok(!JSON.stringify(onPhone).includes(worker.projectRoot))
  const turn={...base,session,prompt:'hold-this-turn',requestId:randomUUID()}
  const move={...next,fromProjectId:home.projectId,confirm:true}
  await call('send',turn)
  await f.blocked.promise
  await assert.rejects(call('move-owner',move))
  f.release.resolve()
  for(let i=0;i<150&&(await call('receipt',turn)).state==='accepted';i++)await wait(75)
  assert.equal((await call('receipt',turn)).state,'done')
  const history=await call('history',turn)
  assert.equal(history.messages.at(-1).text,'read worker')
  assert.equal(history.experts[0].agentUid,home.experts[0].agentUid)
  await assert.rejects(call('move-owner',{...move,projectId:undefined}))
  await assert.rejects(call('move-owner',{...move,confirm:false}))
  await assert.rejects(call('move-owner',{...move,fromProjectId:randomUUID()}))
  await assert.rejects(call('move-owner',{...move,projectRoot:worker.projectRoot}))
  assert.deepEqual(await call('ownership',base),view)
  await call('revoke-directory',grant)
  await assert.rejects(mobile('send',session,{requestId:randomUUID(),prompt:'read'}))
  await call('grant-directory',grant)
  await assert.rejects(call('send',{...turn,requestId:randomUUID()}))
  const other=await call('create-project',{...home,requestId:randomUUID()})
  const bundle={publisher:'examples',name:'bound',version:'0.1.0',opencot:{
    specVersion:'1.0',agent:'agents/lead.md',capabilities:['agent.hosted','session.remote'],
    hosted:{remote:true},experts:[{agent:'agents/reviewer.md',skillIds:[]}]},files:{
      'agents/lead.md':'---\nname: Lead\nmodel: user\npermission: ask\n---\nROLE_LEAD',
      'agents/reviewer.md':'---\nname: Package Reviewer\nmodel: user\npermission: ask\n---\nROLE_REVIEWER'
    }}
  const appOptions={...home,session:other.name,bundle,confirm:true}
  const app=await call('cot-install',appOptions)
  const packageThread={...base,session:app.name}
  assert.equal((await call('history',packageThread)).experts[0].name,'Package Reviewer')
  assert.deepEqual(await call('move-owner',move),{projectId:next.projectId,directories:[]})
  await f.run(['stop'])
  await f.run(['start'])
  assert.deepEqual(await call('ownership',base),{projectId:next.projectId,directories:[]})
  assert.equal((await call('receipt',turn)).state,'done')
  assert.deepEqual((await mobile('history',session)).messages,history.messages)
  assert.deepEqual((await call('history',turn)).experts,[])
  assert.deepEqual((await call('history',packageThread)).experts,[])
  assert.deepEqual((await request(f.home,'agent-center',{action:'detail'})).experts,[])
  await assert.rejects(call('cot-install',appOptions))
  await assert.rejects(mobile('send',app.name,{requestId:randomUUID(),prompt:'@Package Reviewer hi'}))
  assert.equal((await mobile('list')).sessions.filter(s=>s.shortcut).length,1)
  await assert.rejects(call('sync-project-experts',home))
  await assert.rejects(call('sync-project-experts',{...next,experts:[{...next.experts[0],agentUid:home.experts[0].agentUid}]}))
  assert.equal((await call('sync-project-experts',next)).count,1)
  const migrated=(await call('list',base)).sessions.find(r=>r.name===other.name)
  assert.equal(migrated.projectId,next.projectId)
  assert.equal(migrated.priorProjectId,home.projectId)
  assert.equal(migrated.historyOnly,true)
  await assert.rejects(mobile('send',other.name,{requestId:randomUUID(),prompt:'@Reviewer hi'}))
  assert.equal(f.calls.length,2)
})
