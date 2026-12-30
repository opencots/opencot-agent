// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {mkdtemp,readFile,rm} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {Tasks} from '../src/tasks.mjs'
import {MemoryLibrary} from '../src/library.mjs'
import {improveMemory} from '../src/reflection.mjs'
import {sandbox} from './fixture.mjs'

const paths={identity:'identity.md',state:'state.md',reference:'references.md',profile:'users/owner/profile.md',
  decision:'reference/decisions.md',project:'reference/projects.md',preference:'reference/preferences.md',idea:'reference/ideas.md'}
const routes=Object.fromEntries(Object.entries(paths).map(([k,path])=>[k,{path}]))
const now=Date.parse('2026-12-09T10:00:00Z')
async function setup(t){
  const home=await mkdtemp(join(tmpdir(),'opencot-memory-'))
  const db=new DatabaseSync(':memory:')
  t.after(async()=>{db.close();await rm(home,{recursive:true,force:true})})
  const tasks=new Tasks(db,{workspace:home},()=>null,()=>null,now)
  db.exec("UPDATE maintenance SET zone='Asia/Shanghai'")
  const lib=tasks.library=new MemoryLibrary(home,tasks,routes,now)
  const c=tasks.continuity
  const capture=(note,session='work')=>{
    c.record('agent-'+session,note,'')
    return c.facts('list').find(f=>f.note===note)
  }
  const approve=r=>{c.facts('private',r.id);lib.sync()}
  const model=ask=>{
    const studio={tasks,db,profile:tasks.profile,ask}
    improveMemory(studio)
    return studio
  }
  return {db,home,lib,tasks,c,capture,approve,model}
}

test('a new decision deactivates an approved value and never bleeds into named continuations',async t=>{
  const {lib,c,capture,approve}=await setup(t)
  const old=capture('决策：春季发布使用蓝色封面')
  approve(old)
  const replacement=capture('决策：春季发布改用绿色封面')
  assert.deepEqual(replacement.replaces,[old.note])
  assert.match(lib.context('封面颜色','work'),/蓝色/)
  assert.doesNotMatch(lib.context('封面颜色','work'),/绿色/)
  approve(replacement)
  assert.equal(c.facts('list').find(r=>r.id===old.id).state,'superseded')
  assert.doesNotMatch(lib.context('封面颜色','work'),/蓝色/)
  assert.match(lib.context('继续','work'),/绿色/)
  assert.doesNotMatch(lib.context('继续上次的数据库迁移','work')||'',/封面/)
  assert.doesNotMatch(lib.context('继续','another')||'',/封面/)
  lib.turn('work','继续上次的数据库迁移','没有找到')
  assert.doesNotMatch(lib.context('继续','work')||'',/封面/)
  assert.equal(lib.summary().counts.decisions,1)
  const page=lib.command('logs','decisions').rows.find(r=>!r.path.endsWith('INDEX.md'))
  const body=await readFile(join(lib.summary().root,page.path),'utf8')
  assert.match(body,/session:work/)
  assert.doesNotMatch(body,/蓝色/)
  lib.command('sync',null,{confirm:true})
  assert.ok(lib.command('logs','archive').rows.length)
  c.facts('forget',replacement.id)
  lib.sync()
  await assert.rejects(readFile(join(lib.summary().root,page.path)),{code:'ENOENT'})
  assert.doesNotMatch(lib.context('封面','work')||'',/封面/)
  const again=capture(old.note)
  assert.equal(again.state,'review')
  approve(again)
  assert.match(lib.context('继续','work'),/蓝色/)
})

test('weekly tidy archives only explicitly closed projects and an approved reopening restores the topic',async t=>{
  const {lib,db,capture,approve}=await setup(t)
  const done=capture('项目：北风工程：已结项')
  approve(done)
  const next=Date.now()+31*86400000
  lib.sync(next,{},true)
  assert.equal(lib.summary().counts.projects,0)
  assert.doesNotMatch(lib.context('北风工程','work')||'',/北风工程/)
  assert.equal(lib.command('logs','archive').rows.filter(r=>r.path.startsWith('archive/projects/')).length,1)
  assert.equal(db.prepare('SELECT state FROM facts WHERE id=?').get(done.id).state,'private')
  approve(capture('项目：北风工程：进入二期'))
  assert.match(lib.context('北风工程','work'),/二期/)
  assert.equal(lib.command('logs','archive').rows.filter(r=>r.path.startsWith('archive/projects/')).length,0)
})

test('conversation excerpts are restricted to their own session even if text includes another session name',async t=>{
  const {lib}=await setup(t)
  lib.command('policy',null,{detail:true,confirm:true})
  lib.turn('alpha','我的第一条记录','收到')
  lib.turn('beta',' · 本机对话 alpha · 第二条记录','收到')
  const injected=lib.context('继续','alpha')
  assert.match(injected,/第一条记录/)
  assert.doesNotMatch(injected,/第二条记录/)
  const diary=lib.command('logs','diaries').rows[0]
  assert.match(lib.row(diary.path).body,/Local turns · 2\b/)
  assert.doesNotMatch(lib.row(diary.path).body,/第一条记录/)
})

