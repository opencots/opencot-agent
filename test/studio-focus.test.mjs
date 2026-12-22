// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {join} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {mkdir,writeFile} from 'node:fs/promises'
import {sandbox} from './fixture.mjs'
import {Tasks} from '../src/tasks.mjs'
import {Studio} from '../src/studio.mjs'
import {StudioRuns} from '../src/studio-runs.mjs'
import {Focus,candidate,suggestMemory} from '../src/studio-focus.mjs'
import {operation,permitted} from '../src/web-access.mjs'
import {request} from '../src/ipc.mjs'

async function setup(t,tool){
  const {home}=await sandbox(t)
  const workspace=join(home,'workspace')
  await mkdir(workspace,{recursive:true})
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const tasks=new Tasks(db,{workspace,providerId:'test'})
  const calls=[],invoked=[]
  const source={name:'demo',model:'model',providerId:'test'}
  const plugins={home,models:{profiles:[source],primary:source,refresh:async()=>{},supported:()=>true,prepare:async()=>source},
    list:()=>['browser','search'].map(id=>({id,state:'ready',installed:'1.0.0'})),
    row:id=>({meta:JSON.stringify({id,version:'1.0.0'})}),
    command:async(action,id,args)=>{
      invoked.push({action,id,args})
      return {result:'公开网页回执 <script>'}
    }}
  const studio=new Studio(tasks,plugins)
  studio.ask=async(_,role,prompt)=>{
    calls.push(prompt)
    if(prompt.startsWith('【规划】'))return JSON.stringify({steps:[{title:'汇总',task:'检查证据',level:'simple',method:'核实来源'}],checks:['可溯源'],tool})
    if(prompt.startsWith('【复核】'))return JSON.stringify({results:[{pass:true,note:'已核对',quote:'成品',sourceQuote:'[1,2,3]'}],lesson:'版本对比保留原始回执'})
    return '成品'
  }
  const {runs,focus}=studio
  const preview=options=>runs.goal({input:'核对版本，编写报告',...options},null,true)
  const submit=review=>runs.command('submit',null,{ticket:review.ticket})
  return {home,workspace,studio,tasks,db,plugins,calls,invoked,runs,focus,preview,submit}
}

test('inbox persists revision-aware snoozes, links a queued goal once and restores a cancelled todo',async t=>{
  const {studio,focus,runs,calls}=await setup(t)
  await studio.goalPrompt('记个待办：核对版本','main')
  const [todo]=focus.list()
  assert.equal(todo.source,'todo')
  assert.equal(calls.length,0)
  const now=Date.now()
  focus.mark('snooze',todo.id,todo,now)
  assert.equal(new Focus(studio).list(now+3599999).length,0)
  assert.equal(new Focus(studio).list(now+3600000).length,1)
  await assert.rejects(runs.goal({input:'核对',todo}),/待办已变化/)
  studio.tasks.continuity.facts('private',todo.id)
  assert.throws(()=>focus.mark('dismiss',todo.id,todo),/更新/)
  const [next]=focus.list()
  const {id}=await runs.goal({input:'核对',todo:next})
  assert.equal(focus.list().length,0)
  await assert.rejects(runs.goal({input:'核对',todo:next}),/已转为目标/)
  runs.command('cancel',id)
  assert.equal(focus.list()[0].id,todo.id)
  focus.mark('dismiss',todo.id,next)
  assert.equal(new Focus(studio).list().length,0)
  assert.equal(studio.tasks.continuity.facts('list')[0].state,'private')
  assert.equal(calls.length,0)
})

test('only the current local schedule failure and current profile are actionable',async t=>{
  const {db,studio,focus}=await setup(t)
  const add=(id,profile,remote)=>db.prepare("INSERT INTO tasks VALUES(?,?,'active',0,NULL,0)")
    .run(id,JSON.stringify({profile,remote,name:'检查'+id}))
  add('local',studio.profile,false)
  add('other','different',false)
  add('remote',studio.profile,true)
  const result=(id,seq,state)=>db.prepare("INSERT INTO occurrences(task,slot,dispatch,due,trigger,state,finished) VALUES(?,?,?,0,'schedule',?,?)")
    .run(id,String(seq),id+seq,state,seq)
  for(const id of ['local','other','remote'])result(id,1,'failed')
  const [alert]=focus.list()
  assert.equal(focus.list().length,1)
  assert.equal(alert.id,'local')
  focus.mark('dismiss',alert.id,alert)
  assert.equal(focus.list().length,0)
  result('local',2,'failed')
  assert.equal(focus.list().length,1)
  result('local',3,'completed')
  assert.equal(focus.list().length,0)
})

