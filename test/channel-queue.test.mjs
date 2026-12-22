// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import test from 'node:test'
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as wait} from 'node:timers/promises'
import {Dispatch} from '../src/dispatch.mjs'
import {control,descriptor,heads,notices,upgradeMail,NotSubmitted} from '../src/channel-queue.mjs'
import {Plugins} from '../src/plugins.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'

function setup(t,channel='feishu'){
  const db=new DatabaseSync(':memory:')
  db.exec(`CREATE TABLE mail(seq INTEGER PRIMARY KEY,binding TEXT,run TEXT UNIQUE,session TEXT,
    payload TEXT,route TEXT,state TEXT,body TEXT,receipt TEXT,started INTEGER,dispatch TEXT UNIQUE,part INTEGER DEFAULT 0,attachment INTEGER DEFAULT 0)`)
  db.prepare("INSERT INTO mail(binding,run,state) VALUES('old','sent','sent')").run()
  upgradeMail(db)
  upgradeMail(db)
  assert.deepEqual(Object.values(db.prepare("SELECT state,retries,nextRetry FROM mail WHERE binding='old'").get()),['sent',0,0])
  const binding={channel,id:'b'}
  const worker={binding,state:'ready'}
  const tasks={db,profile:'test',pushPolicy:id=>id==='quiet'?'hold':'send',continuity:{context:()=>undefined},
    transaction:fn=>fn()}
  const dispatch=tasks.dispatch=new Dispatch(tasks)
  const core={config:{workspace:'fixture',model:'mock'},call:async(method,p)=>{
    if(method==='channel.inspect')return {authorized:true,sessionId:p.message.conversationId,runId:p.message.messageId}
    if(method==='run.status')return {status:'running',sessionId:row(p.runId).session}
    if(method==='tool.catalog')return {groups:[]}
    if(method==='run.cancel'||method==='session.create'||method==='session.settings.update')return
    throw Error('unexpected call '+method)
  }}
  const host=Object.assign(Object.create(Plugins.prototype),{tasks,db,vault:{open:()=>({})},jobs:new Map(),locks:new Set(),
    workers:new Map([[channel,worker]]),models:{handle:async()=>undefined,route:async()=>undefined},current:()=>core})
  tasks.plugins={binding:()=>binding.id,destinations:()=>[[channel]]}
  const row=run=>db.prepare('SELECT * FROM mail WHERE run=?').get(run)
  const add=(id,session,state='queued',options={})=>{
    const message={messageId:id,conversationId:session,conversationKind:'dm',text:id,...options.message}
    db.prepare('INSERT INTO mail(binding,run,session,state,payload,body,started,dispatch,urgent) VALUES(?,?,?,?,?,?,?,?,?)')
      .run(binding.id,id,session,state,JSON.stringify(message),options.body||'text',Date.now(),options.dispatch??null,control(message))
    host.note(row(id).seq,channel)
    return row(id)
  }
  t.after(async()=>{await dispatch.close();db.close()})
  const pump=run=>host.processRow(core,worker,row(run))
  return {db,host,tasks,core,worker,row,add,dispatch,pump}
}

test('migration, one head per topic, reserved control slot and four running chats per binding',t=>{
  const {db,add}=setup(t)
  add('A1','A','running')
  add('A2','A')
  add('A3','A','queued',{message:{text:'/deny '+'a'.repeat(36)}})
  add('B1','B')
  add('B2','B')
  for(const id of ['C','D','E','F'])add(id,id)
  add('G','G','sending')
  add('G2','G')
  assert.deepEqual(heads(db,'b',Date.now()).map(r=>r.run),['A3','A1','B1','C','D'])
  assert.equal(control({conversationKind:'group',text:'/deny '+'a'.repeat(36)}),0)
  db.exec("UPDATE mail SET state='sent' WHERE run='A1'")
  assert.deepEqual(heads(db,'b',Date.now()).map(r=>r.run),['A3','A2','B1','C','D'])
})

test('priority notices bypass quiet notifications without bypassing validity checks',async t=>{
  const {db,worker,add,tasks,pump,row}=setup(t)
  for(const id of ['quiet','notice','fleet-test','approval-expired'])add(id,null,'reply',{dispatch:id})
  assert.deepEqual(notices(db,'b',tasks,Date.now()).map(r=>r.run),['approval-expired','fleet-test','notice'])
  let requests=0
  worker.request=async()=>{requests++;return 'receipt'}
  await pump('approval-expired')
  await pump('quiet')
  assert.equal(requests,0)
  assert.equal(row('approval-expired').state,'revoked')
  assert.equal(row('quiet').state,'reply')
})

test('one stalled reply cannot freeze other sessions or duplicate a submission',async t=>{
  const {host,worker,add,row}=setup(t)
  add('A','A','reply')
  add('A2','A','reply')
  add('B','B','reply')
  const gate=Promise.withResolvers(),calls=[]
  worker.request=async(_,packet)=>{
    calls.push(packet.deliveryId)
    if(packet.deliveryId==='A-0')await gate.promise
    return 'acked'
  }
  host.tick()
  host.tick()
  await wait(5)
  for(let i=0;i<6;i++)host.tick()
  assert.equal(row('A').state,'sending')
  assert.equal(row('B').state,'sent')
  assert.equal(row('A2').state,'reply')
  assert.deepEqual(calls,['A-0','B-0'])
  gate.resolve()
  await Promise.all(host.jobs.get('feishu').values())
  assert.equal(host.jobs.size,0)
})

