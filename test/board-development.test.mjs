// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {randomUUID,createHash} from 'node:crypto'
import {execFileSync} from 'node:child_process'
import {mkdirSync,mkdtempSync,realpathSync,readFileSync,writeFileSync,rmSync} from 'node:fs'
import {join} from 'node:path'
import {tmpdir} from 'node:os'
import {setTimeout as delay} from 'node:timers/promises'
import {ProjectBoard} from '../src/project-board.mjs'
import {withActor} from '../src/runtime-authority.mjs'
import {validateDevelopmentPlan} from '../src/board-development.mjs'
import {applyDevelopment} from '../src/development-files.mjs'

const hash=s=>createHash('sha256').update(s).digest('hex')
const members=['lead','hardware','fw','ui','test','ws']
const tasks=[
  {id:'A',kind:'analysis',uid:'hardware',title:'分析硬件限制',after:[]},
  {id:'F',kind:'code',uid:'fw',title:'调整固件',after:['A']},
  {id:'U',kind:'code',uid:'ui',title:'调整桌面',after:['A']},
  {id:'T',kind:'test',uid:'test',title:'检查边界',after:['F','U']},
]
const opt={suite:'suite',testerUid:'test',files:[{uid:'fw',file:'fw/a.js'},{uid:'ui',file:'ui/b.js'}]}

