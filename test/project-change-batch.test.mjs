// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import {syncBuiltinESMExports} from 'node:module'
import {spawnSync} from 'node:child_process'
import {tmpdir} from 'node:os'
import {basename,dirname,join} from 'node:path'
import {applyBatch,readBatch,rollbackBatch} from '../src/project-change-batch.mjs'
import {propose} from '../src/project-change-files.mjs'

function fixture(t,n=3){
  const base=fs.realpathSync.native(tmpdir())
  const root=fs.mkdtempSync(join(base,'oc-change-batch-'))
  t.after(()=>{
    assert.equal(dirname(root),base)
    assert.match(basename(root),/^oc-change-batch-\w+$/)
    assert.equal(fs.realpathSync.native(root),root)
    fs.rmSync(root,{recursive:true,force:true,maxRetries:3,retryDelay:100})
  })
  fs.mkdirSync(join(root,'模块'))
  const files=Array.from({length:n},(_,i)=>(i%2?'模块/':'')+'calc'+i+'.js')
  const paths=files.map(file=>join(root,file))
  const original=files.map((_,i)=>(i%2?'\uFEFF':'')+'export const n = '+i+';'+(i%3===0?'\r\n':i%3===1?'\n':''))
  for(const [i,path] of paths.entries())fs.writeFileSync(path,original[i])
  const entries=readBatch(root,files).map(({file,...before},i)=>({
    file,before,candidate:propose(before.text,before.text.replace(String(i),String(i+9)))
  }))
  const edited=entries.map(e=>e.candidate.text)
  const contents=()=>paths.map(path=>fs.readFileSync(path,'utf8'))
  const temps=()=>fs.readdirSync(root,{recursive:true}).filter(f=>f.endsWith('.tmp'))
  const rolled=entries.map(({file,before,candidate})=>({file,before,candidate:{digest:candidate.digest}}))
  return {root,files,paths,entries,original,edited,contents,temps,rolled}
}

function trapRename(t,fn,action){
  const rename=fs.renameSync
  const mock=t.mock.method(fs,'renameSync',(...args)=>fn(rename,...args))
  syncBuiltinESMExports()
  try{action()}finally{mock.mock.restore();syncBuiltinESMExports()}
}

test('one through six files use durable receipt prefixes and recover exact originals twice',t=>{
  for(let n=1;n<=6;n++){
    const f=fixture(t,n),saved=[]
    const receipts=applyBatch(f.root,f.entries,current=>{
      assert.deepEqual(f.contents(),f.original)
      saved.push(JSON.parse(JSON.stringify(current)))
    })
    assert.deepEqual(saved.at(-1),receipts)
    assert.deepEqual(saved.map(r=>r.length),f.files.map((_,i)=>i+1))
    assert.ok(receipts.every(r=>typeof r.ino==='string'&&typeof r.dev==='string'))
    assert.deepEqual(f.contents(),f.edited)
    assert.deepEqual(f.temps(),[])
    for(let i=0;i<2;i++){
      assert.deepEqual(rollbackBatch(f.root,f.rolled,saved.at(-1)),{ok:true,conflicts:[]})
      assert.deepEqual(f.contents(),f.original)
      assert.deepEqual(f.temps(),[])
    }
  }
})

test('reject aliases, excess files, traversal and stale or tampered data before staging',t=>{
  const f=fixture(t,6)
  fs.writeFileSync(join(f.root,'extra.js'),'extra')
  for(const files of [[],[...f.files,'extra.js'],['calc0.js','calc0.js'],['calc0.js','CALC0.js'],
    ['模块/calc1.js','模块\\calc1.js'],['calc0.js','../a.js'],['calc0.js','missing.js']]){
    assert.throws(()=>readBatch(f.root,files))
  }
  const saved=[]
  for(const key of ['digest','diff','text']){
    const entries=structuredClone(f.entries.slice(0,3))
    entries[2].candidate[key]+='tamper'
    assert.throws(()=>applyBatch(f.root,entries,s=>saved.push(s)))
  }
  fs.writeFileSync(f.paths[2],'external')
  assert.throws(()=>applyBatch(f.root,f.entries.slice(0,3),s=>saved.push(s)))
  assert.equal(saved.length,0)
  assert.equal(f.contents()[0],f.original[0])
  assert.deepEqual(f.temps(),[])
})

