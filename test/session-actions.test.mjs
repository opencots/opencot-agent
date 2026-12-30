// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import {test} from 'node:test'
import {randomUUID} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as wait} from 'node:timers/promises'
import {mkdir,writeFile} from 'node:fs/promises'
import {join,dirname} from 'node:path'
import {request} from '../src/ipc.mjs'
import {ConversationIndex} from '../src/conversation-index.mjs'
import {Maintenance} from '../src/maintenance.mjs'
import {SessionActions} from '../src/session-actions.mjs'
import {remoteCall} from '../src/remote-peer.mjs'
import {sandbox} from './fixture.mjs'

async function fixture(t){
  const f=await sandbox(t)
  await f.run(f.init)
  await f.run(['start'])
  const wb=(action,options)=>request(f.home,'workbench',{action,options})
  const phone=(action,options)=>remoteCall(f.home,'beef123456781234',{action,...options})
  const {instance,assistantUid:agentUid}=await wb('catalog')
  const base={instance,folder:'base',workspaceId:'agent',agentUid}
  const projectId=randomUUID(),projectRoot=join(dirname(f.home),'hardware')
  await mkdir(join(projectRoot,'.opencot'),{recursive:true})
  await writeFile(join(projectRoot,'.opencot','workspace.json'),JSON.stringify({id:projectId,registrationId:randomUUID(),rootPath:projectRoot}))
  const create={...base,projectId,projectRoot,title:'Project',requestId:randomUUID()}
  const {name:session}=await wb('create-project',create)
  const desktop=(action,args)=>wb(action,{...base,projectId,session,...args})
  const send=async(session,prompt)=>{
    const requestId=randomUUID()
    await phone('send',{session,requestId,prompt})
    for(let i=0;i<140;i++){
      const result=await phone('receipt',{session,requestId})
      if(result.state==='done')return {session,requestId,prompt}
      assert.equal(result.state,'accepted')
      await wait(60)
    }
    throw Error('never completed')
  }
  return {f,wb,phone,session,projectId,base,desktop,send,create}
}
const mutation=(metadataRev=0)=>({requestId:randomUUID(),metadataRev})

test('an old runtime cannot be reactivated after session state changes, including a staged rollback',async t=>{
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const inbox=new ConversationIndex({profile:'sandbox',db})
  const lifecycle=new SessionActions({db,profile:'sandbox',inbox})
  const update=new Maintenance('sandbox','sandbox')
  const previous={version:'0.9.64',digest:'fixture'}
  update.state={active:{version:'0.9.65'},previous}
  update.needsSessionActions=()=>lifecycle.needsSupport()
  assert.equal(update.previous?.version,previous.version)
  db.prepare('INSERT INTO chat_lifecycle(scope,name,branch_of) VALUES(?,?,?)').run('sandbox','child','parent')
  assert.equal(update.previous,undefined)
  assert.equal(update.canReadSessions({version:'0.9.65'}),true)
  update.canSwitch=()=>true
  update.abort=new AbortController()
  await assert.rejects(update.rotateWhenIdle(previous),/无法识别/)
  assert.equal(update.switchTo,undefined)
  assert.equal(update.copying,false)
})

