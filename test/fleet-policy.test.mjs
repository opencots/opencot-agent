// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {desktopSkills} from '../src/plugin-index.mjs'
import {Fleet} from '../src/fleet.mjs'
import {uid,keyOf,recipe} from '../src/fleet-skills.mjs'
import {checkAttachment} from '../src/fleet-files.mjs'
import {digest} from '../src/plugin-store.mjs'
import {permitted,operation} from '../src/web-access.mjs'

async function setup(t,kind='transfer',returnText=true){
  const db=new DatabaseSync(':memory:')
  const delivery=[]
  const plugins={binding:()=> 'owner',destination:()=>({binding:'owner',session:'session'}),push:(...m)=>delivery.push(m),delivery:()=> 'reply'}
  const core={call:async(_,{after})=>({next:after+60000})}
  const f=new Fleet({db,profile:'fixture',studio:{plugins}},()=>core)
  clearInterval(f.timer)
  t.after(async()=>{await f.close();db.close()})
  const cmd=(a,id,o={})=>f.command(core,a,id,{...o,confirm:true})
  const spec={id:'review',kind,name:'Check',goal:'Check the materials',
    ...kind==='window'?{lane:'semantic',app:'Sample',limit:4}:{}}
  const {hash}=await cmd('save',null,{spec})
  const job={skill:spec.id,hash}
  await cmd('enable',spec.id,{hash,schedule:true,local:false,target:'auto',channel:'loopback',returnText})
  const grant=(name,kind='pc',skills=['review'])=>cmd('grant',null,{name,kind,days:1,skills})
  const packet=(instance,job)=>({instance,protocol:1,keys:[keyOf(f.get('skill',spec.id))],job,
    stats:{memory:4000,total:8000,platform:'win32',cpus:6,load:0}})
  const beat=(n,j)=>f.remote(n.credential,packet(n.id,j))
  return {f,core,cmd,job,spec,grant,packet,beat,delivery}
}
test('all bundled desktop recipes import disabled with their published digest',async t=>{
  const {cmd}=await setup(t)
  for(const item of desktopSkills){
    await cmd('import',null,item)
    assert.deepEqual(await cmd('export',item.spec.id),item)
    await assert.rejects(cmd('run',null,{skill:item.spec.id,hash:item.hash}))
  }
})
test('scope, capability, availability and leases confine failover to unclaimed work',async t=>{
  const {f,job,grant,packet,beat,cmd}=await setup(t)
  const a=await grant('Worker'),b=await grant('Guest','vm'),c=await grant('Different scope','vm',['files'])
  await assert.rejects(grant('Empty','pc',[]))
  await assert.rejects(cmd('run',null,{...job,target:c.id}))
  for(const n of [a,b,c])beat(n)
  assert.throws(()=>f.remote(a.credential,packet('other')))
  assert.deepEqual(f.live.get(c.id).keys,[])
  const {ids:[id]}=await cmd('run',null,job)
  f.assign(Date.now())
  const first=beat(b).offer
  assert.equal(first.id,id)
  f.put('job',{...f.get('job',id),last:Date.now()-21000})
  f.assign(Date.now())
  assert.equal(f.show(id).state,'queued')
  f.assign(Date.now())
  assert.equal(beat(b,{...first,state:'offered'}).close,true)
  const second=beat(a).offer
  assert.equal(second.id,id)
  assert.notEqual(second.lease,first.lease)
  assert.ok(beat(a,{...second,state:'offered'}).start)
  assert.equal(beat(a,{...second,state:'offered'}).close,true)
  f.assign(Date.now()+21000)
  assert.equal(f.show(id).state,'uncertain')
  assert.equal(f.open().length,0)
  await assert.rejects(cmd('retry',id))
  await cmd('retry',id,{checked:true})
  await assert.rejects(cmd('retry',id,{checked:true}))
  assert.equal(f.open().length,1)
})
test('a late tick skips overlap and a new version stops the old schedule and queue',async t=>{
  const {f,core,cmd,job,spec}=await setup(t)
  const s=await cmd('schedule',null,{...job,cron:'* * * * *',zone:'Asia/Shanghai'})
  await f.schedules(core,s.next)
  assert.equal(f.open().length,1)
  await f.schedules(core,f.get('schedule',s.id).next)
  assert.match(f.get('schedule',s.id).reason,/跳过/)
  assert.equal(f.open().length,1)
  await cmd('save',null,{spec:{...spec,goal:'new version'}})
  assert.equal(f.open().length,0)
  assert.equal(f.get('schedule',s.id).enabled,false)
})
for(const shared of [true,false])test('channel review and revocation, share details = '+shared,async t=>{
  const {f,cmd,job,grant,beat,delivery}=await setup(t,'window',shared)
  const node=await grant('test')
  beat(node)
  const dm={id:'owner',channel:'loopback'}
  const send=(text,id=uid())=>f.chat(dm,'session',text,id)
  const text='电脑执行 '+job.skill
  const receipt=await send(text,'unique')
  assert.equal(await send(text,'unique'),receipt)
  assert.equal(f.open().length,1)
  f.assign(Date.now())
  const offer=beat(node).offer
  beat(node,{...offer,state:'offered'})
  const {id}=offer
  const pending={ticket:uid(),expires:Date.now()+10000,review:{params:'private'}}
  const p={...offer,state:'approval',calls:1,pending}
  beat(node,p)
  const [[binding,dispatch,body]]=delivery
  assert.ok(f.mayDeliver(binding,dispatch))
  assert.ok(!f.mayDeliver('other',dispatch))
  assert.equal(body.includes('private'),shared)
  assert.equal((await send('电脑进度 '+id)).includes(pending.ticket),shared)
  assert.throws(()=>beat(node,{...p,pending:{...pending,review:{params:'changed'}}}))
  const reply=await send('电脑批准 '+id+' '+pending.ticket)
  assert.equal(reply.includes('已提交'),shared)
  assert.equal(!!beat(node,p).control,shared)
  assert.match(await send('电脑批准 '+id+' '+pending.ticket),/未能确认/)
  await cmd('disable',job.skill,{hash:job.hash})
  assert.equal(f.mayDeliver(binding,dispatch),false)
  assert.equal(beat(node,p).close,true)
})
test('expired approvals cannot forward, and remote roles cannot change fleet policy',async t=>{
  const {f,cmd,job,grant,beat}=await setup(t,'window')
  const node=await grant('test')
  beat(node)
  await cmd('run',null,job)
  f.assign(Date.now())
  const offer=beat(node).offer
  beat(node,{...offer,state:'offered'})
  const pending={ticket:uid(),expires:Date.now()-5}
  assert.equal(beat(node,{...offer,state:'approval',calls:1,pending}).close,true)
  assert.equal(f.show(offer.id).state,'paused')
  await assert.rejects(cmd('decide',offer.id,{ticket:pending.ticket}))
  for(const role of ['viewer','operator','owner']){
    for(const action of ['grant','join','enable','run','import','schedule'])
      assert.equal(permitted(role,operation('fleet',{action})),false)
    assert.equal(permitted(role,operation('fleet',{action:'decide'})),role==='owner')
  }
})
test('portable recipes and transferred files reject unexpected content',()=>{
  const spec={id:'aa',name:'data',goal:'review',kind:'transfer'}
  for(const bad of [{exec:'x'},{grant:{}},{file:'private'},{kind:'browser',url:'file:///private'}])
    assert.throws(()=>recipe({...spec,...bad}))
  const bytes=Buffer.from('simple')
  const file={name:'summary.txt',data:bytes.toString('base64'),sha256:digest(bytes)}
  assert.equal(checkAttachment(file).size,bytes.length)
  for(const name of ['../summary.txt','sample.exe','summary.xlsx','report.pdf','foo.png'])
    assert.throws(()=>checkAttachment({...file,name}))
  assert.throws(()=>checkAttachment({...file,sha256:'wrong'}))
})
