// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {mkdtempSync,rmSync} from 'node:fs'
import {join} from 'node:path'
import {tmpdir} from 'node:os'
import {Continuity} from '../src/continuity.mjs'
import {answer} from '../src/core.mjs'

const root='agent-fold'
const route={model:'test-model',providerId:'provider-PRIVATE',baseUrl:'https://PRIVATE.invalid'}
const budget={mode:'on',sampleAccepted:true,inputType:'text',actualInput:7500,
  outputReserve:600,historyTokens:4800,attachmentTokens:0,limit:10000}
const success={ok:true,tokensBefore:1200,tokensAfter:430,summary:'PRIVATE',throughMessageId:'PRIVATE'}

function open(t,filename=':memory:') {
  const db=new DatabaseSync(filename)
  t.after(()=>{if(db.isOpen)db.close()})
  return new Continuity({config:{workspace:'PRIVATE'},profile:'profile',db})
}
function configure(c,compact=4000,rotate=0) {
  return c.manage({},root,'policy',{compact,rotate})
}
function populate(c,count=4,size=1100,observation={route,budget}) {
  for(let i=0;i<count;i++)c.record(root,'x'.repeat(size),'done',false,observation)
}
test('only the chosen final assistant event provides the next budget signal',async()=>{
  const core={call:async()=>({events:[
    {type:'assistant.completed',runId:'run',payload:{budget:{actualInput:1},text:'tool',toolCalls:[{}]}},
    {type:'assistant.completed',runId:'run',payload:{budget,text:'final',answerRound:true}},
    {type:'assistant.completed',runId:'run',payload:{budget:{actualInput:2},text:'after'}},
    {type:'assistant.completed',runId:'other',payload:{budget:{actualInput:3},text:'other',answerRound:true}}
  ]})}
  const calls=[]
  assert.equal(await answer(core,root,'run',undefined,value=>calls.push(value)),'final')
  assert.deepEqual(calls,[budget])
})

test('accepted same-route budget advances an enabled policy once and never leaks model or summary',async t=>{
  const c=open(t),calls=[]
  const core={config:route,call:async(method,args)=>{calls.push([method,args]);return success}}
  await configure(c,100000)
  populate(c,4,100)
  for(const changed of [{model:'other'},{baseUrl:'https://other.invalid'},{providerId:'other'}]){
    await c.manage(core,root,'auto',{selection:{...route,...changed}})
  }
  assert.equal(calls.length,0)
  await c.manage(core,root,'auto')
  await c.manage(core,root,'auto')
  assert.equal(calls.length,1)
  assert.deepEqual(calls[0],['session.compact',{sessionId:root,workspaceId:'agent',keepTail:2}])
  const status=await c.manage(core,root,'status')
  assert.deepEqual(status.compaction,{status:'saved',at:status.compaction.at,tokensBefore:1200,
    tokensAfter:430,savedTokens:770,savedPercent:64.2})
  assert.equal(status.chars,0)
  assert.equal(status.turns,4)
  assert.ok(!JSON.stringify(status).includes('PRIVATE'))
  assert.ok(!JSON.stringify(c.folds.get(root,status)).includes('PRIVATE'))
  assert.equal(c.compaction('agent-elsewhere'),undefined)
  c.db.prepare('DELETE FROM threads WHERE scope=? AND root=?').run(c.scope,root)
  assert.equal(c.compaction(root),undefined)
})

test('off, observe, missing, transient and rejected signals never replace the character policy',async t=>{
  const c=open(t)
  const core={config:route,call:async()=>assert.fail('unexpected model call')}
  await configure(c,100000)
  for(const change of [{mode:'off'},{mode:'observe'},{actualInput:0},{limit:0},{sampleAccepted:false},
    {inputType:'image'},{attachmentTokens:5000},{historyTokens:300},{actualInput:300}]){
    populate(c,4,100,{route,budget:{...budget,...change}})
    await c.manage(core,root,'auto')
  }
  await configure(c,0)
  populate(c,4,20000)
  await c.manage(core,root,'auto')
  assert.equal(c.compaction(root),undefined)
})

test('no-gain cooldown survives a database reopen, unchanged retries, and new turns',async t=>{
  const temp=mkdtempSync(join(tmpdir(),'opencot-compaction-'))
  const file=join(temp,'tasks.sqlite')
  let c=open(t,file),calls=0
  t.after(()=>{
    if(c.db.isOpen)c.db.close()
    rmSync(temp,{recursive:true,force:true,maxRetries:4})
  })
  const core={config:route,call:async()=>{
    calls++
    return {ok:false,reason:'no_compression_gain',tokensBefore:50,tokensAfter:90,summary:'PRIVATE'}
  }}
  await configure(c)
  populate(c)
  await c.manage(core,root,'auto')
  const first=c.compaction(root)
  assert.equal(first.status,'no_gain')
  assert.equal(first.savedTokens,0)
  assert.equal(first.retryAt-first.at,60000)
  c.db.close()
  c=open(t,file)
  assert.deepEqual(c.compaction(root),first)
  await c.manage(core,root,'auto')
  c.db.exec('UPDATE thread_compaction SET retryAt=1')
  await c.manage(core,root,'auto')
  assert.equal(calls,1)
  populate(c,1)
  await c.manage(core,root,'auto')
  assert.equal(calls,2)
  const second=c.compaction(root)
  assert.equal(second.retryAt-second.at,120000)
  populate(c,1)
  await c.manage(core,root,'auto')
  assert.equal(calls,2)
  assert.equal(c.thread(root).turns,6)
  assert.ok(c.thread(root).chars>6000)
  const manual=await c.manage({call:async()=>success},root,'compact')
  assert.equal(manual.compaction.savedTokens,770)
  assert.equal(manual.compaction.retryAt,undefined)
})

test('oversized and failed summaries do not block rotation, alter the source, or carry into a new segment',async t=>{
  const c=open(t)
  const calls=[]
  const core={config:route,call:async method=>{
    calls.push(method)
    if(method==='session.rotate')return {ok:true,session:{id:root+'-rot-1'}}
    if(calls.length===1)throw Error('session.compact failed (PRIVATE).')
    return {ok:false,reason:'oversized_turn',tokensBefore:92119}
  }}
  await configure(c,4000,5)
  populate(c)
  const before=c.thread(root)
  await c.manage(core,root,'auto')
  assert.equal(c.compaction(root).status,'failed')
  await assert.rejects(c.manage(core,root,'compact'),/最近一轮/)
  assert.equal(c.compaction(root).status,'oversized')
  assert.deepEqual(c.thread(root),before)
  populate(c,1)
  const next=await c.manage(core,root,'auto')
  assert.equal(next.target,root+'-rot-1')
  assert.equal(next.turns,0)
  assert.equal(c.compaction(root),undefined)
  assert.deepEqual(calls,['session.compact','session.compact','session.rotate'])
})
