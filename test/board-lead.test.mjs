// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {createHash,randomUUID} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {mkdir,readFile,writeFile} from 'node:fs/promises'
import {join,dirname} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'

const hash=s=>createHash('sha256').update(s).digest('hex')
async function setup(t,respond){
  const names=['Lead','Writer','Analyst','Reviewer','Tester']
  const uids=names.map(()=>randomUUID())
  const [lead,worker,analyst,reviewerUid,tester]=uids
  const f=await sandbox(t,(_,prompt)=>{
    const content=respond({prompt,lead,worker,analyst,reviewerUid,tester})
    return {role:'assistant',content:typeof content==='string'?content:JSON.stringify(content)}
  },{prompt_tokens:11,completion_tokens:5,total_tokens:16})
  await f.run(f.init)
  await f.run(['start'])
  const call=(action,options)=>request(f.home,'workbench',{action,options})
  const {instance,assistantUid}=await call('catalog')
  const projectId=randomUUID(),projectRoot=join(dirname(f.home),'project')
  const root=join(projectRoot,'.opencot')
  const experts=[]
  for(const [i,name] of names.entries()){
    const id='agent.'+name.toLowerCase()
    const content='---\nname: '+name+'\nmodel: \npermission: ask\n---\n\nROLE_'+name
    const dir=join(root,'agents',id)
    await mkdir(dir,{recursive:true})
    await writeFile(join(dir,'AGENT.md'),content)
    experts.push({id,name,agentUid:uids[i],modelId:'',read:true,revision:hash(content)})
  }
  await writeFile(join(root,'workspace.json'),JSON.stringify({id:projectId,registrationId:randomUUID(),rootPath:projectRoot}))
  const base={instance,folder:'base',workspaceId:'agent',agentUid:assistantUid,projectRoot,projectId}
  const create=()=>call('create-project',{...base,requestId:randomUUID()})
  const {name:session}=await create()
  const target={...base,session}
  await call('sync-experts',{...target,experts})
  const op=(op,extra={})=>call('board',{...target,op,...extra})
  const change=(operation,row,extra={})=>op(operation,{confirm:true,revision:row.revision,...extra})
  const settle=async()=>{
    for(let i=0;i<180;i++){
      const row=await op('show')
      if(!row.jobs.length)return row
      await wait(60)
    }
    assert.fail('timeout awaiting coordinator')
  }
  const crew={source:'desktop',version:'1',id:randomUUID(),reviewerUid,
    roles:names.map((name,i)=>({memberId:name,roleName:name,uid:uids[i]}))}
  const team={name:'研发',lead,members:uids,minutes:2,budget:12,objective:'明确验证条件',crew}
  const board=await change('team',await op('show'),{team})
  const alerts=async()=>(await call('attention',{instance})).items.filter(x=>x.kind==='board')
  return {lead,worker,reviewerUid,f,team,op,change,settle,call,create,target,board,alerts}
}
test('Lead selects a DAG, independently reviewed corrections and report; only one owner decision signs the round',{timeout:60000},async t=>{
  let reports=0
  const {board,call,target,create,change,settle,alerts,f,op,worker,lead,reviewerUid}=await setup(t,({prompt,worker,analyst,tester})=>{
    if(prompt.includes('Lead 自主拆解'))return {tasks:[{uid:worker,title:'写接口'},{uid:analyst,title:'分析目标'},{uid:tester,title:'测试方案',after:[worker]}]}
    if(prompt.includes('Lead 复核汇报'))return reports++?{decision:'report',report:'已修正，尚待实测。'}:{decision:'rework',tasks:[{uid:worker,title:'补齐接口定义'}]}
    if(prompt.includes('【独立复核】'))return '检查接口完整性'
    return '成员交付内容'
  })
  const access=await call('history',{...target,projectAccessOnly:true})
  assert.equal(access.boardKey,board.boardKey)
  assert.equal(access.projectTools,1)
  assert.equal(access.messages,undefined)
  const other=(await create()).name
  assert.equal((await op('show',{session:other})).boardKey,access.boardKey)
  const listing=async crewIndex=>(await call('list',{...target,crewIndex})).sessions.filter(s=>s.projectId===target.projectId)
  const projectRows=await listing(target.projectId)
  assert.equal(projectRows.length,2)
  for(const s of projectRows)assert.deepEqual(s.crewBoard,{key:board.boardKey,crewId:board.team.crew.id})
  for(const id of [undefined,randomUUID()])assert.ok((await listing(id)).every(s=>!s.crewBoard))
  await assert.rejects(call('history',{...target,projectId:randomUUID(),projectAccessOnly:true}))
  const source={kind:'main',id:'private-source-id'}
  const command={title:'建立可靠的接口',source,requestId:randomUUID()}
  await assert.rejects(change('lead-run',board,{...command,agentUid:worker}))
  await assert.rejects(change('lead-run',board,{...command,draftScope:'stale'}))
  await assert.rejects(change('lead-run',board,{...command,instance:randomUUID()}))
  const launch=await change('lead-run',board,command)
  const id=launch.lead.id
  assert.equal(launch.lead.state,'planning')
  assert.equal((await change('lead-run',board,{...command,session:other})).replayed,true)
  await assert.rejects(change('lead-run',board,{...command,title:'新目标'}))
  const row=await settle()
  assert.equal(row.lead.state,'approval',JSON.stringify({lead:row.lead,attempts:row.attempts}))
  assert.equal(row.used,9)
  assert.equal(row.lead.cycle,1)
  assert.equal(row.lead.report,'已修正，尚待实测。')
  assert.match(row.summary,/成员交付 3\/3 · 独立复核已完成 · Lead 汇报待主人验收 1 件/)
  assert.doesNotMatch(row.summary,/未完成|已取消/)
  assert.equal(row.cards.every(c=>c.state==='review'),true)
  assert.equal(row.attempts[0].uid,lead)
  assert.equal(row.attempts.at(-1).uid,lead)
  const [a,b,d,r,s,x,r2,s2]=row.cards
  assert.notEqual(a.workspace,b.workspace)
  assert.equal(r.uid,reviewerUid)
  assert.equal(r2.uid,reviewerUid)
  assert.deepEqual(d.handoff,[a.id])
  assert.deepEqual(r.handoff,[a.id,b.id,d.id])
  assert.deepEqual(s.handoff,[a.id,b.id,d.id,r.id])
  assert.deepEqual(x.handoff,[a.id,r.id])
  assert.deepEqual(r2.handoff,[x.id,b.id,d.id])
  assert.deepEqual(s2.handoff,[x.id,b.id,d.id,r2.id])
  assert.equal(x.uid,worker)
  assert.equal(x.workspace,a.workspace)
  for(const c of row.cards)assert.equal(await readFile(join(f.home,c.workspace,c.delivery.file),'utf8'),c.result)
  assert.equal(f.calls.length,row.used)
  assert.ok(f.calls.every(x=>!x.tools.length&&!JSON.stringify(x.messages).includes(source.id)))
  const notices=await alerts()
  assert.equal(notices.length,1)
  assert.equal(notices[0].token,s2.id)
  await assert.rejects(change('accept',row,{id:a.id}))
  await assert.rejects(change('close',row))
  await assert.rejects(change('lead-accept',row,{id:randomUUID()}))
  const meta=(await call('list',target)).sessions.find(s=>s.name===target.session)
  await call('trash',{...target,metadataRev:meta.metadataRev,requestId:randomUUID()})
  assert.deepEqual((await alerts()).map(x=>[x.session,x.token]),[[other,s2.id]])
  const accepted=await change('lead-accept',await op('show',{session:other}),{id,session:other})
  await call('restore',{...target,metadataRev:meta.metadataRev+1,requestId:randomUUID()})
  assert.equal(accepted.cards.every(c=>c.state==='accepted'),true)
  assert.match(accepted.summary,/主人已验收整轮交付/)
  assert.equal((await alerts()).length,0)
  const next=await change('close',accepted)
  assert.equal(next.used,0)
  assert.equal(next.lead,undefined)
  const past=(await op('history')).rounds[0]
  assert.deepEqual(past.lead.source,source)
  assert.equal(past.lead.report,row.lead.report)
  assert.equal((await op('evidence',{id:past.id})).evidence.used,9)
  assert.equal((await change('lead-run',board,command)).replayedLead,id)
  assert.equal(f.calls.length,9)
})
test('Invalid plans and budget exhaustion stop without hidden calls, owner can cancel and close',{timeout:60000},async t=>{
  const {board,change,team,settle,f,alerts}=await setup(t,({reviewerUid})=>({tasks:[{uid:reviewerUid,title:'自审'}]}))
  const low=await change('team',board,{team:{...team,budget:3}})
  const command={title:'核对边界',requestId:randomUUID()}
  await assert.rejects(change('lead-run',low,command),/额度/)
  let adequate=await change('team',low,{team})
  adequate=await change('project-policy',adequate,{policy:{calls:3,micros:0}})
  await assert.rejects(change('lead-run',adequate,command),/额度/)
  adequate=await change('project-policy',adequate,{policy:{calls:0,micros:1000}})
  await assert.rejects(change('lead-run',adequate,command),/费用上限/)
  assert.equal(f.calls.length,0)
  adequate=await change('project-policy',adequate,{policy:{calls:0,micros:0}})
  await change('lead-run',adequate,command)
  const failed=await settle()
  assert.equal(failed.lead.state,'failed')
  assert.equal(failed.cards.length,0)
  assert.equal(f.calls.length,1)
  assert.equal((await alerts()).length,1)
  const stop=await change('lead-cancel',failed,{id:failed.lead.id})
  assert.equal((await alerts()).length,0)
  assert.equal((await change('close',stop)).used,0)
})
test('Revocation stops concurrent deliveries, retires all queued cards and permits closure without replay',{timeout:60000},async t=>{
  const {board,change,settle,f,op,alerts}=await setup(t,({prompt,worker,analyst,tester})=>
    prompt.includes('Lead 自主拆解')?{tasks:[{uid:worker,title:'hold-this-turn'},
      {uid:analyst,title:'分析目标'},{uid:tester,title:'测试方案',after:[worker]}]}:'已分析')
  const command={title:'评估可行性',requestId:randomUUID()}
  await change('lead-run',board,command)
  let row
  try{
    await Promise.race([f.blocked.promise,wait(4000)])
    for(let i=0;i<75;i++){
      row=await op('show')
      if(row.cards[1]?.state==='review')break
      await wait(60)
    }
    assert.deepEqual(row.cards.map(c=>c.state),['running','review','queued'])
    assert.equal((await alerts()).length,0)
    await change('project-revoke',row)
  }finally{f.release.resolve()}
  row=await settle()
  assert.equal(row.lead.state,'cancelled')
  assert.equal(row.cards.every(c=>c.state==='cancelled'),true)
  assert.equal(f.calls.length,3)
  assert.equal((await change('close',row)).used,0)
  assert.equal((await change('lead-run',board,command)).replayed,true)
  assert.equal(f.calls.length,3)
})
test('A changed member document prevents continuation and produces one failure notice',{timeout:60000},async t=>{
  const {board,change,settle,f,alerts,target}=await setup(t,({prompt,worker})=>
    prompt.includes('Lead 自主拆解')?{tasks:[{uid:worker,title:'hold-this-turn'}]}:'分析完成')
  await change('lead-run',board,{title:'评估可行性',requestId:randomUUID()})
  try{
    await Promise.race([f.blocked.promise,wait(4000)])
    await writeFile(join(target.projectRoot,'.opencot','agents','agent.writer','AGENT.md'),'new version')
  }finally{f.release.resolve()}
  const row=await settle()
  assert.equal(row.lead.state,'failed')
  assert.equal((await alerts()).length,1)
  assert.equal(f.calls.length,2)
  const cancelled=await change('lead-cancel',row,{id:row.lead.id})
  assert.equal((await change('close',cancelled)).used,0)
})
test('CLI and restart recover an already published report without new calls, or interrupt before another paid wave',{timeout:70000},async t=>{
  const {board,change,settle,f,op,alerts,target}=await setup(t,({prompt,worker})=>{
    if(prompt.includes('Lead 自主拆解'))return {tasks:[{uid:worker,title:'检查边界'}]}
    if(prompt.includes('Lead 复核汇报'))return {decision:'report',report:'还需实测'}
    return '交付内容'
  })
  const cli=(op,fields)=>f.run(['board',op,target.session,'--confirm'],{input:JSON.stringify(fields)})
  const command={title:'评估可行性',requestId:randomUUID(),revision:board.revision}
  await cli('lead-run',command)
  let row=await settle()
  assert.equal(row.lead.state,'approval')
  assert.equal(row.used,4)
  const rewind=async mutate=>{
    await f.run(['stop'])
    const db=new DatabaseSync(join(f.home,'tasks.sqlite'))
    try{
      const saved=JSON.parse(db.prepare('SELECT body FROM project_boards').get().body)
      mutate(saved)
      db.prepare('UPDATE project_boards SET body=?').run(JSON.stringify(saved))
    }finally{db.close()}
    await f.run(['start'])
    return op('show')
  }
  row=await rewind(saved=>{
    const j=saved.attempts.at(-1)
    Object.assign(j,{state:'running',delivery:'pending',finished:undefined})
    saved.job={...j}
    Object.assign(saved.cards.at(-1),{state:'running',delivery:undefined,result:undefined})
    Object.assign(saved.lead,{state:'reporting',report:undefined})
  })
  assert.equal(row.lead.state,'approval',row.job.reason)
  assert.equal(row.lead.report,'还需实测')
  assert.equal(row.job.recovered,true)
  assert.equal((await cli('lead-run',command)).replayed,true)
  assert.equal((await alerts()).length,1)
  assert.equal(f.calls.length,4)
  const next=await rewind(saved=>{
    Object.assign(saved.lead,{state:'reviewing',report:undefined,reportCard:undefined})
    saved.attempts.pop()
    saved.cards.pop()
    saved.job=saved.attempts.at(-1)
  })
  assert.equal(next.lead.state,'interrupted')
  assert.equal((await alerts()).length,1)
  const cancelled=await cli('lead-cancel',{id:next.lead.id,revision:next.revision})
  assert.equal((await change('close',cancelled)).used,0)
  assert.equal(f.calls.length,4)
})