test('split through an exact reply across agents, trash, restore, purge, no hidden data or repeated work',{timeout:75000},async t=>{
  const {f,wb,phone,session,projectId,desktop,send,create}=await fixture(t)
  assert.equal((await phone('list')).sessionActions,true)
  assert.equal((await desktop('list')).sessionActions,true)
  const first=await send(session,'one')
  await send(session,'two')
  await send(session,'three')
  const before=await desktop('history')
  const messages=before.messages
  assert.equal(messages.length,6)
  assert.equal(messages.filter(m=>m.branchId).length,3)
  const split={session,...mutation(),title:'Branch',messageId:messages[3].branchId}
  await assert.rejects(phone('branch',{...split,projectId}))
  await assert.rejects(phone('branch',{...split,messageId:'missing'}))
  await assert.rejects(desktop('branch',{...split,projectId:randomUUID()}))
  await assert.rejects(request(f.home,'conversation',{remote:true,session,action:'branch',options:split}))
  const result=await phone('branch',split)
  const child=result.name
  assert.deepEqual(await phone('branch',split),result)
  await assert.rejects(phone('branch',{...split,title:'new'}))
  assert.notEqual(child,session)
  const phoneRows=(await phone('list')).sessions
  const groupOf=name=>phoneRows.find(s=>s.name===name)?.projectGroup
  assert.ok(groupOf(session))
  assert.deepEqual(groupOf(child),groupOf(session))
  const projects=(await desktop('list')).sessions.filter(s=>s.projectId===projectId)
  assert.equal(projects.length,2)
  const row=projects.find(s=>s.name===child)
  assert.equal(row.branchOf,session)
  assert.equal(row.title,split.title)
  const branch=await desktop('history',{session:child})
  assert.deepEqual(branch.messages.map(m=>m.text),messages.slice(0,4).map(m=>m.text))
  assert.equal(f.calls.length,3)
  const sent=await send(child,'independent reply')
  const context=f.calls.at(-1).messages
  assert.deepEqual(context.filter(m=>m.role==='user').map(m=>m.content),['one','two','independent reply'])
  assert.doesNotMatch(JSON.stringify(context),/\\"three\\"/)
  assert.deepEqual((await phone('history',{session})).messages,messages)
  const trash={session:child,...mutation()}
  assert.deepEqual(await desktop('trash',trash),{name:child})
  assert.deepEqual(await desktop('trash',trash),{name:child})
  await assert.rejects(phone('trash',trash))
  assert.ok(!(await phone('list')).sessions.some(r=>r.name===child))
  const deleted=(await phone('list')).deletedSessions
  assert.equal(deleted[0].metadataRev,1)
  assert.ok(!JSON.stringify(deleted).includes(projectId))
  assert.equal((await desktop('history',{session:child})).deleted,true)
  await assert.rejects(phone('history',{session:child}))
  await assert.rejects(phone('history',{session:child,requestId:sent.requestId}))
  await assert.rejects(phone('send',sent))
  await assert.rejects(phone('send',{...sent,requestId:randomUUID()}))
  await assert.rejects(phone('branch',{...split,session:child,...mutation(1)}))
  await assert.rejects(desktop('manage-session',{session:child,...mutation(1),archived:false}))
  const hidden=await request(f.home,'conversation',{action:'search',session:'main',options:{query:'independent reply'}})
  assert.equal(hidden.hits.length,0)
  await f.run(['stop']);await f.run(['start'])
  assert.deepEqual(await phone('branch',split),result)
  assert.equal((await desktop('list')).deletedSessions[0].projectId,projectId)
  await assert.rejects(phone('restore',{session:child,...mutation()}))
  const restore={session:child,...mutation(1)}
  assert.deepEqual(await phone('restore',restore),{name:child})
  assert.deepEqual(await phone('restore',restore),{name:child})
  assert.equal((await desktop('history',{session:child})).messages.at(-2).text,'independent reply')
  await phone('send',sent)
  assert.equal(f.calls.length,4)
  await phone('trash',{session,...mutation()})
  await assert.rejects(desktop('purge',mutation(1)))
  await assert.rejects(phone('purge',{session,...mutation(1)}))
  const purge={...mutation(1),confirm:true}
  await desktop('purge',purge)
  await desktop('purge',purge)
  assert.deepEqual((await phone('list')).deletedSessions,[])
  await assert.rejects(wb('create-project',create))
  await assert.rejects(phone('send',first))
  await assert.rejects(phone('restore',{session,...mutation(1)}))
  assert.equal((await phone('history',{session:child})).messages.length,6)
  assert.equal(f.calls.length,4)
  const sub=await desktop('branch',{session:child,...mutation(2),messageId:branch.messages[1].branchId})
  assert.equal((await phone('history',{session:sub.name})).messages.length,2)
  await phone('trash',{session:sub.name,...mutation()})
  const confirm={session:sub.name,...mutation(1),confirm:true}
  await phone('purge',confirm)
  await f.run(['stop']);await f.run(['start'])
  await phone('purge',confirm)
  await assert.rejects(phone('history',{session:sub.name}))
  assert.equal((await desktop('list')).sessions.filter(s=>s.projectId===projectId).length,1)
  assert.equal(f.calls.length,4)
})

