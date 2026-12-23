// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import test from 'node:test'
import {randomUUID} from 'node:crypto'
import {join,dirname} from 'node:path'
import {mkdirSync,writeFileSync,renameSync} from 'node:fs'
import {DatabaseSync} from 'node:sqlite'
import {Folders} from '../src/folders.mjs'
import {request} from '../src/ipc.mjs'
import {companion} from '../src/pet-bridge.mjs'
import {sandbox} from './fixture.mjs'

test('two concurrent pet and web conversations read distinct roots, retain their own binding and replay safely',async t=>{
  const f=await sandbox(t,data=>{
    const last=data.messages.at(-1)
    if(last.role==='tool')return {role:'assistant',content:JSON.stringify(last.content).includes('blue-only')?'blue':'red'}
    return {role:'assistant',tool_calls:[{index:0,id:'read-'+randomUUID(),type:'function',function:{name:'work_text',arguments:JSON.stringify({input:'read marker.txt'})}}]}
  })
  const {home,run}=f
  const [blue,red]=['Blue Lab','Red'].map(name=>{
    const root=join(dirname(home),name)
    mkdirSync(root)
    writeFileSync(join(root,'marker.txt'),name==='Red'?'red-only':'blue-only')
    return root
  })
  await run(f.init);await run(['start'])
  const folders=(action='list',options)=>request(home,'folders',{action,options})
  const history=session=>request(home,'conversation',{action:'history',session})
  const chat=(session,prompt,requestId=randomUUID())=>request(home,'chat',{session,prompt,requestId})
  const pet=companion(home)
  const first=await pet({op:'send',session:'pet',prompt:'把 “'+blue+'” 加入到你的工作区目录并使用。',requestId:randomUUID()})
  const approve=first.reply.match(/确认工作目录 \w+/)[0]
  assert.match((await chat('other',approve)).reply,/原会话/)
  assert.equal((await folders()).folders.length,1)
  const id=randomUUID()
  assert.match((await chat('pet',approve,id)).reply,/已切换/)
  const original=(await folders()).folders[1]
  assert.equal(original.bindings,1)
  assert.equal((await pet({op:'state',session:'pet'})).folder,'Blue Lab')
  assert.equal((await history('other')).folderBound,false)
  const another=(await folders('add',{path:red,confirm:true})).folders[2]
  const [a,b]=await Promise.all([chat('pet','查看标记文件'),chat('other','分析一下 RED 项目。')])
  assert.equal(a.reply,'blue');assert.equal(b.reply,'red')
  const task=(await history('pet')).messages.find(m=>m.task)?.task
  assert.ok(task.project&&task.steps.some(e=>e.path==='marker.txt'))
  const preview=(location,session='pet',remote=false)=>request(home,'conversation',{action:'source',session,remote,options:{taskId:task.id,location}})
  assert.deepEqual((await preview('marker.txt#L1')).lines,['blue-only'])
  assert.equal((await pet({op:'source',session:'pet',taskId:task.id,location:'marker.txt:1'})).line,1)
  await assert.rejects(preview('marker.txt','other'))
  await assert.rejects(preview('marker.txt','pet',true))
  await assert.rejects(preview('marker.txt#L2'))
  await assert.rejects(preview('../Red/marker.txt'))
  for(const color of ['red','blue'])assert.ok(f.calls.some(c=>JSON.stringify(c.messages).includes(color+'-only')))
  assert.ok(f.calls.every(c=>!c.tools.includes('work_create')&&!c.tools.includes('work_command')))
  const list=(await request(home,'conversation',{action:'list'})).sessions
  assert.equal(list.find(s=>s.name==='pet').boundFolder,'Blue Lab')
  assert.equal(list.find(s=>s.name==='other').boundFolder,'Red')
  assert.match((await chat('other','看看你有哪些工作目录')).reply,/当前 · .*Red/)
  await assert.rejects(folders('remove',{id:another.id,confirm:true}),/绑定/)
  await folders('use',{id:another.id,confirm:true})
  assert.equal((await history('main')).folder,'Red')
  assert.equal((await history('pet')).folder,'Blue Lab')
  await run(['stop']);await run(['start'])
  assert.equal((await history('pet')).folder,'Blue Lab')
  assert.equal((await history('other')).folder,'Red')
  assert.equal((await history('main')).folderBound,false)
  await chat('pet','切换到 Red 项目')
  assert.ok((await chat('pet',approve,id)).replayed)
  assert.equal((await history('pet')).folder,'Red')
  await assert.rejects(preview('marker.txt'))
  await chat('pet','切回基础目录')
  assert.equal((await history('pet')).folder,'')
  await chat('pet','解除工作目录绑定')
  assert.equal((await history('pet')).folder,'Red')
  assert.equal((await history('pet')).folderBound,false)
  assert.equal((await history('other')).folderBound,true)
  assert.equal((await request(home,'conversation',{action:'history',session:'pet',remote:true})).folder,undefined)
})

test('registry ambiguity, replaced directories, host-only paths and cross-profile bindings',async t=>{
  const {home}=await sandbox(t)
  const db=new DatabaseSync(':memory:');t.after(()=>db.close())
  const base=join(dirname(home),'base')
  const instance=profile=>new Folders(home,{db,profile,config:{workspace:base}},()=>false)
  const x=instance('one'),y=instance('two')
  const chat=text=>x.prompt('local','main',text)
  const [left,right]=['left','right'].map(dir=>{
    const path=join(dirname(home),dir,'Twin')
    mkdirSync(path,{recursive:true})
    x.command('add',{path,confirm:true})
    return path
  })
  for(const input of ['分析一下 Twin 项目','切换到 Twin 项目'])assert.match(chat(input),/多个同名/)
  assert.match(chat('分析一下不存在的项目'),/未找到/)
  assert.equal(x.selected('main'),'base')
  assert.equal(chat('切换到 Sol'),undefined)
  assert.equal(x.prompt('telegram','main','查看工作目录'),undefined)
  assert.equal(x.prompt('telegram','main','切换到 '+left),undefined)
  assert.match(x.prompt('local','main','分析一下 '+left,true),/执行任务前/)
  assert.match(chat('切换到 '+left),/已切换/)
  assert.equal(x.current('main'),left)
  assert.equal(y.current('main'),base)
  assert.match(chat('把 '+right+' 加入工作目录并使用'),/已切换/)
  assert.equal(x.current('main'),right)
  renameSync(right,right+'-old');mkdirSync(right)
  assert.throws(()=>x.current('main'))
  assert.match(chat('分析一下 '+right),/不可用/)
  assert.equal(chat('解除绑定').includes('实例默认'),true)
  const path=join(dirname(home),'new-name')
  const code=chat('新建工作目录 '+path+' 并使用').match(/确认工作目录 (\w+)/)[1]
  assert.equal(x.list().requests[0].use,true)
  x.command('accept',{key:code,confirm:true})
  assert.equal(x.current('main'),path)
  assert.equal(x.current('other'),base)
  const dm=x.prompt('telegram','main','把 '+left+' 加入工作目录并使用')
  assert.ok(!dm.includes(code))
  assert.equal(x.list().requests[0].use,false)
})
