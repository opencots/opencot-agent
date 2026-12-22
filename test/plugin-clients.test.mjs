// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import test from 'node:test'
import {join,dirname} from 'node:path'
import {writeFileSync,realpathSync} from 'node:fs'
import {setTimeout as pause} from 'node:timers/promises'
import {gunzipSync} from 'node:zlib'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {sha} from '../src/plugin-bundle.mjs'
import {courier} from '../src/plugin-clients-builtin.mjs'

test('managed clients require separate exact-byte approval, pair privately, revoke and recover after failed upgrades',{timeout:90000},async t=>{
  const x=await sandbox(t)
  await x.run([...x.init,'--auth','none'])
  await x.run(['start'])
  const id='courier'
  const call=(op,o={})=>request(x.home,'plugin',{action:'external-'+op,id,options:{confirm:true,...o}})
  const {author,review}=await call('review',{ref:'builtin:courier'})
  await call('install',{author,review})
  const approve=p=>call('client-install',{review:p.review,sha256:p.digest})
  const target=({revision,digest})=>({revision,sha256:digest})
  const p=await call('client-review')
  assert.equal(p.digest,courier.digest)
  await assert.rejects(call('client-install',{review:p.review,sha256:'a'.repeat(64)}))
  await assert.rejects(approve(p))
  const i=await approve(await call('client-review'))
  assert.equal(i.status,'stopped')
  await assert.rejects(call('client-start',target(i)))
  const cfg={revision:i.revision,owner:'private-owner',conversation:'private-chat',settings:{test:'sensitive-value'}}
  const c=await x.run(['plugin','client-configure',id,'--confirm'],{input:JSON.stringify(cfg)})
  await assert.rejects(call('bind',{owner:'person',conversation:'chat'}))
  await assert.rejects(call('client-start',target(i)))
  const live=await call('client-start',target(c))
  assert.equal(live.status,'running')
  const health=await call('client-health')
  assert.ok(health.runtime.pid)
  assert.ok(Object.values(health.dependencies).every(Boolean))
  assert.doesNotMatch(JSON.stringify(health),/private-owner|private-chat|sensitive-value|endpoint|token/)
  assert.equal(x.calls.length,0)
  const answer=await call('client-demo',{revision:live.revision,text:'hello managed client'})
  assert.match(answer.reply,/本地回答/)
  assert.equal(x.calls.length,1)
  const stopped=await call('client-stop',target(live))
  assert.ok(stopped.configured&&stopped.validated)
  assert.equal((await call('client-health')).dependencies.pairing,false)
  const stage=async(code,version)=>{
    const file=join(dirname(x.home),'review.mjs')
    writeFileSync(file,code)
    const entry=realpathSync.native(file)
    await assert.rejects(call('client-import',{entry,version,sha256:'0'.repeat(64)}))
    const reviewed=await call('client-import',{entry,version,sha256:sha(code)})
    writeFileSync(file,'process.exit(11)')
    return approve(reviewed)
  }
  const bad=await stage('process.exit(8)','1.1.0')
  assert.equal(bad.status,'stopped')
  await assert.rejects(call('client-start',target(bad)))
  await assert.rejects(call('client-launch',target(bad)))
  const back=await call('client-health')
  assert.equal(back.failed.digest,bad.digest)
  assert.equal(back.digest,courier.digest)
  assert.equal(back.history[0].event,'auto-rollback')
  assert.ok(back.configured&&!back.dependencies.pairing)
  const source=gunzipSync(Buffer.from(courier.data,'base64')).toString()
  const good=await stage(source+'\n// test','1.2.0')
  const local=await call('client-launch',target(good))
  assert.equal(local.status,'running')
  await call('disable')
  const disabled=await call('client-health')
  assert.equal(disabled.status,'stopped')
  const old=await call('client-rollback',{revision:disabled.revision,sha256:courier.digest})
  // Simulate a process exiting after its authenticated ready handshake.
  const unstable=await stage(source+'\nsetTimeout(()=>process.exit(1),1200)','1.3.0')
  await call('client-launch',target(unstable))
  let crashed
  for(let n=0;n<60;n++){
    await pause(100)
    crashed=await call('client-health')
    if(crashed.status==='failed')break
  }
  assert.equal(crashed.status,'failed')
  assert.ok(crashed.configured&&!crashed.dependencies.pairing)
  assert.equal(crashed.previous.digest,old.digest)
  await assert.rejects(call('client-rollback',{revision:unstable.revision,sha256:courier.digest}))
  const previous=await call('client-rollback',{revision:crashed.revision,sha256:courier.digest})
  await call('client-start',target(previous))
  await x.run(['stop'])
  await x.run(['start'])
  const dormant=await call('client-health')
  assert.ok(dormant.configured&&!dormant.dependencies.pairing)
  assert.equal(dormant.status,'stopped')
  await call('unbind')
  const clear=await call('client-health')
  assert.equal(clear.configured,false)
  await call('client-remove',target(clear))
  assert.equal((await call('client-health')).installed,false)
  await approve(await call('client-review'))
  await call('uninstall')
  await assert.rejects(call('client-health'))
  const next=await call('review',{ref:'builtin:courier'})
  assert.ok(!(await call('install',{author,review:next.review})).client.installed)
})
