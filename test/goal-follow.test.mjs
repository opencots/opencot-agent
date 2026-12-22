// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as wait} from 'node:timers/promises'
import {Tasks} from '../src/tasks.mjs'
import {Studio} from '../src/studio.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {operation,permitted} from '../src/web-access.mjs'

const hour=3600000
const plan=JSON.stringify({steps:[{title:'分析',task:'写出完整简报',method:'检查交付',level:'simple'}],checks:['有结论']})
const review=(quote,extra)=>JSON.stringify({lesson:'逐项检查交付日期',results:[{pass:true,quote,note:'已核对'}],...extra})
const answer=p=>p.startsWith('【规划】')?plan:p.startsWith('【复核】')?review(JSON.parse(p.split('\n').at(-1)).成品):'第一版报告'
const spec={id:'brief-test',name:'摘要',version:'1.0.9',description:'撰写摘要',steps:['提取 {{input}}','汇总 {{previous}}'],example:'初始样例'}
const options={direction:'追加一个场景',rounds:3,hours:2,limit:5,confirm:true}
async function fixture(t,reply=answer,reference=false){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const config={workspace:process.cwd(),providerId:'test'}
  const tasks=new Tasks(db,config,()=>null,()=>null)
  const primary={name:'main',model:'base',providerId:'local'}
  const plugins={models:{primary,profiles:[primary],refresh:async()=>{},prepare:async(_,s)=>s,supported:()=>true}}
  const studio=new Studio(tasks,plugins)
  const calls=[]
  studio.ask=async(_,role,prompt)=>{calls.push(prompt);return reply(prompt,calls.length)}
  if(reference){
    studio.save(spec,'local')
    await studio.command({},'enable',spec.id)
  }
  const {runs, follows}=studio
  const {id}=await runs.goal({input:'不应自动带入的内部目标',reference:reference?spec.id:undefined})
  await runs.tick({})
  return {studio,tasks,plugins,db,calls,runs,follows,id,now:Date.now()}
}

test('missed intervals coalesce, only a reviewed answer is carried over and a cited stop condition ends the chain',async t=>{
  const {runs,id,now,calls,follows,tasks,plugins}=await fixture(t,(p,n)=>{
    if(n<=3)return answer(p)
    if(p.startsWith('【复核】'))return review('含四个场景',{reached:true,proof:'含四个场景'})
    if(p.startsWith('【执行】'))return '最终文档，含四个场景'
    return plan
  })
  follows.start(id,{...options,until:'有四个场景'},now)
  follows.tick(now+hour)
  assert.equal(runs.list().length,1)
  const later=now+72*hour
  follows.tick(later)
  follows.tick(later+360000)
  const f=follows.get(id)
  assert.equal(f.issued,1)
  assert.equal(runs.list().length,2)
  const restarted=new Studio(tasks,plugins)
  restarted.ask=async(...args)=>await runs.studio.ask(...args)
  restarted.follows.tick(later+hour)
  await restarted.runs.tick({})
  assert.equal(calls.length,6)
  for(const p of calls.slice(3)){
    assert.match(p,/第一版报告/)
    assert.doesNotMatch(p,/不应自动带入的内部目标/)
  }
  assert.equal(restarted.runs.show(f.latest).follow.proof,'含四个场景')
  restarted.follows.tick(later+2*hour)
  assert.match(restarted.follows.get(id).reason,/停止条件/)
  assert.equal(restarted.runs.list().length,2)
})

test('three rounds use only the latest answer and wait a whole interval after a slow completion',async t=>{
  const {runs,id,now,calls,follows,db}=await fixture(t,(p,n)=>
    p.startsWith('【执行】')?'交付稿第'+Math.floor(n/3)+'版':answer(p))
  follows.start(id,{...options,limit:3},now)
  let completed=now,previous=id
  for(let round=1;round<=3;round++){
    const due=completed+2*hour
    follows.tick(due-60000)
    assert.equal(follows.get(id).issued,round-1)
    follows.tick(due)
    const f=follows.get(id)
    assert.equal(f.issued,round)
    assert.equal(runs.show(f.latest).follow.from,previous)
    assert.equal(f.due,null)
    await runs.tick({})
    assert.equal(runs.show(f.latest).answer,'交付稿第'+round+'版')
    assert.equal(calls.length,3*(round+1))
    for(const prompt of calls.slice(-3)){
      assert.ok(prompt.includes('交付稿第'+(round-1)+'版'))
      if(round>1)assert.ok(!prompt.includes('交付稿第'+(round-2)+'版'))
    }
    completed=due+hour/2
    db.prepare('UPDATE studio_runs SET updated=? WHERE id=?').run(completed,f.latest)
    previous=f.latest
  }
  follows.tick(completed+48*hour)
  assert.equal(follows.get(id).state,'done')
  assert.equal(runs.list().length,4)
  assert.equal(calls.length,12)
})

