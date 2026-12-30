// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createHash,createHmac,randomUUID} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {mkdir,readFile,writeFile} from 'node:fs/promises'
import {join,dirname} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {Core} from '../src/core.mjs'
import {load} from '../src/profile.mjs'
import {Folders} from '../src/folders.mjs'
import {Workbench} from '../src/workbench.mjs'
import {Work} from '../src/work.mjs'
import {namedSessions} from '../src/workspace.mjs'
import {SupportSupervisor} from '../src/guest-supervisor.mjs'
import {makeGuestSnapshot,publishGuestKnowledge} from '../src/guest-knowledge.mjs'
import {supportReview} from '../src/guest-review.mjs'
import {serviceInsight} from '../src/expert-service-memory.mjs'

const quote='小维耳机的保修期是 18 个月。'
const question='小维耳机的保修期是多久？'
const name='客服专家'
const digest=raw=>createHash('sha256').update(raw).digest('hex')

async function desktop(profileDir){
  const worker=join(profileDir,'worker'),hardware=join(profileDir,'hardware'),location=join(worker,'public')
  await mkdir(location,{recursive:true})
  await mkdir(hardware)
  await writeFile(join(location,'support.md'),quote)
  await writeFile(join(worker,'private.md'),'SECRET_WORKER')
  await writeFile(join(hardware,'private.md'),'SECRET_HARDWARE')
  const host=new Core(profileDir,{workspace:worker})
  const workspaceId=randomUUID(),expertWorkspaceId=randomUUID()
  try{
    await host.call('workspace.open',{workspaceId,name:'worker',rootPath:worker})
    await host.call('workspace.open',{workspaceId:expertWorkspaceId,name:'hardware',rootPath:hardware})
    const {source}=await host.call('knowledge.sources.add',{kind:'folder',label:'客服演示库',location})
    for(let i=0;i<100;i++){
      if((await host.call('knowledge.sources.list')).sources.some(s=>s.id===source.id&&s.status==='ready'))break
      await wait(30)
    }
    const sourceIds=[source.id]
    const create=async(workspaceId,path,body)=>{
      const id='support-demo'
      const {agent}=await host.call('agent.create',{workspaceId,id,name,modelId:'test-model',permissionLevel:'plan',
        skillMode:'pinned',pluginMode:'selected',pluginIds:['none'],connectorMode:'selected',connectorIds:['none'],
        intentMount:{mode:'off'},knowledgeSourceIds:sourceIds,body})
      const file=join(path,'.opencot','agents',id,'AGENT.md')
      const raw=(await readFile(file,'utf8')).replace('---\n','---\ntools: knowledge_search\n')
      await writeFile(file,raw)
      return {id,name,agentUid:agent.agentUid,modelId:'test-model',revision:digest(raw),read:false}
    }
    const legacy=await create(workspaceId,worker,'OBSOLETE_WORKER_ROLE')
    const entry=await create(expertWorkspaceId,hardware,'HARDWARE_SUPPORT_ROLE')
    const base={profileDir,workspaceId,sourceIds}
    const original=makeGuestSnapshot({...base,expertUid:legacy.agentUid})
    const snapshot=makeGuestSnapshot({...base,expertWorkspaceId,expertUid:entry.agentUid})
    return {original,snapshot,entry,worker,hardware,workspaceId,expertWorkspaceId}
  }finally{await host.close()}
}

