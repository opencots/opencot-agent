// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {setImmediate as tick} from 'node:timers/promises'
import {isChangeRequest,parseChangeRequest,parseBatchOutput} from '../src/change-request.mjs'
import {buildProposal} from '../src/project-changes.mjs'
import {CodexWorker,askCodex,codexInput} from '../src/codex-executor.mjs'

test('only a leading explicit delegation starts a change and paths remain literal',()=>{
  assert.deepEqual(parseChangeRequest('维特，让 Codex 修改 "src/计 算.js" 和 b.ts：拒绝零数量'),
    {files:['src/计 算.js','b.ts'],instruction:'拒绝零数量'})
  assert.deepEqual(parseChangeRequest('Ask Codex to modify \x60a x.js\x60, b.js and c.js: Fix quantities'),
    {files:['a x.js','b.js','c.js'],instruction:'Fix quantities'})
  assert.deepEqual(parseChangeRequest('/codex a.js: fix it'),{files:['a.js'],instruction:'fix it'})
  for(const prompt of ['如何让 Codex 修改 a.js','> /codex a.js: note','tell me about Codex','/codexx','codeX review a.js'])
    assert.equal(isChangeRequest(prompt),false)
  for(const prompt of ['/codex','/codex a.js','/codex a.js: Describe the changes','/codex a.js: 请填写修改要求',
    '/codex a.js: password=example','/codex a.js,b.js,c.js,d.js,e.js,f.js,g.js: fix'])
    assert.throws(()=>parseChangeRequest(prompt))
})

test('a batch must exactly cover the approved paths, in any response order',()=>{
  const sources=['a.js','b.js'].map((file,i)=>({file,text:'return '+i+'\n'}))
  const [a,b]=sources.map(({file},i)=>({file,edits:[{before:String(i),after:String(i+1)}]}))
  const parse=files=>parseBatchOutput(sources,JSON.stringify({files}),buildProposal)
  const out=parse([b,a])
  assert.deepEqual(out.map(row=>row.file),['a.js','b.js'])
  assert.match(out[0].candidate.diff,/\+return 1/)
  for(const files of [[a],[a,a],[a,b,b],[a,{...b,file:'other.js'}],[a,{...b,shell:'run'}],[a,{...b,edits:[]}]])
    assert.throws(()=>parse(files))
  assert.throws(()=>parseBatchOutput(sources,JSON.stringify({files:[a,b],extra:true}),buildProposal))
  assert.throws(()=>parseBatchOutput(sources,JSON.stringify({files:[a,b]}),()=>({diff:'文'.repeat(8193)})))
})

const files=[{file:'a.js',source:'return 1\n'}]
const start=()=>({step:'start',instruction:'fix',id:randomUUID(),files})
test('proposal worker refuses concurrent, cancelled and previously consumed jobs',async t=>{
  let attempts=0,signal
  const worker=new CodexWorker(async(_,s)=>{attempts++;signal=s;return 'valid'},async()=>({}))
  t.after(()=>worker.close())
  const one=start(),two=start()
  assert.equal(worker.exchange(one).state,'busy')
  assert.throws(()=>worker.exchange(two))
  await tick()
  assert.throws(()=>worker.exchange({step:'cancel',id:two.id}))
  assert.deepEqual(worker.exchange({step:'poll',id:one.id}),{state:'done',output:'valid'})
  assert.throws(()=>worker.exchange(one))
  worker.exchange(two)
  await tick()
  assert.equal(worker.exchange({step:'cancel',id:two.id}).state,'cancelled')
  assert.equal(signal.aborted,true)
  assert.throws(()=>worker.exchange(two))
  assert.equal(attempts,2)
  assert.throws(()=>codexInput('fix',[{file:'a.js',source:'文'.repeat(11000)}]))
})

test('lost polling cancels the user side and never submits another attempt',async t=>{
  t.mock.timers.enable({apis:['setTimeout']})
  let signal
  const worker=new CodexWorker(async(_,s)=>{signal=s;return new Promise(()=>{})},async()=>({}))
  t.after(()=>worker.close())
  const request=start()
  worker.exchange(request)
  await tick()
  t.mock.timers.tick(16001)
  assert.equal(signal.aborted,true)
  assert.throws(()=>worker.exchange(request))
  assert.throws(()=>worker.exchange({step:'poll',id:request.id}))
})

test('an aborted wait sends a matching cancel without resending sources',async()=>{
  const controller=new AbortController(),packets=[]
  const worker={async proposal(packet){
    packets.push(packet)
    if(packet.step==='start')controller.abort()
    return {state:'busy'}
  }}
  await assert.rejects(askCodex(worker,'fix',files,controller.signal,()=>{}),{name:'AbortError'})
  assert.equal(packets.length,2)
  assert.deepEqual(packets[1],{step:'cancel',id:packets[0].id})
})
