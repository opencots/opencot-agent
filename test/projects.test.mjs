// SPDX-License-Identifier: MIT
import {DatabaseSync} from 'node:sqlite'
import test from 'node:test'
import assert from 'node:assert/strict'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {Dispatch} from '../src/dispatch.mjs'
import {Continuity} from '../src/continuity.mjs'
import {Supervision} from '../src/supervision.mjs'
import {request} from '../src/ipc.mjs'
import {permitted,operation} from '../src/web-access.mjs'

function fixture(t){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const sent=[]
  const tasks={db,profile:'p',config:{workspace:'workspace'},binding:'binding',
    channel:()=>({push:(...args)=>sent.push(args)}),transaction:f=>{
      db.exec('BEGIN')
      try{f();db.exec('COMMIT')}catch(e){db.exec('ROLLBACK');throw e}
    }}
  const d=tasks.dispatch=new Dispatch(tasks)
  tasks.continuity=new Continuity(tasks)
  tasks.supervision=new Supervision(tasks,{})
  const service=d.projects
  const cmd=(op,id,opts)=>service.command(id,{op,confirm:true,...opts})
  const create=name=>cmd('create',null,{name,note:'保密分析记录'})
  const queue=(p,opts)=>cmd('schedule',p.id,{steps:['秘密计划'],...opts})
  const grant=(p,opts)=>cmd('grant',p.id,{...p.choices[0],revision:p.revision,...opts})
  const incoming=text=>service.inbound('telegram',tasks.binding,'chat',text)
  const set=(p,state)=>db.prepare('UPDATE plans SET state=? WHERE id=?').run(state,p.items[0].task)
  return {db,tasks,service,cmd,create,queue,grant,incoming,set,sent}
}

test('cross-channel resumption needs an enrolled DM, one live revision and a second explicit confirmation',t=>{
  const {service,cmd,create,queue,grant,incoming,set,tasks}=fixture(t)
  const p=queue(create('春季计划'))
  assert.match(incoming('项目进度').body,/没有唯一/)
  set(p,'interrupted')
  const granted=grant(p,{relay:true,excerpt:'周二交付'})
  const progress=incoming('上午那个项目分析得怎么样了？')
  assert.match(progress.body,/周二交付/)
  assert.doesNotMatch(progress.body,/秘密|保密|token|票据/)
  assert.equal(service.policy(progress.dispatch),'send')
  const confirm=()=>incoming('继续做').body.match(/确认接力 [a-f0-9]{12}/)[0]
  const stale=confirm()
  set(p,'queued')
  set(p,'interrupted')
  assert.match(incoming(stale).body,/没有唯一/)
  const one=confirm()
  assert.match(incoming(one).body,/已从未完成步骤继续/)
  assert.match(incoming(one).body,/没有唯一/)
  assert.equal(service.view(p).items[0].state,'queued')
  tasks.binding='other'
  assert.equal(service.policy(progress.dispatch),'cancel')
  assert.match(incoming('项目进度').body,/没有唯一/)
  tasks.binding='binding'
  set(p,'interrupted')
  const previous=confirm()
  cmd('revoke',p.id,{grant:granted.grants[0].id})
  assert.equal(service.policy(progress.dispatch),'cancel')
  assert.match(incoming(previous).body,/没有唯一/)
  const g=grant(service.show(p.id),{relay:false})
  assert.match(incoming('继续项目 '+p.id).body,/仅支持/)
  assert.throws(()=>cmd('grant',p.id,{...g.choices[0],revision:g.revision,excerpt:'password=1234'}))
  assert.throws(()=>cmd('grant',p.id,{...g.choices[0],revision:p.revision}))
  assert.deepEqual(new Dispatch({...tasks,profile:'other'}).projects.projects(),[])
  assert.equal(permitted('owner',operation('dispatch',{action:'project'})),false)
})

