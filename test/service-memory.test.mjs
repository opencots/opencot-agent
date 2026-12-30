// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {join} from 'node:path'
import {sandbox} from './fixture.mjs'
import {load} from '../src/profile.mjs'
import {credentials} from '../src/windows.mjs'
import {serve} from '../src/service.mjs'
import {request} from '../src/ipc.mjs'
import {scanHistory} from '../src/memory-history.mjs'
import {NightlyMemory} from '../src/memory-cycle.mjs'

test('switching between ordinary and hosted workers retains private memory, history and review settings',async t=>{
  const {home,init,run,calls}=await sandbox(t)
  const library=(action,id,options)=>request(home,'library',{action,id,options})
  const confirm={confirm:true}
  await run([...init,'--auth','none'])
  await run(['start'])
  await library('skill-review-off',undefined,confirm)
  await run(['chat','请记住我叫小林'])
  await run(['chat','帮我看看纸鸢附件'])
  const identity=await library('show','identity')
  const before=await library('logs','handoffs')
  assert.equal(before.rows.length,1)
  await run(['stop'])

  // Exercise the actual host path with an isolated profile and mock model.
  // Do not install an OS service or touch credentials of other instances.
  const stop=new AbortController(),ready=Promise.withResolvers()
  const done=serve(home,ready.resolve,undefined,{signal:stop.signal,event:()=>{},credentials:credentials(await load(home),{})})
  try{
    await Promise.race([done,ready.promise])
    const {personal,review}=await library('list')
    assert.equal(personal.owner,'小林')
    assert.equal(review.enabled,false)
    assert.deepEqual(await library('show','identity'),identity)
    assert.deepEqual(await library('logs','handoffs'),before)
    for(const action of ['backfill','night','recall']){
      await assert.rejects(request(home,'library',{action,remote:true,options:{...confirm,query:'纸鸢'}}),/本机主人/)
      if(action!=='recall')await assert.rejects(library(action))
    }
    assert.equal((await library('backfill',undefined,confirm)).local,1)
    assert.equal((await library('backfill',undefined,confirm)).added,0)
    assert.match(JSON.stringify(await library('recall',undefined,{query:'纸鸢'})),/纸鸢附件/)
    const ask=prompt=>request(home,'chat',{session:'new',prompt})
    assert.match((await ask('今天聊了什么？')).reply,/纸鸢附件/)
    assert.match((await ask('我喜欢简洁的回答')).reply,/私有记忆/)
    assert.equal(calls.length,1)
    await ask('请帮我写一段和记忆有关的话')
    assert.equal(calls.length,2)
    const tools=calls.at(-1).tools
    assert.deepEqual(tools.filter(name=>name.startsWith('memory_')).sort(),['memory_history','memory_read','memory_search'])
    assert.ok(tools.every(name=>name.startsWith('memory_')||['file_search','grep_search','list_dir','read'].includes(name)))
    assert.doesNotMatch(JSON.stringify(calls.at(-1)),/纸鸢附件|小林/)
    assert.equal((await library('night',undefined,confirm)).days,1)
  }finally{
    stop.abort()
    await done
  }
  await run(['start'])
  const {personal,review}=await library('list')
  assert.equal(personal.owner,'小林')
  assert.equal(review.enabled,false)
  assert.ok(personal.night.last)
  assert.match((await library('show','profile')).body,/简洁/)
})

test('personal backfill omits foreign pins, orphan workbench sessions, project turns and phone receipts',async t=>{
  let db,runtime
  t.after(()=>{db?.close();runtime?.close()})
  const {home,init,run}=await sandbox(t)
  await run([...init,'--auth','none'])
  db=new DatabaseSync(':memory:')
  runtime=new DatabaseSync(join(home,'runtime.sqlite'))
  db.exec(`CREATE TABLE chat_index(scope,name); CREATE TABLE chat_flags(scope,name,archived);
    CREATE TABLE chat_delivery(run,id); CREATE TABLE workbench_threads(name,profile,uid,workspace,folder);
    CREATE TABLE workbench_thread_projects(thread);`)
  runtime.exec(`CREATE TABLE logical_sessions(id,workspace_id);
    CREATE TABLE session_messages(session_id,run_id,role,content_json,created_at);
    CREATE TABLE agent_session_compositions(session_id,agent_id,agent_uid);`)
  const add=(name,uid)=>{
    const lane='agent-'+name
    db.prepare("INSERT INTO chat_index VALUES('p',?)").run(name)
    runtime.prepare("INSERT INTO logical_sessions VALUES(?,'agent')").run(lane)
    if(uid!==undefined)runtime.prepare("INSERT INTO agent_session_compositions VALUES(?,'same-name',?)").run(lane,uid)
    return key=>runtime.prepare("INSERT INTO session_messages VALUES(?,?,'user',?,?)").run(lane,key,JSON.stringify({text:key}),Date.now())
  }
  const main=add('main','mine')
  main('local');main('phone');main('desktop')
  db.exec("INSERT INTO chat_delivery VALUES('phone','remote:bbbb:1'),('desktop','remote:aaaa:2')")
  add('legacy')('legacy')
  add('retired',null)('retired')
  add('another','foreign')('another')
  for(const role of ['personal','foreign','project','orphan']){
    const name='wb-'+role.charCodeAt(0).toString(16).repeat(15)+role.length.toString(16).padStart(2,'0')
    add(name,'mine')(role)
    if(role!=='orphan')db.prepare("INSERT INTO workbench_threads VALUES(?,'p',?,'agent','base')").run(name,role==='foreign'?'foreign':'mine')
    if(role==='project')db.prepare('INSERT INTO workbench_thread_projects VALUES(?)').run(name)
  }
  const tasks={profile:'p',workbench:{device:'aaaa'},conversationMemory:{uid:'mine'}}
  const seen=[]
  scanHistory({db,lib:{home},tasks,all:()=>[]},({key})=>seen.push(key),{localOnly:true})
  assert.deepEqual(seen,['local','desktop','legacy','personal'])
})

test('personal nightly summaries defer to a running review and advertise their activity until completion',async t=>{
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  db.exec(`CREATE TABLE memory_observations(scope,event,day,topics);
    INSERT INTO memory_observations VALUES('p','one','2025-01-01','["files"]');
    CREATE TABLE memory_changes(scope,seq,at)`)
  const review={running:true}
  const tasks={current:()=>true,memory:{timer:()=>({zone:'UTC'})},conversationMemory:{review}}
  const night=new NightlyMemory({tasks,db,scope:'p',lib:{safeSync(){}},atomic:fn=>fn(),patterns(){},
    get:(sql,...args)=>db.prepare(sql).get('p',...args),all:(sql,...args)=>db.prepare(sql).all('p',...args)})
  const now=Date.parse('2025-01-02T03:00:00Z')
  assert.equal(await night.run(now),undefined)
  assert.equal(night.running,false)
  review.running=false
  const done=night.run(now)
  assert.equal(night.running,true)
  assert.equal(await night.run(now,true),undefined)
  assert.deepEqual(await done,{days:1})
  assert.equal(night.running,false)
  assert.equal(night.status().last,now)
})