async function setup(t,flags={}){
  const home=mkdtempSync(join(realpathSync.native(tmpdir()),'oc-dev-board-'))
  const root=join(home,'repo'),db=new DatabaseSync(':memory:')
  t.after(()=>{db.close();rmSync(home,{recursive:true,force:true,maxRetries:6})})
  for(const {file,uid} of opt.files){
    mkdirSync(join(root,uid),{recursive:true})
    writeFileSync(join(root,file),'module.exports=0\n')
  }
  const git=(...args)=>execFileSync('git',['-c','core.hooksPath='+join(home,'no-hooks'),'-c','core.autocrlf=false',...args],
    {cwd:root,encoding:'utf8',windowsHide:true,env:{...process.env,GIT_CONFIG_GLOBAL:process.platform==='win32'?'NUL':'/dev/null',GIT_CONFIG_NOSYSTEM:'1'}})
  git('init','--quiet')
  git('add','--','fw/a.js','ui/b.js')
  git('-c','user.name=Fixture','-c','user.email=fixture@example.invalid','commit','-qm','fixture')
  const read=()=>opt.files.map(f=>readFileSync(join(root,f.file),'utf8'))
  const dbTx=fn=>{db.exec('BEGIN');try{fn();db.exec('COMMIT')}catch(e){db.exec('ROLLBACK');throw e}}
  const runner={id:'suite',kind:'docker',image:'dummy',entry:join(home,'entry.mjs'),docker:join(home,'test.exe'),
    sha256:hash('suite'),clientSha256:hash('test')}
  writeFileSync(runner.entry,'suite')
  writeFileSync(runner.docker,'test')
  const replacement={...runner,id:'suite-v2',entry:join(home,'entry-v2.mjs'),sha256:hash('suite-v2')}
  writeFileSync(replacement.entry,'suite-v2')
  const checks=[],calls=[]
  const engines={workspace:root,pin:id=>id===replacement.id?replacement:runner,verify:r=>r,rows:()=>[],invoke:async(r,input)=>{
    const tested=JSON.parse(input).files.map(f=>f.text)
    const passed=tested.every(s=>!s.includes('=0'))&&!(flags.failFinal&&read()[0]!=='module.exports=0\n')&&
      !(flags.invalidSuite&&r.id==='suite'&&tested[1].includes('=2'))
    checks.push({tested,source:read(),passed,suite:r.id})
    return JSON.stringify({passed,tests:[{name:'roundtrip',total:2,failed:passed?0:1}]})
  }}
  const entries=members.map(agentUid=>({agentUid,name:agentUid,revision:'v1',read:true}))
  const core={home,assistant:{agentUid:'owner'},config:{},call:async(_,o)=>({session:{id:o.sessionId,workspaceId:'agent',agentUid:'owner'}})}
  const directory={project:'project',path:root}
  const wb={instance:'inst',profile:'profile',db,models:{refresh:async()=>{}},scope:()=>({uid:'owner',directory}),
    ownership:{validateThread(){},validateTurn:()=>root},inbox:{checkVisible(){},visible:()=>true},
    references:{command:()=>({briefVersion:'v1'})},
    tasks:{transaction:dbTx,continuity:{thread:()=>({target:'agent-thread'})},plugins:{engines,
      projectChanges:{proof:{project:()=>directory.project,policy:()=>({})}}}},
    experts:{list:()=>entries,runtime:{source:e=>({model:'model-'+e.agentUid,providerId:'fixture'})},
      document:()=>({revision:'v1',body:'role'}),runChild:async(_,work,{entry,task,reviewOnly})=>{
        reviewOnly.verify()
        const uid=entry.agentUid
        calls.push({uid,task})
        const n=calls.filter(c=>c.uid===uid).length
        const reply=task.includes('【Lead 开发计划】')?flags.question&&n===1?{question:'协议？'}:{tasks}:
          task.includes('【开发候选】')?{text:'module.exports='+(flags.noChange?0:n)+'\n'}:
          task.includes('【选择验证套件】')?{suite:task.includes('"suite":"suite-v2"')?'suite-v2':'suite',criteria:'应有输出'}:
          task.includes('【独立开发复核】')?{verdict:'pass',review:'建议改善用户提示'}:
          task.includes('【Lead 写回评估】')?task.includes('必须返回 rework')?
            {decision:'rework',tasks:[{uid:'ui',title:'改进提示'}],reason:'复核建议'}:{decision:'write',reason:'测试通过'}:
          task.includes('【Lead 正式汇报】')?{report:'仅验证软件。'}:'实物未测'
        return {ok:!(flags.failOnce&&uid==='ui'&&n===1),board:reviewOnly.board,usage:{inputTokens:2,outputTokens:3,totalCost:0.001},
          reply:typeof reply==='string'?reply:JSON.stringify(reply)}
      }
    }}
  const b=new ProjectBoard(wb),busy=new Set()
  const command=(op,extra={})=>withActor({kind:'owner',verify(){}},()=>b.command(core,
    {session:'thread',projectId:directory.project,contractVersion:1,op,...extra},busy))
  const change=(op,row,extra={})=>command(op,{confirm:true,id:row.lead?.id,revision:row.revision,requestId:randomUUID(),...extra})
  const team={name:'crew',lead:'lead',members,budget:19,minutes:1,objective:'检查边界',
    crew:{source:'desktop',id:'crew',version:'1',reviewerUid:'ws',roles:members.map(uid=>({uid,memberId:uid,roleName:uid}))}}
  const row=await change('team',await command('show'),{team})
  const start=(development=opt,extra={})=>change('lead-run',row,{title:'修复两个故障',development,...extra})
  const settle=async()=>{
    for(let i=0;i<500;i++){
      if(!busy.size)return command('show')
      await delay(30)
    }
    assert.fail('development wave timed out')
  }
  return {b,core,command,start,settle,change,read,checks,calls,root,row,alerts:()=>b.attention(core)}
}

