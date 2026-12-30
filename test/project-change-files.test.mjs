// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import test from 'node:test'
import {createHash} from 'node:crypto'
import fs from 'node:fs'
import {syncBuiltinESMExports} from 'node:module'
import {tmpdir} from 'node:os'
import {basename,dirname,join} from 'node:path'
import {readSource,propose,replaceSource} from '../src/project-change-files.mjs'

const sha=value=>createHash('sha256').update(value).digest('hex')
function fixture(t,text='old\n'){
  const base=fs.realpathSync.native(tmpdir())
  const dir=fs.mkdtempSync(join(base,'oc-review-files-'))
  t.after(()=>{
    assert.equal(dirname(dir),base)
    assert.match(basename(dir),/^oc-review-files-\w+$/)
    assert.equal(fs.realpathSync.native(dir),dir)
    fs.rmSync(dir,{recursive:true,force:true,maxRetries:3,retryDelay:100})
  })
  const root=join(dir,'project'),file='模块/demo.js'
  fs.mkdirSync(join(root,'模块'),{recursive:true})
  const path=join(root,file)
  fs.writeFileSync(path,text,{mode:0o750})
  return {dir,root,file,path,read:()=>readSource(root,file),commit:(...args)=>replaceSource(root,file,...args)}
}

test('approval and rollback replace exactly the reviewed bytes including UTF-8 BOM, CRLF and final newline',t=>{
  const text='\uFEFFfunction total(q, cents) {\r\n  return q + cents\r\n}\r\n'
  const f=fixture(t,text)
  const mode=fs.statSync(f.path).mode
  const old=f.read()
  assert.deepEqual(old,{text,digest:sha(text)})
  const change=propose(old.text,'function total(q, cents) {\n  return q * cents\n}')
  assert.equal(change.text,text.replace('+','*'))
  assert.equal(change.digest,sha(change.text))
  assert.match(change.diff,/^-  return q \+ cents\n\+  return q \* cents$/m)
  assert.doesNotMatch(change.diff,/\r|\uFEFF/)
  assert.deepEqual(f.read(),old)
  assert.deepEqual(f.commit(old.digest,change.text),{digest:change.digest})
  assert.equal(fs.readFileSync(f.path,'utf8'),change.text)
  assert.equal(fs.statSync(f.path).mode,mode)
  assert.throws(()=>f.commit(old.digest,change.text))
  assert.deepEqual(f.commit(change.digest,old.text),{digest:old.digest})
  assert.deepEqual(fs.readFileSync(f.path),Buffer.from(text))
  assert.deepEqual(fs.readdirSync(dirname(f.path)),['demo.js'])
})

test('diff retains three lines of context and correct offsets for disjoint additions and deletions',()=>{
  const src='A\nB\nC\nD\nE\nF\nG\nH\nI\nJ\nK\nL\n'
  const diff=propose(src,'A\n+\nB\nC\nD\nE\nF\nG\nH\nI\nJ\nK\n').diff
  assert.equal(diff,'--- a/source\n+++ b/source\n@@ -1,4 +1,5 @@\n A\n++\n B\n C\n D\n@@ -9,4 +10,3 @@\n I\n J\n K\n-L\n')
  const change=propose('x','\uFEFFy\n')
  assert.equal(change.text,'y')
  assert.match(change.diff,/-x\n\\ No newline at end of file\n\+y\n\\ No newline at end of file\n$/)
  assert.throws(()=>propose('a\r\nb\r\n','\uFEFFa\nb'))
  assert.throws(()=>propose('abc','abc\n'))
})

test('size limits apply to UTF-8 bytes after conversion and complete diff, without truncation',t=>{
  const f=fixture(t,'x'.repeat(32768))
  assert.equal(f.read().text.length,32768)
  assert.throws(()=>propose('x','中'.repeat(10923)))
  assert.throws(()=>propose('a\r\n','b'.repeat(32767)))
  assert.throws(()=>propose('A'.repeat(26000),'B'.repeat(26000)),/48 KiB/)
  const change=propose('x\n'.repeat(14000),'x\n'.repeat(13999)+'z\n')
  assert.ok(change.diff.length<180)
  assert.match(change.diff,/^-x\n\+z$/m)
  fs.appendFileSync(f.path,'x')
  assert.throws(f.read)
})

