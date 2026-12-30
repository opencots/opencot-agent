// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {execFileSync} from 'node:child_process'
import {join} from 'node:path'
import {tmpdir} from 'node:os'
import {mkdtempSync,realpathSync,writeFileSync,readFileSync,rmSync,unlinkSync,utimesSync} from 'node:fs'
import {readSource,propose} from '../src/project-change-files.mjs'
import {verifyPublishedGit} from '../src/project-change-proof.mjs'
import {gitBaseline,inspectGit,checkoutCandidate,publishCandidate,releaseCandidate} from '../src/git-candidates.mjs'

test('Git cleanup preserves unknown files and resumes interrupted writes from staged inode receipts',{timeout:100000},async t=>{
  const tmp=realpathSync.native(tmpdir())
  const root=mkdtempSync(join(tmp,'oc-test-recovery-'))
  t.after(()=>rmSync(root,{recursive:true,force:true,maxRetries:3}))
  const git=(...args)=>execFileSync('git',['-c','core.hooksPath='+join(root,'no-hooks'),'-c','core.autocrlf=false',...args],
    {cwd:root,encoding:'utf8',windowsHide:true,env:{...process.env,GIT_CONFIG_GLOBAL:process.platform==='win32'?'NUL':'/dev/null',GIT_CONFIG_NOSYSTEM:'1'}})
  const file='index.js'
  writeFileSync(join(root,file),'module.exports=1\n')
  git('init','--quiet')
  git('add','--',file)
  git('-c','user.name=Fixture','-c','user.email=fixture@example.invalid','commit','-qm','fixture')
  const staleIndex=readFileSync(join(root,'.git','index'))
  const earlier=new Date(Date.now()-120000)
  utimesSync(join(root,file),earlier,earlier)
  const before=readSource(root,file,true)
  const base=await inspectGit(root,file,before)
  assert.deepEqual(readFileSync(join(root,'.git','index')),staleIndex,'a read-only preview must not refresh index metadata')
  const {file:omitted,...legacy}=base
  const record={git:legacy,files:[{file,base:before.digest,candidate:'new'}],base:before.digest,candidate:'new'}
  assert.doesNotThrow(()=>verifyPublishedGit(root,record))
  assert.equal(record.git.file,undefined)
  assert.throws(()=>gitBaseline(root,file,before,legacy))
  assert.throws(()=>verifyPublishedGit(root,{...record,git:{...base,file:'wrong.js'}}))
  assert.throws(()=>verifyPublishedGit(root,{...record,git:{...legacy,stamp:'changed'}}))
  assert.throws(()=>verifyPublishedGit(root,{...record,base:'different'}))
  assert.throws(()=>verifyPublishedGit(root,{...record,files:[...record.files,...record.files]}))
  const proposal=propose(before.text,'module.exports=2')
  for(const phase of ['publish','reset','extra']){
    const row={id:randomUUID(),file,git:base}
    const source=await checkoutCandidate(root,row,before)
    if(phase==='publish'){
      assert.throws(()=>publishCandidate(root,row,source,proposal,()=>{throw Error('interruption')}),/interruption/)
      assert.ok(row.publication)
    }else{
      publishCandidate(root,row,source,proposal)
      if(phase==='reset'){
        const clean=await releaseCandidate(root,row,()=>{},reset=>{row.reset=reset;throw Error('interruption')})
        assert.equal(clean,false)
        assert.ok(row.reset)
      }else{
        const extra=join(tmp,'opencot-candidate-'+row.id,'keep-me.txt')
        writeFileSync(extra,'owner-created content')
        assert.equal(await releaseCandidate(root,row),false)
        assert.equal(readFileSync(extra,'utf8'),'owner-created content')
        unlinkSync(extra)
      }
    }
    assert.equal(await releaseCandidate(root,row),true,phase)
    assert.equal(await releaseCandidate(root,row),true,'idempotent cleanup')
    assert.equal(git('worktree','list','--porcelain').split('worktree ').length-1,1)
    assert.equal(readSource(root,file).digest,before.digest)
  }
})
