// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {writeFile} from 'node:fs/promises'
import {join} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {signature} from '../src/workflow-proof.mjs'
import {StudioRuns} from '../src/studio-runs.mjs'
import {assessGoal,goalUsage,ownerChecks,recordUsage} from '../src/goal-acceptance.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'

const plan=checks=>JSON.stringify({steps:[{level:'simple',title:'整理',task:'核对',method:'按原始记录逐项核对数据'}],checks})
const review=(quote,sourceQuote)=>JSON.stringify({results:[{pass:true,note:'核对无误',quote,sourceQuote}],lesson:'重新核对'})
const setup=(t,replies)=>{
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const m={name:'test',providerId:'demo',model:'mock'}
  const models={profiles:[m],primary:m,refresh:async()=>{},supported:()=>true,prepare:async()=>m}
  const calls=[],learned=[]
  const studio={jobs:0,db,profile:'demo',plugins:{models},learning:{tick(){},observeGoal(row){learned.push(row.id)}},
    ask:async(_,role,prompt)=>{calls.push(prompt);return replies.shift()}}
  const runs=new StudioRuns(studio)
  return {runs,calls,learned,studio,pin:m}
}

test('planner and reviewer cannot agree away a wrong total from the original rows, with or without role routing',async t=>{
  for(const routed of [false,true]){
    const {runs,pin,learned}=setup(t,[plan(['红色总数应为 12']),'红色总数 12',review('12')])
    const options={input:'请汇总红色 6 个与 4 个',limit:3}
    const {id}=routed?runs.command('submit',null,await runs.goal({...options,roles:{planner:pin,executor:pin,assessor:pin}},null,true)):
      await runs.goal(options)
    await runs.tick({})
    const result=runs.show(id)
    assert.equal(result.state,'needs_review')
    assert.equal(result.diagnosis.code,'sum')
    assert.equal(result.acceptance.checks[0].sum,'10.00')
    assert.equal(result.acceptance.state,'failed')
    assert.deepEqual(learned,[])
    assert.throws(()=>runs.command('draft',id))
    assert.throws(()=>runs.command('lesson',id,{text:'wrong'}))
  }
})

test('default goals require real quotes and never retry an unverified external action',async t=>{
  for(const [text,quote,reason] of [['成品',undefined,'evidence'],['成品','错误引文','evidence'],['邮件已发送','已发送','effect']]){
    const {runs,calls,learned}=setup(t,[plan(['检查'] ),text,review(quote)])
    const {id}=await runs.goal({input:'写邮件'})
    await runs.tick({})
    const result=runs.show(id)
    assert.equal(result.state,'needs_review')
    assert.equal(result.acceptance.reason,reason)
    assert.equal(calls.length,3)
    assert.deepEqual(learned,[])
  }
})

test('a user condition survives planner omission, the initial verdict survives repair and user edits create a new run',async t=>{
  const {runs,calls,studio}=setup(t,[plan(['整理']),'进度',review('进度'),'进度与风险',review('风险'),plan(['编写']),'新目标',review('新目标')])
  const {id}=await runs.goal({input:'敏感旧要求',required:['风险']})
  await runs.tick({})
  const detail=runs.show(id)
  assert.equal(detail.state,'completed')
  assert.equal(detail.acceptance.state,'checked')
  assert.equal(detail.firstAssessment.reason,'literal')
  assert.match(calls[3],/未找到「风险」/)
  const again=new StudioRuns(studio)
  const revision=await again.goal({revisionOf:id,input:'新任务'})
  await again.tick({})
  const revised=again.show(revision.id)
  assert.equal(revised.acceptance.state,'reviewed')
  assert.deepEqual(revised.revision,{root:id,previous:id,number:2})
  assert.equal(again.show(id).input,'敏感旧要求')
  assert.doesNotMatch(calls.slice(5).join(''),/敏感旧要求|风险/)
})

test('same snapshot serves aggregation and evidence, unsupported or contradictory statements stay visible',()=>{
  const r={input:'汇总各行',plan:{checks:['合计']},sum:{column:'price',key:'id',equals:{column:'color',value:'red'}},
    materials:[{first:7,text:'id,color,price\na,red,0.10\nb,red,0.20\nb,red,0.20\nc,blue,7'}]}
  const result=(text,sourceQuote)=>assessGoal(r,text,[{pass:true,evidence:'合计',sourceQuote}])
  const ok=result('合计=0.30','b,red,0.20')
  assert.equal(ok.state,'checked')
  assert.equal(ok.checks[0].first,9)
  assert.equal(ok.checks[1].duplicates,1)
  assert.equal(ok.checks[1].count,2)
  assert.equal(result('合计=0.30','b,red,0.30').state,'pending')
  assert.equal(result('合计=0.30\n合计=0.50','a,red,0.10').state,'failed')
  r.sum.column='absent'
  assert.equal(result('合计=0.30','a,red,0.10').state,'pending')
  delete r.sum
  assert.equal(result('合计=0.30','a,red,0.10').state,'pending')
})

