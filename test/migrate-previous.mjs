// SPDX-License-Identifier: MIT
// Set OPENCOT_PREVIOUS_CLI to a trusted 0.9.54 installation for a cross-version run.
// Both binaries share only a disposable profile and a local mock provider.
import {spawn} from 'node:child_process'
import {once} from 'node:events'
import assert from 'node:assert/strict'
import test from 'node:test'
import {mkdirSync} from 'node:fs'
import {dirname,join} from 'node:path'
import {request} from '../src/ipc.mjs'
import {sandbox} from './fixture.mjs'

const previous=process.env.OPENCOT_PREVIOUS_CLI
test('0.9.54 approved notes, nightly policy, session and pending batch survive migration',{skip:!previous,timeout:60000},async t=>{
  const x=await sandbox(t)
  async function old(args){
    const env={...process.env,OPENCOT_AGENT_HOME:x.home,NO_PROXY:'127.0.0.1'}
    for(const key of ['API_KEY','TELEGRAM_TOKEN','FALLBACK_API_KEY'])delete env['OPENCOT_AGENT_'+key]
    const child=spawn(process.execPath,[previous,...args,'--json'],{env,windowsHide:true,timeout:30000})
    let text='',err=''
    child.stdout.on('data',b=>text+=b)
    child.stderr.on('data',b=>err+=b)
    child.stdin.end()
    assert.equal((await once(child,'close'))[0],0,err)
    return JSON.parse(text)
  }
  await old([...x.init,'--auth','none'])
  await old(['start'])
  assert.equal((await old(['status'])).version,'0.9.54')
  await old(['memory','add','项目：北风工程：等待测试'])
  await old(['studio','auto'])
  await old(['chat','决策：春季发布使用蓝色封面','--session','release'])
  const [candidate]=await old(['fact','list'])
  await old(['fact','private',candidate.id])
  const path=join(dirname(x.home),'existing project')
  mkdirSync(path)
  const folders=(action,options)=>request(x.home,'folders',{action,options})
  const added=(await folders('add',{path,confirm:true})).folders[1]
  await folders('use',{id:added.id,confirm:true})
  await old(['stop'])
  await x.run(['start'])
  assert.equal((await x.run(['status'])).version,'0.9.55')
  const upgraded=await folders('list')
  assert.ok(upgraded.folders.some(f=>f.id===added.id&&f.path===path&&f.active&&f.available&&!f.bindings))
  const inherited=await request(x.home,'conversation',{action:'history',session:'release'})
  assert.equal(inherited.folder,'existing project')
  assert.equal(inherited.folderBound,false)
  await folders('use',{id:'base',confirm:true})
  const info=await x.run(['library','list'])
  assert.equal(info.reflection.nightly,true)
  assert.equal(info.reflection.enabled,true)
  assert.equal(info.reflection.pending,1)
  assert.ok(info.counts.projects&&info.counts.decisions)
  assert.match((await x.run(['library','show','project'])).body,/北风工程/)
  assert.equal((await x.run(['fact','list']))[0].id,candidate.id)
  await x.run(['chat','决策：春季发布改用绿色封面','--session','release'])
  const next=(await x.run(['fact','list'])).find(f=>f.state==='review')
  await x.run(['fact','private',next.id])
  const d=await x.run(['library','show','decision'])
  assert.match(d.body,/绿色/)
  assert.doesNotMatch(d.body,/蓝色/)
  await x.run(['chat','继续上次的数据库迁移','--session','other'])
  assert.doesNotMatch(JSON.stringify(x.calls.at(-1)),/绿色封面|蓝色封面/)
})
