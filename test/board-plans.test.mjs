// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {validatePlan,planRequest,planDraft,draftView,analysisVersion,developmentInstruction,
  reorderPlan,questionFor,answerTask,plannedTask,analysisExcerpt,selectedInputs} from '../src/board-plans.mjs'

const roles=['hardware','tests','firmware','desktop','lead','reviewer'].map((uid,i)=>({
  uid,roleName:uid,...([2,3].includes(i)?{folder:uid,engine:uid+'-engine'}:{})
}))
const team={lead:'lead',budget:8,objective:'define the wire format',crew:{roles,reviewerUid:'reviewer'}}
const keys=['A','B','C','D','E']
const example=()=>({version:2,cards:keys.map((key,i)=>{
  const after=i<2?[]:keys.slice(0,i<4?2:4)
  return {key,type:i<2?'analysis':i===4?'summary':'code',uid:roles[i].uid,title:'work-'+key,after,inputs:[...after],
    ...(i===2||i===3?{file:roles[i].folder+'/module.js'}:{}),acceptance:'examine '+key}
})})

test('v2 planning returns a preview only, and the graph cannot expand its budget or scope',()=>{
  const prompt=planRequest(team,'goal for a new device')
  assert.match(prompt,/goal for a new device/)
  assert.throws(()=>planRequest({...team,crew:{roles}},'no reviewer'))
  const board={team,cards:[],used:1}
  const job={id:randomUUID(),deliveryEngine:'local-suite',goal:'task'}
  const draft=planDraft(JSON.stringify(example()),board,job)
  assert.equal(board.cards.length,0)
  assert.deepEqual(draftView(draft).cards.map(c=>c.calls),[1,1,2,2,1])
  assert.throws(()=>planDraft(example(),{...board,used:2},job))
  for(const mutate of [
    p=>p.cards.pop(),p=>p.cards[4].after.push('ghost'),p=>p.cards[2].after[0]='E',
    p=>p.cards[2].inputs.push('D'),p=>p.cards[0].inputs=['A'],p=>p.cards[1].uid='hardware',
    p=>p.cards[1].uid='reviewer',p=>p.cards[3].file='firmware/a.js',p=>p.cards[3].file='desktop/../x.js',
    p=>p.cards[3].file='desktop/.env',p=>p.cards[2].type='run',p=>p.cards[1].key='A',
    p=>p.cards[3].engine='other',p=>p.cards[4].approval=true,p=>p.cards[0].accepted=true
  ]){
    const p=example();mutate(p)
    assert.throws(()=>validatePlan(team,p))
  }
})

test('only the pinned source excerpts enter a single-file development proposal',()=>{
  const board={cards:example().cards.map(c=>({...c,id:c.key}))}
  const [a,b,c,d]=board.cards
  for(const x of [a,b]){
    Object.assign(x,{state:'accepted',child:randomUUID(),result:'wire-'+x.key+'x'.repeat(240)+'private-tail'})
    x.analysisVersion=analysisVersion(x)
  }
  const text=developmentInstruction(board,c,c.file)
  assert.match(text,/wire-A/)
  assert.match(text,/wire-B/)
  assert.doesNotMatch(text,/private-tail/)
  assert.throws(()=>developmentInstruction(board,c,d.file))
  assert.throws(()=>developmentInstruction(board,a,c.file))
  a.result+='!'
  assert.throws(()=>developmentInstruction(board,c,c.file))
})

test('maximum-length repair notes and Unicode analysis still produce an exact bounded preview',()=>{
  const board={cards:example().cards.map(c=>({...c,id:c.key}))}
  const [a,b,c]=board.cards
  for(const x of [a,b]){
    Object.assign(x,{state:'accepted',child:randomUUID(),result:'z'.repeat(209)+'🧩'})
    x.analysisVersion=analysisVersion(x)
    assert.equal(analysisExcerpt(x),'z'.repeat(209))
  }
  c.title='a'.repeat(210)+'\n修复要求：'+'修'.repeat(250)
  c.acceptance='其'.repeat(120)
  const text=developmentInstruction(board,c,c.file)
  assert.ok(text.length<=1000&&text.includes(c.title))
  for(const r of selectedInputs(board,c)){
    assert.ok(r.excerpt.length>100&&r.excerpt.length<210)
    assert.ok(text.includes(r.key+' ['+r.version.slice(0,16)+'] '+r.excerpt))
  }
  assert.throws(()=>analysisExcerpt({result:'\u200bhi'}))
  assert.throws(()=>analysisExcerpt({result:'password=unsafe'}))
})

test('a plan can only move unstarted cards and cannot put a dependent before its prerequisites',()=>{
  const board={approvedPlan:{},attempts:[],cards:example().cards.map(c=>({...c,id:c.key,state:'queued'}))}
  assert.throws(()=>reorderPlan(board,['B','A','D','C','E'],id=>id==='C'))
  reorderPlan(board,['B','A','D','C','E'])
  assert.throws(()=>reorderPlan(board,['D','A','B','C','E']))
  board.cards[0].state='running'
  assert.throws(()=>reorderPlan(board,keys))
  assert.throws(()=>reorderPlan(board,['B','B','D','C','E']))
})

test('a clarification is data tied to one scoped attempt, never an approval or reusable instruction',()=>{
  const card={...example().cards[0],id:randomUUID(),state:'waiting',child:randomUUID()}
  const job={id:card.child,card:card.id,session:'s',uid:card.uid,state:'done'}
  const board={round:'one',attempts:[job]},data={board,session:'s',request:{id:randomUUID()}}
  assert.throws(()=>questionFor('{"question":"x","approval":true}',board,card,job))
  const q=card.question=questionFor('{"question":"Which protocol?"}',board,card,job)
  const answer={questionId:q.id,answer:'ASCII only'},b={verify(){}}
  assert.throws(()=>answerTask(b,{...data,session:'other'},card,answer))
  assert.throws(()=>answerTask({...b,verify(){throw Error('revoked')}},data,card,answer))
  assert.throws(()=>answerTask(b,{...data,board:{...board,round:'two'}},card,answer))
  assert.equal(answerTask(b,data,card,answer),job.id)
  assert.match(plannedTask(card,'task'),/ASCII only/)
  assert.throws(()=>answerTask(b,data,card,answer))
  assert.throws(()=>plannedTask({type:'summary'},'goal',{verified:false}))
})