test('legacy support migrates in place, dispatches a native home expert with only approved evidence, then pauses on move',{timeout:50000},async t=>{
  const f=await sandbox(t,()=>({role:'assistant',content:JSON.stringify({id:1,quote})}))
  await f.run(f.init)
  const {original,snapshot,entry,worker,hardware,workspaceId,expertWorkspaceId}=await desktop(dirname(f.home))
  const db=new DatabaseSync(':memory:'),tasks={db,profile:'vit',config:await load(f.home)}
  const core=new Core(f.home,tasks.config)
  const agentUid=randomUUID(),subject=randomUUID(),service=randomUUID(),uid='123456789012'
  const config={agent:'a'.repeat(26),enabled:true,owner:randomUUID(),secret:'0'.repeat(64)}
  try{
    await core.bootstrap()
    core.assistant={agentUid}
    tasks.folders=new Folders(f.home,tasks)
    tasks.workbench=new Workbench(tasks,null,{profiles:[]})
    const {ownership,experts}=tasks.workbench
    tasks.ownerWork=core.work=new Work(tasks,{list:()=>[]},'维特')
    const app=tasks.support=new SupportSupervisor(tasks,{instanceName:'维特',current:()=>core,remote:{config}})
    const env=app.environment(),binding=publishGuestKnowledge(tasks,original)
    app.check(env,{name:'TaoSha',subject,uid})
    app.decide(env,app.get(env,subject),'active','granted','local','Previous release',service,binding)
    const row=app.get(env,subject),thread=app.thread(env,row)
    const old=randomUUID()
    app.memory.send(thread,old,question,async()=>quote,()=>true)
    await wait(5)
    const {changed}=db.prepare('SELECT changed FROM guest_turns WHERE request=?').get(old)
    db.prepare("INSERT INTO support_events VALUES(?,?,?,?,'expert-call',?,1)").run(env.scope,subject,service,changed,binding.expertUid)
    db.prepare("INSERT INTO support_events VALUES(?,?,?,?,'answered',?,1)").run(env.scope,subject,service,changed,binding.expertUid)
    const previous=app.memory.history(thread)
    assert.equal(app.valid(env,row),false)
    const command=(action,options)=>ownership.command(core,action,{agentUid,projectId:expertWorkspaceId,...options})
    command('bind-owner',{projectRoot:hardware})
    experts.sync(ownership.home(),[entry],agentUid)
    assert.throws(()=>app.local('eligible-experts',{workspaceId}))
    command('grant-directory',{directoryId:workspaceId,directoryRoot:worker,access:'read'})
    assert.deepEqual(app.local('eligible-experts',{workspaceId}),[{workspaceId:expertWorkspaceId,expertUid:entry.agentUid,name}])
    const migrate=options=>app.local('migrate-expert',{workspaceId,revision:binding.revision,previousExpertUid:binding.expertUid,uid,expertUid:entry.agentUid,...options})
    assert.throws(()=>migrate({uid:'123456789013'}))
    assert.throws(()=>migrate({expertUid:binding.expertUid}))
    assert.throws(()=>migrate({snapshot:{...snapshot,sources:[]}}))
    assert.throws(()=>migrate({revision:'a'.repeat(64)}))
    db.exec("CREATE TRIGGER audit_failure BEFORE INSERT ON support_decisions BEGIN SELECT RAISE(ABORT,'audit failed'); END")
    assert.throws(()=>migrate({}),/audit failed/)
    db.exec('DROP TRIGGER audit_failure')
    assert.deepEqual(app.get(env,subject),row)
    assert.deepEqual(app.local('sources'),[binding])
    const migrated=migrate({})
    assert.equal(migrated.migrated,1)
    assert.equal(migrated.expertWorkspaceId,expertWorkspaceId)
    const active=app.get(env,subject)
    assert.equal(active.service,service)
    assert.equal(app.valid(env,row),false)
    assert.equal(app.valid(env,active),true)
    assert.deepEqual(app.memory.history(thread),previous)
    const review=supportReview(app,env)
    review.review(active,JSON.parse(active.binding),'TaoSha')
    assert.ok(review.experience().some(line=>line.includes(binding.revision.slice(0,12))))
    const insight=()=>serviceInsight(tasks,ownership.home(),experts.list(ownership.home())[0])
    const history=insight()
    assert.equal(history.historical,1)
    assert.equal(history.calls.length,0)
    assert.equal(history.lessons.length,1)
    assert.match(history.lessons[0].topic,/保修期/)
    assert.equal(history.lessons[0].summary,quote)
    assert.ok(history.lessons[0].source.startsWith(binding.revision.slice(0,12)+'/'))
    assert.deepEqual(insight(),history)
    assert.equal(serviceInsight(tasks,ownership.home(),{...entry,agentUid:binding.expertUid,runtime:{memory:true}}),undefined)
    assert.equal(serviceInsight(tasks,ownership.home(),{...entry,runtime:{memory:false}}),undefined)
    const packet={agent:config.agent,owner:config.owner,subject,device:'a'.repeat(16),id:'b'.repeat(32),
      until:Math.floor(Date.now()/1000)+8,kind:'guest-peer',serviceId:service,offer:'c'.repeat(64)}
    const encoded=Buffer.from(JSON.stringify(packet)).toString('base64url')
    const proof=encoded+'.'+createHmac('sha256',config.secret).update(encoded).digest('hex')
    const send={proof,body:{action:'send',session:'main',requestId:randomUUID(),prompt:question}}
    assert.deepEqual(app.remoteRequest(send),{accepted:true})
    assert.deepEqual(app.remoteRequest(send),{accepted:true})
    for(let i=0;i<200&&app.memory.list(thread).sessions[0].busy;i++)await wait(50)
    const delegation=db.prepare('SELECT * FROM expert_delegations').get()
    assert.equal(delegation?.state,'done',JSON.stringify(delegation))
    assert.equal(delegation.uid,entry.agentUid)
    assert.equal(delegation.project,expertWorkspaceId)
    assert.deepEqual(await namedSessions(core),[])
    assert.equal(f.calls.length,1)
    assert.deepEqual(f.calls[0].tools,[])
    const input=JSON.stringify(f.calls[0].messages)
    assert.match(input,/HARDWARE_SUPPORT_ROLE/)
    assert.ok(input.includes('evidenceId')&&input.includes(history.lessons[0].summary))
    assert.doesNotMatch(input,/ksrc_|TaoSha/)
    assert.ok(input.includes(quote)&&input.includes(question))
    assert.doesNotMatch(input,/SECRET_|OBSOLETE_WORKER_ROLE/)
    assert.equal(db.prepare('SELECT answer FROM guest_turns WHERE request=?').get(send.body.requestId).answer,quote)
    assert.deepEqual(app.remoteRequest(send),{accepted:true})
    assert.equal(f.calls.length,1)
    const {historical,calls}=insight()
    assert.equal(insight().lessons.length,1)
    assert.equal(insight().lessons[0].count,2)
    assert.equal(historical,1)
    assert.equal(calls.length,1)
    assert.equal(calls[0].contextCount,1)
    assert.deepEqual(calls[0].entries,[{kind:'service',ref:history.lessons[0].ref,summary:history.lessons[0].summary,lesson:history.lessons[0]}])
    assert.doesNotMatch(JSON.stringify(calls),/TaoSha|保修期是多久|SECRET|worker/)
    experts.sync(ownership.home(),[{...entry,read:true}],agentUid)
    assert.deepEqual(app.local('eligible-experts',{workspaceId}),[])
    assert.deepEqual(app.remoteRequest(send),{denied:true})
    experts.sync(ownership.home(),[entry],agentUid)
    command('revoke-directory',{directoryId:workspaceId})
    assert.equal(app.get(env,subject).status,'paused')
    assert.equal(insight(),undefined)
    command('grant-directory',{directoryId:workspaceId,directoryRoot:worker,access:'read'})
    assert.deepEqual(app.remoteRequest(send),{denied:true})
    const resume=app.command('/support resume '+uid,'local')
    app.command(resume.match(/确认授权 \d+/u)[0],'local')
    assert.equal(app.get(env,subject).status,'active')
    command('move-owner',{projectId:workspaceId,projectRoot:worker,fromProjectId:expertWorkspaceId,confirm:true})
    assert.equal(app.get(env,subject).status,'paused')
    assert.deepEqual(app.remoteRequest(send),{denied:true})
    assert.equal(app.memory.receipt(thread,old).state,'done')
  }finally{
    tasks.support?.close()
    await core.close()
    db.close()
  }
})
