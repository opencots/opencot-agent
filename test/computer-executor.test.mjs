// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {randomUUID} from 'node:crypto'
import {Computer} from '../src/computer.mjs'
import {nextPrompt,prepareAction} from '../src/computer-actions.mjs'
import {DesktopRelay} from '../src/native-desktop.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'

const target={id:'window',pid:29,app:'Test',title:'Test document',lanes:['semantic'],focused:true}
const model={name:'test',model:'test-model',providerId:'test-provider',auth:'none'}
const core={call:async()=>({text:JSON.stringify({plan:['update text'],action:{kind:'set_text',ref:'edit',text:'value'}})})}
const observe=()=>({root:target.id,lane:'semantic',state:randomUUID(),sha256:'a'.repeat(64),
  controls:[{ref:'edit',name:'field',value:'',actions:['set_text']}]})

function fixture(t,service=false){
  const db=new DatabaseSync(':memory:')
  const pc=new Computer({db,profile:'test',tasks:{config:{workspace:''}},plugins:{home:process.cwd(),workers:new Map(),
    models:{profiles:[model],supported:()=>true,refresh:async()=>{},prepare:async()=>model}}},undefined,service)
  // Do not access or lock the real desktop in unit tests. The opt-in SCM
  // test below uses the Windows lease across two distinct identities.
  let leased=false
  const runtime=pc.runtime
  runtime.native=(relay,onClose,virtual,automatic)=>{
    assert.equal(relay&&automatic&&!virtual,true)
    const worker=new DesktopRelay(()=>{
      runtime.nativeWorker=runtime.connection=null
      onClose()
    })
    runtime.nativeWorker=worker
    runtime.connection={executor:true,backend:'native-bridge'}
    return worker
  }
  runtime.claimPreview=()=>{assert.equal(leased,false);leased=true;runtime.release=()=>{leased=false}}
  runtime.releasePreview=()=>runtime.releaseDesktop()
  const call=(action,options,id)=>pc.command(core,action,id,options)
  t.after(async()=>{await pc.close();db.close()})
  return {pc,call,leased:()=>leased}
}

function attach(pc,{drop=false}={}){
  const worker=pc.attachExecutor()
  const events=[]
  const state={target:{...target}}
  const pump=(async()=>{
    let receipt
    while(!worker.closed){
      const {packet}=await worker.poll(worker.id,receipt)
      receipt=undefined
      if(!packet)continue
      events.push(packet.op)
      if(drop&&packet.op==='act'){worker.close();break}
      receipt={seq:packet.seq,ok:true,data:packet.op==='windows'?{windows:[state.target]}:
        packet.op==='observe'?observe():{status:'dispatched'}}
    }
  })()
  return {worker,events,state,pump}
}

for(const service of [true,false])test('executor preview, takeover and lost action, service='+service,async t=>{
  const {pc,call,leased}=fixture(t,service)
  const {worker,pump,events,state}=attach(pc,{drop:true})
  assert.equal(pc.list().executorConnected,true)
  assert.equal(leased(),false)
  assert.throws(()=>pc.attachExecutor())
  for(const action of ['open','focus','launch','virtual'])await assert.rejects(call(action,{confirm:true}))
  for(const key of ['tools','files'])await assert.rejects(call('start',{[key]:true}))
  await call('windows')
  const first=await call('preview',{root:target.id,lane:'semantic'})
  assert.equal(leased(),true)
  pc.releasePreview()
  assert.equal(leased(),false)
  await assert.rejects(call('start',{...model,confirm:true,limit:4,ticket:first.id,goal:'check'}))
  const preview=()=>pc.refreshGrantedPreview(target,'semantic',worker)
  for(const [field,value] of Object.entries({pid:23,id:'changed',title:'other',app:'Excel',lanes:[]})){
    state.target={...target,[field]:value}
    await assert.rejects(preview())
    assert.equal(leased(),false)
  }
  state.target={...target}
  const ticket=(await preview()).id
  const args={...model,ticket,confirm:true,limit:4,goal:'check'}
  await assert.rejects(call('start',{...args,auto:true}))
  const run=await call('start',args)
  await pc.finished
  const approved={confirm:true,ticket:pc.show(run.id).pending.ticket}
  await assert.rejects(call('approve',{...approved,automatic:true},run.id))
  await call('approve',approved,run.id)
  await pc.finished
  await pump
  assert.equal(events.filter(op=>op==='act').length,1)
  assert.equal(pc.show(run.id).state,'uncertain')
  assert.equal(pc.list().executorConnected,false)
  assert.equal(leased(),false)
  const next=attach(pc)
  await assert.rejects(call('approve',approved,run.id))
  await assert.rejects(preview())
  const grant=await pc.refreshGrantedPreview(target,'semantic',next.worker)
  const active=await call('start',{...args,ticket:grant.id})
  await pc.finished
  const old=pc.sequence
  pc.detachExecutor()
  await next.pump
  assert.notEqual(pc.sequence,old)
  assert.equal(pc.show(active.id).state,'paused')
  assert.equal(pc.show(active.id).pending,undefined)
  assert.equal(leased(),false)
  assert.ok(!next.events.includes('act'))
})

