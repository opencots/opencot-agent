// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {mkdtempSync,mkdirSync,readFileSync,writeFileSync,realpathSync,rmSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {join,dirname} from 'node:path'
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as delay} from 'node:timers/promises'
import {Tasks} from '../src/tasks.mjs'
import {Supervision} from '../src/supervision.mjs'
import {Workflows,Resources} from '../src/workflows.mjs'
import {aggregate,releaseProof,sha} from '../src/workflow-proof.mjs'
import {prepareExtension} from '../src/connections.mjs'
import {compile} from '../src/workflow-spec.mjs'
import {sandbox} from './fixture.mjs'

const a={op:'file',path:'a.csv',id:'a'}
const b={op:'file',path:'b.csv',id:'b'}
const total={id:'total',op:'sum',after:['a','b'],column:'amount',key:'id',expected:'10.00'}
const out={id:'out',op:'write',after:['total'],path:'report.json'}
const dm={id:'dm',op:'notify',after:['out'],channel:'telegram'}
const spec=(steps=[a,b,total,out])=>({title:'核对明细',steps})
const csv=['id,amount\r\n1,6.00\r\n','id,amount\n2,4.00\n1,6\n']
const browser=(id,path)=>({op:'browser',id,args:{url:'https://example.org',steps:[{action:'download',value:path}]}})
function setup(t){
  const root=realpathSync.native(mkdtempSync(join(tmpdir(),'oc-flow-')))
  const home=join(root,'private')
  mkdirSync(home)
  const db=new DatabaseSync(':memory:')
  const sent=[]
  const transport={push(binding,id,message){sent.push({binding,id,message})},delivery:()=>transport.status||'queued'}
  const tasks=new Tasks(db,{workspace:root,providerId:'p'},()=>null,()=>transport)
  const plugins=tasks.plugins={home,tasks,workers:new Map(),binding:()=>null,studio:{notices:{target:()=>({binding:tasks.binding,transport,session:null})}},
    list:()=>[{id:'browser',installed:'1.2.0'}],row:()=>({meta:'{"version":"1.2.0"}'}),prepareExtension:(...args)=>prepareExtension(plugins,...args)}
  tasks.binding='owner'
  tasks.supervision=new Supervision(tasks,plugins)
  t.after(async()=>{
    await tasks.workflows.close()
    db.close()
    if(dirname(root)===realpathSync.native(tmpdir()))rmSync(root,{recursive:true,force:true})
  })
  const write=(file,text)=>writeFileSync(join(root,file),text)
  write('a.csv',csv[0]);write('b.csv',csv[1])
  let id
  const show=()=>tasks.workflows.view(id)
  const read=()=>tasks.workflows.read(id)
  const set=r=>tasks.workflows.save(r)
  const cmd=(action,o={})=>tasks.workflows.command(action,id,{confirm:true,revision:read().updated,...o})
  const start=(s=spec())=>{id=tasks.workflows.command('create',null,{spec:s,confirm:true}).id;return id}
  const tick=async(n=1)=>{while(n--){tasks.workflows.tick();await Promise.all(tasks.workflows.running)}}
  const approve=async step=>{
    const v=show(),n=v.steps.find(x=>x.id===step)
    assert.ok(n.ticket,n.issue)
    cmd('approve',{step,ticket:n.ticket})
    await Promise.all(tasks.workflows.running)
  }
  const reboot=()=>{tasks.workflows=new Workflows(tasks,plugins)}
  return {root,home,db,tasks,plugins,sent,transport,write,start,show,read,set,cmd,tick,approve,reboot}
}

