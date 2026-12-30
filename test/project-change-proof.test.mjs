// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {createHash,randomUUID} from 'node:crypto'
import {DesktopRelay} from '../src/native-desktop.mjs'
import {SuiteWorker,executeEngine} from '../src/engine-runner.mjs'
import {runController} from '../src/user-executor.mjs'
import {mkdtempSync,readFileSync,realpathSync,rmSync,writeFileSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {projectRecovery} from '../src/chat-recovery.mjs'
import {ProjectProof,verifyChanges,verifyInputs,viaExecutor} from '../src/project-change-proof.mjs'
import {applyBatch} from '../src/project-change-batch.mjs'
import {propose,readSource} from '../src/project-change-files.mjs'

const sample={spec:{file:'price.js'},before:{text:'export const price=2'},candidate:{text:'export const price=3'},
  signal:new AbortController().signal,verify(){}}
const policy={runner:{kind:'docker'},required:true}
for(const [base,next,tests,blocked] of [[true,true,'passed',false],[true,false,'regression',true],
  [false,true,'fixed',false],[false,false,'baseline-failed',true]]){
  test('pinned suite classifies '+tests,async()=>{
    const answers=[base,next],received=[]
    const invoke=async(ref,input)=>{
      assert.equal(ref.kind,'docker')
      received.push(JSON.parse(input))
      return JSON.stringify({passed:answers.shift()})
    }
    const e=await verifyChanges(sample,{invoke},policy)
    assert.equal(e.tests,tests)
    assert.equal(e.blocked,blocked)
    assert.deepEqual(received.map(x=>x.files[0].text),[sample.before.text,sample.candidate.text])
  })
}
test('syntax, invalid test outputs and isolation failures cannot be approved when required',async()=>{
  const malformed=async()=>'{"passed":false,"passed":true}'
  const bad=await verifyChanges({...sample,candidate:{text:'export const = ?'}},{invoke:malformed},policy)
  assert.equal(bad.syntax,'failed')
  assert.equal(bad.blocked,true)
  assert.equal(bad.reason,'malformed')
  const missing=await verifyChanges(sample,{invoke:()=>{throw Error('private runner path')}},policy)
  assert.equal(missing.blocked,true)
  assert.equal(missing.reason,'unavailable')
  const id='b53c41b0-643e-4e8c-8610-84077740d1c1'
  const view=projectRecovery({available:true,epoch:id,cursor:0,activeRuns:[],tools:[],tasks:[]},
    {change:{token:id,state:'pending'},changeEvidence:{...missing,debug:'private runner path'}})
  assert.deepEqual(view.changeEvidence,missing)
  assert.doesNotMatch(JSON.stringify(view),/private runner path/)
})

test('interrupted undo reconciles a published prefix without replaying, and never overwrites an intervening edit',t=>{
  const root=realpathSync.native(mkdtempSync(join(tmpdir(),'oc-undo-')))
  const db=new DatabaseSync(':memory:')
  t.after(()=>{db.close();rmSync(root,{recursive:true,force:true})})
  db.exec('CREATE TABLE project_changes(profile TEXT,id TEXT,scope TEXT,session TEXT,state TEXT,decision TEXT)')
  const tasks={plugins:{vault:{open:value=>JSON.parse(value)}},workbench:{
    scope:()=>({uid:'uid',directory:{project:'test'}}),inbox:{checkVisible(){}},ownership:{validateThread(){}}
  },ownerWork:{currentRoot:()=>root}}
  const core={assistant:{agentUid:'uid'}}
  const service=new ProjectProof({db,profile:'p',tasks})
  const project=service.project(core,'session')
  const {version}=service.configure(project,{confirm:true,retain:true})
  for(const id of ['prefix','all','external','stale','expired']){
    const inverse=['a.js','b.js'].map(file=>{
      writeFileSync(join(root,file),'now')
      return {file,before:readSource(root,file),candidate:propose('now','earlier')}
    })
    const receipts=applyBatch(root,id==='all'?inverse:inverse.slice(0,1),()=>true)
    if(id==='external')writeFileSync(join(root,'a.js'),'external')
    db.prepare('INSERT INTO project_changes VALUES(?,?,?,?,?,?)').run('p',id,'s','session','done','approve-change')
    db.prepare('INSERT INTO change_points VALUES(?,?,?,?,?,?)').run('p',id,project,'undoing',Date.now()+(id==='expired'?-10:60000),
      JSON.stringify({inverse,receipts,origin:'s',policy:id==='stale'?'previous':version}))
    service.save(id,{syntax:'passed',tests:'not-run',write:'written',review:'accepted',blocked:false,required:false})
    service.prune()
    if(id==='expired')assert.equal(db.prepare("SELECT 1 FROM change_points WHERE id='expired'").get(),undefined)
    service.recoverUndo(core,()=>'s')
    service.recoverUndo(core,()=>'s')
    assert.equal(readSource(root,'a.js').text,id==='external'?'external':id==='prefix'?'now':'earlier')
    assert.equal(service.get(id).write,id==='all'?'rolled-back':id==='prefix'?'written':'conflict')
  }
})

test('explicit read-only dependencies are identical in both isolated inputs and bound through publication',async t=>{
  const root=realpathSync.native(mkdtempSync(join(tmpdir(),'oc-proof-')))
  const db=new DatabaseSync(':memory:')
  t.after(()=>{db.close();rmSync(root,{recursive:true,force:true})})
  writeFileSync(join(root,'tax.js'),'export const tax=0.1')
  writeFileSync(join(root,'other.js'),'private unrelated text')
  const inputs=[]
  const engines={pin:id=>({kind:'docker',id}),invoke:async(_ref,input)=>{
    inputs.push(JSON.parse(input))
    return '{"passed":true}'
  }}
  const store=new ProjectProof({db,profile:'a',engines})
  const configure=dependencies=>store.configure('project',{confirm:true,required:true,engine:'suite',dependencies})
  for(const paths of [['../tax.js'],['D:/tax.js'],['tax.js','TAX.js'],['.git/tax.js'],['a//b.js'],['a\\b.js'],['./tax.js']])
    assert.throws(()=>configure(paths))
  const policy=configure(['tax.js'])
  const job={...sample,ctx:{root},policy}
  const result=await verifyChanges(job,engines,policy)
  assert.equal(result.tests,'passed')
  assert.equal(inputs.length,2)
  assert.deepEqual(inputs[0].files.map(e=>e.file),['price.js','tax.js'])
  assert.deepEqual(inputs[0].files[1],inputs[1].files[1])
  assert.notEqual(inputs[0].files[0].text,inputs[1].files[0].text)
  assert.doesNotMatch(JSON.stringify(inputs),/private unrelated/)
  verifyInputs(job)
  writeFileSync(join(root,'tax.js'),'export const tax=0.2')
  assert.throws(()=>verifyInputs(job))
  await assert.rejects(verifyChanges(job,engines,configure(['price.js'])))
  writeFileSync(join(root,'tax.js'),'const password="private"')
  await assert.rejects(verifyChanges(job,engines,policy))
  assert.equal(inputs.length,2)
})

test('service delegates only the pinned isolated tests, declines extra host arguments and refuses revoked or offline relays',async t=>{
  const temp=realpathSync.native(mkdtempSync(join(tmpdir(),'oc-suite-')))
  const db=new DatabaseSync(':memory:')
  t.after(()=>{db.close();rmSync(temp,{recursive:true,force:true})})
  const script='console.log(JSON.stringify({passed:true}))',entry=join(temp,'approved.mjs')
  writeFileSync(entry,script)
  const worker=new DesktopRelay(()=>{}),agentUid=randomUUID(),ready=Promise.withResolvers()
  const executor={enabled:true,online:true,revocations:3,pc:{runtime:{nativeWorker:worker}}}
  const pin={kind:'docker',id:'suite',sha256:createHash('sha256').update(script).digest('hex'),
    image:'sha256:'+'a'.repeat(64),clientSha256:'b'.repeat(64)}
  const events=[],calls=[]
  const call=async(action,id,options)=>{
    if(action==='discover')return {enabled:true,agentUid,projectSuite:1}
    if(action==='attach'){
      worker.projectSuite=options.projectSuite===1
      ready.resolve()
      return {id:worker.id,agentUid}
    }
    if(action==='next'){
      const row=await worker.poll(id,options)
      if(row.packet)events.push(row.packet)
      return row
    }
  }
  const suite=new SuiteWorker(async args=>{
    calls.push(args)
    return JSON.stringify({passed:JSON.parse(args.input).files[0].text.includes('price=3')})
  })
  const controller=runController(call,new AbortController().signal,{
    open:()=>({call:async()=>({ready:true}),close(){}}),suiteWorker:()=>suite})
  const engines={verify:()=>({...pin,entry}),pin:()=>pin,workspace:join(temp,'workspace'),
    withLock:(signal,fn)=>fn(signal),invoke:()=>assert.fail('host fallback')}
  const service=new ProjectProof({db,profile:'p',engines})
  service.executor=executor
  const config=()=>service.configure('test',{engine:'suite',required:true,confirm:true},true)
  try{
    await ready.promise
    const policy=config()
    assert.equal(policy.relay,3)
    const job={...sample,core:{service:true},suiteExecutor:executor,policy}
    const result=await verifyChanges(job,engines,policy)
    assert.equal(result.tests,'fixed')
    job.evidence=result
    assert.equal(calls.length,2)
    assert.ok(events.every(p=>p.op==='project-suite'&&!p.args.docker&&!p.args.entry))
    assert.doesNotMatch(JSON.stringify(events),/oc-suite-|workspace/)
    assert.throws(()=>suite.exchange(calls[0]))
    assert.throws(()=>suite.exchange({...calls[0],id:randomUUID(),docker:'unsafe'}))
    assert.throws(()=>suite.exchange({...calls[0],id:randomUUID(),script:'not approved'}))
    assert.throws(()=>suite.exchange({...calls[0],id:randomUUID(),image:'untrusted:latest'}))
    verifyInputs(job)
    executor.revocations++
    assert.throws(()=>verifyInputs(job))
    const offline=await verifyChanges({...sample,core:{service:true},suiteExecutor:executor,policy},engines,policy)
    assert.equal(offline.tests,'not-run')
    assert.equal(offline.blocked,true)
    executor.online=false
    assert.throws(config)
    assert.equal(calls.length,2)
  }finally{
    worker.close()
    await controller
  }
})

const docker=process.env.OPENCOT_TEST_DOCKER,image=process.env.OPENCOT_TEST_IMAGE
test('real Windows user relay runs two isolated pinned snapshots with one selected dependency',
  {timeout:65000,skip:!docker||!image||process.platform!=='win32'},async t=>{
  const base=realpathSync.native(mkdtempSync(join(tmpdir(),'oc-docker-proof-')))
  t.after(()=>rmSync(base,{recursive:true,force:true}))
  const entry=join(base,'suite.mjs')
  const script=`import {networkInterfaces} from 'node:os'
    import {existsSync} from 'node:fs'
    if(process.getuid()!==65534||Object.keys(networkInterfaces()).some(x=>x!=='lo')||
      existsSync('/var/run/docker.sock')||process.env.OPENCOT_AGENT_API_KEY)throw Error()
    const {files}=JSON.parse(input)
    if(files.length!==2||files[0].file!=='price.js'||files[1].file!=='tax.js')throw Error()
    const data=files[0].text+'\\n'+files[1].text
    const {price,tax}=await import('data:text/javascript;base64,'+Buffer.from(data).toString('base64'))
    console.log(JSON.stringify({passed:price+tax===4}))`
  writeFileSync(entry,script)
  writeFileSync(join(base,'tax.js'),'export const tax=1')
  writeFileSync(join(base,'not-approved.js'),'not included')
  const digest=data=>createHash('sha256').update(data).digest('hex')
  const runner={kind:'docker',image,clientSha256:digest(readFileSync(docker)),sha256:digest(script)}
  const worker=new DesktopRelay(()=>{}),agentUid=randomUUID(),ready=Promise.withResolvers()
  const executor={enabled:true,online:true,revocations:2,pc:{runtime:{nativeWorker:worker}}}
  const call=async(action,id,options)=>{
    if(action==='discover')return {enabled:true,agentUid,projectSuite:1}
    if(action==='attach'){
      worker.projectSuite=options.projectSuite===1
      ready.resolve()
      return {id:worker.id,agentUid}
    }
    if(action==='next')return worker.poll(id,options)
  }
  const controller=runController(call,new AbortController().signal,{
    open:()=>({call:async()=>({ready:true}),close(){}})})
  const policy={runner,required:true,relay:2,dependencies:['tax.js']}
  const engines={verify:()=>({...runner,entry}),workspace:join(base,'workspace'),withLock:(s,fn)=>fn(s)}
  try{
    await ready.promise
    const result=await verifyChanges({...sample,core:{service:true},suiteExecutor:executor,policy,ctx:{root:base}},engines,policy)
    assert.equal(result.tests,'fixed',JSON.stringify(result))
    // A success-shaped stdout and a non-zero exit can never pass. The
    // failure record may keep the exit status but neither output stream.
    const failing='console.log(JSON.stringify({passed:true}));console.error("private failure");process.exitCode=17'
    writeFileSync(entry,failing)
    const badRunner={...runner,sha256:digest(failing),entry,docker}
    const local={...engines,verify:()=>badRunner}
    const input=JSON.stringify({files:[{file:'price.js',text:'a'}]})
    const check=error=>error.exitCode===17&&!error.message.includes('private failure')
    await assert.rejects(executeEngine(badRunner,local.workspace,input,null,sample.signal),check)
    await assert.rejects(viaExecutor({...sample,suiteExecutor:executor,policy:{runner:badRunner,relay:2}},local,input),check)
  }finally{worker.close();await controller}
})

test('project checks decline command injection, unapproved engines and service-side Docker',async t=>{
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const policyStore=new ProjectProof({db,profile:'a',engines:{pin:()=>({kind:'codex'})}})
  for(const extra of [{engine:'codex'},{engine:'local',command:'run'},{required:true},{docker:'user supplied'}, {engine:{kind:'docker'}}])
    assert.throws(()=>policyStore.configure('a',{...extra,confirm:true}))
  let calls=0
  const evidence=await verifyChanges({...sample,core:{service:true}},{invoke:()=>{calls++}},policy)
  assert.equal(calls,0)
  assert.equal(evidence.blocked,true)
  assert.equal(evidence.reason,'unavailable')
})