test('relevance uses approved local facts only, with revocation checks before queue and model calls',async t=>{
  const {studio,preview,submit,runs,calls}=await setup(t)
  const c=studio.tasks.continuity
  c.capture('local','我喜欢用中文简短回答')
  c.capture('local','我喜欢蓝色的卡片')
  c.capture('private-chat','我喜欢其他渠道的约定')
  for(const f of c.facts('list')){
    if(!f.note.includes('蓝色'))c.facts(f.origin==='local'?'private':'shared',f.id)
  }
  const lesson=candidate(studio,'lesson','版本对比保留原始回执','test')
  c.facts('private',lesson.id)
  assert.deepEqual(suggestMemory(studio,'核对版本').map(r=>r.note),['【经验】版本对比保留原始回执','我喜欢用中文简短回答'])
  await assert.rejects(runs.goal({input:'核对版本',recall:true}),/预览/)
  const first=await preview({recall:true})
  assert.equal(first.memories.length,2)
  c.facts('forget',lesson.id)
  assert.throws(()=>submit(first),/记忆已更新/)
  const {id}=submit(await preview({recall:true}))
  c.facts('forget',c.facts('list').find(f=>f.note.includes('中文')).id)
  await runs.tick({})
  assert.equal(runs.show(id).state,'interrupted')
  assert.match(runs.show(id).reason,/记忆已更新/)
  assert.throws(()=>runs.command('resume',id),/记忆已更新/)
  assert.equal(calls.length,0)
})

test('local analysis uses only approved snapshots, and the reviewed lesson needs separate approval',async t=>{
  const {workspace,studio,preview,submit,runs,calls,invoked}=await setup(t,{name:'inspect'})
  const file=join(workspace,'list.json')
  await writeFile(file,'private\n[1,2,3]\nprivate')
  const {id}=submit(await preview({tools:true,files:[{path:'list.json',first:2,last:2}]}))
  await writeFile(file,'[100]')
  await runs.tick({})
  const r=runs.show(id)
  assert.equal(r.state,'completed')
  assert.equal(r.tool.receipt[0].entries,3)
  assert.equal(invoked.length,0)
  assert.match(calls[1],/"entries":3/)
  assert.doesNotMatch(calls.join(' '),/private|\[100\]/)
  assert.throws(()=>runs.command('lesson',id,{text:'密钥 abc'}))
  const saved=runs.command('lesson',id,{text:r.lesson})
  assert.equal(studio.tasks.continuity.facts('list')[0].state,'review')
  assert.deepEqual(suggestMemory(studio,'对比版本'),[])
  studio.tasks.continuity.facts('private',saved.id)
  assert.equal(suggestMemory(studio,'对比版本')[0].id,saved.id)
})

test('a web request is pinned, approved once, and not sent to the model until the separate receipt decision',async t=>{
  const {studio,runs,preview,submit,focus,invoked,calls}=await setup(t,{name:'browser',input:'https://example.org/docs'})
  const {id}=submit(await preview({tools:true}))
  await runs.tick({})
  const view=runs.show(id)
  assert.equal(view.state,'approval')
  assert.equal(calls.length,1)
  assert.equal(invoked.length,0)
  const [notice]=focus.list()
  assert.throws(()=>focus.mark('dismiss',id,notice))
  assert.throws(()=>runs.command('approve',id,{ticket:'stale'}))
  assert.equal(view.tool.review.input,'https://example.org/docs')
  const one={ticket:view.tool.ticket}
  const pending=runs.command('approve',id,one)
  assert.throws(()=>runs.command('approve',id,one))
  await pending
  assert.deepEqual(invoked,[{action:'tool',id:'browser',args:{text:'https://example.org/docs'}}])
  assert.equal(runs.show(id).state,'receipt')
  assert.throws(()=>runs.command('share',id,one))
  assert.equal(calls.length,1)
  const restarted=new StudioRuns(studio)
  assert.equal(restarted.tick({}),undefined)
  const two={ticket:restarted.show(id).tool.ticket}
  restarted.command('share',id,two)
  assert.throws(()=>restarted.command('share',id,two))
  await restarted.tick({})
  assert.equal(invoked.length,1)
  assert.equal(restarted.show(id).state,'completed')
  assert.equal(calls.length,3)
  assert.ok(calls.slice(1).every(p=>p.includes('公开网页回执')))
  assert.equal(focus.list()[0].state,'completed')
})