test('project plans respect priority, due time, sleeping projects, wakeup, exact links, and one completion push',t=>{
  const {service,cmd,db,create,queue,grant,tasks,set,sent}=fixture(t)
  const now=Date.now()
  const a=queue(create('春'),{priority:3})
  const b=queue(create('夏'),{priority:1})
  const c=queue(create('秋'),{priority:0,due:now+9000})
  assert.equal(service.nextPlan(now+500).id,b.items[0].task)
  assert.equal(service.nextPlan(now+10000).id,c.items[0].task)
  assert.equal(service.nextPlan(now+360000).id,a.items[0].task)
  cmd('pause',b.id,{wake:now+3000})
  const sleeping=tasks.supervision.describe(tasks.supervision.latest(b.items[0].task),false,now+1000000)
  assert.equal(sleeping.stale,false)
  assert.match(sleeping.next,/休眠/)
  assert.equal(service.nextPlan(now+800).id,a.items[0].task)
  service.tick(now+3200)
  assert.equal(service.nextPlan(now+4000).id,b.items[0].task)
  assert.throws(()=>cmd('link',b.id,{task:a.items[0].task}))
  assert.throws(()=>cmd('archive',b.id))
  const p=grant(a,{notify:true})
  set(a,'completed')
  service.tick(now+6000)
  service.tick(now+9000)
  assert.equal(sent.length,1)
  assert.match(sent[0][2],/完成 1\/1/)
  assert.doesNotMatch(sent[0][2],/保密|秘密/)
  assert.equal(service.policy(sent[0][1]),'send')
  cmd('pause',p.id)
  assert.equal(service.policy(sent[0][1]),'hold')
  cmd('wake',p.id)
  const id=tasks.continuity.plans('add',null,['note']).id
  cmd('link',p.id,{task:id})
  assert.equal(service.policy(sent[0][1]),'cancel')
  assert.equal(service.show(p.id).grants.length,0)
  db.prepare("UPDATE plans SET state='interrupted' WHERE id=?").run(id)
  assert.throws(()=>cmd('resume',p.id,{task:id,checkpoint:service.show(p.id).items[0].revision}))
  assert.throws(()=>grant(service.show(p.id),{relay:true}))
})

test('real CLI, Rust plans, owner loopback DM, isolated group, persistent note and restore cleanup',{timeout:90000},async t=>{
  const {run,init,home,calls}=await sandbox(t)
  await run([...init,'--auth','none'])
  await run(['start'])
  const channel=(action,options)=>request(home,'plugin',{action,id:'loopback',options})
  await channel('install')
  await channel('configure',{groups:['room']})
  await channel('enable')
  await channel('probe')
  const project=(op,id,opts={})=>run(['project',op,...(id?[id]:[]),'--confirm'],{input:JSON.stringify(opts)})
  const p=await project('create',null,{name:'联调',note:'初始'})
  const show=()=>run(['project','show',p.id])
  await assert.rejects(request(home,'dispatch',{action:'project',options:{op:'list'},remote:true}))
  const n=await project('note',p.id,{note:'仅限本机的项目备注',session:'a',share:true})
  await run(['chat','--session','a','本机请求甲'])
  await run(['chat','--session','b','本机请求乙'])
  assert.match(JSON.stringify(calls[0]),/仅限本机的项目备注/)
  assert.doesNotMatch(JSON.stringify(calls[1]),/仅限本机的项目备注/)
  assert.match((await run(['chat','项目进度 联调'])).reply,/仅限本机的项目备注/)
  assert.equal(calls.length,2)
  const next=await project('schedule',p.id,{steps:['草拟一个发布计划'],revision:n.revision,share:true})
  const eventual=async fn=>{
    for(let i=0;i<120;i++){const r=await fn();if(r)return r;await wait(130)}
    assert.fail('timed out')
  }
  await eventual(async()=> (await request(home,'plan',{action:'show',id:next.items[0].task})).state==='completed')
  assert.match(JSON.stringify(calls[2]),/仅限本机的项目备注/)
  await channel('inject',{messageId:'10',text:'hello'})
  const dm=await show()
  const grant=await project('grant',p.id,{...dm.choices[0],revision:dm.revision,excerpt:'交接快照'})
  await channel('inject',{messageId:'11',text:'项目进度 联调'})
  const messages=async()=> (await channel('queue')).messages.filter(m=>m.state==='sent')
  const sent=await eventual(async()=> (await messages()).find(m=>m.reply?.includes('交接快照')))
  assert.match(sent.reply,/完成 1\/1/)
  assert.doesNotMatch(sent.reply,/仅限本机|草拟/)
  await channel('inject',{messageId:'12',text:'项目进度 联调',group:true,conversationId:'room'})
  await eventual(async()=> (await messages()).length>=3)
  assert.equal((await messages()).filter(m=>m.reply?.includes('交接快照')).length,1)
  assert.equal(JSON.stringify(calls.slice(-2)).includes('仅限本机的项目备注'),false)
  const backup=await run(['backup','create'])
  await project('revoke',p.id,{grant:grant.grants[0].id})
  await run(['stop'])
  await run(['backup','restore',backup.id,'--confirm'])
  await run(['start'])
  const restored=await show()
  assert.equal(restored.phase,'sleep')
  assert.equal(restored.session,null)
  assert.equal(restored.note,'仅限本机的项目备注')
  assert.deepEqual(restored.grants,[])
  assert.equal((await run(['project','list'])).projects.length,1)
})