test('sensitive paths, path escapes, hard links and linked directories are not valid review targets',t=>{
  const f=fixture(t)
  for(const name of ['../other.js','/root.js','C:\\file.js','src\\..\\app.js','app:ads.js',
    'node_modules/lib.js','.secret.js','.git/hooks/demo.py','settings.json','secrets.js','tokens.js',
    'api-key.ts','auth.js','id_ed25519.txt','private-key.txt','credential.md','x\u202E.js','x\u200B.js','nul.js']){
    assert.throws(()=>readSource(f.root,name))
    assert.throws(()=>replaceSource(f.root,name,sha('old\n'),'no\n'))
  }
  const secret=join(f.root,'auth.js')
  fs.writeFileSync(secret,'secret value')
  assert.throws(()=>readSource(f.root,'auth.js'))
  const outside=join(f.dir,'other')
  fs.mkdirSync(outside)
  fs.writeFileSync(join(outside,'other.js'),'outside')
  fs.symlinkSync(outside,join(f.root,'link'),process.platform==='win32'?'junction':'dir')
  assert.throws(()=>readSource(f.root,'link/other.js'))
  assert.throws(()=>replaceSource(f.root,'link/other.js',sha('outside'),'no'))
  assert.equal(fs.readFileSync(join(outside,'other.js'),'utf8'),'outside')
  fs.linkSync(f.path,join(outside,'copy.js'))
  assert.throws(f.read)
  assert.throws(()=>f.commit(sha('old\n'),'no'))
})

test('malformed UTF-8, unsafe controls and suspected credentials fail on read, preview and write',t=>{
  const f=fixture(t)
  const safe=f.read()
  for(const text of ['',' \n','x\0y','x\ry','x\u202Ey','\uFEFFa\uFEFFb','x\u2066y','x\u000by','a\u2028b',
    'x\u200by','a\u0085b','x\u00ady','key: Bearer '+ 'a'.repeat(18),'-----BEGIN RSA PRIVATE KEY-----',
    'const apiKey = "fake_example"','client_secret: local','password = "sample"','const token = "example"',
    'secret: "demo"','aws_secret_access_key=example','https://user:example@host/','ghp_'+'A'.repeat(24)]){
    assert.throws(()=>propose(safe.text,text))
    assert.throws(()=>f.commit(safe.digest,text))
    assert.deepEqual(f.read(),safe)
    fs.writeFileSync(f.path,text)
    assert.throws(f.read)
    fs.writeFileSync(f.path,safe.text)
  }
  assert.throws(()=>propose('x','\ud800'))
  assert.throws(()=>propose('x\ny\r\n','z'))
  fs.writeFileSync(f.path,Buffer.from([0xc3,0x28]))
  assert.throws(f.read)
})

test('manual edits after preview and after publication survive stale approval and rollback',t=>{
  const f=fixture(t),old=f.read()
  const change=propose(old.text,'candidate')
  fs.writeFileSync(f.path,'manual')
  assert.throws(()=>f.commit(old.digest,change.text),/版本冲突/)
  assert.equal(f.read().text,'manual')
  f.commit(f.read().digest,change.text)
  fs.writeFileSync(f.path,'newer')
  assert.throws(()=>f.commit(change.digest,old.text),/版本冲突/)
  assert.equal(f.read().text,'newer')
})

function intercept(t,method,callback,execute){
  const fn=fs[method]
  const mock=t.mock.method(fs,method,(...args)=>callback(fn,...args))
  syncBuiltinESMExports()
  try{execute()}finally{mock.mock.restore();syncBuiltinESMExports()}
}

test('final preflight detects a concurrent edit, competing commits and stage substitution',t=>{
  const f=fixture(t),old=f.read()
  let conflict=false
  intercept(t,'fsyncSync',(fn,fd)=>{
    fn(fd)
    assert.throws(()=>f.commit(old.digest,'racing\n'),/版本冲突/)
    conflict=true
    fs.writeFileSync(f.path,'manual\n')
  },()=>assert.throws(()=>f.commit(old.digest,'update\n'),/版本冲突/))
  assert.equal(conflict,true)
  assert.equal(f.read().text,'manual\n')
  assert.deepEqual(fs.readdirSync(dirname(f.path)),['demo.js'])
  const before=f.read()
  intercept(t,'fsyncSync',(fn,fd)=>{
    fn(fd)
    const stage=fs.readdirSync(dirname(f.path)).find(s=>s.endsWith('.tmp'))
    fs.writeFileSync(join(dirname(f.path),stage),'substituted')
  },()=>assert.throws(()=>f.commit(before.digest,'update\n'),/版本冲突/))
  assert.deepEqual(f.read(),before)
  assert.deepEqual(fs.readdirSync(dirname(f.path)),['demo.js'])
})

test('a refused atomic rename leaves the original untouched without a partial file',t=>{
  const f=fixture(t),old=f.read()
  intercept(t,'renameSync',()=>{throw Object.assign(Error('denied'),{code:'EACCES'})},
    ()=>assert.throws(()=>f.commit(old.digest,'new'),/版本冲突/))
  assert.deepEqual(f.read(),old)
  assert.deepEqual(fs.readdirSync(dirname(f.path)),['demo.js'])
})
