// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {mkdtempSync,mkdirSync,writeFileSync,linkSync,rmSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {standingFiles,standingContext} from '../src/expert-standing.mjs'

function setup(t){
  const root=mkdtempSync(join(tmpdir(),'opencot-standing-'))
  t.after(()=>rmSync(root,{force:true,recursive:true}))
  const base=join(root,'.opencot','memory')
  const own=join(root,'.opencot','agents','ceramics','memory')
  for(const path of [base,own])mkdirSync(path,{recursive:true})
  return {root,base,own,files:()=>standingFiles(root,'ceramics')}
}

test('owner standing memory selects each file independently and keeps the same UTF-8 ceilings',t=>{
  const {root,base,own,files}=setup(t)
  assert.equal(standingContext(files()),'')
  writeFileSync(join(base,'identity.md'),'hidden workspace identity')
  writeFileSync(join(own,'identity.md'),'ceramics expert')
  writeFileSync(join(own,'state.md'),'  \n')
  writeFileSync(join(base,'state.md'),'kiln A')
  writeFileSync(join(base,'references.md'),'z'.repeat(4095)+'陶瓷')
  writeFileSync(join(own,'experience.md'),'unrelated file')
  const list=files()
  assert.deepEqual(list.map(f=>f.layer),['expert','workspace','workspace'])
  assert.equal(list[2].body,'z'.repeat(4095))
  const text=standingContext(list)
  assert.match(text,/ceramics expert/)
  assert.match(text,/kiln A/)
  assert.doesNotMatch(text,/hidden workspace|unrelated|�/)
  assert.deepEqual(standingFiles(root,'..'),[])
  writeFileSync(join(own,'state.md'),'kiln B')
  assert.notEqual(files()[1].ref,list[1].ref)
})
test('unreadable or linked overrides block fallback, including external hard links',t=>{
  const {root,base,own,files}=setup(t)
  for(const name of ['identity','state','references'])writeFileSync(join(base,name+'.md'),'must not appear')
  writeFileSync(join(own,'identity.md'),Buffer.from([0xff,0x01]))
  mkdirSync(join(own,'state.md'))
  writeFileSync(join(root,'other'),'external')
  linkSync(join(root,'other'),join(own,'references.md'))
  assert.deepEqual(files(),[])
})
