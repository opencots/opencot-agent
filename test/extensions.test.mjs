import test from 'node:test'
import assert from 'node:assert/strict'
import { setTimeout as wait } from 'node:timers/promises'
import { sandbox } from './fixture.mjs'
import { request } from '../src/ipc.mjs'
import { validate, official } from '../src/plugin-store.mjs'
import { DatabaseSync } from 'node:sqlite'
import { join } from 'node:path'

async function until(fn) {
  for(let n=0;n<100;n++){
    const result=await fn()
    if(result)return result
    await wait(180)
  }
  assert.fail('timeout waiting for fixture')
}

test('offline plugin lifecycle, Rust identity gate and durable per-conversation delivery',async t=>{
  const {run,home,init,calls}=await sandbox(t)
  await run(init)
  await run(['start'])
  const call=(action,options,id='loopback')=>request(home,'plugin',{id,action,options})
  assert.match((await run(['chat','你有哪些插件？'])).reply,/飞书/)
  assert.equal(calls.length,0)
  await call('install')
  await call('configure',{groups:['room']})
  await call('enable')
  assert.ok((await call('probe')).connected)
  const send=options=>call('inject',{text:'ping',messageId:'17',...options})
  await send({senderId:'untrusted'})
  await send({group:true,conversationId:'other'})
  assert.equal((await call('queue')).messages.length,0)
  await send()
  await send()
  await send({conversationId:'other'})
  await send({group:true,conversationId:'room'})
  const sent=async()=> (await call('queue')).messages.filter(m=>m.state==='sent')
  await until(async()=> (await sent()).length===3)
  assert.equal(calls.length,3)
  for(const c of calls)assert.deepEqual(c.tools??[],[])
  assert.equal((await sent())[0].reply,'本地回答 ✓')
  await run(['stop'])
  await run(['start'])
  await call('probe')
  await send()
  assert.equal((await sent()).length,3)
  const {id}=await run(['task','add','--notify','always','--message','daily notice','--channel','loopback'])
  await until(async()=> (await sent()).length===4)
  assert.match((await sent())[0].reply,/daily notice/)
  assert.equal((await run(['task','show',id])).delivery,'sent')
  await call('disable')
  await call('configure',{owner:'different'})
  assert.equal((await call('queue')).messages.length,0)
  assert.equal((await run(['task','show',id])).state,'blocked')
  await call('uninstall')
  assert.equal((await call('list')).plugins[0].installed,null)
  for(const action of ['install','enable'])await call(action,{},'tools')
  assert.equal((await call('tool',{text:'count 中文'},'tools')).result,'{"characters":2,"bytes":6,"lines":1}')
  assert.match((await run(['chat','/tools json {"x":2}'])).reply,/"x": 2/)
  assert.equal(calls.length,3)
})

test('reviewable memory, real step checkpoints, native rotation and restart',async t=>{
  const {run,home,init,calls}=await sandbox(t)
  await run(init)
  await run(['start'])
  await run(['chat','我喜欢短句回答。我的密码是 TEST_SECRET'])
  const facts=await run(['fact','list'])
  assert.equal(facts.length,1)
  await run(['fact','shared',facts[0].id])
  await run(['chat','你好'])
  assert.match(JSON.stringify(calls.at(-1)),/Reviewed preferences/)
  await run(['fact','forget',facts[0].id])
  assert.equal((await run(['fact','list'])).length,0)
  await run(['thread','policy','0','8'])
  const before=await run(['thread','status'])
  assert.equal(before.turns,2)
  const rotated=await run(['thread','rotate'])
  assert.match(rotated.target,/^agent-main-rot-/)
  await run(['chat','after rotation'])
  const history=await request(home,'conversation',{action:'history',session:'main'})
  assert.equal(history.messages.at(-1).text,'本地回答 ✓')
  const {id}=await run(['plan','add','first step','second step'])
  const plan=()=>request(home,'plan',{action:'show',id})
  await until(async()=> (await plan()).results.length===2)
  assert.equal((await plan()).state,'completed')
  const count=calls.length
  await run(['stop'])
  const db=new DatabaseSync(join(home,'tasks.sqlite'))
  db.prepare("UPDATE plans SET results=?,state='interrupted' WHERE id=?").run('["saved"]',id)
  db.close()
  await run(['start'])
  assert.equal((await run(['thread','status'])).target,rotated.target)
  await run(['plan','resume',id])
  await until(async()=> (await plan()).state==='completed')
  assert.deepEqual((await plan()).results,['saved','本地回答 ✓'])
  assert.equal(calls.length,count+1)
})
test('catalog rejects unexpected capability, transport protocol and executable identifiers',()=>{
  for(const patch of [{id:'../test'},{protocol:'other'},{permissions:['shell']},{sha256:'x'}]){
    assert.throws(()=>validate({...official.get('tools'),...patch}))
  }
})

test('manual context compaction keeps the same conversation and its turn counter',async t=>{
  const {run,init,home}=await sandbox(t)
  await run(init)
  await run(['start'])
  const send=prompt=>request(home,'chat',{session:'long',prompt})
  for(let n=0;n<9;n++)await send('step '+n+' '+'context '.repeat(1300))
  const updated=await run(['thread','compact','--session','long'])
  assert.equal(updated.turns,9)
  assert.equal(updated.chars,0)
  assert.equal(updated.target,'agent-long')
  assert.equal((await send('still working')).reply,'本地回答 ✓')
})
