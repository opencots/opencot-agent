// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {activeErrors,checkBudget,checkGain,interval,status} from './runtime-soak.mjs'

const minute=60000,start=new Date(2026,0,5,12).getTime()
const initial={state:'observing',pid:123,mode:'observe',start,last:start,elapsed:0,turns:0}

test('a stale heartbeat, an exited probe and clock rollback cannot show healthy',()=>{
  const alive=()=>true
  assert.equal(status(initial,start+minute,alive).state,'observing')
  assert.equal(status(initial,start+3*minute,alive).reason,'heartbeat_gap')
  assert.equal(status(initial,start-1,alive).state,'interrupted')
  assert.equal(status(initial,start+minute,()=>false).reason,'process_exited')
  for(const state of ['failed','passed','interrupted'])
    assert.equal(status({...initial,state},start+3*minute,()=>false).state,state)
})

test('observe requires a complete elapsed day, quick advances only simulated slots',()=>{
  const day={...initial},quick={...initial,mode:'quick'}
  for(let m=0;m<=24*60;m++){
    const elapsed=m*minute
    const {slot,dayChanged}=interval(day,start+elapsed,elapsed)
    assert.equal(slot,Math.floor(m/60))
    assert.equal(dayChanged,m>=12*60)
    if(slot===day.turns&&slot<24)day.turns++
    Object.assign(day,{last:start+elapsed,elapsed})
  }
  assert.equal(day.turns,24)
  for(let turns=0;turns<=24;turns++){
    const {slot,dayChanged}=interval({...quick,turns},start+turns,turns)
    assert.equal(slot,turns)
    assert.equal(dayChanged,turns>=12)
  }
  assert.throws(()=>interval(initial,start+180000,180000),{code:'heartbeat_gap'})
  assert.throws(()=>interval(initial,start-1,0),{code:'heartbeat_gap'})
  const elapsed=61*minute
  assert.throws(()=>interval({...initial,last:start+elapsed,elapsed},start+elapsed,elapsed),{code:'skipped_hour'})
  assert.throws(()=>interval({...initial,last:start+elapsed,elapsed},start+elapsed,elapsed-180000),{code:'heartbeat_gap'})
})

test('the probe rejects lost samples on restart and a cache double count',()=>{
  const b={actualInput:2048,cacheRead:100,policy:'auto',mode:'on',calibrationReady:true,
    persisted:true,sampleAccepted:true,minSamples:8,samples:13,estimatedInput:2150,calibratedInput:2150}
  assert.equal(checkBudget(b,2048,13).samples,13)
  assert.throws(()=>checkBudget({...b,samples:1},2048,13))
  assert.throws(()=>checkBudget({...b,persisted:false},2048,13))
  assert.throws(()=>checkBudget({...b,actualInput:2148},2048,13))
  assert.throws(()=>checkBudget({...b,samples:7},2048,7))
})

test('a fold must have new evidence of positive gain, never reuse a previous fold',()=>{
  const fold={at:1000,status:'saved',tokensBefore:500,tokensAfter:300,savedTokens:200}
  const previous=checkGain(fold)
  assert.equal(previous.savedTokens,200)
  assert.throws(()=>checkGain(fold,previous))
  assert.throws(()=>checkGain({...fold,status:'failed'}))
  assert.throws(()=>checkGain({...fold,savedTokens:201}))
  assert.throws(()=>checkGain({...fold,tokensAfter:500,savedTokens:0}))
})

test('warm-up and fallback observations cannot skew the active error comparison',()=>{
  const on={mode:'on',baselineInput:750,estimatedInput:1050,actualInput:1000}
  const cold={mode:'observe',baselineInput:1000,estimatedInput:1000,actualInput:1000}
  const records=Array(8).fill(cold)
  assert.equal(activeErrors(records),undefined)
  records.push(...Array(16).fill(on),cold)
  assert.deepEqual(activeErrors(records),{count:16,baseline:0.25,calibrated:0.05})
})
