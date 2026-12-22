// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {randomUUID} from 'node:crypto'
import {readFile,writeFile} from 'node:fs/promises'
import {join} from 'node:path'
import {setTimeout as delay} from 'node:timers/promises'
import {Work} from '../src/work.mjs'
import {request} from '../src/ipc.mjs'
import {companion} from '../src/pet-bridge.mjs'
import {sandbox} from './fixture.mjs'

async function pending(pet){
  for(let i=0;i<100;i++){
    const item=(await pet({op:'reviews'})).items[0]
    if(item)return {...item,reviewId:item.id}
    await delay(70)
  }
  assert.fail('missing card')
}
const model=(data,prompt)=>{
  if(!data.tools?.length||data.messages.at(-1).role==='tool')return {role:'assistant',content:'done'}
  const replace=prompt.includes('replace')
  const args=replace?{path:'fixed.md',before:'old',after:'new'}:{path:'draft.md',content:'hello'}
  return {role:'assistant',tool_calls:[{index:0,id:'step',type:'function',function:{
    name:replace?'work_replace':'work_create',arguments:JSON.stringify(args)}}]}
}
const local={mode:'local',nickname:'小林',confirm:true}
test('fixed origin and owner are local controls. Pet reviews another session, rechecks deferred files across restart',async t=>{
  const f=await sandbox(t,model)
  await f.run(f.init);await f.run(['start'])
  const desk=(action,options={},remote=false)=>request(f.home,'work',{action,session:'main',options,remote})
  const pet=companion(f.home)
  const send=(prompt,execute=false)=>pet({op:'send',session:'pet',prompt,execute,requestId:randomUUID()})
  await assert.rejects(desk('policy',local,true))
  await assert.rejects(desk('inbox',{},true))
  await assert.rejects(desk('policy',{...local,mode:'files',channel:'loopback'}))
  await desk('policy',local)
  await assert.rejects(request(f.home,'conversation',{action:'flags',session:'main',options:{archived:true,pinned:false}}))
  for(const q of ['谁是你的主人','你有主人的概念吗？','我是谁','你是谁'])assert.match((await send(q)).reply,/小林/)
  assert.equal(f.calls.length,0)
  assert.match((await pet({op:'history',session:'pet'})).messages.at(-1).text,/小林/)
  assert.equal((await pet({op:'state',session:'main'})).ownerName,'小林')
  const run=send('write',true);run.catch(()=>{})
  const item=await pending(pet)
  assert.equal(item.session,'pet')
  const inspect=()=>pet({...item,op:'inspect'})
  assert.match((await inspect()).text,/draft.md/)
  const act=(decision,challenge)=>pet({...item,op:'decide',decision,challenge})
  await assert.rejects(pet({...item,op:'decide',decision:'approve',session:'main'}))
  await act('defer')
  assert.match((await run).reply,/已暂存/)
  assert.equal(f.calls.length,1)
  const stale=(await inspect()).challenge
  assert.ok(stale)
  const backup=await f.run(['backup','create'])
  await f.run(['stop']);await f.run(['start'])
  assert.equal((await desk('inbox')).owner,'小林')
  await assert.rejects(act('approve'))
  await assert.rejects(act('resume',stale))
  const {challenge}=await inspect()
  assert.ok(challenge&&challenge!==stale)
  const results=await Promise.allSettled([act('resume',challenge),act('resume',challenge)])
  assert.equal(results.filter(x=>x.status==='fulfilled').length,1)
  assert.equal(await readFile(join(f.home,'workspace','draft.md'),'utf8'),'hello')
  assert.equal((await desk('inbox')).recent[0].state,'verified')
  const file=join(f.home,'workspace','fixed.md')
  await writeFile(file,'old')
  const second=send('replace',true);second.catch(()=>{})
  const b=await pending(pet)
  await pet({...b,op:'decide',decision:'defer'})
  assert.match((await second).reply,/已暂存/)
  assert.equal(f.calls.length,2)
  const v=await pet({...b,op:'inspect'})
  await writeFile(file,'old+more')
  await assert.rejects(pet({...b,op:'decide',decision:'resume',challenge:v.challenge}))
  assert.equal(await readFile(file,'utf8'),'old+more')
  await pet({...b,op:'decide',decision:'dismiss',challenge:v.challenge})
  assert.equal((await desk('inbox')).pending.length,0)
  assert.ok(!JSON.stringify(f.calls).includes('小林'))
  await f.run(['stop'])
  await f.run(['backup','restore',backup.id,'--confirm'])
  await f.run(['start'])
  const recovered=await desk('inbox')
  assert.equal(recovered.pending.length,0)
  assert.equal(recovered.recent[0].state,'uncertain')
  assert.equal(recovered.nickname,'小林')
  await assert.rejects(act('resume',challenge))
})

