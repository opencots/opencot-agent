// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createHash} from 'node:crypto'
import {readFile,realpath,writeFile} from 'node:fs/promises'
import {join,dirname} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {cliOptions,readReply} from '../src/engine-runner.mjs'
import {operation,permitted} from '../src/web-access.mjs'
import {benchmark,cases} from '../src/evaluation.mjs'

const digest=b=>createHash('sha256').update(b).digest('hex')
const json=x=>({input:JSON.stringify(x)})
test('runtime delegates text only and rejects incomplete or tool-bearing output',()=>{
  for(const kind of ['codex','claude']){
    const args=cliOptions(kind,'sample')
    assert.ok(args.includes('sample'))
    assert.ok(args.includes(kind==='codex'?'read-only':'--bare'))
    assert.throws(()=>readReply(kind,'{"status":"completed"}'))
  }
  const item=type=>JSON.stringify({type:'item.completed',item:{type,text:'answer'}})
  const success=item('agent_message')+'\n{"type":"turn.completed"}'
  assert.equal(readReply('codex',success),'answer')
  assert.throws(()=>readReply('codex',item('command_execution')+'\n'+success))
  assert.equal(readReply('claude','{"type":"result","subtype":"success","result":"yes"}'),'yes')
  for(const op of ['register','unlock','run','evaluate','enable','disable','scores','list'])
    assert(!permitted('owner',operation('runtime',{action:op})))
})

test('benchmark records counts and timings without saving provider output',async()=>{
  const replies=[JSON.stringify(cases[0].answer),'{"total":13}','hidden-response']
  const result=await benchmark({id:'native'},async()=>replies.shift(),new AbortController().signal)
  assert.equal(result.passed,1)
  assert.deepEqual(result.results.map(r=>r.status),['passed','mismatch','format'])
  assert(!JSON.stringify(result).includes('hidden-response'))
})

test('CLI enrollment is private, disabled by default, revocable and never stores an unlocked API key',{timeout:60000},async t=>{
  const {run,home,init}=await sandbox(t)
  await run(init);await run(['start'])
  const entry=await realpath(process.execPath)
  const args=json({kind:'claude',entry,sha256:digest(await readFile(entry)),model:'test-model'})
  await run(['runtime','register','tester','--confirm'],args)
  const list=async()=> (await run(['runtime','list'])).engines[0]
  assert.equal((await list()).enabled,false)
  await assert.rejects(request(home,'runtime',{remote:true,action:'list'}))
  await run(['runtime','enable','tester','--confirm'])
  assert.equal((await list()).ready,false)
  await run(['runtime','unlock','tester','--confirm'],json({apiKey:'test-phrase-do-not-persist'}))
  assert.equal((await list()).ready,true)
  const {ticket}=await run(['runtime','review','tester'],json({input:'abc'}))
  await run(['runtime','disable','tester','--confirm'])
  await run(['runtime','run','tester',ticket,'--confirm'],{fail:true})
  await run(['runtime','enable','tester','--confirm'])
  await run(['runtime','unlock','tester','--confirm'],json({apiKey:'test-phrase-do-not-persist'}))
  await run(['stop']);await run(['start'])
  assert.equal((await list()).ready,false)
  await run(['runtime','remove','tester','--confirm'])
  assert.equal((await run(['runtime','list'])).engines.length,0)
})

test('native benchmark uses only the fixed suite, no previous prompt or personal data',{timeout:60000},async t=>{
  const replies=cases.map(c=>JSON.stringify(c.answer))
  const {run,init,calls}=await sandbox(t,()=>({role:'assistant',content:replies.shift()}))
  await run(init);await run(['start'])
  const report=await run(['runtime','evaluate','native','--confirm'])
  assert.equal(report.passed,3)
  assert.equal(calls.length,3)
  assert.equal((await run(['runtime','scores'])).scores[0].total,3)
})

const docker=process.env.OPENCOT_TEST_DOCKER,image=process.env.OPENCOT_TEST_IMAGE
test('isolated Docker backend, one-use approval and supervised planner → container → reviewer',{timeout:120000,skip:!docker||!image},async t=>{
  const plan={steps:[{title:'汇总',task:'整理资料',level:'simple',method:'处理'}],checks:['已检查']}
  const {run,init,home,calls}=await sandbox(t,(_data,prompt)=>({role:'assistant',content:JSON.stringify(
    prompt.includes('【规划】')?plan:{results:[{pass:true,note:'已验证',quote:'isolated'}]})}))
  await run(init);await run(['start'])
  const entry=join(await realpath(dirname(home)),'engine.mjs')
  const script="import {networkInterfaces} from 'node:os';import {existsSync,writeFileSync} from 'node:fs';"+
    "if(process.getuid()!==65534||Object.keys(networkInterfaces()).some(x=>x!=='lo')||existsSync('/var/run/docker.sock')||process.env.OPENCOT_AGENT_API_KEY)throw Error();"+
    "try{writeFileSync('/host-check','unsafe');process.exit(9)}catch{};console.log('isolated '+input.length)"
  await writeFile(entry,script)
  const cfg={entry,sha256:digest(script),kind:'docker',image,docker,clientSha256:digest(await readFile(docker))}
  await run(['runtime','register','safe','--confirm'],json(cfg))
  await run(['runtime','enable','safe','--confirm'])
  const ticket=async()=> (await run(['runtime','review','safe'],json({input:'ok'}))).ticket
  const key=await ticket()
  const call=['runtime','run','safe',key,'--confirm']
  assert.equal((await run(call)).output,'isolated 2')
  await run(call,{fail:true})
  const opt={input:'请处理',runtime:'safe'}
  await run(['studio','goal'],{...json(opt),fail:true})
  await run(['studio','preview'],{...json({...opt,continuous:true}),fail:true})
  const p=await run(['studio','preview'],json(opt))
  assert.equal(p.runtime.kind,'docker')
  const {id}=await run(['studio','submit',p.ticket])
  let detail
  for(let i=0;i<40;i++){
    detail=await run(['studio','show',id])
    if(!['queued','running'].includes(detail.state))break
    await wait(400)
  }
  assert.equal(detail.state,'completed',detail.reason)
  assert.equal(detail.calls[1].engine,'docker')
  assert.match(detail.answer,/^isolated /)
  assert.equal(calls.length,2)
  const current=await ticket()
  await writeFile(entry,'console.log(1)')
  await run(['runtime','run','safe',current,'--confirm'],{fail:true})
})
