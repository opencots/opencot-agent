// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {spawn} from 'node:child_process'
import {existsSync,readFileSync} from 'node:fs'
import {createInterface} from 'node:readline'
import {once} from 'node:events'
import {join,dirname,resolve} from 'node:path'
import {randomUUID} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {sandbox} from './fixture.mjs'
import {companion,settings} from '../src/pet-bridge.mjs'
import {activity} from '../src/pet-activity.mjs'
import {reserve,reserveAccount,accountBusy} from '../src/instance-lease.mjs'
import {request} from '../src/ipc.mjs'

const file=process.env.TEST_AGENT_CLI?resolve(dirname(process.env.TEST_AGENT_CLI),'../windows/pet.mjs'):resolve('windows/pet.mjs')
const key=()=>randomUUID().replaceAll('-','')
function launch(t,home){
  const proc=spawn(process.execPath,[file],{windowsHide:true,stdio:['pipe','pipe','ignore'],env:{...process.env,OPENCOT_AGENT_HOME:home}})
  const replies=new Map()
  let seq=0
  const lines=createInterface({input:proc.stdout})
  lines.on('line',line=>{
    const {id,ok,data,error}=JSON.parse(line)
    const item=replies.get(id)
    replies.delete(id)
    if(ok)item.resolve(data)
    else item.reject(Error(error))
  })
  t.after(async()=>{
    const gone=proc.exitCode===null?once(proc,'close'):null
    proc.stdin.end()
    await gone
  })
  return (op,args={})=>{
    const id=++seq
    const item=Promise.withResolvers()
    replies.set(id,item)
    proc.stdin.write(JSON.stringify({id,op,...args})+'\n')
    return item.promise
  }
}

test('pet preferences stay local and never block first-time configuration',{timeout:45000},async t=>{
  const {home,run,init}=await sandbox(t)
  const set=settings(home)
  const p=await set()
  assert.equal(p.enabled,false)
  assert.equal(p.themes.length,5)
  assert.equal(existsSync(home),false)
  await Promise.all([set({character:'modou',enabled:true}),set({x:-540,y:160})])
  assert.equal((await set()).character,'modou')
  assert.equal((await set()).x,-540)
  for(const data of [{character:'../bad'},{session:'probe-x'},{x:1.1},{home:'bad'},{prompt:'bad'},{enabled:1}]){
    await assert.rejects(set(data))
  }
  await run(init)
  await run(['start'])
  assert.equal((await companion(home)({op:'state'})).state,'ready')
})