test('disabled, changed and interrupted external tools never execute or automatically retry',async t=>{
  const {studio,db,runs,plugins,preview,submit,invoked}=await setup(t,{name:'search',input:'OpenCoT'})
  const direct=await runs.goal({input:'直接生成'})
  await runs.tick({})
  assert.equal(runs.show(direct.id).state,'interrupted')
  assert.match(runs.show(direct.id).reason,/未开放/)
  const {id}=submit(await preview({tools:true}))
  await runs.tick({})
  const approval=runs.show(id).tool
  plugins.row=()=>({meta:'changed'})
  assert.throws(()=>runs.command('approve',id,{ticket:approval.ticket}),/已变化/)
  assert.equal(runs.show(id).tool.ticket,undefined)
  runs.command('cancel',id)
  assert.throws(()=>runs.command('approve',id,{ticket:approval.ticket}))
  assert.equal(invoked.length,0)
  db.prepare("UPDATE studio_runs SET state='tool_running' WHERE id=?").run(id)
  const restarted=new StudioRuns(studio)
  assert.equal(restarted.show(id).state,'uncertain')
  assert.throws(()=>restarted.command('resume',id))
  assert.equal(restarted.tick({}),undefined)
  assert.equal(invoked.length,0)
})

test('a goal cannot introduce arguments, change the named executable or run an unapproved command',async t=>{
  const tool={name:'command',command:'version',args:['other']}
  const {home,workspace,runs,preview,submit}=await setup(t,tool)
  const write=args=>writeFile(join(home,'work-commands.json'),JSON.stringify({workspace,commands:[{name:'version',executable:process.execPath,args}]}))
  await write(['--version'])
  const first=submit(await preview({tools:true}))
  await runs.tick({})
  assert.equal(runs.show(first.id).state,'interrupted')
  delete tool.args
  const {id}=submit(await preview({tools:true}))
  await runs.tick({})
  const before=runs.show(id)
  assert.deepEqual(before.tool.review.args,['--version'])
  await write(['--help'])
  assert.throws(()=>runs.command('approve',id,{ticket:before.tool.ticket}),/已变化/)
  assert.equal(runs.show(id).state,'approval')
})

test('restoring a backup voids the exact pending command approval without executing it',async t=>{
  const {home,init,run,calls}=await sandbox(t,()=>({role:'assistant',content:JSON.stringify({
    steps:[{title:'检查',task:'检查版本',level:'simple',method:'核对'}],checks:['确定版本'],tool:{name:'command',command:'version'}
  })}))
  await run([...init,'--auth','none'])
  await writeFile(join(home,'work-commands.json'),JSON.stringify({workspace:join(home,'workspace'),
    commands:[{name:'version',executable:process.execPath,args:['--version']}]}))
  await run(['start'])
  const review=await run(['studio','preview'],{input:JSON.stringify({input:'检查版本',tools:true})})
  const {id}=await run(['studio','submit',review.ticket])
  let state
  for(let i=0;i<80;i++){
    state=await request(home,'studio',{action:'show',id})
    if(state.state==='approval')break
    await wait(125)
  }
  assert.equal(state.state,'approval')
  const backup=await run(['backup','create'])
  await run(['stop'])
  await run(['backup','restore',backup.id,'--confirm'])
  await run(['start'])
  await run(['studio','approve',id,state.tool.ticket,'--confirm'],{fail:true})
  const restored=await run(['studio','show',id])
  assert.equal(restored.state,'cancelled')
  assert.equal(restored.tool.receipt,undefined)
  assert.equal(calls.length,1)
})

test('only local owner can access new studio actions, reminder CLI does not call the model',async t=>{
  const {run,home,init,calls}=await sandbox(t)
  await run([...init,'--auth','none'])
  await run(['start'])
  for(const action of ['attention','inbox','dismiss','snooze','lesson','approve','share']){
    const op=operation('studio',{action})
    assert.equal(op,'studio.'+action)
    for(const role of ['owner','operator','viewer'])assert.equal(permitted(role,op),false)
    await assert.rejects(request(home,'studio',{action,remote:true}))
  }
  await run(['chat','/todo 准备项目汇报'])
  const [row]=await run(['studio','inbox'])
  assert.equal(row.title,'【待办】准备项目汇报')
  await run(['studio','dismiss',row.id,row.source,row.revision])
  await run(['studio','approve',row.id,'no-confirm'],{fail:true})
  assert.deepEqual(await run(['studio','inbox']),[])
  assert.equal(calls.length,0)
})