test('one discussion owns independent boards in multiple registered directories and survives restart',{timeout:60000},async t=>{
  const {f,call,target,board,team}=await setup(t,()=>assert.fail('indexing never invokes a model'))
  await call('bind-owner',target)
  const directoryId=randomUUID(),directoryRoot=join(dirname(f.home),'second')
  await mkdir(join(directoryRoot,'.opencot'),{recursive:true})
  await writeFile(join(directoryRoot,'.opencot','workspace.json'),JSON.stringify({
    id:directoryId,registrationId:randomUUID(),rootPath:directoryRoot
  }))
  const grant={...target,directoryId,directoryRoot,access:'read'}
  await call('grant-directory',grant)
  const {name:session}=await call('create-project',{...grant,requestId:randomUUID()})
  const second={...target,session}
  const blank=await call('board',{...second,op:'show'})
  assert.notEqual(blank.boardKey,board.boardKey)
  assert.equal(blank.team,null)
  const other=await call('board',{...second,op:'team',revision:blank.revision,confirm:true,
    team:{...team,budget:7,objective:'第二个目录的验收目标'}})
  const index=async()=>new Map((await call('list',{...target,crewIndex:target.projectId})).sessions.map(s=>[s.name,s.crewBoard]))
  const expected=async()=>{
    const rows=await index()
    assert.deepEqual(rows.get(target.session),{key:board.boardKey,crewId:team.crew.id})
    assert.deepEqual(rows.get(session),{key:other.boardKey,crewId:team.crew.id,directoryId})
    const first=await call('board',{...target,op:'show'})
    assert.equal(first.team.budget,team.budget)
    assert.equal(first.team.objective,team.objective)
    assert.equal((await call('board',{...second,op:'show'})).team.budget,7)
    assert.equal(first.used,0)
  }
  await expected()
  await f.run(['stop'])
  await f.run(['start'])
  await expected()
  await call('revoke-directory',grant)
  const rows=await index()
  assert.equal(rows.get(session),undefined)
  assert.equal(rows.get(target.session).crewId,team.crew.id)
})
