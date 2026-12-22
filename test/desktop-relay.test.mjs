// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DesktopRelay} from '../src/native-desktop.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'

test('interactive bridge hands off each action once and cannot redeliver on reconnect',async()=>{
  let ended=0
  const relay=new DesktopRelay(()=>ended++)
  const waiting=relay.poll(relay.id)
  await assert.rejects(relay.poll(relay.id))
  const work=relay.call('act',{state:'scope',key:'action-1'})
  const {packet}=await waiting
  assert.equal(packet.op,'act')
  assert.equal(packet.args.key,'action-1')
  await assert.rejects(relay.poll('unknown',{seq:packet.seq,ok:true,data:{status:'dispatched'}}))
  await assert.rejects(relay.poll(relay.id))
  const next=relay.poll(relay.id,{seq:packet.seq,ok:true,data:{status:'dispatched'}})
  assert.equal((await work).status,'dispatched')
  const lost=relay.call('act',{state:'other',key:'action-2'})
  assert.equal((await next).packet.args.key,'action-2')
  relay.close()
  await assert.rejects(lost,/断开/)
  await assert.rejects(relay.call('act'))
  await assert.rejects(relay.poll(relay.id))
  assert.equal(ended,1)
})

test('ordinary local agents do not accept a desktop relay or a remote native launch',async t=>{
  const {run,init,home}=await sandbox(t)
  await run(init);await run(['start'])
  await assert.rejects(request(home,'desktop',{action:'attach',options:{confirm:true}}))
  await assert.rejects(request(home,'computer',{remote:true,action:'launch',options:{confirm:true}}))
  await run(['computer','launch'],{fail:true})
  assert.equal((await run(['computer','list'])).connected,false)
})

test('isolated Windows Agent launches built-in helper without plugin, archive or network',{skip:process.platform!=='win32'||process.env.OPENCOT_DESKTOP_FIXTURE!=='1'},async t=>{
  const {run,init,calls}=await sandbox(t)
  await run(init);await run(['start'])
  const before=await run(['computer','list'])
  assert.ok(before.nativeAvailable&&!before.installed&&!before.enabled)
  const live=await run(['computer','launch','--confirm'])
  assert.ok(live.connected&&live.backend==='native'&&!live.installed)
  await run(['computer','launch-noca','--confirm'],{fail:true})
  const end=await run(['computer','disconnect','--confirm'])
  assert.ok(!end.connected&&!end.installed&&!end.enabled)
  assert.equal(calls.length,0)
})