test('personal branches keep history, prevent default deletions and lock mutations during ongoing work',{timeout:50000},async t=>{
  const {f,phone,send,wb,base}=await fixture(t)
  for(const session of ['main','pet','system'])await assert.rejects(phone('trash',{session,...mutation()}))
  const session='main'
  await send(session,'primary')
  const history=await phone('history',{session})
  const {name}=await wb('branch',{...base,session,...mutation(),messageId:history.messages.at(-1).branchId,title:'Fork'})
  assert.equal((await phone('history',{session:name})).messages.length,2)
  const blocked=send(name,'hold-this-turn')
  try{
    await f.blocked.promise
    await assert.rejects(phone('trash',{session:name,...mutation()}))
  }finally{f.release.resolve()}
  await blocked
  await phone('trash',{session:name,...mutation()})
  await wb('restore',{...base,session:name,...mutation(1)})
  assert.equal((await phone('history',{session:name})).messages.length,4)
  assert.equal(f.calls.length,2)
})

test('a split and a deletion interrupted after kernel commit remain hidden until idempotent recovery',{timeout:50000},async t=>{
  const {f,phone,session,desktop,send}=await fixture(t)
  await send(session,'Recovery test')
  const messageId=(await desktop('history')).messages.at(-1).branchId
  const branch={session,...mutation(),messageId,title:'Interrupted branch'}
  const db=new DatabaseSync(join(f.home,'tasks.sqlite'))
  try{
    db.exec("CREATE TRIGGER block_publish BEFORE INSERT ON chat_metadata_ops BEGIN SELECT RAISE(ABORT,'interrupt'); END")
    await assert.rejects(phone('branch',branch))
    const pending=db.prepare('SELECT target FROM chat_intents').get()
    assert.ok(pending?.target)
    assert.equal((await phone('list')).sessions.some(r=>r.name===pending.target),false)
    await assert.rejects(phone('history',{session:pending.target}))
    db.exec('DROP TRIGGER block_publish')
    await f.run(['stop']);await f.run(['start'])
    assert.equal((await phone('branch',branch)).name,pending.target)
    assert.equal((await desktop('list')).sessions.filter(r=>r.branchOf===session).length,1)
    assert.equal((await phone('history',{session:pending.target})).messages.length,2)
    db.exec("CREATE TRIGGER block_publish BEFORE INSERT ON chat_metadata_ops BEGIN SELECT RAISE(ABORT,'interrupt'); END")
    const trash={session,...mutation()}
    await assert.rejects(phone('trash',trash))
    await assert.rejects(phone('history',{session}))
    await assert.rejects(phone('send',{session,requestId:randomUUID(),prompt:'do not execute'}))
    db.exec('DROP TRIGGER block_publish')
    await f.run(['stop']);await f.run(['start'])
    await phone('trash',trash)
    assert.equal((await desktop('list')).deletedSessions[0].name,session)
    await desktop('restore',mutation(1))
    assert.equal((await desktop('history')).messages.length,2)
    assert.equal(f.calls.length,1)
  }finally{db.close()}
})

test('rotated roots can be restored, never split, purged or addressed by successor name',{timeout:40000},async t=>{
  const {f,session,phone,desktop,send}=await fixture(t)
  await send(session,'before-one')
  await send(session,'before-two')
  const boundary=(await desktop('history')).messages.at(-1).branchId
  const {target}=await request(f.home,'thread',{action:'rotate',session})
  const lane=target.slice(6)
  await send(session,'after rotation')
  const context=await phone('history',{session})
  assert.equal(context.messages.some(m=>m.branchId),false)
  await assert.rejects(phone('branch',{session,...mutation(),messageId:boundary}))
  await phone('trash',{session,...mutation()})
  const deleted=(await desktop('list')).deletedSessions
  assert.equal(deleted[0].purgeBlocked,'rotated')
  await assert.rejects(phone('purge',{session,...mutation(1),confirm:true}),/Rotated sessions/)
  await assert.rejects(phone('history',{session:lane}))
  await assert.rejects(phone('send',{session:lane,prompt:'do not execute',requestId:randomUUID()}))
  await desktop('restore',mutation(1))
  assert.deepEqual((await phone('history',{session})).messages,context.messages)
})
