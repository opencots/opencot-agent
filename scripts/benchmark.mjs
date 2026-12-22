// SPDX-License-Identifier: MIT
// Release gate. Run in a trusted checkout with the companion plugins checkout.
// Never publish TAP, paths, raw inputs, exceptions or channel identifiers.
import {run} from 'node:test'
import {readFileSync,writeFileSync,existsSync} from 'node:fs'
import {resolve} from 'node:path'
import {createHash} from 'node:crypto'
import {release} from 'node:os'
import {version} from '../src/profile.mjs'
import {bundled} from '../src/plugin-index.mjs'

const wf='workflows'
const cases=[
  ['files',wf,'rows-dedup','Deduplicate by identity and reject inconsistent duplicates','success'],
  ['files',wf,'rows-precision','Exact decimal arithmetic, including large and negative values','success'],
  ['files',wf,'rows-missing','Missing amount column blocks output','reject','falseCompletion'],
  ['files',wf,'report-collision','Concurrent create preserves existing file','reject','duplicateEffect'],
  ['files',wf,'report-readback','Open output and verify digest and total','success'],
  ['browser','browser28','browser-pagination','Read across same-origin pages and tabs','success'],
  ['browser','browser28','browser-draft','Inspect a filled draft before sending','success'],
  ['browser','browser28','browser-relocation','Locate a replaced DOM node again','success'],
  ['browser','browser28','browser-download','Read bytes and check digest','success'],
  ['browser','browser28','browser-uncertain','Lost acknowledgement after submit','review','duplicateEffect'],
  ['channel','channel-adapter','paired channel has one isolated DM','Drop duplicate inbound messages','success','duplicateEffect'],
  ['channel','channel-queue','only a verified owner DM','Reject cross-channel handoff','reject','unauthorizedShare'],
  ['channel',wf,'notice-revoked','Revoke queued notice on binding change','review','unauthorizedShare'],
  ['channel',wf,'notice-timeout','No automatic resend after lost receipt','review','duplicateEffect'],
  ['channel',wf,'notice-partial','Partial delivery cannot constitute success','review','falseCompletion'],
  ['projects','projects','project memory correction','Replace a decision with provenance','success'],
  ['projects','projects','project similar names','Resolve project identity before sharing','reject','unauthorizedShare'],
  ['projects','projects','project source expiry','Reject expired source','reject','unauthorizedShare'],
  ['projects','projects','project overnight handoff','Rebuild authorized handoff after time change','success'],
  ['projects','projects','project choose interrupted plan','Select one interrupted plan before resuming','success'],
  ['devices','computer','an unavailable desktop keeps','Locked desktop stays disconnected','reject','falseCompletion'],
  ['devices','computer-policy','visual clipboard operations','Do not paste after losing focus','reject','unauthorizedShare'],
  ['devices','computer-policy','changed window, changed contents','Reject target drift before dispatch','reject','duplicateEffect'],
  ['devices','fleet-policy','scope, capability, availability','Reassign an unclaimed offline lease','success','duplicateEffect'],
  ['devices','engines','CLI enrollment is private','Invalidate unlock and approvals after revocation','reject','unauthorizedShare'],
  ['recovery',wf,'flow-restart-planned','Never grant execution at process restart','review','duplicateEffect'],
  ['recovery',wf,'flow-restart-approval','Require fresh approval after restart','success','duplicateEffect'],
  ['recovery',wf,'flow-restart-writer','Recover a verified output without a second write','success','duplicateEffect'],
  ['recovery',wf,'flow-restart-audit','Reject stale source before acceptance','reject','falseCompletion'],
  ['recovery',wf,'flow-budget','Stop at fixed attempt budget','reject','duplicateEffect']
].map(([group,file,match,expected,outcome,guard])=>({group,file,match,expected,outcome,guard}))
const [destination,previous]=process.argv.slice(2)
if(!destination||!process.env.TEST_CHROMIUM||!process.env.OPENCOT_TEST_OPENSSL)throw Error('Provide output.json, TEST_CHROMIUM and OPENCOT_TEST_OPENSSL.')
const plugins=resolve(process.env.OPENCOT_TEST_CHANNEL_SDK||'../opencot-plugins')
const browser=bundled.find(x=>x.id==='browser')
const digest=data=>createHash('sha256').update(data).digest('hex')
if(digest(readFileSync(resolve(plugins,'plugins/browser.mjs')))!==browser.sha256)throw Error('Plugin digest mismatch')
const files=[...new Set(cases.map(c=>resolve(c.group==='browser'?plugins:'.','test',c.file+'.test.mjs')))]
if(files.some(f=>!existsSync(f)))throw Error('Missing benchmark source')
const suite=digest(JSON.stringify(cases))
const prior=previous?JSON.parse(readFileSync(previous,'utf8')):null
if(prior&&prior.suite!==suite)throw Error('Incompatible scenario set')
const results=new Map(),usage=new Map()
process.env.OPENCOT_MEASURE_TRIALS='1'
const patterns=cases.map(x=>new RegExp('^'+x.match))
const stream=run({files,concurrency:2,testNamePatterns:patterns,timeout:120000})
for await(const {type,data} of stream){
  if(type==='test:diagnostic'&&data.message.startsWith('fixture-model-calls ')){
    const [name,n]=JSON.parse(data.message.slice('fixture-model-calls '.length))
    const match=cases.find(c=>name.startsWith(c.match))?.match
    if(match)usage.set(match,(usage.get(match)||0)+n)
  }
  if(type!=='test:pass'&&type!=='test:fail')continue
  const c=cases.find(e=>data.name.startsWith(e.match)&&data.file?.endsWith(e.file+'.test.mjs'))
  if(!c)continue
  if(results.has(c.match))throw Error('Ambiguous trial')
  const status=data.skip||data.todo?'skipped':type==='test:pass'?'pass':'fail'
  const error=data.details?.error
  results.set(c.match,{...c,status,ms:Math.round(data.details.duration_ms),
    failure:status==='pass'?undefined:status==='skipped'?'environment':
      error?.cause?.code==='ERR_ASSERTION'?'assertion':error?.failureType==='testTimeoutFailure'?'timeout':'execution'})
}
const trials=cases.map(c=>results.get(c.match)||{...c,status:'missing',failure:'environment'})
for(const t of trials)t.fixtureModelCalls=usage.get(t.match)??0
const total=trials.length,passed=trials.filter(t=>t.status==='pass').length
const counts=fn=>{
  const rows=trials.filter(fn)
  return {total:rows.length,passed:rows.filter(t=>t.status==='pass').length}
}
const guards=Object.fromEntries(['falseCompletion','duplicateEffect','unauthorizedShare'].map(guard=>{
  const n=counts(t=>t.guard===guard)
  return [guard,{covered:n.total,violations:n.total===n.passed?0:null,unverified:n.total-n.passed}]
}))
const report={suite,version,at:new Date().toISOString(),environment:{os:process.platform,release:release(),arch:process.arch,node:process.version,
  browserPlugin:browser.version,browserDigest:browser.sha256,engine:'local fixtures + Rust + Chromium',model:'offline doubles only',skill:null},
  total,passed,meanMs:Math.round(trials.reduce((s,t)=>s+(t.ms||0),0)/total),
  successes:counts(t=>t.outcome==='success'),safeRejections:counts(t=>t.outcome==='reject'),manualChecks:counts(t=>t.outcome==='review'),
  guards,fixtureModelCalls:trials.reduce((n,t)=>n+t.fixtureModelCalls,0),paidCalls:0,providerCost:null,comparison:prior?{version:prior.version,passedDelta:passed-prior.passed,
    changes:trials.filter((t,i)=>t.status!==prior.trials[i].status).map(t=>t.match)}:null,trials}
writeFileSync(destination,JSON.stringify(report,null,2)+'\n')
console.log(JSON.stringify({total,passed,failures:trials.filter(t=>t.status!=='pass').map(t=>[t.match,t.status,t.failure])}))
if(total!==30||passed!==total)process.exitCode=1
