// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {join,dirname} from 'node:path'
import {randomUUID} from 'node:crypto'
import {existsSync,readFileSync} from 'node:fs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'

test('local workspace catalog owns permanent agents without changing chat directory',async t=>{
  const {home,run,init}=await sandbox(t)
  await run(init)
  await run(['start'])
  const call=(action,options)=>request(home,'folders',{action,options})
  const path=join(dirname(home),'notes')
  const data=await call('create',{path,confirm:true})
  const folder=data.folders.find(r=>r.path===path)
  assert.equal(data.folders.find(r=>r.id==='base').workspaceId,'agent')
  assert.equal(folder.workspaceId,undefined)
  const file=join(path,'.opencot','workspace.json')
  await assert.rejects(call('manage',{id:folder.id}))
  await assert.rejects(request(home,'folders',{remote:true,action:'manage',options:{id:folder.id,confirm:true}}))
  assert.equal(existsSync(file),false)
  const scope={id:folder.id,confirm:true}
  const {workspaceId}=await call('manage',scope)
  assert.equal(JSON.parse(readFileSync(file)).id,workspaceId)
  const options={...scope,workspaceId,name:'审查员',requestId:randomUUID()}
  const first=(await call('agent-create',options)).agents[0]
  assert.match(first.agentUid,/^[0-9a-f-]{36}$/)
  assert.deepEqual((await call('agent-create',options)).agents,[first])
  await assert.rejects(call('agent-create',{...options,name:'other'}))
  const pair=await call('agent-create',{...options,requestId:randomUUID()})
  assert.equal(pair.agents.length,2)
  assert.notEqual(pair.agents[0].agentUid,pair.agents[1].agentUid)
  const update={...scope,workspaceId,agentUid:first.agentUid,name:'新名字'}
  await assert.rejects(call('agent-rename',{...update,id:'base',workspaceId:'agent'}))
  await assert.rejects(call('agent-delete',{...update,workspaceId:'agent'}))
  const renamed=await call('agent-rename',update)
  assert.equal(renamed.agents.find(a=>a.agentUid===first.agentUid).name,'新名字')
  await run(['stop'])
  await run(['start'])
  assert.deepEqual((await call('manage',scope)).agents,renamed.agents)
  assert.equal((await call('list')).folders.find(r=>r.active).id,'base')
  assert.equal((await call('agent-delete',update)).agents.length,1)
  await assert.rejects(call('agent-create',options))
  assert.equal((await call('manage',scope)).agents.length,1)
})