test('an executor cannot use paste or copy through a visual hotkey',()=>{
  const studio={tasks:{config:{}}}
  const frame={lane:'visual'}
  const run={windowOnly:true,clipboard:false}
  assert.throws(()=>prepareAction(studio,run,frame,{kind:'hotkey',key:'ctrl+c'}))
  assert.throws(()=>prepareAction(studio,run,frame,{kind:'paste',text:'private'}))
  assert.equal(prepareAction(studio,run,frame,{kind:'hotkey',key:'ctrl+s'}).action.action,'hotkey')
  const visual={...run,lane:'visual',events:[],evidence:[],tools:[]}
  assert.doesNotMatch(nextPrompt(visual,frame),/ctrl\+c|command\(|paste\(/)
  assert.match(nextPrompt({...visual,windowOnly:false},frame),/ctrl\+c/)
})

test('Windows user and system service share an exclusive desktop lease only while active',{
  skip:process.platform!=='win32'||process.env.OPENCOT_TEST_SCM!=='1',timeout:120000,
},async t=>{
  const a=await sandbox(t),b=await sandbox(t)
  for(const f of [a,b])await f.run([...f.init,'--auth','none'])
  assert.equal((await a.run(['service','status'])).installed,false)
  const attach=async({home})=>{
    const desktop=(action,id,options)=>request(home,'desktop',{action,id,options})
    const {agentUid}=await desktop('discover')
    const {id}=await desktop('attach',null,{executor:true,agentUid})
    const loop=(async()=>{
      let receipt
      for(;;){
        const {packet,closed}=await desktop('next',id,receipt)
        if(closed)break
        receipt=undefined
        if(!packet)continue
        assert.ok(['windows','observe'].includes(packet.op))
        receipt={seq:packet.seq,ok:true,data:packet.op==='observe'?observe():{windows:[target]}}
      }
    })()
    const call=(action,options)=>request(home,'computer',{action,options})
    const preview=async()=>{
      await call('windows')
      return call('preview',{root:target.id,lane:'semantic'})
    }
    return {call,preview,detach:async()=>{await desktop('detach',id);await loop}}
  }
  const clients=[]
  try{
    await a.run(['service','install'])
    await b.run(['start'])
    for(const f of [a,b])clients.push(await attach(f))
    for(const [owner,blocked] of [clients,[...clients].reverse()]){
      assert.equal((await owner.preview()).target.id,target.id)
      await assert.rejects(blocked.preview(),/其他实例/)
      await owner.call('stop')
    }
    for(const client of clients)assert.equal((await client.call('list')).executorConnected,true)
    assert.equal(a.calls.length+b.calls.length,0)
  }finally{
    await Promise.allSettled(clients.map(c=>c.detach()))
    await a.run(['service','uninstall'])
  }
})