test('identical results, exhausted rounds, stale changes and invalid stopping evidence cannot start extra rounds',async t=>{
  for(const kind of ['duplicate','cap','invalid']){
    const {runs,follows,id,now}=await fixture(t,(p,n)=>{
      if(n>3&&kind==='invalid'&&p.startsWith('【复核】'))return review('报告',{reached:true,proof:'不存在的证据'})
      if(n>3&&kind==='cap'&&p.startsWith('【执行】'))return '修改稿'
      return answer(p)
    })
    const config={...options,rounds:kind==='cap'?1:2,until:kind==='invalid'?'达成条件':''}
    assert.throws(()=>follows.start(id,{...config,confirm:false}))
    assert.throws(()=>follows.start(id,{...config,rounds:13}))
    assert.throws(()=>follows.start(id,{...config,hours:0}))
    const track=follows.start(id,config,now)
    assert.throws(()=>follows.start(id,config))
    const paused=follows.change(id,'hold',{revision:track.revision,confirm:true},now)
    follows.tick(now+6*hour)
    assert.equal(runs.list().length,1)
    assert.throws(()=>follows.change(id,'unhold',{revision:track.revision,confirm:true}))
    follows.change(id,'unhold',{revision:paused.revision,confirm:true},now+7*hour)
    follows.tick(now+8*hour)
    assert.equal(runs.list().length,1)
    follows.tick(now+10*hour)
    await runs.tick({})
    follows.tick(now+20*hour)
    assert.equal(runs.list().length,2)
    const f=follows.get(id)
    if(kind==='invalid'){
      assert.equal(f.current,'interrupted')
      assert.equal(runs.show(f.latest).diagnosis.code,'format')
      assert.throws(()=>runs.command('resume',f.latest,{extra:1}),/约定预算/)
    }else assert.match(f.reason,kind==='cap'?/轮数/:/无变化/)
  }
})

test('local phrasing resolves a unique short ID, needs fresh same-session consent and never calls a model',async t=>{
  const {id,studio,runs,calls,follows,db}=await fixture(t)
  const chat=(text,session='main')=>studio.goalPrompt(text,session)
  const key=id.slice(0,8)
  assert.match(await chat('请问最近进展')??'',/^$/)
  const team=runs.enqueue(null,{kind:'team',tasks:[{role:'甲',goal:'整理'},{role:'乙',goal:'复核'}]})
  assert.ok((await chat('我有哪些目标？')).includes(key))
  assert.ok(!(await chat('请问 我有哪些目标？')).includes(team.id.slice(0,8)))
  assert.ok((await chat('我有哪些任务？')).includes(team.id.slice(0,8)))
  assert.match(await chat('帮我查看目标 '+key),/第一版报告/)
  follows.start(id,options)
  const hold=await chat('暂停跟进 '+key)
  const token=hold.match(/确认操作 [a-f0-9]+/)[0]
  await assert.rejects(chat(token,'other'))
  assert.equal(follows.get(id).state,'active')
  assert.match(await chat(token),/已暂停/)
  await assert.rejects(chat(token))
  const resume=await chat('恢复跟进 '+key)
  assert.match(await chat(resume.match(/确认操作 [a-f0-9]+/)[0]),/跟进中/)
  assert.match(await chat('查看跟进计划'),/追加一个场景/)
  const queued=await runs.goal({input:'新任务'})
  const confirm=await chat('取消目标 '+queued.id)
  db.prepare('UPDATE studio_runs SET updated=updated+1 WHERE id=?').run(queued.id)
  await assert.rejects(chat(confirm.match(/确认操作 [a-f0-9]+/)[0]),/状态/)
  assert.equal(runs.show(queued.id).state,'queued')
  assert.equal(calls.length,3)
})