test('missing literal, false tool reports and contradictory original numbers cannot be overridden by a quoted answer',()=>{
  const assess=(options,answer='成品')=>assessGoal({input:'撰写',plan:{checks:['清单']},...options},answer,[{pass:true,evidence:'成品'}])
  assert.equal(assess({input:'必须包含“注意事项”'}).reason,'literal')
  assert.equal(assess({input:'汇总 6 与 4，总数应为 12'},'成品合计=12').reason,'sum')
  assert.equal(assess({input:'汇总 2026 年的进度'}).state,'reviewed')
  const receipt={verified:true,output:'ok'}
  const r={tool:{name:'command'},shared:1,receipt,toolTrace:{receiptHash:signature(receipt)}}
  assert.equal(assess(r).state,'reviewed')
  receipt.output='tampered'
  assert.equal(assess(r).reason,'receipt')
  receipt.verified=false
  r.toolTrace.receiptHash=signature(receipt)
  assert.equal(assess(r).reason,'receipt')
})

test('legacy or modified results cannot silently become new skills',async t=>{
  const {runs}=setup(t,[plan(['整理']),'合规产品',review('产品')])
  const {id}=await runs.goal({input:'请整理'})
  await runs.tick({})
  assert.equal(runs.show(id).canLearn,true)
  const {outputs}=runs.read(id)
  outputs[1]='已替换内容'
  runs.db.prepare('UPDATE studio_runs SET outputs=? WHERE id=?').run(JSON.stringify(outputs),id)
  assert.throws(()=>runs.command('draft',id))
  runs.db.prepare("UPDATE studio_runs SET request=json_remove(request,'$.acceptance') WHERE id=?").run(id)
  assert.equal(runs.show(id).canLearn,false)
  assert.throws(()=>runs.command('draft',id))
})

test('incomplete, cached and missing provider usage do not produce a fictitious charge',()=>{
  const rates={input:2,output:3}
  assert.throws(()=>ownerChecks({rates,fallback:'other'}))
  assert.throws(()=>ownerChecks({rates:{input:-1,output:1}}))
  assert.throws(()=>ownerChecks({sum:{column:'price'}}))
  assert.throws(()=>ownerChecks({required:[' ']}))
  const first={},second={},r={calls:[first,second],rates}
  recordUsage(first,{inputTokens:1000,outputTokens:200,totalTokens:1200})
  assert.equal(goalUsage(r).estimatedUSD,null)
  recordUsage(second,{inputTokens:500,outputTokens:300,totalTokens:800})
  assert.equal(goalUsage(r).estimatedUSD,.0045)
  recordUsage(second,{inputTokens:40,outputTokens:20,totalTokens:60,cacheWriteTokens:1})
  assert.equal(goalUsage(r).estimatedUSD,null)
  recordUsage(first,{inputTokens:NaN})
  assert.equal(goalUsage(r).reported,1)
  recordUsage(second,{inputTokens:30})
  assert.equal(goalUsage(r).reported,0)
})

test('CLI goal preview and isolated kernel account for provider usage with source rows frozen at submission',async t=>{
  const {home,init,run}=await sandbox(t,(_,p)=>({role:'assistant',content:p.includes('【规划】')?plan(['汇总']):
    p.includes('【复核】')?review('合计=10.00','red,6'):'红色\n合计=10.00'}),
    {prompt_tokens:100,completion_tokens:30,total_tokens:130})
  await run([...init,'--auth','none'])
  const path=join(home,'workspace','rows.csv')
  await writeFile(path,'color,amount\nred,6\nred,4\nblue,5')
  await run(['start'])
  const options={input:'汇总红色',required:['红色'],files:[{path:'rows.csv'}],sum:{column:'amount',equals:{column:'color',value:'red'}},
    rates:{input:2,output:8}}
  const preview=await run(['studio','preview'],{input:JSON.stringify(options)})
  assert.deepEqual(preview.sum,options.sum)
  const {id}=await run(['studio','submit',preview.ticket])
  await writeFile(path,'color,amount\nred,12')
  let result
  for(let i=0;i<100;i++){
    result=await request(home,'studio',{action:'show',id})
    if(!['queued','running'].includes(result.state))break
    await wait(100)
  }
  assert.equal(result.state,'completed',result.reason)
  assert.equal(result.acceptance.state,'checked')
  assert.equal(result.usage.reported,3)
  assert.equal(result.usage.tokens.totalTokens,390)
  assert.equal(result.usage.estimatedUSD,.00132)
})
