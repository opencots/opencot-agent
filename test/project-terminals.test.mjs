// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {createServer} from 'node:net'
import {chmodSync} from 'node:fs'
import {randomUUID} from 'node:crypto'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {once} from 'node:events'
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as delay} from 'node:timers/promises'
import {terminalAction,terminalSnapshot,refreshTerminals,monitorTerminals,terminalWaiting,closeTerminals} from '../src/project-terminals.mjs'
import {DesktopRelay} from '../src/native-desktop.mjs'
import {runController} from '../src/user-executor.mjs'

test('local generation 1 events, exact identity, shell, disconnect and exit with no inputs',async t=>{
  const windows=process.platform==='win32'
  const socket=windows?'\\\\.\\pipe\\herdr-core-test-'+randomUUID():join(tmpdir(),'hc-'+randomUUID())
  const original=[process.env.OPENCOT_HC_SOCKET,process.env.OPENCOT_HC_ID]
  process.env.OPENCOT_HC_SOCKET=socket
  process.env.OPENCOT_HC_ID='pinned-id'
  const calls=[],clients=new Set()
  let generation=1,core='pinned-id',stream
  const sample={address:'t1',created_ms:10,cwd:tmpdir(),state:'live',pid:1,foreground:{pid:2,name:'node'},argv:['secret-source'],title:'secret-title',status:{state:'busy',msg:'secret-msg'}}
  const server=createServer(client=>{
    clients.add(client)
    client.on('error',()=>{})
    client.on('close',()=>clients.delete(client))
    client.setEncoding('utf8')
    client.on('data',chunk=>{
      const {id,method,params}=JSON.parse(chunk)
      if(method==='terminal.list')assert.equal(params.on,'pinned-id')
      calls.push(method)
      const hello={generation,core:{id:core},methods:['events.subscribe','terminal.list']}
      const rows=[sample,{...sample,address:'t2'},{...sample,address:'t3',cwd:join(tmpdir(),'other')}]
      if(method==='events.subscribe')stream=client
      const result=method==='hello'?hello:{terminals:params.terminal?rows.filter(x=>x.address===params.terminal):rows,seq:5}
      client.write(JSON.stringify({jsonrpc:'2.0',id,result})+'\n')
    })
  })
  server.listen(socket)
  await once(server,'listening')
  if(!windows)chmodSync(socket,0o600)
  const db=new DatabaseSync(':memory:')
  t.after(()=>{
    db.close()
    for(const c of clients)c.destroy()
    server.close()
    for(const [i,k] of ['OPENCOT_HC_SOCKET','OPENCOT_HC_ID'].entries())if(original[i])process.env[k]=original[i];else delete process.env[k]
  })
  const ctx={path:tmpdir(),core:{},scope:'alpha'},board={cards:[{id:'a'}]}
  const b={db,data:()=>({board,stamp:'x'}),view:()=>terminalSnapshot(b,ctx,board)}
  const list=()=>terminalAction(b,ctx,{op:'project-terminals'},()=>{})
  const refresh=()=>refreshTerminals(b,ctx,board,()=>{})
  const obs=()=>b.view().observations[0]
  generation=0;await assert.rejects(list,/旧版 Herdr pane/)
  generation=1;core='changed';await assert.rejects(list)
  core='pinned-id'
  const {terminals}=await list()
  assert.deepEqual(terminals.map(x=>x.address),['t1','t2'])
  assert.doesNotMatch(JSON.stringify(terminals),/secret/)
  await terminalAction(b,ctx,{op:'project-attach',id:'a',revision:'x',externalId:terminals[0].id},()=>{})
  assert.equal(obs().state,'live')
  assert.equal(obs().report,'busy')
  const watches=()=>calls.filter(m=>m==='events.subscribe').length
  const initial=watches()
  ctx.session='main'
  board.cards.push({id:'b'})
  db.exec("CREATE TABLE project_boards(profile,scope);INSERT INTO project_boards VALUES('profile','alpha')")
  Object.assign(b,{profile:'profile',context:()=>ctx,row:()=>({body:JSON.stringify(board)})})
  const act=(op,id,args={})=>terminalAction(b,ctx,{op,id,revision:'x',...args},()=>{})
  const select={externalId:terminals[0].id}
  await act('project-draft','b',select)
  await act('project-draft','b',select)
  assert.equal(b.view().drafts.length,1)
  await assert.rejects(act('project-attach','b',{externalId:terminals[1].id,draft:true}))
  sample.foreground.pid=99
  await assert.rejects(act('project-attach','b',{...select,draft:true}))
  sample.foreground.pid=2
  await act('project-attach','b',{...select,draft:true})
  assert.equal(watches(),initial)
  closeTerminals(b)
  await monitorTerminals(b,ctx.core,100)
  assert.equal(watches(),initial)
  sample.status.state='blocked'
  for(const id of ['a','b'])await act('project-watch',id,{enabled:true})
  assert.equal(watches(),initial+1)
  assert.equal(terminalWaiting(b,ctx.core).length,1)
  stream.write(JSON.stringify({jsonrpc:'2.0',method:'missed',params:{seq:5}})+'\n')
  for(let i=0;i<100&&obs().state!=='lost';i++)await delay(5)
  assert.deepEqual(terminalWaiting(b,ctx.core),[])
  await monitorTerminals(b,ctx.core,4101)
  assert.equal(watches(),initial+2)
  assert.equal(terminalWaiting(b,ctx.core).length,1)
  await act('project-watch','a',{enabled:false})
  assert.equal(terminalWaiting(b,ctx.core)[0].token,'b')
  await act('project-detach','b')
  assert.deepEqual(terminalWaiting(b,ctx.core),[])
  sample.status.state='busy'
  await refresh()
  stream.write(JSON.stringify({jsonrpc:'2.0',method:'event',params:{type:'foreground',terminal:'t1'}})+'\n')
  sample.foreground={pid:3,name:'pwsh.exe'}
  for(let i=0;i<100&&obs().state!=='lost';i++)await delay(5)
  await refresh()
  assert.equal(obs().state,'shell')
  stream.destroy()
  for(let i=0;i<100&&obs().state!=='lost';i++)await delay(5)
  assert.equal(obs().state,'lost')
  sample.foreground={pid:4,name:'node'}
  await refresh()
  assert.equal(obs().state,'changed')
  stream.destroy()
  for(let i=0;i<100&&obs().state!=='lost';i++)await delay(5)
  sample.pid=8
  await refresh()
  assert.equal(obs().state,'recovered')
  assert.equal(obs().report,undefined)
  stream.destroy()
  for(let i=0;i<100&&obs().state!=='lost';i++)await delay(5)
  sample.foreground={pid:8,name:'cmd.exe'}
  await refresh()
  assert.equal(obs().state,'recovered-shell')
  stream.destroy()
  for(let i=0;i<100&&obs().state!=='lost';i++)await delay(5)
  sample.state='finished'
  await refresh()
  assert.equal(obs().state,'finished')
  assert.equal(terminalSnapshot(b,{...ctx,scope:'other'},board).observations.length,0)
  assert.ok(calls.every(m=>['hello','events.subscribe','terminal.list'].includes(m)))
  await terminalAction(b,ctx,{op:'project-detach',id:'a'},()=>{})
  assert.equal(obs(),undefined)

  // Session 0 never receives a path, endpoint, command, environment or screen.
  const agentUid=randomUUID(),relay=new DesktopRelay(()=>{}),messages=[]
  const x=b.terminalExecutor={enabled:true,online:true,revocations:0,pc:{runtime:{nativeWorker:relay}}}
  ctx.core.service=true
  assert.equal(b.view().enabled,false)
  const ready=Promise.withResolvers()
  const controller=runController(async(action,id,o)=>{
    if(action==='discover')return {agentUid,enabled:true,terminalObserver:1}
    if(action==='attach'){
      relay.terminalObserver=o.terminalObserver
      ready.resolve()
      return {agentUid,id:relay.id}
    }
    if(action==='next'){
      const r=await relay.poll(id,o)
      if(r.packet)messages.push(r.packet)
      return r
    }
  },new AbortController().signal,{open:()=>({call:async()=>({ready:true}),close(){}})})
  try{
    await ready.promise
    assert.equal(b.view().enabled,true)
    sample.state='live'
    sample.foreground={pid:9,name:'node'}
    const {terminals}=await list()
    assert.equal(terminals.length,2)
    await terminalAction(b,ctx,{op:'project-attach',id:'a',revision:'x',externalId:terminals[1].id},()=>{})
    assert.equal(obs().address,'t2')
    assert.equal(obs().state,'live')
    x.online=false
    assert.equal(obs().state,'observer-offline')
    x.online=true
    x.enabled=false
    x.revocations++
    assert.equal(obs(),undefined)
    x.enabled=true
    assert.equal(obs(),undefined)
    assert.ok(messages.every(m=>m.op==='terminal-observe'&&/^[a-f0-9]{64}$/.test(m.args.project)))
    assert.doesNotMatch(JSON.stringify(messages),/secret|pinned-id|herdr-core|\.exe|\.sock/)
    await assert.rejects(relay.observeTerminals({project:'a'.repeat(64),socket:'other'}))
  }finally{relay.close();await controller}
})
