// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import {test} from 'node:test'
import {createHash,randomUUID} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {mkdtempSync,readFileSync,writeFileSync,rmSync,realpathSync} from 'node:fs'
import {join} from 'node:path'
import {tmpdir} from 'node:os'
import {buildProposal,ProjectChanges} from '../src/project-changes.mjs'
import {readSource,stageSource} from '../src/project-change-files.mjs'

test('proposal edits are bounded, unambiguous and relative only to the original',()=>{
  const make=(...edits)=>buildProposal('a b c c\r\n',JSON.stringify({edits:edits.map(([before,after])=>({before,after}))}))
  assert.equal(make(['a','b'],['b','a']).text,'b a c c\r\n')
  assert.throws(()=>make(['a b','x'],['b','y']))
  assert.throws(()=>make(['c','d']))
  assert.throws(()=>make(['','z']))
  assert.throws(()=>make(['a','\u202e']))
  assert.throws(()=>make(['a','password="xyz123"']))
  assert.throws(()=>buildProposal('a','{"edits":[{"before":"a","after":"x","file":"other"}]}'))
  assert.throws(()=>buildProposal('a','{"edits":[{"before":"a","after":"x"}],"command":"true"}'))
})

test('restart expires previews, does not replay work, and rolls back only the published version in the bound project',t=>{
  const dir=realpathSync.native(mkdtempSync(join(tmpdir(),'oc-change-')))
  const db=new DatabaseSync(':memory:')
  t.after(()=>{db.close();rmSync(dir,{recursive:true,force:true})})
  const profile='demo',uid=randomUUID(),directory={project:randomUUID()}
  const key=createHash('sha256').update(JSON.stringify([dir,uid,directory])).digest('hex')
  const tasks={workbench:{scope:()=>({uid,directory}),ownership:{validateThread(){}},touch(){}},ownerWork:{currentRoot:()=>dir}}
  const runtime=()=>new ProjectChanges({tasks,profile,db})
  runtime()
  const add=(state,actual,wanted,root=key,legacy=false)=>{
    const id=randomUUID(),file=id+'.js',path=join(dir,file)
    writeFileSync(path,'original')
    const base=readSource(dir,file).digest
    const stage=stageSource(dir,file,base,'approved')
    stage.commit()
    if(!legacy)db.prepare('INSERT INTO project_change_single VALUES(?,?,?)').run(profile,id,JSON.stringify(stage.receipt))
    const candidate=readSource(dir,file).digest
    if(actual!=='approved')writeFileSync(path,actual)
    db.prepare('INSERT INTO project_changes(profile,id,session,state,file,original,base,candidate,root_key) VALUES(?,?,?,?,?,?,?,?,?)')
      .run(profile,id,'project',state,file,['applying','verifying','rolling-back'].includes(state)?'original':null,base,candidate,root)
    return ()=>{
      const row=db.prepare('SELECT * FROM project_changes WHERE id=?').get(id)
      assert.equal(row.state,wanted)
      assert.equal(row.original,wanted==='rollback-conflict'?'original':null)
      assert.equal(readFileSync(path,'utf8'),wanted==='rolled-back'?'original':actual)
    }
  }
  const checks=[add('pending','original','expired'),add('external','original','unknown'),
    add('applying','original','rolled-back'),add('verifying','approved','rolled-back'),
    add('verifying','approved','rollback-conflict',key,true),
    add('rolling-back','another editor','rollback-conflict'),add('verifying','approved','rollback-conflict','different workspace')]
  runtime().recover()
  runtime().recover()
  for(const check of checks)check()
})