test('rows-dedup',()=>{
  assert.deepEqual(aggregate(csv,total),{sum:'10.00',column:'amount',count:2,duplicates:1})
  assert.throws(()=>aggregate([...csv,'id,amount\n1,7'],total))
  assert.throws(()=>aggregate(csv,{...total,expected:'12.00'}))
  assert.equal(aggregate(['id,amount,color\n"a,b",1,red\nc,4,blue'],{...total,expected:'1.00',equals:{column:'color',value:'red'}}).count,1)
})
test('rows-precision',()=>{
  assert.equal(aggregate(['amount\n9999999999999999.90\n0.10\n-1.01'],{column:'amount'}).sum,'9999999999999998.99')
  assert.throws(()=>aggregate(['amount\n0.001'],{column:'amount'}))
  assert.equal(aggregate(['[{"amount":"0.10"},{"amount":"0.20"}]'],{column:'amount'}).sum,'0.30')
})
test('rows-missing',async t=>{
  const x=setup(t)
  x.write('a.csv','id,cost\n1,6')
  x.start()
  await x.tick(4)
  assert.equal(x.show().state,'failed')
  assert.equal(x.show().steps[3].attempts,undefined)
  assert.throws(()=>aggregate(['amount,amount\n1,1'],total))
})
test('report-collision',async t=>{
  const x=setup(t)
  x.start();await x.tick(3)
  const permit=x.show().steps[3]
  x.write('report.json','private')
  assert.throws(()=>x.cmd('approve',{step:'out',ticket:permit.ticket}))
  assert.equal(readFileSync(join(x.root,'report.json'),'utf8'),'private')
  assert.equal(x.show().state,'approval')
})
test('report-readback',async t=>{
  const x=setup(t)
  const id=x.start()
  await x.tick()
  assert.equal(x.show().done,2)
  await x.tick(2)
  await x.approve('out')
  const body=readFileSync(join(x.root,'report.json'),'utf8')
  const job=x.tasks.supervision.command('show',id)
  assert.equal(job.kind,'workflow')
  assert.equal(job.state,'completed')
  assert.equal(job.evidence[3].sha256,sha(body))
  assert.equal(JSON.parse(body).sum,'10.00')
  x.start(spec([{op:'checkpoint',id:'gate',task:id}]))
  await x.tick()
  assert.equal(x.show().state,'completed')
})
test('flow-restart-planned',async t=>{
  const x=setup(t)
  x.start()
  x.reboot();await x.tick()
  assert.equal(x.show().state,'interrupted')
  assert.equal(x.show().used,0)
  x.cmd('resume');await x.tick(2)
  assert.equal(x.show().done,3)
})
test('flow-restart-approval',async t=>{
  const x=setup(t)
  x.start();await x.tick(3)
  const ticket=x.show().steps[3].ticket
  x.reboot();x.cmd('resume');await x.tick()
  assert.throws(()=>x.cmd('approve',{step:'out',ticket}))
  await x.approve('out')
  assert.equal(x.show().used,4)
})
test('flow-restart-writer',async t=>{
  const x=setup(t)
  x.start();await x.tick(3)
  const r=x.read()
  const text=JSON.stringify(r.nodes[2].evidence,null,2)+'\n'
  Object.assign(r.nodes[3],{state:'running',expected:sha(text),attempts:1})
  x.set({...r,state:'running',used:4})
  x.write('report.json',text)
  x.reboot();x.cmd('resume');await x.tick()
  assert.equal(x.show().state,'completed')
  assert.equal(x.show().steps[3].recovered,true)
  assert.equal(x.show().used,4)
})
test('flow-restart-audit',async t=>{
  const x=setup(t)
  x.start();await x.tick(2);x.reboot()
  x.write('a.csv','id,amount\n1,8')
  assert.throws(()=>x.cmd('resume'))
  assert.equal(x.show().state,'interrupted')
  x.write('a.csv',csv[0]);x.cmd('resume');await x.tick()
  x.write('a.csv','id,amount\n1,9')
  assert.throws(()=>x.cmd('approve',{step:'out',ticket:x.show().steps[3].ticket}))
})
test('flow-budget',async t=>{
  const x=setup(t)
  x.start({...spec([{...a,path:'missing.csv'}]),limit:2})
  await x.tick()
  assert.equal(x.show().state,'failed')
  assert.throws(()=>x.cmd('revise',{spec:{...spec([a]),limit:5}}))
  x.cmd('resume');await x.tick()
  assert.equal(x.show().used,2)
  assert.throws(()=>x.cmd('resume'))
  assert.equal(x.show().used,2)
})
test('dependency validation, exclusive locks and bounded partial replanning',async t=>{
  const x=setup(t)
  for(const after of [['missing'],['a'],['b','b']])assert.throws(()=>compile(spec([{...a,after},b])))
  assert.throws(()=>compile(spec([{...a,after:['b']},{...b,after:['a']}])))
  const lock=new Resources()
  const release=lock.take(['file:x'])
  assert.ok(release)
  assert.equal(lock.take(['workspace']),undefined)
  assert.equal(lock.take(['file:x']),undefined)
  release()
  assert.ok(lock.take(['workspace']))
  assert.equal(lock.take(['file:y']),undefined)
  x.start(spec([a,{...b,path:'old.csv'},total,out]))
  await x.tick()
  assert.throws(()=>x.cmd('revise',{spec:spec([{...a,path:'old.csv'},b,total,out])}))
  x.cmd('revise',{spec:spec()})
  await x.tick(3)
  await x.approve('out')
  assert.equal(x.show().state,'completed')
  assert.equal(x.show().steps[0].attempts,1)
  assert.equal(x.show().steps[1].attempts,2)
})
test('two downloads, independent totals, verified write, owner delivery and no blind retry',async t=>{
  const x=setup(t)
  x.plugins.workers.set('browser',{state:'ready',request:async(op,args)=>{
    assert.equal(op,'flow')
    const body=csv[args.steps[0].value==='/a'?0:1]
    return {verified:true,status:'completed',results:[],receipts:[{step:0,action:'download',bytes:Buffer.byteLength(body),status:200,sha256:sha(body)}],
      download:Buffer.from(body).toString('base64')}
  }})
  x.start(spec([browser('a','/a'),browser('b','/b'),total,out,dm]))
  await x.tick()
  for(const id of ['a','b'])await x.approve(id)
  await x.tick(2);await x.approve('out');await x.tick()
  await x.approve('dm')
  const dispatch=x.sent[0].id
  assert.equal(x.tasks.pushPolicy(dispatch),'send')
  assert.equal(x.show().state,'receipt')
  x.reboot();await x.tick()
  assert.equal(x.show().state,'receipt')
  x.transport.status='sent';await x.tick()
  x.cmd('resume');await x.tick()
  assert.equal(x.show().state,'completed')
  assert.equal(x.show().steps[4].evidence.status,'platform-accepted')
  assert.equal(x.sent.length,1)
  assert.ok(!x.sent[0].message.includes('report.json'))
})
for(const trial of ['notice-revoked','notice-timeout','notice-partial'])test(trial,async t=>{
  const x=setup(t)
  const send={...dm,after:['a']}
  x.start(spec([a,send]))
  await x.tick(2);await x.approve('dm')
  if(trial==='notice-revoked')x.tasks.binding='other'
  if(trial==='notice-timeout')x.transport.status='uncertain'
  if(trial==='notice-partial')x.transport.status='sending'
  await x.tick()
  if(trial==='notice-partial'){
    assert.equal(x.show().state,'receipt')
    x.transport.status='failed';await x.tick()
  }
  assert.equal(x.tasks.pushPolicy(x.sent[0].id),'cancel')
  assert.equal(x.show().state,'uncertain')
  x.reboot()
  assert.throws(()=>x.cmd('resume'))
  assert.equal(x.sent.length,1)
})
test('release requires exact tag, commit and full set of server-reported SHA-256 digests',async()=>{
  const expected={repo:'example/a',tag:'v2',commit:'a'.repeat(40),assets:[{name:'report',sha256:sha('ok')}]}
  const info={tag_name:'v2',draft:false,id:2,assets:[{name:'report',size:2,state:'uploaded',digest:'sha256:'+sha('ok')}]}
  const get=async url=>url.includes('/commits/')?{sha:expected.commit}:info
  assert.equal((await releaseProof(expected,null,get)).release,2)
  info.assets[0].digest='sha256:'+sha('wrong')
  await assert.rejects(releaseProof(expected,null,get))
})
test('flow CLI with isolated Rust daemon, plus no-tool planning',async t=>{
  const x=await sandbox(t,()=>({role:'assistant',content:JSON.stringify(spec())}))
  const root=join(realpathSync.native(dirname(x.home)),'reports')
  mkdirSync(root)
  for(const [i,n] of [a,b].entries())writeFileSync(join(root,n.path),csv[i])
  await x.run([...x.init,'--workspace',root,'--auth','none'])
  await x.run(['start'])
  const plan=await x.run(['flow','plan','--confirm'],{input:JSON.stringify({prompt:'核对两份明细'})})
  assert.equal(x.calls[0].tools.length,0)
  assert.equal(plan.steps.length,4)
  const {id}=await x.run(['flow','create','--confirm'],{input:JSON.stringify(plan)})
  let v
  for(let i=0;i<18;i++){
    v=await x.run(['flow','show',id])
    if(v.state==='approval')break
    await delay(200)
  }
  assert.equal(v.state,'approval')
  await x.run(['flow','approve',id,String(v.updated),'--confirm'],{input:JSON.stringify({step:'out',ticket:v.steps[3].ticket})})
  assert.equal((await x.run(['flow','list']))[0].state,'completed')
})

