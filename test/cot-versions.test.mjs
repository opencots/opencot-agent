// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {generateKeyPairSync,sign} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {CotRuntime,compileCot,hostedBytes} from '../src/cot-runtime.mjs'
import {ToolWorker,canSleep} from '../src/tool-worker.mjs'
import {official} from '../src/plugin-store.mjs'

function bundle(version='1.0.0',keys){
  const role=name=>'---\nname: '+name+'\nmodel: user\npermission: ask\n---\nReview '+version
  const value={publisher:'studio',name:'review',version,opencot:{agent:'agents/lead.md',specVersion:'1.0',
    capabilities:['agent.hosted','session.remote'],hosted:{remote:true},
    experts:[{agent:'agents/reviewer.md'}],crew:{name:'Quality',members:['agent.reviewer'],lead:'agent.reviewer',
      budget:2,minutes:10,objective:'Check changes'}},
    files:{'agents/lead.md':role('Lead'),'agents/reviewer.md':role('Reviewer')}}
  if(keys)value.proof={key:keys.publicKey.export({format:'der',type:'spki'}).toString('base64'),
    signature:sign(null,hostedBytes(value),keys.privateKey).toString('base64')}
  return value
}
const d={project:'p',registration:'r',fingerprint:'f'}
function setup(t){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  db.exec('CREATE TABLE chat_lifecycle(scope,name,purged);CREATE TABLE expert_auto_seen(a,b,c);CREATE TABLE expert_auto_policy(a,b,c,d,e,f,g)')
  const options={db,profile:'local',folders:{checkDesktop:()=>{}}}
  const cot=new CotRuntime(options)
  const view=b=>cot.preview(d,'owner',b,true)
  const install=(b,extra)=>cot.install(d,'owner',b,id=>({name:'wb-'+id.replaceAll('-','')}),extra)
  return {db,cot,view,install,options}
}
test('v1 previews reject conflict before install, v2 coexistence preserves old chats, fork and rollback',async t=>{
  const {db,cot,view,install,options}=setup(t)
  const a=bundle(),b=bundle('1.1.0')
  assert.equal(view(a).decision,'create')
  const first=await install(a)
  const old=cot.find(first.name)
  cot.bindChild('fork',first.name,old)
  assert.throws(()=>cot.preview(d,'owner',b),/冲突/)
  assert.equal(view(b).decision,'version-conflict')
  assert.equal(view(b).trust,'unsigned')
  await assert.rejects(install(b))
  await assert.rejects(install(b,{coexist:true}))
  const revision=view(b).revision
  const second=await install(b,{coexist:true,cotRevision:revision,cotProtocol:2})
  assert.match(second.title,/1\.1\.0/)
  assert.notEqual(second.experts[0].agentUid,first.experts[0].agentUid)
  assert.deepEqual(new CotRuntime(options).read({...d,cotSession:'fork'}),JSON.parse(old.snapshot))
  assert.equal((await install(a)).name,first.name)
  await assert.rejects(install(b,{cotRevision:revision}),/重新预检/)
  const changed=bundle()
  changed.files['agents/lead.md']+='!'
  assert.equal(view(changed).decision,'content-conflict')
  await assert.rejects(install(changed,{coexist:true,cotRevision:view(changed).revision}))
  assert.equal(cot.projectCrews(d,'owner').length,2)
  assert.deepEqual(cot.projectCrews(d,'owner')[0].roles,[{memberId:'agent.reviewer',roleName:'Reviewer',lead:true}])
  for(const k of Object.keys(d))assert.deepEqual(cot.projectCrews({...d,[k]:'other'},'owner'),[])
  assert.deepEqual(cot.projectCrews(d,'other'),[])
  db.prepare('INSERT INTO chat_lifecycle VALUES(?,?,1)').run('local',first.name)
  assert.equal(view(a).decision,'rebuild')
  const rebuilt=await install(a)
  assert.notEqual(rebuilt.name,first.name)
  assert.equal(rebuilt.experts[0].agentUid,first.experts[0].agentUid)
  assert.equal(cot.find('fork').digest,old.digest)
})
test('a failed create reserves its identity but does not expose a team template before a successful retry',async t=>{
  const {cot,view,install}=setup(t)
  let pending
  await assert.rejects(cot.install(d,'owner',bundle(),id=>{pending=id;throw Error('interrupted')}))
  assert.deepEqual(cot.projectCrews(d,'owner'),[])
  assert.equal(view(bundle()).decision,'create')
  assert.equal((await install(bundle())).name,'wb-'+pending.replaceAll('-',''))
  assert.equal(cot.projectCrews(d,'owner').length,1)
})
test('signed hosted text pins publisher key, rejects altered text, unknown keys and crew authority',async t=>{
  const {view,install}=setup(t)
  const key=generateKeyPairSync('ed25519'),first=bundle('1.0.0',key)
  assert.equal(view(first).trust,'first-use')
  await install(first)
  assert.equal(view(bundle('1.1.0',key)).trust,'pinned')
  for(const b of [bundle('1.1.0'),bundle('1.1.0',generateKeyPairSync('ed25519'))]){
    assert.equal(view(b).decision,'publisher-conflict')
    await assert.rejects(install(b,{coexist:true,cotRevision:view(b).revision}))
  }
  first.files['agents/lead.md']+='changed'
  assert.throws(()=>compileCot(first),/签名/)
  for(const extra of [{grant:true},{members:['agent.unknown']},{objective:'C:/files'},{name:'api-key=123'},{budget:10000}]){
    const b=bundle()
    Object.assign(b.opencot.crew,extra)
    assert.throws(()=>compileCot(b))
  }
})
test('diagnostics expose no prompts, share a single cold start and prevent sleep with subscriptions',async()=>{
  const meta=official.get('tools')
  assert.equal(canSleep({...meta,subscriptions:['events']},meta),false)
  const pending=Promise.withResolvers()
  const tool=new ToolWorker(()=>({ready:{promise:Promise.resolve(true)},request:()=>pending.promise,stop(){}}))
  const calls=[tool.request('SECRET'),tool.request('SECRET')]
  assert.equal(tool.diagnostics.inFlight,2)
  assert.equal(tool.diagnostics.wakes,1)
  assert.equal(tool.diagnostics.lastWake,'request')
  assert.ok(!JSON.stringify(tool.diagnostics).includes('SECRET'))
  pending.resolve()
  await Promise.all(calls)
  assert.equal(typeof tool.diagnostics.coldStartMs,'number')
  assert.equal(tool.diagnostics.inFlight,0)
  await tool.stop()
})