test('bilingual concepts, durable session anchors, review provenance and categorised pages',async t=>{
  const {tasks,home,lib,capture,approve}=await setup(t)
  approve(capture('项目：数据库迁移：先在内部验证'))
  approve(capture('决策：数据库迁移：按批次执行','different'))
  approve(capture('项目：年度预算：单独审批'))
  const msg='continue the SQL migration'
  assert.match(lib.context(msg,'temp'),/先在内部验证/)
  assert.match(lib.context(msg,'temp'),/按批次执行/)
  assert.doesNotMatch(lib.context(msg,'temp'),/年度预算/)
  lib.turn('temp',msg,'ok')
  const restarted=new MemoryLibrary(home,tasks,routes)
  assert.match(restarted.context('继续','temp'),/数据库迁移/)
  assert.equal(restarted.summary().counts.projects,2)
  assert.equal(restarted.summary().counts.decisions,1)
  assert.ok(restarted.summary().counts.diaries)
  assert.throws(()=>restarted.command('show','reference/projects/../../config.json'))
  assert.throws(()=>restarted.command('logs','../../'))
  assert.throws(()=>restarted.command('edit','reference/decisions/INDEX.md',{rev:1,text:'change',confirm:true}))
})

test('nightly queue catches up after downtime, keeps 75 turns and defers new arrivals at the high water mark',async t=>{
  const {model}=await setup(t)
  const seen=[]
  const ask=async(_core,_role,prompt)=>{
    seen.push(...JSON.parse(prompt.split('\n').at(-1)).map(t=>t.prompt))
    return '[]'
  }
  let s=model(ask)
  s.observe('chat','prior','ignore')
  await s.reflect(null,'auto',now)
  for(let i=0;i<75;i++)s.observe('chat','turn '+i,'reply')
  assert.equal(s.memoryStatus().pending,75)
  const at=Date.parse('2026-12-09T18:00:00Z')
  assert.equal(s.memoryStatus().next,at)
  await s.idle(null,at-1)
  assert.equal(seen.length,0)
  await s.idle(null,at+3600000)
  s.observe('chat','later','reply')
  s=model(ask)
  for(let i=1;i<16;i++)await s.idle(null,at+3600000+60000*i)
  assert.deepEqual(seen,Array.from({length:75},(_,i)=>'turn '+i))
  assert.equal(s.memoryStatus().processed,75)
  assert.equal(s.memoryStatus().pending,1)
  await s.idle(null,at+86400000)
  assert.equal(s.memoryStatus().pending,0)
  assert.equal(seen.at(-1),'later')
})

test('invalid model output never advances coverage; quoted suggestions need owner approval',async t=>{
  const {model,c,approve,lib}=await setup(t)
  const quote='风险优先于成本'
  const proposal={seq:1,kind:'pattern',subject:'决策原则',note:quote,quote}
  const answers=['not JSON',JSON.stringify([{...proposal,quote:'未说过的话'}]),
    JSON.stringify([proposal,{...proposal,kind:'correction',note:'优先考虑风险'}])]
  const s=model(async()=>answers.shift())
  await s.reflect(null,'auto',now)
  s.observe('serious','我的原则是'+quote,' understood')
  for(let i=0;i<2;i++)await assert.rejects(s.reflect(null,'reflect',now))
  assert.equal(s.memoryStatus().pending,1)
  assert.ok(s.memoryStatus().problem)
  assert.equal((await s.reflect(null,'reflect',now)).added,2)
  assert.equal(s.memoryStatus().pending,0)
  assert.equal(s.memoryStatus().problem,null)
  lib.sync()
  const pattern='users/owner/thinking-patterns.md'
  const corrections='reference/corrections.jsonl'
  assert.doesNotMatch(lib.row(pattern).body,/风险/)
  assert.equal(lib.row(corrections).body,'')
  for(const f of c.facts('list'))approve(f)
  assert.match(lib.row(pattern).body,/风险优先于成本/)
  assert.match(lib.context('你好','home'),/风险优先于成本/)
  assert.equal(JSON.parse(lib.row(corrections).body).quote,quote)
  assert.equal(JSON.parse(lib.row(corrections).body).source,'session:serious')
})

test('nightly model budget, old consent and manual clearing are respected',async t=>{
  const {model,db,tasks}=await setup(t)
  let calls=0
  const s=model(async()=>{calls++;return '[]'})
  db.prepare('INSERT INTO reflection_policy VALUES(?,1,0)').run(tasks.profile)
  s.observe('a','old consent','reply')
  await s.idle(null,now)
  assert.equal(calls,0)
  await s.reflect(null,'auto',now)
  for(let i=0;i<100;i++)s.observe('a','more '+i,'reply')
  const at=s.memoryStatus().next
  for(let i=0;i<14;i++)await s.idle(null,at+60000*i)
  assert.equal(calls,12)
  assert.equal(s.memoryStatus().pending,5)
  await s.reflect(null,'pause',now)
  assert.equal(s.memoryStatus().pending,0)
  assert.equal(s.memoryStatus().enabled,false)
})

test('owner memory in a real session never injects an obsolete decision or unrelated topic into the model',async t=>{
  const {run,init,calls}=await sandbox(t)
  await run([...init,'--auth','none'])
  await run(['start'])
  for(const value of ['使用蓝色','改用绿色']){
    await run(['chat','决策：春季发布'+value+'封面'])
    const fact=(await run(['fact','list'])).find(f=>f.state==='review')
    await run(['fact','private',fact.id])
  }
  const system=()=>JSON.stringify(calls.at(-1).messages.filter(m=>m.role==='system'))
  await run(['chat','封面定的什么颜色？','--session','review'])
  assert.match(system(),/绿色/)
  assert.doesNotMatch(system(),/蓝色/)
  await run(['chat','继续上次的数据库迁移','--session','review'])
  assert.doesNotMatch(system(),/封面/)
})
