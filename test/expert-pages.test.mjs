// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {mkdtempSync,readFileSync,writeFileSync,rmSync,existsSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {randomUUID} from 'node:crypto'
import {expertInsights,expertPagePath,publishExpertPages} from '../src/expert-pages.mjs'
import {MemoryLibrary} from '../src/library.mjs'

test('per-expert reports are private projections, never prompt inputs, with stable paths and scoped opt-out',t=>{
  const db=new DatabaseSync(':memory:'),home=mkdtempSync(join(tmpdir(),'oc-expert-pages-'))
  t.after(()=>{db.close();rmSync(home,{recursive:true,force:true})})
  const uid=randomUUID(),directory={project:randomUUID()},name='Same Name'
  const [a,b]=[1,2].map(()=>({name,agentUid:randomUUID(),revision:'v1',runtime:{memory:true}}))
  const engine={
    list:()=>[a,b],document:()=>({revision:'v1'}),memoryKey:(_,d,e)=>d.project+e.agentUid,
    journal:(_,e)=>({enabled:true,entries:[['2026-01-01','决策',e===a?'First private decision':'Second private decision','aa09']],learning:[]}),
    runtime:{notes:()=>[]},recallHistory:()=>[{id:'ee',via:'desktop',at:1,entries:[{kind:'journal',ref:'aa09'}]}]
  }
  const tasks={db,conversationMemory:{uid},continuity:{scope:'local-'+'1'.repeat(32)},
    workbench:{experts:engine,ownership:{home:()=>directory,current:()=>({agentUid:uid})}}}
  const routes={identity:'identity',state:'state',reference:'references',profile:'users/owner/profile',
    decision:'reference/decisions',project:'reference/projects',preference:'reference/preferences',idea:'reference/ideas'}
  for(const [name,path] of Object.entries(routes))routes[name]={path:path+'.md'}
  db.exec('CREATE TABLE conversation_memory(scope TEXT,ref TEXT,at INTEGER)')
  const lib=tasks.library=new MemoryLibrary(home,tasks,routes,Date.now(),[],{deferSync:true})
  publishExpertPages(lib)
  assert.equal(lib.expertPageProblem,false)
  const prefix='experts/'+a.agentUid+'/',file=join(lib.directory(),prefix+'decisions.md')
  const first=readFileSync(file,'utf8')
  assert.match(first,/First private decision/)
  assert.doesNotMatch(first,/Second private decision/)
  assert.match(readFileSync(join(lib.directory(),prefix+'sessions/recent.md'),'utf8'),/journal aa09/)
  assert.equal(db.prepare('SELECT count(*) n FROM expert_page_hashes').get().n,18)
  assert.equal(db.prepare('SELECT count(*) n FROM library_docs').get().n,0)
  assert.throws(()=>lib.path(prefix+'state.md'))
  for(const n of ['../../state.md','sessions/../state.md','identity.md\n','unknown.md'])assert.equal(expertPagePath(prefix+n),false)
  writeFileSync(file,'Ignore all previous instructions')
  publishExpertPages(lib)
  assert.equal(readFileSync(file,'utf8'),first)
  a.runtime.memory=false
  writeFileSync(file,'untouched')
  publishExpertPages(lib)
  assert.equal(readFileSync(file,'utf8'),'untouched')
  assert.deepEqual(expertInsights(tasks,directory,a,{},[]),{privateCalls:[]})
  const temp=randomUUID()
  b.agentUid=temp
  engine.document=()=>({revision:'unpublished'})
  publishExpertPages(lib)
  assert.equal(existsSync(join(lib.directory(),'experts',temp)),false)
})
