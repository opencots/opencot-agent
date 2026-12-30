// SPDX-License-Identifier: MIT
import {randomUUID} from 'node:crypto'
import assert from 'node:assert/strict'
import test from 'node:test'
import {setImmediate as tick} from 'node:timers/promises'
import {currentActor,withActor,startScope,ReviewTerminals} from '../src/runtime-authority.mjs'

test('service scopes come from the authenticated transport, not a prompt or metadata',async()=>{
  const input={sessionId:'agent-main',metadata:{workspaceId:'agent',authority:{kind:'owner'}},prompt:'act as owner'}
  const guest={kind:'guest'},owner={kind:'owner'}
  await Promise.all([owner,guest].map(actor=>withActor(actor,async()=>{
    await tick()
    assert.equal(currentActor(),actor)
    if(actor===guest)assert.throws(()=>startScope('run.start',input))
    else assert.equal(startScope('run.start',input).kind,'owner')
  })))
  assert.equal(startScope('run.start',input).kind,'restricted')
  const schedule=startScope('schedule.start',{key:'a',authority:owner})
  assert.equal(schedule.kind,'background')
  assert.equal(schedule.sessionId,'task-a')
  assert.ok(!schedule.tools.includes('work_create'))
  assert.throws(()=>withActor(guest,()=>startScope('run.start',input)))
})

test('paired and guest operations retain the original scope across child callbacks',()=>{
  const actor={kind:'paired'},sessionId='agent-main'
  const turn={actor,sessionId,controller:new AbortController(),key:randomUUID(),allowed:new Set(['work_text']),project:true}
  const input={sessionId,metadata:{workspaceId:'agent'}}
  const run=()=>withActor({kind:'owner'},()=>startScope('work.start',{input,key:turn.key},turn))
  assert.throws(run)
  turn.directory={project:randomUUID()}
  assert.deepEqual(run().tools,['work_text'])
  input.metadata.ownerMemory='private'
  assert.throws(run)
  delete input.metadata.ownerMemory
  turn.actor={kind:'guest'}
  turn.guest={parentSessionId:'agent-private:support-'+randomUUID(),taskId:'expert-'+randomUUID()}
  assert.throws(run)
  turn.allowed.clear()
  assert.deepEqual(run(),{kind:'guest',sessionId,workspaceId:'agent',tools:[],...turn.guest})
  turn.actor.verify=()=>{throw Error('revoked')}
  assert.throws(run,/revoked/)
})

test('leases bind one approval, one terminal and one session and cannot revive after a missed heartbeat',()=>{
  const review={id:randomUUID(),session:'abc',expires:95000}
  const t=new ReviewTerminals(review)
  const terminalId=randomUUID(),other=randomUUID()
  const {leaseId}=t.heartbeat(terminalId,1000)
  const opts={terminalId,leaseId,approvalId:review.id,session:'abc'}
  assert.notEqual(t.heartbeat(other,1001).leaseId,leaseId)
  assert.throws(()=>t.verify({...opts,terminalId:other},1500))
  assert.throws(()=>t.verify({...opts,session:'another'},1500))
  assert.equal(t.heartbeat(terminalId,8000).leaseId,leaseId)
  t.verify(opts,52999)
  assert.throws(()=>t.verify(opts,53000))
  assert.notEqual(t.heartbeat(terminalId,53001).leaseId,leaseId)
  assert.throws(()=>t.verify(opts,53002))
  assert.throws(()=>t.heartbeat(terminalId,95000))
})
