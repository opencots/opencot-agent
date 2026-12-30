// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {randomUUID} from 'node:crypto'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {setImmediate as tick} from 'node:timers/promises'
import {mkdtempSync,readFileSync,rmSync,writeFileSync} from 'node:fs'
import {MemoryLibrary} from '../src/library.mjs'
import {SupportSupervisor} from '../src/guest-supervisor.mjs'
import {operation,permitted} from '../src/web-access.mjs'
import {memoryPanel} from '../src/web/library.js'

async function fixture(t){
  const db=new DatabaseSync(':memory:'),home=mkdtempSync(join(tmpdir(),'owner-support-'))
  const config={agent:'a'.repeat(26),enabled:true,owner:randomUUID()}
  const remote={config,identity:{command:async()=>({signedIn:true,accountId:config.owner})}}
  const core={assistant:{agentUid:randomUUID()}}
  const tasks={db,continuity:{scope:'local-'+'1'.repeat(32)},workbench:{instance:randomUUID()}}
  const app=tasks.support=new SupportSupervisor(tasks,{instanceName:'维特',current:()=>core,remote})
  t.after(()=>{app.close();db.close();rmSync(home,{recursive:true,force:true})})
  const paths=['identity.md','state.md','references.md','users/owner/profile.md','reference/decisions.md',
    'reference/projects.md','reference/preferences.md','reference/ideas.md']
  const routes=Object.fromEntries(['identity','state','reference','profile','decision','project','preference','idea'].map((k,i)=>[k,{path:paths[i]}]))
  const lib=tasks.library=new MemoryLibrary(home,tasks,routes,Date.now(),[],{deferSync:true})
  const env=app.environment()
  const b={workspaceName:'worker',workspaceId:randomUUID(),sourceNames:['X3 客服库'],expertName:'客服专家',expertUid:randomUUID(),revision:'b'.repeat(64)}
  function add(name,uid,prompt){
    const row={subject:randomUUID(),service:randomUUID(),scope:env.scope}
    db.prepare("INSERT INTO support_clients VALUES (?,?,?,?,?,?,?,'active',?)")
      .run(row.scope,row.subject,name,uid,Date.now(),row.service,JSON.stringify(b),Date.now())
    app.memory.send(app.thread(env,row),randomUUID(),prompt,async()=>'了解',()=>true)
    app.record(env,row,'question')
    return row
  }
  const visitor=add('TaoSha','162292733830','我的设备型号是 X3')
  add('Jane','100000000001','我的设备型号是 Y9')
  await tick()
  app.syncPages()
  assert.equal(app.pageProblem,null)
  const call=(action,key,o)=>lib.command(action,key,o)
  return {lib,db,call,remote,app,core,tasks,visitor}
}
test('approved local owner can inspect only current, verified private projections',async t=>{
  const {lib,db,call,app,core,tasks,remote,visitor}=await fixture(t)
  const {docs,users}=await call('support-index')
  assert.equal(docs.length,20)
  assert.equal(users.length,2)
  const id=users.find(u=>u.name==='TaoSha').id
  const chats=await app.ownerView('visitor-index',{instance:tasks.workbench.instance,agentUid:core.assistant.agentUid})
  assert.equal(chats.find(c=>c.name==='TaoSha').id,id)
  assert.equal(docs.filter(d=>d.user===id).length,5)
  const file=docs.find(d=>d.user===id&&d.path.includes('/sessions/'))
  for(const d of docs){
    const r=await call('support-show',d.id)
    assert.equal(r.body,readFileSync(join(lib.directory(),d.path),'utf8'))
  }
  const result=await call('support-search',null,{query:'taosha'})
  assert.ok(result.rows.some(r=>r.id===file.id))
  assert.ok(!result.rows.some(r=>r.user&&r.user!==id))
  assert.equal(call('search',null,{query:'TaoSha'}).rows.length,0)
  assert.throws(()=>call('show',file.path))
  assert.throws(()=>call('edit',file.path,{confirm:true,text:'change'}))
  await assert.rejects(call('support-show','../identity.md'))
  await assert.rejects(call('support-show',file.path))
  for(const action of ['support-index','support-show','support-search']){
    const op=operation('library',{action})
    assert.equal(op,'library.'+action)
    for(const role of ['owner','viewer','operator'])assert.equal(permitted(role,op),false)
  }
  writeFileSync(join(lib.directory(),file.path),'unverified')
  await assert.rejects(call('support-show',file.id))
  await assert.rejects(call('support-search',null,{query:'unverified'}))
  app.syncPages()
  assert.doesNotMatch((await call('support-show',file.id)).body,/unverified|Y9/)
  db.prepare('UPDATE support_clients SET service=? WHERE subject=?').run(randomUUID(),visitor.subject)
  await assert.rejects(call('support-show',file.id))
  app.syncPages()
  await assert.rejects(call('support-show',file.id))
  remote.identity.command=async()=>({signedIn:true,accountId:visitor.subject})
  await assert.rejects(call('support-index'))
  await assert.rejects(call('support-search',null,{query:'TaoSha'}))
  remote.identity.command=async()=>({signedIn:false})
  await assert.rejects(call('support-index'))
})
test('desktop memory panel selects an individual visitor and shows private records without edit controls',async t=>{
  const {call}=await fixture(t)
  const {users,docs}=await call('support-index')
  const visitor=users.find(u=>u.name==='TaoSha').id
  const esc=s=>String(s).replaceAll('<','&lt;')
  let dialog
  const panel=memoryPanel({visitor,ready:()=>true,heading:()=>'',render:()=>{},esc,dateTime:String,
    open:(title,content)=>{dialog=title+content},btn:(action,label)=>'<button>'+label+'</button>',
    api:async(route,{action,id,options})=>route==='fact'?[]:action==='list'?{docs:[],counts:{}}:call(action,id,options)})
  await panel.load()
  assert.match(panel.page(),/用户记忆 · 2/)
  assert.match(panel.page(),/TaoSha/)
  assert.match(panel.page(),/1 次提问/)
  assert.match(panel.page(),/会话记忆/)
  assert.match(panel.page(),/历史归档/)
  await panel.click('support-file',docs.find(d=>d.user===visitor&&d.path.includes('/sessions/')).id)
  assert.match(dialog,/X3/)
  assert.doesNotMatch(dialog,/Y9|编辑|回滚/)
  await panel.click('support-group','supervisor')
  assert.match(panel.page(),/监管复盘/)
  await panel.click('support-group','services')
  assert.match(panel.page(),/服务经验/)
  await panel.submit({dataset:{action:'search'}},{query:'TaoSha'})
  assert.match(dialog,/用户画像/)
})
