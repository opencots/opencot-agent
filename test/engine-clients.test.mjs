// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {mockEngine} from './mock-engine.mjs'
import {executeEngine} from '../src/engine-runner.mjs'

// Local protocol doubles. No SDK credentials, cloud requests or CLI accounts.
test('Codex and Claude subprocess protocols separate key, ephemeral cwd and stdin',async t=>{
  const {entry,sha256,workspace}=await mockEngine(t)
  for(const kind of ['codex','claude']){
    const res=await executeEngine({entry,sha256,kind,model:'sample'},workspace,'[task]','test-only',new AbortController().signal)
    assert.equal(res,kind)
  }
})
