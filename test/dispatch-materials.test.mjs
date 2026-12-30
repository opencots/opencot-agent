// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createHash} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {loadDispatchPacket,materialsForRole,normalizeDispatchPacket} from '../src/dispatch-materials.mjs'
import {ConversationMemory} from '../src/conversation-memory.mjs'
import {ProjectReferences} from '../src/project-references.mjs'

const members=['lead','test','review']
const team={members,lead:'lead',crew:{roles:members.map(uid=>({uid}))}}
const briefVersion='a'.repeat(64)
function material(kind,source,text,recipients){
  const truncated=false
  const version=createHash('sha256').update(JSON.stringify(['dispatch-evidence/v1',kind,source,text,truncated])).digest('hex')
  return {kind,source,text,recipients,version,truncated,redacted:kind==='terminal'}
}
const tests=material('tests','suite-37','CRLF and -0 already covered', ['review','test'])
const log=material('terminal','private-terminal','HIDDEN-MARKER',['test'])
const packet={briefVersion,materials:[tests,log]}
test('only authorized roles receive scoped excerpts, no implicit Lead access',()=>{
  const clean=normalizeDispatchPacket(packet,team,briefVersion)
  assert.match(materialsForRole(clean,'review'),/CRLF and -0/)
  assert.doesNotMatch(materialsForRole(clean,'review'),/HIDDEN|private-terminal/)
  assert.match(materialsForRole(clean,'test'),/HIDDEN/)
  assert.equal(materialsForRole(clean,'lead'),'')
  assert.equal(materialsForRole(undefined,'lead'),'')
  for(const edit of [{text:'unapproved'},{recipients:[]},{recipients:['other']},{redacted:false},{raw:'ignored?'}]){
    assert.throws(()=>normalizeDispatchPacket({...packet,materials:[{...log,...edit}]},team,briefVersion))
  }
})
test('reject stale grants and brief versions, including empty packets',async()=>{
  const data={session:'thread',core:{assistant:{agentUid:'owner'}},directory:{project:'p'},board:{team}}
  const b={wb:{references:{command:async(core,o)=>{
    assert.equal(o.agentUid,'owner')
    if(o.projectId!=='p'||o.draftScope!=='bound'||o.op!=='brief')throw Error('revoked')
    return {briefVersion}
  }}}}
  assert.deepEqual(await loadDispatchPacket(b,data,{packet,draftScope:'bound'}),packet)
  await assert.rejects(loadDispatchPacket(b,data,{packet,draftScope:'stale'}),/revoked/)
  await assert.rejects(loadDispatchPacket(b,data,{packet:{briefVersion:'old',materials:[]},draftScope:'bound'}),/简报/)
})
test('the real brief is stable across entrances and invalidates on board or grant change',async()=>{
  const db=new DatabaseSync(':memory:')
  try{
    db.exec("CREATE TABLE workbench_threads(name,changed,profile,title);CREATE TABLE workbench_thread_projects(thread,project);"+
      "CREATE TABLE project_changes(profile,session,updated)")
    let scope='one',summary='initial',grant='approved'
    const directory={project:'p1'}
    const core={assistant:{agentUid:'owner'}}
    const wb={db,profile:'home',tasks:{},models:{current:()=>({source:{model:'offline'}})},draftScope:()=>grant,
      board:{context:()=>({scope,directory}),snapshot:()=>({cards:[],summary})}}
    wb.references=new ProjectReferences(wb)
    const brief=async session=>(await wb.references.command(core,{session,op:'brief',
      projectId:directory.project,agentUid:'owner',draftScope:grant})).briefVersion
    const first=await brief('thread1')
    assert.equal(first,await brief('thread2'))
    const data={session:'thread2',core,directory,board:{team}}
    const request={draftScope:grant,packet:{...packet,briefVersion:first}}
    assert.deepEqual(await loadDispatchPacket({wb},data,request),request.packet)
    summary='updated'
    await assert.rejects(loadDispatchPacket({wb},data,request),/简报/)
    summary='initial';scope='two'
    assert.notEqual(first,await brief('thread1'))
    scope='one';grant='retired'
    await assert.rejects(loadDispatchPacket({wb},data,request),/授权/)
  }finally{db.close()}
})
test('forced background backfill retains neither messages nor index for private branches',async()=>{
  const db=new DatabaseSync(':memory:')
  try{
    db.exec("CREATE TABLE workbench_threads(name,changed,profile,uid);CREATE TABLE workbench_thread_roots(thread);"+
      "INSERT INTO workbench_threads VALUES('private',1,'home','expert'),('other',1,'home','expert');"+
      "INSERT INTO workbench_thread_roots VALUES('private'),('other')")
    const scope=name=>({name,uid:'expert',folder:'base',workspace:'agent',directory:{project:'p'}})
    const m=new ConversationMemory({db,profile:'home',workbench:{scope,ownership:{validateTurn(){}}}},'expert')
    const core={assistant:{agentUid:'expert'},call:async(method,{sessionId})=>{
      if(method==='run.status')return {status:'completed'}
      const privateTopic=sessionId==='agent-private'
      const turnId='turn:work-'+sessionId
      return {session:{id:sessionId,workspaceId:'agent',settings:{privateTopic}},messages:[
        {role:'user',text:privateTopic?'记住 HIDDEN-MARKER':'请记住项目代号 Maple37',turnId},
        {role:'assistant',text:'ok',turnId}]}
    }}
    await m.backfill(core,undefined,true)
    assert.equal(m.problem,undefined)
    assert.deepEqual(db.prepare('SELECT session FROM conversation_memory_index').all().map(r=>r.session),['other'])
    assert.deepEqual(db.prepare('SELECT session FROM conversation_memory').all().map(r=>r.session),['other'])
  }finally{db.close()}
})
