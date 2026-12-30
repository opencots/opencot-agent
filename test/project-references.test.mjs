// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {mkdir,writeFile} from 'node:fs/promises'
import {join,dirname} from 'node:path'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {validateReferences} from '../src/project-references.mjs'
import {setTimeout as wait} from 'node:timers/promises'
import {ToolWorker,canSleep} from '../src/tool-worker.mjs'
import {official} from '../src/plugin-store.mjs'

test('only reviewed tools wake on use, share a process, sleep after the last call and stop permanently',async()=>{
  assert.ok(canSleep(official.get('tools'),official.get('tools')))
  for(const id of ['computer','feishu','loopback'])assert.ok(!canSleep(official.get(id),official.get(id)))
  assert.ok(!canSleep({...official.get('tools'),worker:'changed'},official.get('tools')))
  let started=0,stops=0
  const tool=new ToolWorker(exit=>{
    started++
    const w={ready:{promise:Promise.resolve(true)},state:'ready',request:async n=>{await wait(n);return n},stop(){stops++;exit(w)}}
    return w
  },25)
  assert.equal(started,0)
  const slow=tool.request(90)
  await tool.request(2)
  await wait(40)
  assert.equal(stops,0)
  assert.equal(await slow,90)
  await wait(60)
  assert.ok(tool.sleeping)
  assert.equal(stops,1)
  assert.ok(await tool.ready.promise)
  assert.equal(started,2)
  await tool.stop()
  await assert.rejects(tool.request(1))
  assert.equal(stops,2)
})

test('project materials are resolved at submission, scoped, bounded, pinned by version, and never grant tools', {timeout:60000},async t=>{
  const f=await sandbox(t)
  await f.run(f.init)
  await f.run(['start'])
  const call=(action,options)=>request(f.home,'workbench',{action,options})
  const {instance,assistantUid:agentUid}=await call('catalog')
  async function root(name){
    const projectRoot=join(dirname(f.home),name),projectId=randomUUID()
    await mkdir(join(projectRoot,'.opencot'),{recursive:true})
    await writeFile(join(projectRoot,'.opencot','workspace.json'),JSON.stringify({id:projectId,registrationId:randomUUID(),rootPath:projectRoot}))
    return {instance,agentUid,folder:'base',workspaceId:'agent',projectRoot,projectId}
  }
  const base=await root('alpha')
  async function create(base){
    const {name:session}=await call('create-project',{...base,requestId:randomUUID()})
    const {draftScope,projectTools}=await call('history',{...base,session})
    assert.equal(projectTools,1)
    return {...base,session,draftScope}
  }
  const first=await create(base),second=await create(base),other=await create(await root('beta'))
  const list=(target,extra={})=>call('references',{...target,op:'list',...extra})
  async function send(target,prompt,material){
    const requestId=randomUUID()
    await call('send',{...target,prompt,requestId,material})
    for(let i=0;i<100;i++){
      const {state}=await call('receipt',{...target,requestId})
      if(state==='done')return
      if(state==='failed')throw Error('failed')
      assert.equal(state,'accepted')
      await wait(50)
    }
    assert.fail('receipt timeout')
  }
  await send(first,'决定采用串行写入，批准前验收')
  const {items,pinVersion}=await list(second,{source:first.session})
  const {text,...ref}=items.find(x=>x.kind==='message'&&x.text.includes('串行写入'))
  assert.throws(()=>validateReferences([ref,ref]))
  await call('references',{...second,op:'pin',ref,pinVersion})
  assert.equal((await list(second)).decision.version,ref.version)
  await assert.rejects(list(other,{source:first.session}))
  assert.ok(!(await list(other)).decision)
  await assert.rejects(list(first,{file:'../beta/file.md'}))
  const file=join(base.projectRoot,'guide.md')
  await writeFile(file,'bound-file-123')
  const record=await list(second,{file:'guide.md'})
  const {text:excerpt,...fileRef}=record.items.find(x=>x.kind==='file')
  const material={refs:[ref,fileRef],modelKey:record.route.key}
  const before=f.calls.length
  await send(second,'根据材料总结',material)
  assert.match(JSON.stringify(f.calls.at(-1).messages),/bound-file-123/)
  assert.match(JSON.stringify(f.calls.at(-1).messages),/串行写入/)
  assert.deepEqual(f.calls.at(-1).tools,[])
  assert.equal(f.calls.length,before+1)
  await writeFile(file,'changed')
  await assert.rejects(send(second,'stale source',material))
  await assert.rejects(send(other,'different scope',material))
  assert.equal(f.calls.length,before+1)
  const {messages}=await call('history',second)
  assert.doesNotMatch(JSON.stringify(messages),/bound-file-123/)
  for(let i=0;i<2;i++){
    await request(f.home,'thread',{action:'rotate',session:first.session})
    if(i===0)await send(first,'决定变更为按模块处理')
  }
  const found=await list(second,{source:first.session,query:'串行写入'})
  assert.equal(found.decision?.version,ref.version)
  assert.ok(found.items.some(x=>x.kind==='message'&&x.version===ref.version))
  const replacement=await list(second,{source:first.session,query:'按模块处理'})
  const {text:_,...next}=replacement.items.find(i=>i.kind==='message'&&i.text.includes('决定变更'))
  await call('references',{...second,op:'pin',ref:next,pinVersion:replacement.pinVersion})
  const head=await list(second)
  assert.equal(head.decision.version,next.version)
  assert.equal(head.replaced[0].prior.version,ref.version)
  await call('references',{...second,op:'clear',pinVersion:head.pinVersion})
  assert.equal((await list(second)).replaced.length,0)
})

test('enabled tool sleeps across a real daemon restart, probe wakes once and disable closes it',async t=>{
  const f=await sandbox(t)
  await f.run(f.init)
  await f.run(['start'])
  const tool=action=>request(f.home,'plugin',{action,id:'tools'})
  await tool('install')
  assert.equal((await tool('enable')).sleeping,true)
  assert.ok((await tool('probe')).connected)
  assert.equal((await tool('list')).plugins[0].sleeping,false)
  await f.run(['stop'])
  await f.run(['start'])
  assert.equal((await tool('list')).plugins[0].sleeping,true)
  await tool('disable')
  await assert.rejects(tool('probe'))
})
