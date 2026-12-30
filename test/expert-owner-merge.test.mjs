// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {ProjectExperts} from '../src/project-experts.mjs'
import {ConversationMemory} from '../src/conversation-memory.mjs'
import {MemoryReview,validateReview} from '../src/memory-review.mjs'
import {recallRefs} from '../src/expert-recall-trace.mjs'

const base=Date.parse('2026-06-15T09:00:00Z')
function setup(t){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  db.exec('CREATE TABLE chat_flags(name TEXT,scope TEXT,archived INTEGER)')
  const directory={project:'kiln',registration:'new',fingerprint:'original'}
  const expert={agentUid:'ceramicist',runtime:{memory:true}}
  const core={assistant:{agentUid:'owner'},config:{}}
  const tasks={db,profile:'desk',memory:{timer:()=>({zone:'UTC'})},continuity:{},library:{safeSync(){}}}
  const experts=new ProjectExperts(tasks,{profiles:[]})
  const memory=tasks.conversationMemory=new ConversationMemory(tasks,core.assistant.agentUid)
  const scope=experts.memoryKey(memory.uid,directory,expert)
  tasks.workbench={experts:{memoryScopes:()=>[{scope}]}}
  memory.projectScopes=()=>[]
  const prompts=[]
  const studio={ask(_core,_title,prompt){
    prompts.push(prompt)
    const evidence=JSON.parse(prompt.split('\nEvidence\n').at(-1))
    return JSON.stringify({items:evidence.map(({source,text})=>({
      source,type:'lesson',topic:'glaze',summary:text,quote:text,equivalentTo:1
    }))})
  }}
  const restart=()=>memory.review=new MemoryReview(memory,studio,base)
  restart()
  const add=(i,text)=>memory.saveExperience(scope,'session-'+i,'run-'+i,[],text,base+i)
  const tick=i=>memory.review.tick(core,base+i+300000,true)
  const journal=(d=directory,e=expert)=>experts.journal(d,e).learning
  const history=()=>experts.trace.history(scope,accept=>memory.expertRecallSources(scope,directory,accept))
  return {db,memory,experts,scope,directory,expert,prompts,add,tick,restart,journal,history,studio,core}
}

test('automatic and desktop experience merges without changing evidence or historical recall labels',async t=>{
  const {db,memory,experts,scope,directory,expert,add,tick,restart,journal,history}=setup(t)
  const first='Compare ceramic glaze samples in daylight'
  const second='In daylight, compare the ceramic glaze samples'
  add(1,first)
  await tick(1)
  const selection=memory.expertContext(scope,directory,'glaze',true)
  experts.trace.record(scope,'dispatch-1','automatic',recallRefs([],selection))
  const originalCall=history()
  assert.ok(originalCall[0].entries.some(x=>x.kind==='review'&&x.summary.includes(first)))
  const ledger=()=>db.prepare('SELECT * FROM review_batches ORDER BY at').all()
  const oldBatch=ledger()[0]
  memory.save(scope,'session-2','desktop:2','What should I compare?',second,true,base+2)
  add(3,second)
  await tick(3)
  assert.deepEqual(ledger()[0],oldBatch)
  assert.equal(db.prepare('SELECT count(*) n FROM conversation_memory WHERE scope=?').get(scope).n,3)
  assert.equal(db.prepare('SELECT count(*) n FROM review_coverage WHERE scope=?').get(scope).n,3)
  assert.deepEqual(history(),originalCall)
  const projected=journal()
  assert.equal(projected.length,1)
  assert.deepEqual(projected[0].originals.map(e=>e.quote),[second,second,first])
  assert.equal(new Set(projected[0].originals.map(e=>e.ref)).size,3)
  for(const automatic of [true,false]){
    const result=memory.expertContext(scope,directory,'ceramic',automatic)
    assert.deepEqual(result.selected,[{kind:'review',ref:projected[0].ref,text:projected[0].summary}])
    assert.ok(!result.context.includes(first))
  }
  restart()
  assert.deepEqual(journal(),projected)
  assert.deepEqual(history(),originalCall)
  assert.deepEqual(journal({...directory,registration:'moved'}),[])
  assert.deepEqual(journal(directory,{...expert,agentUid:'other'}),[])
  db.exec("INSERT INTO chat_flags VALUES('session-1','desk',1)")
  assert.equal(journal()[0].originals.length,2)
  assert.doesNotMatch(JSON.stringify(journal()),/Compare ceramic/)
  assert.equal(history()[0].entries.find(x=>x.kind==='review').summary,'')
  memory.save(scope,'session-4','run-4','忘记glaze','',true,base+4)
  assert.deepEqual(journal(),[])
  assert.equal(memory.review.recall(scope,'glaze'),undefined)
})