test('desktop pipe handles concurrent send, model choice, cancellation, history and isolated homes',{timeout:90000},async t=>{
  const cleanup=[]
  const hooks={after:fn=>cleanup.unshift(fn)}
  const {home,run,init,blocked,release,calls}=await sandbox(hooks)
  t.after(async()=>{
    release.resolve()
    const errors=[]
    for(const close of cleanup)try{await close()}catch(e){errors.push(e)}
    if(errors.length)throw new AggregateError(errors,'pet teardown')
  })
  await run([...init,'--auth','none'])
  await run(['models','add','sol','--model','gpt-6.2-sol','--base-url',init[2],'--auth','none'])
  const name='小秘书'
  const second=await run(['instance','create',name,'--confirm'])
  await run([...init,'--auth','none','--instance',name])
  await run(['start'])
  await run(['instance','start',name,'--confirm'])
  hooks.after(()=>run(['instance','stop',name,'--confirm']))
  const a=launch(hooks,home),b=launch(hooks,second.home),session='pet'
  const send=(client,prompt,requestId=key())=>client('send',{session,prompt,requestId})
  await a('set',{patch:{enabled:true,character:'huazhi'}})
  await b('set',{patch:{enabled:true,character:'xiaohe'}})
  assert.equal((await a('get')).character,'huazhi')
  assert.equal((await b('get')).character,'xiaohe')
  assert.equal((await a('state')).state,'ready')
  await assert.rejects(request(home,'pet',{session,remote:true}))
  await assert.rejects(a('approve',{session}))
  assert.ok((await a('models',{session})).items.some(m=>m.name==='sol'))
  assert.equal((await a('model',{session,name:'sol'})).current,'sol')
  assert.equal((await a('state',{session})).model,'gpt-6.2-sol')
  assert.notEqual((await b('state',{session})).model,'gpt-6.2-sol')
  const first=key()
  const parallel=await Promise.all([send(a,'slow-one',first),send(b,'fast-two')])
  assert.deepEqual(parallel.map(r=>r.reply),['alpha','beta'])
  assert.ok(calls.some(c=>c.model==='gpt-6.2-sol'))
  assert.equal((await send(a,'slow-one',first)).reply,'alpha')
  await assert.rejects(send(a,'different',first))
  assert.equal(calls.length,2)
  const left=JSON.stringify(await a('history',{session})),right=JSON.stringify(await b('history',{session}))
  assert.ok(left.includes('alpha')&&!left.includes('beta')&&!right.includes('alpha')&&right.includes('beta'))
  assert.ok((await a('sessions')).items.some(item=>item.id==='pet'))
  assert.doesNotMatch(readFileSync(join(home,'pet.json'),'utf8'),/slow-one|alpha|apiKey|Bearer/)
  const id=key()
  const pending=send(a,'hold-this-turn',id).catch(()=>null)
  await Promise.race([blocked.promise,pending.then(()=>assert.fail('missing active request'))])
  try{
    const live=await a('progress',{session,requestId:id})
    assert.notEqual(live.status,'idle')
    assert.equal((await a('cancel',{session:'other',requestId:id})).status,'idle')
    assert.equal((await a('cancel',{session,requestId:id})).status,'cancelling')
  }finally{release.resolve()}
  await pending
  assert.equal((await a('progress',{session,requestId:id})).status,'idle')
  assert.equal((await send(b,'fast-two')).reply,'beta')
})

test('local notifications are scoped, deduplicable and do not expose drafts or approval tickets',()=>{
  const db=new DatabaseSync(':memory:')
  try{
    db.exec("CREATE TABLE work_transitions(seq,profile,id,kind,state,at);CREATE TABLE occurrences(seq,state,finished);"+
      "CREATE TABLE dispatch_log(id,source,created,profile,state);"+
      "INSERT INTO work_transitions VALUES(1,'p','ee42','goal','approval',10),(2,'p','ee42','goal','completed',20),"+
      "(3,'p','99','computer','approval',20),(4,'other','unrelated','goal','approval',21);"+
      "INSERT INTO dispatch_log VALUES('private','telegram',11,'p','done');INSERT INTO occurrences VALUES(12,'completed',50)")
    const work={live:new Map([['s',{pending:{view:{id:'secret-ticket',expires:400,text:'private input'}}}]])}
    const get=()=>activity({db,profile:'p'},work,null,120)
    assert.deepEqual(get(),get())
    assert.equal(get().approvals.length,2)
    assert.equal(get().notifications.length,5)
    assert.doesNotMatch(JSON.stringify(get()),/private|secret-ticket|unrelated/)
  }finally{db.close()}
})

test('exclusive peripheral and bot claims reject concurrent ownership and release cleanly',async()=>{
  const slot=['desktop-test',key()]
  const release=reserve(slot,'blocked')
  try{
    assert.throws(()=>reserve(slot,'blocked'),/blocked/)
    const program="import {reserve} from './src/instance-lease.mjs';try{reserve("+JSON.stringify(slot)+",'busy');process.exitCode=2}catch(e){if(e.message!=='busy')throw e}"
    const proc=spawn(process.execPath,['--input-type=module','-e',program],{windowsHide:true,stdio:'ignore'})
    assert.equal((await once(proc,'close'))[0],0)
  }finally{release()}
  reserve(slot,'blocked')()
  const home=resolve(key()),id=key()
  const lock=reserveAccount(join(home,'instances','A'),'feishu',{appId:id})
  try{
    assert.throws(()=>reserveAccount(home,'feishu',{appId:id}),e=>e.message===accountBusy)
    reserveAccount(home,'feishu',{appId:key()})()
  }finally{lock()}
})