function runtime(t){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const sent=[]
  const dest={session:'dm',binding:randomUUID(),state:'sent'}
  const plugins={destinations:()=>[['feishu','飞书']],destination:()=>dest,binding:()=>dest.binding,
    delivery:()=>dest.state,receipt:()=>dest.receipt,push:(_,dispatch,body)=>{sent.push({dispatch,body});return true}}
  const work=new Work({db,profile:'test',config:{workspace:'test'}},plugins,'维特')
  const {desk}=work
  desk.configure({...local,channel:'feishu',mode:'files'})
  const turn={id:'test',session:'meeting'}
  work.live.set(turn.session,turn)
  const start=(content='demo')=>work.request(turn,'work_create',{path:'plan.md',content})
  t.after(()=>turn.pending?.resolve('cancelled'))
  return {desk,work,turn,sent,dest,start}
}
test('delivery, receipt, binding, instance, and single decision are independent gates',async t=>{
  const a=runtime(t),b=runtime(t)
  const done=a.start(),other=b.start()
  const dm=(text,parent)=>a.work.answer(a.dest.binding,'dm',text,parent)
  const code=a.sent[0].body.match(/\/approve \S+/)[0]
  assert.equal(dm('同意'),undefined)
  assert.match(b.work.answer(b.dest.binding,'dm',code),/未转交/)
  a.dest.receipt='trusted'
  a.dest.state='uncertain'
  assert.match(dm(code),/未转交/)
  assert.equal(a.desk.list().pending[0].delivery,'uncertain')
  assert.equal(a.sent.length,1)
  a.dest.state='failed'
  assert.equal(a.desk.list().pending.length,1)
  a.dest.state='sent'
  assert.match(dm('同意','wrong'),/未转交/)
  assert.match(a.work.answer('wrong','dm',code),/未转交/)
  assert.match(dm('同意','trusted'),/已批准/)
  assert.equal(await done,'approved')
  assert.match(dm(code),/未转交/)
  const dispatch=b.sent[0].dispatch
  assert.equal(b.work.mayForward(b.dest.binding,dispatch),true)
  b.dest.binding=randomUUID()
  assert.equal(b.work.mayForward(b.dest.binding,dispatch),false)
  assert.equal(b.desk.list().linked,false)
  b.turn.pending.resolve('denied')
  assert.equal(await other,'denied')
})
test('private text stays local, revocation blocks dispatch, restart never replays approvals',async t=>{
  const a=runtime(t)
  const done=a.start('password=secret')
  assert.ok(!a.sent[0].body.includes('secret'))
  assert.equal(a.turn.pending.forward,undefined)
  a.turn.pending.resolve('denied')
  await done
  const wait=a.start()
  const {dispatch}=a.turn.pending.forward
  a.desk.configure(local)
  assert.equal(a.work.mayForward(a.dest.binding,dispatch),false)
  a.turn.pending.resolve('approved')
  await wait
  const fresh=new Work(a.work.tasks,a.work.plugins,'维特')
  assert.ok(fresh.desk.list().recent.some(r=>r.state==='uncertain'))
  assert.equal(fresh.desk.list().pending.length,0)
  fresh.tasks.loginNeeded=true;fresh.desk.account();fresh.desk.account()
  assert.equal(fresh.desk.list().messages.length,1)
  fresh.tasks.loginNeeded=false;fresh.desk.account()
  assert.equal(fresh.desk.list().messages.length,0)
})