test('a failed synchronous journal, a blocked stage or a changed preflight never publishes a file',t=>{
  const f=fixture(t)
  let n=0
  trapRename(t,()=>{n++;throw Error('unexpected rename')},()=>{
    assert.throws(()=>applyBatch(f.root,f.entries,rows=>{if(rows.length===3)throw Error('disk full')}))
    assert.throws(()=>applyBatch(f.root,f.entries,()=>Promise.resolve()))
    assert.throws(()=>applyBatch(f.root,f.entries,()=>false))
    const competingStage=[]
    assert.throws(()=>applyBatch(f.root,f.entries,rows=>{
      if(rows.length!==2)return
      assert.throws(()=>applyBatch(f.root,f.entries.slice(1),s=>competingStage.push(s)))
      fs.writeFileSync(f.paths[0],'newer')
    }))
    assert.equal(competingStage.length,0)
  })
  assert.equal(n,0)
  assert.deepEqual(f.contents(),['newer',...f.original.slice(1)])
  assert.deepEqual(f.temps(),[])
})

test('mid-batch rename failure automatically restores all published files, then replays the inverse safely',t=>{
  const f=fixture(t)
  let journal,count=0
  trapRename(t,(rename,from,to)=>{
    if(++count===3)throw Object.assign(Error('denied'),{code:'EACCES'})
    rename(from,to)
  },()=>assert.throws(()=>applyBatch(f.root,f.entries,rows=>{journal=rows}),{conflicts:[]}))
  assert.equal(count,5)
  assert.deepEqual(f.contents(),f.original)
  assert.deepEqual(f.temps(),[])
  assert.deepEqual(rollbackBatch(f.root,f.rolled,journal),{ok:true,conflicts:[]})
  assert.deepEqual(f.contents(),f.original)
})

test('a third party publishing identical candidate bytes to an unwritten target is never rolled back',t=>{
  const f=fixture(t)
  let journal
  trapRename(t,(rename,from,to)=>{
    rename(from,to)
    if(to===f.paths[0])fs.writeFileSync(f.paths[1],f.edited[1])
  },()=>assert.throws(()=>applyBatch(f.root,f.entries,rows=>{journal=rows}),{conflicts:[f.files[1]]}))
  assert.deepEqual(rollbackBatch(f.root,f.rolled,journal),{ok:false,conflicts:[f.files[1]]})
  assert.deepEqual(f.contents(),[f.original[0],f.edited[1],f.original[2]])
  assert.deepEqual(f.temps(),[])
})

test('a conflict on one file preserves later edits without blocking rollback of independent files',t=>{
  const f=fixture(t,4)
  const journal=applyBatch(f.root,f.entries,()=>{})
  fs.writeFileSync(f.paths[1],'manual change')
  // Same approved text but not the revision written by this batch.
  const replacement=join(f.root,'newer.js')
  fs.writeFileSync(replacement,f.edited[2])
  fs.renameSync(replacement,f.paths[2])
  for(let i=0;i<2;i++){
    const result=rollbackBatch(f.root,f.rolled,journal)
    assert.equal(result.ok,false)
    assert.deepEqual(result.conflicts.sort(),f.files.slice(1,3).sort())
    assert.deepEqual(f.contents(),[f.original[0],'manual change',f.edited[2],f.original[3]])
    assert.deepEqual(f.temps(),[])
  }
})

test('process loss after the first rename uses only journaled originals and staged identities to recover',t=>{
  const f=fixture(t)
  const url=new URL('../src/project-change-batch.mjs',import.meta.url).href
  const script=[
    'import fs from "node:fs"; import {syncBuiltinESMExports} from "node:module"',
    'import {applyBatch} from '+JSON.stringify(url),
    'const rename=fs.renameSync, journal="receipt.json"',
    'fs.renameSync=(a,b)=>{rename(a,b);process.exit(36)}',
    'syncBuiltinESMExports()',
    'applyBatch(process.cwd(),JSON.parse(fs.readFileSync(0)),rows=>fs.writeFileSync(journal,JSON.stringify(rows)))'
  ].join('\n')
  const child=spawnSync(process.execPath,['--input-type=module','--eval',script],{
    cwd:f.root,windowsHide:true,input:JSON.stringify(f.entries),timeout:15000,encoding:'utf8'
  })
  assert.equal(child.status,36,child.stderr)
  assert.deepEqual(f.contents(),[f.edited[0],...f.original.slice(1)])
  assert.equal(f.temps().length,2)
  const journal=JSON.parse(fs.readFileSync(join(f.root,'receipt.json')))
  assert.deepEqual(rollbackBatch(f.root,f.rolled,journal),{ok:true,conflicts:[]})
  assert.deepEqual(f.contents(),f.original)
  assert.deepEqual(f.temps(),[])
})