test('Development plan rejects cycles, hidden commands, role reassignment and missing test edges',()=>{
  const b={team:{lead:'lead',crew:{reviewerUid:'ws'},members},lead:{development:opt},used:1,leadCeiling:15}
  assert.deepEqual(validateDevelopmentPlan(b,{tasks},s=>s),tasks)
  for(const [i,delta] of [[0,{after:['U']}],[1,{uid:'ws'}],[2,{file:'../x'}],[2,{command:'no'}],[3,{after:['F']}],[3,{uid:'lead'}]]){
    const copy=structuredClone(tasks)
    Object.assign(copy[i],delta)
    assert.throws(()=>validateDevelopmentPlan(b,{tasks:copy},s=>s))
  }
})
test('Account roles deliver two real Git candidates, targeted rework, owner write, fresh suite and separate signature',{timeout:120000},async t=>{
  const {b,core,start,change,settle,read,checks,calls,alerts,command}=await setup(t)
  const requestId=randomUUID()
  const material={kind:'note',source:'user',text:'private-canary-1888',truncated:false,redacted:false,recipients:['hardware']}
  material.version=hash(JSON.stringify(['dispatch-evidence/v1','note','user',material.text,false]))
  const options={...opt,requestImprovement:true}
  const input={requestId,packet:{briefVersion:'v1',materials:[material]}}
  await start(options,input)
  let row=await settle()
  assert.equal(row.lead.state,'write',JSON.stringify([row.lead.reason,row.job,row.cards.map(c=>[c.title,c.state])]))
  assert.equal((await start(options,input)).replayed,true)
  await assert.rejects(start({...options,confirmPlan:true},input))
  assert.equal(calls.filter(c=>c.uid==='fw').length,1)
  assert.equal(calls.filter(c=>c.uid==='ui').length,2)
  assert.deepEqual(calls.filter(c=>c.task.includes(material.text)).map(x=>x.uid),['hardware'])
  assert.equal(row.lead.cycle,1)
  const d=row.lead.development
  assert.equal(d.cycles[0].candidates.find(x=>x.uid==='fw').digest,d.candidates.find(x=>x.uid==='fw').digest)
  assert.equal(d.candidates.every(c=>c.diff&&c.worktreeId),true)
  assert.deepEqual(read(),['module.exports=0\n','module.exports=0\n'])
  assert.deepEqual(alerts().map(a=>a.state),['write'])
  await assert.rejects(change('lead-write',row,{digest:'other'}))
  await assert.rejects(change('lead-accept',row))
  const approval={digest:d.digest,requestId:randomUUID()}
  await change('lead-write',row,approval)
  assert.equal((await change('lead-write',row,approval)).replayed,true)
  row=await settle()
  assert.equal(row.lead.state,'approval',JSON.stringify([row.lead.reason,row.job]))
  assert.deepEqual(read(),['module.exports=1\n','module.exports=2\n'])
  assert.equal(row.used,12)
  assert.equal(row.lead.development.final.passed,true)
  assert.deepEqual(checks.map(x=>x.passed),[false,true,true,true])
  assert.deepEqual(checks.at(-1).tested,read())
  assert.deepEqual(alerts().map(a=>a.state),['review'])
  assert.doesNotMatch(JSON.stringify(await command('evidence')),/private-canary|journal|pendingTrees/)
  await b.recover(core)
  row=await change('lead-accept',row)
  assert.equal(row.lead.state,'accepted')
  assert.equal(alerts().length,0)
  assert.equal((await change('close',row)).used,0)
})
test('Lead clarifies and revises before confirmation. Declining write leaves both files unchanged',async t=>{
  const {start,change,settle,read,alerts}=await setup(t,{question:true})
  await start({...opt,confirmPlan:true})
  let row=await settle()
  assert.equal(row.lead.state,'clarification')
  assert.deepEqual(alerts().map(x=>x.state),['clarification'])
  await change('lead-answer',row,{answer:'兼容旧版'})
  const first=await settle()
  assert.equal(first.lead.state,'confirmation')
  assert.equal(first.cards.length,0)
  assert.equal(first.lead.development.plans.length,1)
  await change('lead-revise',first,{reason:'补充对照验证'})
  row=await settle()
  assert.equal(row.lead.development.plans.length,2)
  assert.deepEqual(alerts().map(x=>x.state),['confirmation'])
  await assert.rejects(change('lead-confirm',first))
  await change('lead-confirm',row)
  row=await settle()
  assert.equal(row.lead.state,'write')
  row=await change('lead-cancel',row)
  assert.equal(row.lead.state,'cancelled')
  assert.deepEqual(read(),['module.exports=0\n','module.exports=0\n'])
  assert.equal(alerts().length,0)
  assert.equal((await change('close',row)).used,0)
})
test('A failed paid child requires acknowledgement. Retrying leaves a delivered sibling alone and deduplicates',async t=>{
  const {start,change,settle,read,calls}=await setup(t,{failOnce:true})
  await start()
  const failed=await settle()
  assert.equal(failed.lead.state,'failed')
  assert.equal(failed.lead.retryPaid,true)
  await assert.rejects(change('lead-resume',failed),/重新产生模型费用/)
  const input={requestId:randomUUID(),retryPaid:true}
  await change('lead-resume',failed,input)
  assert.equal((await change('lead-resume',failed,input)).replayed,true)
  const row=await settle()
  assert.equal(row.lead.state,'write',row.lead.reason)
  assert.equal(calls.filter(c=>c.uid==='fw').length,1)
  assert.equal(calls.filter(c=>c.uid==='ui').length,2)
  assert.deepEqual(read(),['module.exports=0\n','module.exports=0\n'])
})
test('Unchanged source cannot be promoted to a developer candidate',async t=>{
  const {start,settle,read,checks}=await setup(t,{noChange:true})
  await start()
  const row=await settle()
  assert.equal(row.lead.state,'failed')
  assert.equal(row.lead.development.candidates.length,0)
  assert.equal(checks.length,1)
  assert.deepEqual(read(),['module.exports=0\n','module.exports=0\n'])
})
test('An intervening edit blocks approval and preserves that edit',async t=>{
  const {start,change,settle,read,root}=await setup(t)
  await start()
  const row=await settle()
  assert.equal(row.lead.state,'write')
  writeFileSync(join(root,'ui/b.js'),'module.exports=20\n')
  await assert.rejects(change('lead-write',row,{digest:row.lead.development.digest}))
  assert.deepEqual(read(),['module.exports=0\n','module.exports=20\n'])
})
test('Failed post-write test restores original sources, records failure and cannot become a signed result',async t=>{
  const {start,change,settle,read,calls}=await setup(t,{failFinal:true})
  await start()
  let row=await settle()
  assert.equal(row.lead.state,'write')
  await change('lead-write',row,{digest:row.lead.development.digest})
  row=await settle()
  assert.equal(row.lead.state,'interrupted')
  assert.equal(row.lead.development.final.passed,false)
  assert.equal(row.lead.development.blocked,true)
  assert.deepEqual(row.lead.development.rollback.conflicts,[])
  assert.deepEqual(read(),['module.exports=0\n','module.exports=0\n'])
  assert.equal(calls.some(c=>c.task.includes('【Lead 正式汇报】')),false)
  await assert.rejects(change('lead-accept',row))
  await assert.rejects(change('lead-resume',row))
})
test('Restart after file replacement but before a durable suite result rolls back and requests a new approval',async t=>{
  const {b,core,start,settle,read,change,calls}=await setup(t)
  await start()
  const row=await settle()
  assert.equal(row.lead.state,'write')
  const data=b.data(b.context(core,'thread')),{board}=data,ctx=board.development
  board.lead.state='applying'
  board.lead.development.approval={id:randomUUID(),digest:row.lead.development.digest,at:Date.now()}
  applyDevelopment(b,data,ctx,ctx.candidates,()=>{},()=>{data.revision=b.save(data,board)})
  assert.deepEqual(read(),['module.exports=1\n','module.exports=1\n'])
  const count=calls.length
  await b.recover(core)
  const restored=await settle()
  assert.equal(restored.lead.state,'write',restored.lead.reason)
  assert.equal(restored.lead.development.approval,undefined)
  assert.equal(calls.length,count)
  assert.deepEqual(read(),['module.exports=0\n','module.exports=0\n'])
  await assert.rejects(change('lead-write',row,{digest:row.lead.development.digest}))
  await change('lead-write',restored,{digest:restored.lead.development.digest})
  assert.equal((await settle()).lead.state,'approval')
})
test('Soft cost stop blocks new work. Owner can raise it and continue without paying for the plan again',async t=>{
  const {row,change,settle,alerts,calls}=await setup(t)
  const changed=await change('project-soft-limit',row,{policy:{softMicros:500}})
  await change('lead-run',changed,{title:'修复两个故障',development:opt})
  const paused=await settle()
  assert.equal(paused.lead.state,'interrupted',paused.lead.reason)
  assert.equal(paused.lead.budgetPause,true)
  assert.equal(calls.length,1)
  assert.deepEqual(alerts().map(x=>x.state),['budget'])
  await assert.rejects(change('lead-resume',paused),/软阈值/)
  const raised=await change('project-soft-limit',paused,{policy:{softMicros:0}})
  await change('lead-resume',raised)
  const resumed=await settle()
  assert.equal(resumed.lead.state,'write',resumed.lead.reason)
  assert.equal(calls.filter(x=>x.task.includes('【Lead 开发计划】')).length,1)
})
test('Owner replaces a failed suite. Frozen candidates, superseded review evidence and four fresh model calls',async t=>{
  const {start,change,settle,read,calls,checks,command}=await setup(t,{invalidSuite:true})
  await start({...opt,requestImprovement:true})
  const failed=await settle()
  const old=failed.lead.development
  assert.equal(failed.lead.state,'failed',failed.lead.reason)
  assert.equal(old.blocked,true)
  assert.equal(old.preflight.passed,false)
  const count=calls.length
  const input={digest:old.preflight.receipt,engine:'suite-v2',reason:'补全受限 CommonJS 入口支持',requestId:randomUUID()}
  for(const delta of [{reason:''},{digest:'x'},{engine:'suite'},{engine:'unchanged'}]){
    await assert.rejects(change('lead-retest',failed,{...input,...delta}))
  }
  await assert.rejects(change('lead-resume',failed,{retryPaid:true}))
  assert.equal(calls.length,count)
  const [sent,replayed]=await Promise.all([change('lead-retest',failed,input),change('lead-retest',failed,input)])
  assert.equal(sent.lead.development.suite,'suite-v2')
  assert.equal(replayed.replayed,true)
  const row=await settle()
  const current=row.lead.development
  assert.equal(row.lead.state,'write',row.lead.reason)
  assert.equal(current.retests.length,1)
  assert.equal(current.retests[0].receipt,old.preflight.receipt)
  assert.equal(current.retests[0].baseline.receipt,old.baseline.receipt)
  assert.deepEqual(current.candidates,old.candidates)
  assert.deepEqual(current.cycles.slice(0,2),old.cycles)
  assert.equal(current.preflight.passed,true)
  assert.deepEqual(read(),['module.exports=0\n','module.exports=0\n'])
  assert.deepEqual(calls.slice(count).map(c=>c.uid),['test','ws','lead'])
  assert.deepEqual(checks.slice(-2).map(r=>[r.suite,r.passed]),[['suite-v2',false],['suite-v2',true]])
  await assert.rejects(change('lead-retest',failed,{...input,engine:'suite-v3'}))
  await assert.rejects(change('lead-retest',row,{...input,requestId:randomUUID()}))
  await change('lead-write',row,{digest:current.digest})
  const final=await settle()
  assert.equal(final.lead.state,'approval',final.lead.reason)
  assert.equal(final.lead.development.final.suite,'suite-v2')
  assert.deepEqual(calls.slice(count).map(c=>c.uid),['test','ws','lead','lead'])
  const accepted=await change('lead-accept',final)
  assert.equal(accepted.lead.state,'accepted')
  await change('close',accepted)
  const {rounds:[history]}=await command('history')
  assert.equal(history.cards.some(c=>c.replacedBy&&c.developmentKind==='test'),true)
  assert.equal(history.cards.filter(c=>c.outdated&&c.developmentKind==='review').length,2)
  const {evidence}=await command('evidence',{id:history.id})
  assert.equal(evidence.lead.development.retests[0].receipt,old.preflight.receipt)
  assert.equal(evidence.lead.development.approval.digest,current.digest)
  assert.doesNotMatch(JSON.stringify(evidence),/module\.exports|journal|pendingTrees/)
})
test('Daily cap, unauditable cost and revocation block a previously prepared write',async t=>{
  const {start,change,settle,read,calls}=await setup(t)
  await start()
  let row=await settle()
  assert.equal(row.lead.state,'write')
  const count=calls.length,approval={digest:row.lead.development.digest}
  row=await change('project-policy',row,{policy:{calls:count,micros:0}})
  await assert.rejects(change('lead-write',row,approval),/剩余额度不足/)
  row=await change('project-policy',row,{policy:{calls:0,micros:100000}})
  await assert.rejects(change('lead-write',row,approval),/调用费用上限/)
  row=await change('project-policy',row,{policy:{calls:0,micros:0}})
  row=await change('project-revoke',row)
  await assert.rejects(change('lead-write',row,approval),/已停用/)
  assert.equal(calls.length,count)
  assert.deepEqual(read(),['module.exports=0\n','module.exports=0\n'])
  assert.equal((await change('lead-cancel',row)).lead.state,'cancelled')
})