test('only definitely unsubmitted messages retry, using the same delivery ID and part',async t=>{
  const {db,worker,add,row,pump}=setup(t)
  add('chunk','A','reply',{body:'a'.repeat(1300)})
  const ids=[]
  worker.request=async(_,packet)=>{
    ids.push(packet.deliveryId)
    if(ids.length===2)return {undelivered:'authorization'}
    if(ids.length===3)throw new NotSubmitted()
    return 'receipt'
  }
  await pump('chunk')
  await pump('chunk')
  assert.equal(row('chunk').retries,1)
  assert.equal(row('chunk').state,'reply')
  assert.equal(heads(db,'b',Date.now()).length,0)
  assert.equal(heads(db,'b',row('chunk').nextRetry)[0].run,'chunk')
  await pump('chunk')
  await pump('chunk')
  assert.equal(row('chunk').state,'sent')
  assert.equal(row('chunk').retries,0)
  assert.deepEqual(ids,['chunk-0','chunk-1','chunk-1','chunk-1'])
  for(const key of ['timeout','error','marker','exhausted']){
    add(key,'B','reply')
    worker.request=async()=>{
      if(key==='timeout')throw Error('timeout')
      if(key==='marker')return {undelivered:'authorization',receipt:'ambiguous'}
      if(key==='exhausted')return {undelivered:'authorization'}
      return undefined
    }
    for(let i=0;i<(key==='exhausted'?4:1);i++)await pump(key)
    assert.equal(row(key).state,'uncertain')
    assert.equal(row(key).retries,key==='exhausted'?3:0)
  }
})

test('untrusted marker outside Feishu cannot cause an automatic retry',async t=>{
  const {add,worker,pump,row}=setup(t,'loopback')
  add('x','A','reply')
  worker.request=async()=>({undelivered:'authorization'})
  await pump('x')
  assert.equal(row('x').state,'uncertain')
})

test('dispatch cancellation is scoped to the matching queued or running conversation',async t=>{
  const {add,dispatch,pump,row,core}=setup(t)
  const calls=[],base=core.call
  core.call=async(method,p)=>{calls.push(method);return base(method,p)}
  for(const state of ['queued','running']){
    const mail=add(state,state,state)
    const id=dispatch.note(descriptor(mail,'feishu'))
    await dispatch.command('cancel',id,{confirm:true})
    await pump(state)
    assert.equal(row(state).state,'cancelled')
    assert.equal(dispatch.row(id).state,'cancelled')
  }
  assert.deepEqual(calls,['channel.inspect','channel.inspect','run.status','run.cancel'])
})

test('queued cancellation behind a stalled turn is immediate and terminal states reconcile after restart',async t=>{
  const {db,host,tasks,add,row,dispatch}=setup(t)
  tasks.plugins=host
  const active=add('active','dm','running')
  const pending=add('pending','dm')
  await dispatch.command('cancel',pending.tracker,{confirm:true})
  assert.equal(row('active').state,'running')
  assert.equal(row('pending').state,'cancelled')
  assert.equal(row('pending').tracker,null)
  assert.equal(dispatch.row(pending.tracker).state,'cancelled')
  db.prepare("UPDATE mail SET state='sent' WHERE seq=?").run(active.seq)
  assert.equal(dispatch.row(active.tracker).state,'running')
  host.note(active.seq,'feishu')
  assert.equal(row('active').tracker,null)
  assert.equal(dispatch.row(active.tracker).state,'sent')
})

test('only a verified owner DM receives the handoff with the exact binding',async t=>{
  const {add,dispatch,core,pump}=setup(t)
  const contexts=[],base=core.call
  core.call=async(method,p)=>{
    if(method!=='channel.start')return base(method,p)
    contexts.push(p.injectedContext)
    return {id:p.message.messageId,sessionId:p.message.conversationId}
  }
  const {id}=dispatch.share({...dispatch.destinations()[0],text:'private handoff'})
  add('dm','direct')
  add('room','room','queued',{message:{conversationKind:'group'}})
  await pump('dm')
  await pump('room')
  assert.match(contexts[0],/private handoff/)
  assert.equal(contexts[1],undefined)
  await dispatch.command('revoke',id,{confirm:true})
  assert.equal(dispatch.handoff('feishu:b'),undefined)
})

test('real Rust topic identities: fast topic replies while slow topic remains in flight',async t=>{
  const {home,run,init,release,calls}=await sandbox(t)
  await run(init)
  await run(['start'])
  const call=(action,options)=>request(home,'plugin',{id:'loopback',action,options})
  await call('install')
  await call('configure',{groups:['room']})
  await call('enable')
  await call('probe')
  const send=(topic,text,messageId)=>call('inject',{conversationId:'room',group:true,topic,text,messageId})
  await send('A','hold-this-turn','1')
  await send('A','after A','2')
  await send('B','fast-two','1')
  const until=async fn=>{
    for(let attempt=0;attempt<125;attempt++){
      const messages=(await call('queue')).messages.reverse()
      if(fn(messages))return messages
      await wait(120)
    }
    assert.fail('timed out waiting for channel')
  }
  try{
    const [a,next,b]=await until(rows=>rows[2]?.state==='sent')
    assert.equal(a.state,'running')
    assert.equal(next.state,'queued')
    assert.equal(a.session,next.session)
    assert.notEqual(b.session,a.session)
    assert.equal(b.reply,'beta')
    assert.equal(calls.length,2)
  }finally{release.resolve()}
  await until(rows=>rows.length===3&&rows.every(r=>r.state==='sent'))
  assert.equal(calls.length,3)
})