test('model nominations use only the same expert and remain subject to local evidence checks',async t=>{
  const {db,scope,prompts,journal,add,tick,memory,directory}=setup(t)
  const original='Compare glaze samples in daylight'
  const next='Use natural light to compare glaze swatches'
  memory.saveExperience('expert:other','elsewhere','other',[],'Other private glaze lesson',base)
  db.prepare('INSERT INTO review_batches VALUES(?,?,?,?,?,?,?,?,?)')
    .run('service',memory.review.owner,'service:unrelated','2026-06-15',base,'reviewed',0,
      JSON.stringify([{type:'lesson',summary:'Service-only glaze lesson'}]),0)
  add(1,original)
  await tick(1)
  add(2,next)
  await tick(2)
  assert.equal(prompts.length,2)
  assert.ok(!prompts[0].split('\nEvidence\n')[0].includes(original))
  assert.ok(prompts[1].split('\nEvidence\n')[0].includes(original))
  assert.doesNotMatch(prompts.join('\n'),/Other private|Service-only/)
  assert.equal(journal().length,1)
  assert.deepEqual(journal()[0].originals.map(o=>o.quote),[next,original])
  const byAlias=memory.expertContext(scope,directory,'daylight')
  assert.equal(byAlias.selected.length,1)
  assert.equal(byAlias.selected[0].text,journal()[0].summary)
  add(3,'Use natural light to compare 40 glaze swatches')
  await tick(3)
  assert.equal(journal().length,2)
  assert.deepEqual(journal()[1].originals.map(o=>o.quote),[next,original])
  assert.equal(memory.review.calls(base),3)
  assert.equal(await tick(4),undefined)
})

test('unreviewed and offline lessons also coalesce without a paid request',async t=>{
  const {scope,prompts,memory,add,tick,journal,directory}=setup(t)
  memory.tasks.plugins={models:{refresh(){},supported:()=>false}}
  add(1,'Compare ceramic glaze samples in daylight')
  add(2,'In daylight, compare the ceramic glaze samples')
  assert.equal(memory.expertContext(scope,directory,'glaze').selected.length,1)
  const result=await memory.review.tick({assistant:{agentUid:memory.uid},config:{auth:'account'}},base+300100,true)
  assert.equal(result.state,'local')
  assert.equal(journal()[0].originals.length,2)
  assert.equal(await tick(3),undefined)
  assert.equal(prompts.length,0)
})

test('within-batch nominations use evidence order and require a validated earlier item',async t=>{
  const {studio,journal,add,tick}=setup(t)
  const first='Compare glaze samples in daylight'
  const second='Use natural light to compare glaze swatches'
  const lesson=(source,text,peer)=>({source,type:'lesson',topic:'glaze',summary:text,quote:text,equivalentSource:peer})
  const rows=[lesson(2,second,1),lesson(1,first,2)]
  studio.ask=()=>JSON.stringify({items:rows})
  add(1,second)
  add(2,first)
  assert.equal((await tick(2)).state,'reviewed')
  assert.equal(journal().length,1)
  assert.deepEqual(journal()[0].originals.map(e=>e.quote),[second,first])
  const evidence=[first,second].map((text,i)=>({text,ref:String(i),category:'Expert observation (unverified)'}))
  const output=items=>validateReview(JSON.stringify({items}),evidence,true)
  assert.ok(output(rows)[0].equivalentTo)
  assert.ok(!output(rows)[1].equivalentTo)
  assert.ok(!output([rows[0],{...rows[1],quote:'missing'}])[0].equivalentTo)
  assert.ok(!output([{...rows[0],equivalentSource:2},rows[1]])[0].equivalentTo)
})

test('account drift or withdrawn comparison data discards in-flight model nominations',async t=>{
  for(const change of ['archive','instance','owner']){
    const {studio,db,scope,add,tick,core,memory}=setup(t)
    add(1,'Compare glaze samples in daylight')
    await tick(1)
    add(2,'Use natural light to compare glaze swatches')
    const {ask}=studio
    const gate=Promise.withResolvers()
    studio.ask=async(...args)=>{await gate.promise;return ask(...args)}
    const pending=tick(2)
    if(change==='archive')db.exec("INSERT INTO chat_flags VALUES('session-1','desk',1)")
    if(change==='instance')memory.tasks.profile='other'
    if(change==='owner')memory.uid=core.assistant.agentUid='other'
    gate.resolve()
    assert.equal((await pending).state,'fallback')
    const receipt=db.prepare('SELECT items FROM review_batches ORDER BY at DESC LIMIT 1').get()
    assert.doesNotMatch(receipt.items,/equivalentTo|daylight/)
    if(change!=='archive')assert.equal(memory.review.snapshot(scope),undefined)
  }
})
