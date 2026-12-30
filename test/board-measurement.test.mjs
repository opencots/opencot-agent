// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {attachMeasurement,summaryFacts} from '../src/board-measurement.mjs'
import {reviewEvidence} from '../src/project-review-evidence.mjs'

function setup(){
  const files={a:'a'.repeat(64),b:'b'.repeat(64)}
  const cards=['a','b'].map(id=>({id,key:id,changeId:'change-'+id,artifact:'receipt-'+id}))
  const board={joint:{},round:'r1',used:10,approvedPlan:{version:2},team:{budget:16},cards}
  const joint={ids:['a','b'],receipt:'R',verified:true,finished:20,spec:{round:'r1',cards:cards.map(({id})=>({files:[{file:id,digest:files[id]}]}))}}
  const changes=cards.map(c=>({id:c.changeId,card:c.id,verified:true,receipt:c.artifact,proof:{tests:'fixed',review:'accepted'}}))
  const input={source:'virtual',valid:2,invalid:1,frames:3,bytes:12,sha256:'1'.repeat(64),capturedAt:30,files,private:'omit'}
  return {board,joint,changes,input}
}
test('only owner observations matching both delivered digests can accompany the exact current joint receipt',()=>{
  const d=setup()
  for(const patch of [{files:{a:'mismatch',b:d.input.files.b}},{frames:4},{valid:-1},{source:'accepted'},{capturedAt:19},{capturedAt:60}]){
    assert.throws(()=>attachMeasurement(d,{...d.input,...patch},40))
  }
  assert.throws(()=>attachMeasurement({...d,joint:{...d.joint,verified:false}},d.input,40))
  attachMeasurement(d,d.input,40)
  assert.throws(()=>attachMeasurement(d,d.input,40))
  assert.equal(d.board.joint.measurements.length,1)
  assert.equal(d.board.joint.measurements[0].private,undefined)
  assert.equal(d.board.joint.measurements[0].receipt,'R')
  assert.equal(d.joint.verified,true)
  d.board.cards.push({type:'summary',state:'accepted'})
  assert.throws(()=>attachMeasurement(d,{...d.input,sha256:'4'.repeat(64)},40))
  const facts=summaryFacts(d)
  assert.equal(facts.reservationsIncludingThisSummary,11)
  assert.equal(facts.reviews[0].review,'accepted')
  d.changes[0].verified=false
  assert.throws(()=>summaryFacts(d))
})
test('code review receives completed candidate checks without paths, secrets or unrelated assurances',()=>{
  const job={before:{digest:'a'},candidate:{digest:'b'},evidence:{tests:'fixed',syntax:'passed',required:true,blocked:false},
    policy:{runner:{sha256:'test',entry:'private',grant:'grant'}}}
  const result=reviewEvidence(job)
  assert.deepEqual(result.docker,{suiteDigest:'test',basePassed:false,candidatePassed:true})
  assert.doesNotMatch(JSON.stringify(result),/private|grant/)
  job.evidence.tests='not-run'
  assert.equal(reviewEvidence(job).docker,undefined)
})
