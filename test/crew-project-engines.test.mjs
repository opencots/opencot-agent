// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createHash} from 'node:crypto'
import {mkdtemp,realpath,rm,writeFile} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {DatabaseSync} from 'node:sqlite'
import {Engines,claudeGateway} from '../src/engines.mjs'

async function setup(t){
  const dir=await mkdtemp(join(tmpdir(),'oc-pin-'))
  const file=join(dir,'engine.exe'),content='fixture for pinning only'
  await writeFile(file,content,{mode:0o700})
  const db=new DatabaseSync(':memory:')
  const tasks={db,profile:'unit',config:{workspace:join(dir,'work')},current:()=>({service:false})}
  const e=new Engines(tasks)
  t.after(async()=>{e.close();db.close();await rm(dir,{recursive:true,force:true})})
  const cfg={entry:await realpath(file),model:'default',sha256:createHash('sha256').update(content).digest('hex')}
  const cmd=(action,opt={},id='worker')=>e.command(action,id,{confirm:true,...opt})
  return {tasks,e,cfg,cmd}
}

test('native login for proposals requires explicit local consent and a fresh unlock after restart',async t=>{
  const {tasks,e,cfg,cmd}=await setup(t)
  const auth='codex-project',permit={auth,sha256:cfg.sha256}
  const pin=()=>e.pinProject('worker')
  await cmd('register',{...cfg,kind:'codex',auth})
  await assert.rejects(cmd('unlock',permit))
  await cmd('enable')
  assert.throws(pin)
  for(const opt of [{},{...permit,sha256:'0'.repeat(64)},{...permit,confirm:false},{...permit,apiKey:'private'}])
    await assert.rejects(cmd('unlock',opt))
  tasks.current=()=>({service:true})
  await assert.rejects(cmd('unlock',permit))
  tasks.current=()=>({service:false})
  await cmd('unlock',permit)
  const ref=pin()
  assert.equal(ref.auth,auth)
  const [engine]=(await cmd('list')).engines
  assert(engine.ready&&engine.projectOnly&&!engine.reviewOnly)
  assert.throws(()=>e.pinReview('worker'))
  assert.throws(()=>e.pin('worker'))
  await assert.rejects(cmd('review',{input:'no ordinary tasks'}))
  await assert.rejects(e.invokeProject({...ref,model:'other'},'invalid'))
  tasks.current=()=>({service:true})
  assert.throws(pin)
  tasks.current=()=>({service:false})
  const restarted=new Engines(tasks)
  assert.throws(()=>restarted.pinProject('worker'))
  restarted.close()
  await cmd('disable')
  assert.throws(pin)
  await cmd('enable')
  assert.throws(pin)
  await cmd('unlock',permit)
  assert.notEqual(pin().grant,ref.grant)
  e.close()
  assert.throws(pin)
})

test('review-only registration cannot grant project execution',async t=>{
  const {e,cmd,cfg}=await setup(t)
  await cmd('register',{...cfg,kind:'codex',auth:'codex-login'})
  await cmd('enable')
  assert.equal(e.pinReview('worker').auth,'codex-login')
  assert.throws(()=>e.pinProject('worker'))
  await assert.rejects(cmd('unlock',{auth:'codex-project',sha256:cfg.sha256}))
})

test('Claude gateway must be canonical and confirmed again when unlocking',async t=>{
  const {e,cmd,cfg}=await setup(t)
  const baseUrl='http://127.0.0.1:37861'
  assert.equal(claudeGateway('https://example.org/v1/'),'https://example.org/v1')
  for(const x of ['file:///etc','http://example.com','http://localhost:9000','http://127.1:8000',
      'http://127.0.0.1','https://a:b@example.org','https://example.org/?key=test','https://example.org/#test',
      'https://example.org/../v1','https://example.org/%20','https://example.org/\n'])assert.throws(()=>claudeGateway(x))
  await assert.rejects(cmd('register',{...cfg,kind:'codex',baseUrl}))
  await cmd('register',{...cfg,kind:'claude',baseUrl})
  await cmd('enable')
  const apiKey='temporary-test-phrase'
  await assert.rejects(cmd('unlock',{apiKey}))
  await assert.rejects(cmd('unlock',{apiKey,baseUrl:'https://example.org'}))
  await cmd('unlock',{apiKey,baseUrl})
  const ref=e.pinProject('worker')
  assert.equal(ref.baseUrl,baseUrl)
  assert(!JSON.stringify(e.rows()).includes(apiKey))
  await cmd('unlock',{apiKey,baseUrl})
  assert.throws(()=>e.verify(ref))
})