test('separate login permission pins the destination, never persists the grant and cannot authorize a mutation',async t=>{
  const x=setup(t)
  const meta=(await import('../src/plugin-index.mjs')).bundled.find(x=>x.id==='browser')
  x.plugins.row=()=>({meta:JSON.stringify(meta)})
  const url='https://example.org/session'
  const token='fixture-only-test-value'
  const step={id:'review',op:'browser',login:true,args:{url,steps:[{action:'verify',selector:'h1',value:'ok'}]}}
  let calls=0
  x.plugins.workers.set('browser',{state:'ready',request:async(op,args)=>{
    calls++
    assert.equal(args.sessionGrant,token)
    return {verified:true,status:'completed',results:['ok'],receipts:[{step:0,action:'verify',sha256:sha('ok')}]}
  }})
  assert.throws(()=>compile(spec([{...step,args:{...step.args,allowPost:true}}])))
  x.start(spec([step]))
  await x.tick()
  const permit=()=>({step:'review',bearer:token,url,ticket:x.show().steps[0].ticket})
  assert.throws(()=>x.cmd('approve',permit()))
  assert.throws(()=>x.cmd('authorize',{...permit(),url:url+'2'}))
  assert.equal(calls,0)
  x.cmd('authorize',permit())
  await Promise.all(x.tasks.workflows.running)
  assert.equal(x.show().state,'completed')
  assert.equal(calls,1)
  assert.ok(!JSON.stringify(x.read()).includes(token))
})