test('diagnostics do not forward raw provider errors and natural resume reuses existing checkpoints',async t=>{
  const {id,studio,calls,runs}=await fixture(t,(p,n)=>{
    if(n===2)throw Error('slot=DO-NOT-LEAK-123')
    return answer(p)
  })
  const result=runs.command('diagnose',id)
  assert.equal(result.diagnosis.code,'request')
  assert.equal(result.diagnosis.step,2)
  const detail=await studio.goalPrompt('诊断目标 '+id,'s')
  assert.match(detail,/请求/)
  assert.doesNotMatch(detail,/DO-NOT-LEAK/)
  const message=await studio.goalPrompt('继续目标 '+id,'s')
  assert.equal(runs.show(id).state,'interrupted')
  await studio.goalPrompt(message.match(/确认操作 [a-f0-9]+/)[0],'s')
  await runs.tick({})
  assert.equal(runs.show(id).state,'completed')
  assert.equal(calls.filter(c=>c.startsWith('【规划】')).length,1)
})

test('two skill revisions share the same prefix and cannot switch without owner adoption or after a version change',async t=>{
  const {id,runs,studio,calls}=await fixture(t,(p,n)=>n<=3?answer(p):n===4?'同一份中间结果':p.includes('交付日期')?'候选答案':'原始答案',true)
  assert.equal(runs.show(id).canImprove,true)
  const draft=runs.command('improve',id)
  assert.equal(draft.calls,3)
  assert.equal(draft.spec.version,'1.0.10')
  const sample={input:'独立新样例',confirm:true}
  assert.throws(()=>runs.command('compare',id,{...sample,lesson:'{{input}}'}))
  assert.throws(()=>runs.command('compare',id,{...sample,input:spec.example}))
  const trial=runs.command('compare',id,sample)
  await runs.tick({})
  const report=runs.show(trial.id)
  assert.equal(calls.length,6)
  assert.ok(calls.slice(-2).every(s=>s.includes('同一份中间结果')))
  assert.deepEqual(report.parts.map(p=>p.result),['同一份中间结果','原始答案','候选答案'])
  assert.equal(studio.row(spec.id).enabled,1)
  const confirm={ticket:report.comparison.ticket,confirm:true}
  assert.throws(()=>runs.command('adopt',trial.id,{...confirm,ticket:'old'}))
  await studio.command({},'disable',spec.id)
  assert.throws(()=>runs.command('adopt',trial.id,confirm))
  await studio.command({},'enable',spec.id)
  runs.command('adopt',trial.id,confirm)
  assert.equal(studio.row(spec.id).enabled,0)
  assert.equal(JSON.parse(studio.row(spec.id).manifest).version,'1.0.10')
  assert.throws(()=>runs.command('adopt',trial.id,confirm))
  await studio.command({},'rollback',spec.id)
  assert.equal(JSON.parse(studio.row(spec.id).manifest).version,spec.version)
  assert.throws(()=>runs.command('adopt',trial.id,confirm))
})

test('CLI and IPC keep plans local and restoring an isolated backup suspends scheduled work',async t=>{
  const {run,home,init,calls}=await sandbox(t,(_,p)=>({role:'assistant',content:p.includes('【规划】')?plan:p.includes('【复核】')?review('报告正文'):'报告正文'}))
  await run([...init,'--auth','none'])
  await run(['start'])
  for(const action of ['follow','tracks','hold','unhold','end','diagnose','improve','compare','adopt']){
    const op=operation('studio',{action})
    assert.equal(op,'studio.'+action)
    for(const role of ['viewer','operator','owner'])assert.equal(permitted(role,op),false)
    await assert.rejects(request(home,'studio',{action,remote:true}))
  }
  const {id}=await run(['studio','goal','生成报告'])
  for(let i=0;i<80;i++){
    const detail=await request(home,'studio',{action:'show',id})
    if(detail.state==='completed')break
    await wait(125)
  }
  const input=JSON.stringify(options)
  await run(['studio','follow',id],{fail:true,input})
  const track=await run(['studio','follow',id,'--confirm'],{input})
  assert.equal(track.state,'active')
  assert.equal((await run(['studio','diagnose',id])).diagnosis,null)
  assert.match((await run(['chat','查看跟进计划'])).reply,/追加一个场景/)
  const backup=await run(['backup','create'])
  await run(['stop'])
  await run(['backup','restore',backup.id,'--confirm'])
  await run(['start'])
  const [restored]=await run(['studio','tracks'])
  assert.equal(restored.state,'paused')
  await run(['studio','unhold',id,String(track.revision),'--confirm'],{fail:true})
  await run(['studio','end',id,String(restored.revision),'--confirm'])
  assert.equal((await run(['studio','tracks']))[0].state,'ended')
  assert.equal(calls.length,3)
})
