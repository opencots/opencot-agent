// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {mkdir,writeFile} from 'node:fs/promises'
import {join,dirname} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {ConversationIndex} from '../src/conversation-index.mjs'
import {request} from '../src/ipc.mjs'
import {remoteCall} from '../src/remote-peer.mjs'
import {openConsole} from '../src/web.mjs'

test('archive visibility, legacy memory exclusions and delivery claims are separate',t=>{
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const a=new ConversationIndex({db,profile:'first'})
  const b=new ConversationIndex({db,profile:'second'})
  const name='same'
  const flags=()=>db.prepare('SELECT * FROM chat_flags WHERE scope=? AND name=?').get(a.scope,name)
  const change=(metadataRev,patch)=>a.update(name,'manage-session',{metadataRev,requestId:randomUUID(),...patch})
  db.prepare('INSERT INTO chat_flags VALUES(?,?,?,?)').run(a.scope,name,0,1)
  const title={title:'已归档的会话'}
  assert.equal(a.view(name).archived,true)
  assert.equal(change(0,title).archived,true)
  assert.equal(flags().archived,1)
  assert.equal(b.view(name).archived,false)
  assert.equal(b.view(name).metadataRev,0)
  assert.equal(change(1,{archived:false}).archived,false)
  assert.equal(flags().archived,0)
  assert.equal(change(2,{archived:true}).archived,true)
  assert.equal(flags().archived,0)
  assert.throws(()=>change(3,{pinned:true}),/先恢复/)
  assert.throws(()=>change(3,{archived:false,pinned:true}))
  assert.throws(()=>change(3,{title:' '}))
  assert.throws(()=>change(3,{title:'valid',archived:'no'}))
  assert.throws(()=>change(3,{pinned:1}))
  assert.throws(()=>change(3,{archived:null}))
  assert.throws(()=>a.update(name,'manage-session',{metadataRev:3,archived:false}))
  assert.equal(change(3,{archived:false}).title,title.title)
  const d=a.claim(null,randomUUID(),name,'test')
  assert.throws(()=>change(4,{archived:true}),/尚未确认/)
  d.fail(Object.assign(Error('failed'),{chatFailed:true}))
  assert.equal(change(4,{archived:true}).archived,true)
})