test('independent reviewed downloads may overlap but a write still waits for their join',async t=>{
  const x=setup(t)
  const release=Promise.withResolvers()
  x.plugins.workers.set('browser',{state:'ready',request:async(op,args)=>{
    const body=csv[args.steps[0].value==='/a'?0:1]
    await release.promise
    return {verified:true,status:'completed',results:[],receipts:[{step:0,action:'download',bytes:Buffer.byteLength(body),status:200,sha256:sha(body)}],
      download:Buffer.from(body).toString('base64')}
  }})
  x.start(spec([browser('a','/a'),browser('b','/b'),total,out]))
  await x.tick()
  try{
    for(const step of ['a','b'])x.cmd('approve',{step,ticket:x.show().steps.find(n=>n.id===step).ticket})
    assert.equal(x.tasks.workflows.running.size,2)
    assert.equal(x.show().steps[2].state,'queued')
    assert.throws(()=>x.cmd('pause'))
  }finally{release.resolve()}
  await Promise.all(x.tasks.workflows.running);await x.tick(2)
  assert.equal(x.show().steps[3].state,'approval')
})
test('command approval is single-use and a nonzero exit blocks dependents and requires a new permit',async t=>{
  const x=setup(t)
  x.write('private/work-commands.json',JSON.stringify({workspace:x.root,commands:[
    {name:'check',executable:process.execPath,args:['-e','process.exit(3)']}
  ]}))
  x.start(spec([{id:'lint',op:'command',command:'check'},{...a,after:['lint']}]))
  await x.tick()
  const ticket=x.show().steps[0].ticket
  x.cmd('approve',{step:'lint',ticket})
  await Promise.all(x.tasks.workflows.running)
  assert.equal(x.show().steps[0].evidence.exitCode,3)
  assert.equal(x.show().state,'failed')
  assert.equal(x.show().steps[1].attempts,undefined)
  x.cmd('resume');await x.tick()
  assert.throws(()=>x.cmd('approve',{step:'lint',ticket}))
  assert.equal(x.show().used,1)
})