test('workbench, console and authorized phone share revisions without changing project identity or resending', {timeout:60000},async t=>{
  const f=await sandbox(t)
  await f.run(f.init)
  await f.run(['start'])
  const op=(action,options)=>request(f.home,'workbench',{action,options})
  const phone=(action,options)=>remoteCall(f.home,'beef123456781234',{action,...options})
  const {instance,assistantUid:agentUid}=await op('catalog')
  const base={instance,folder:'base',workspaceId:'agent'}
  const projectId=randomUUID(),projectRoot=join(dirname(f.home),'hardware')
  await mkdir(join(projectRoot,'.opencot'),{recursive:true})
  await writeFile(join(projectRoot,'.opencot','workspace.json'),JSON.stringify({id:projectId,registrationId:randomUUID(),rootPath:projectRoot}))
  const create={...base,projectId,projectRoot,agentUid,title:'Original',requestId:randomUUID()}
  const {name:session}=await op('create-project',create)
  const directory={...base,agentUid,projectId,session}
  const item=async source=>(await source).sessions.find(s=>s.name===session)
  const desk=(action,options)=>request(f.home,'conversation',{session,action,options})
  const manage=patch=>op('manage-session',{...directory,requestId:randomUUID(),...patch})
  const first=await op('history',directory)
  assert.equal(first.metadataRev,0)
  const rename={requestId:randomUUID(),metadataRev:0,title:'量产验收清单'}
  for(const wrong of [{projectId:undefined},{instance:randomUUID()},{projectId:randomUUID()},{agentUid:randomUUID()},{session:'main'}])
    await assert.rejects(manage({...rename,...wrong}))
  await assert.rejects(phone('rename',{session,title:'bad'}))
  await assert.rejects(request(f.home,'workbench',{action:'manage-session',remote:true,options:{...directory,...rename}}))
  const result=await manage(rename)
  assert.deepEqual(result,{title:rename.title,pinned:false,archived:false,metadataRev:1})
  assert.deepEqual(await manage(rename),result)
  await assert.rejects(manage({...rename,title:'其他标题'}),/编号/)
  await assert.rejects(manage({metadataRev:0,title:'stale'}),/刷新/)
  assert.equal((await op('create-project',create)).name,session)
  assert.equal((await op('history',{...directory,since:first.revision})).title,rename.title)
  const msg={session,requestId:randomUUID(),prompt:'hold-this-turn'}
  await phone('send',msg)
  try{
    await f.blocked.promise
    await assert.rejects(manage({metadataRev:1,archived:true}),/运行/)
    await assert.rejects(desk('flags',{pinned:false,archived:true}),/运行/)
    assert.equal((await manage({metadataRev:1,pinned:true})).metadataRev,2)
  }finally{f.release.resolve()}
  const receipt=()=>phone('receipt',{session,requestId:msg.requestId})
  for(let i=0;i<100&&(await receipt()).state==='accepted';i++)await wait(80)
  assert.equal((await receipt()).state,'done')
  const all=async()=>Promise.all([item(op('list',base)),item(desk('list')),item(phone('list')),
    desk('history'),desk('pulse'),op('history',directory),phone('history',{session})])
  for(const row of await all()){
    assert.equal(row.title,rename.title)
    assert.equal(row.metadataRev,2)
    assert.ok(row.pinned&&!row.archived)
  }
  const mobile=await item(phone('list'))
  assert.ok(!JSON.stringify(mobile).includes(projectId))
  assert.ok(!Object.hasOwn(mobile,'snippet'))
  assert.equal((await item(request(f.home,'conversation',{action:'list',remote:true}))).title,'hardware · Original')
  const hide=await manage({metadataRev:2,archived:true})
  assert.deepEqual(hide,{title:rename.title,pinned:false,archived:true,metadataRev:3})
  await assert.rejects(op('send',{...directory,prompt:'reject',requestId:randomUUID()}),/归档/)
  await assert.rejects(request(f.home,'chat',{session,prompt:'reject'}),/归档/)
  const other={session,prompt:'new',requestId:randomUUID()}
  await assert.rejects(phone('send',other),/归档/)
  assert.equal((await phone('receipt',{session,requestId:other.requestId})).state,'missing')
  assert.equal((await phone('send',msg)).accepted,true)
  assert.equal((await receipt()).state,'done')
  const page=await phone('history',{session,requestId:msg.requestId})
  assert.equal(page.archived,true)
  assert.equal(page.messages.length,2)
  await f.run(['stop'])
  await f.run(['start'])
  assert.deepEqual(await manage(rename),result)
  for(const row of await all())assert.equal(row.archived,true)
  assert.equal(f.calls.length,1)
  const restore={requestId:randomUUID(),metadataRev:3,pinned:false,archived:false}
  assert.equal((await desk('flags',restore)).metadataRev,4)
  assert.equal((await desk('flags',restore)).metadataRev,4)
  assert.equal((await item(phone('list'))).archived,false)
  assert.equal((await op('history',directory)).messages.length,2)
  const races=await Promise.allSettled([manage({metadataRev:4,title:'A'}),manage({metadataRev:4,title:'B'})])
  assert.equal(races.filter(x=>x.status==='fulfilled').length,1)
  assert.equal((await item(phone('list'))).metadataRev,5)
})

test('console metadata controls protect the main chat, remain local and reject stale revisions',async t=>{
  const f=await sandbox(t)
  await f.run(f.init)
  await f.run(['start'])
  const app=await openConsole(f.home)
  t.after(()=>app.close())
  const {origin,hash}=new URL(app.url)
  const api=(route,key,body)=>fetch(origin+'/api/'+route,{method:'POST',headers:{Origin:origin,'Content-Type':'application/json',
    Authorization:'Bearer '+key},body:JSON.stringify(body)})
  const login=await (await api('login',hash.slice(1),{})).json()
  const change=body=>api('conversation',login.session,{session:'main',requestId:randomUUID(),metadataRev:0,...body})
  const response=await change({action:'rename',title:'主线'})
  assert.equal(response.status,200)
  assert.deepEqual(await response.json(),{pinned:true,title:'主线',archived:false,metadataRev:1})
  assert.ok(!(await change({action:'rename',title:'覆盖'})).ok)
  assert.ok(!(await change({action:'flags',pinned:false,archived:true,metadataRev:1})).ok)
  const {sessions}=await remoteCall(f.home,'beef123456781234',{action:'list'})
  assert.equal(sessions[0].name,'main')
  assert.equal(sessions[0].title,'主线')
  assert.equal(sessions[0].pinned,true)
  assert.equal((await request(f.home,'conversation',{remote:true,session:'main',action:'history'})).title,undefined)
  const {assistantUid,instance}=await request(f.home,'workbench',{action:'catalog'})
  const patch={instance,folder:'base',workspaceId:'agent',session:'main',agentUid:assistantUid,
    requestId:randomUUID(),metadataRev:1}
  const update=body=>request(f.home,'workbench',{action:'manage-session',options:{...patch,...body}})
  await assert.rejects(update({pinned:false}),/固定置顶/)
  await assert.rejects(update({archived:true}),/固定置顶/)
  assert.equal((await update({title:'主会话'})).metadataRev,2)
})
