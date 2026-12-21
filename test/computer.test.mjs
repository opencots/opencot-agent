// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import test from 'node:test'
import {request} from '../src/ipc.mjs'
import {operation,permitted} from '../src/web-access.mjs'
import {desktopFixture,png} from './computer-fixture.mjs'
import {desktopAction,prepareAction} from '../src/computer-actions.mjs'

test('controller worker, Rust isolated vision, semantic approvals and evidence review',async t=>{
  const f=await desktopFixture(t)
  if(!f)return
  const {call,poll,actions,home,calls,run}=f
  for(const action of ['list','windows','show','start','approve','view','install','open','replan','accept','share','stop']){
    for(const role of ['owner','operator','viewer'])assert.equal(permitted(role,operation('computer',{action})),false)
    await assert.rejects(request(home,'computer',{action,remote:true}))
  }
  await assert.rejects(request(home,'plugin',{action:'tool',id:'computer',options:{text:'act'}}))
  assert.match((await run(['chat','帮我看看现在电脑上打开了哪些软件'])).reply,/记事本/)
  assert.equal(calls.length,0)
  const pick=async lane=>{
    const {windows,displays}=await call('windows')
    assert.equal(displays[0].primary,true)
    const frame=await call('preview',{root:windows[0].id,lane})
    assert.doesNotMatch(JSON.stringify(frame),/DO_NOT_EXPOSE/)
    return {ticket:frame.id,confirm:true,goal:'核对清单',limit:6,...frame.models[0]}
  }
  const input=await pick('semantic')
  await assert.rejects(call('start',{...input,confirm:false}))
  const first=await call('start',input)
  const proposed=await poll(first.id,['approval'])
  assert.equal(actions.length,0)
  const consent={ticket:proposed.pending.ticket,confirm:true}
  await assert.rejects(call('approve',{...consent,ticket:'old'},first.id))
  await call('approve',consent,first.id)
  await assert.rejects(call('approve',consent,first.id))
  const fresh=await poll(first.id,['receipt'])
  await assert.rejects(call('replan',{confirm:true,ticket:fresh.pending.ticket,feedback:'重试'},first.id))
  assert.equal(actions.length,1)
  assert.equal(actions[0].actions[0].action,'set_text')
  assert.equal(calls.length,1)
  await call('share',{ticket:fresh.pending.ticket,confirm:true},first.id)
  const review=await poll(first.id,['review'])
  assert.equal(review.checks[0].id,review.evidence.at(-1).id)
  await call('accept',{ticket:review.pending.ticket,confirm:true},first.id)
  assert.equal((await call('show',{},first.id)).state,'completed')
  const visual=await call('start',await pick('visual'))
  await poll(visual.id,['review'])
  assert.ok(JSON.stringify(calls.at(-1).messages).includes('data:image/png;base64,'+png))
  assert.doesNotMatch(JSON.stringify(await call('show',{},visual.id)),/iVBOR|DO_NOT_EXPOSE/)
  await call('stop')
  assert.equal((await call('show',{},visual.id)).state,'paused')
  assert.ok(calls.every(c=>!c.tools.length))
  await run(['plugin','disable','computer'])
  assert.equal((await call('list')).connected,false)
})

test('an unavailable desktop keeps the controller disconnected for both local and bridge clients',async t=>{
  const f=await desktopFixture(t,{locked:true})
  if(!f)return
  const {call,connection,calls}=f
  await assert.rejects(call('connect',connection),/桌面尚未就绪/)
  assert.equal((await call('list')).connected,false)
  assert.deepEqual(await call('connect',connection,'bridge'),{ready:false})
  assert.equal((await call('list')).connected,false)
  await assert.rejects(call('windows'))
  assert.equal(calls.length,0)
})

test('only bounded actions tied to the observed window are accepted',()=>{
  const screen={lane:'visual',width:100,height:60}
  for(const op of [{kind:'click',x:100,y:0},{kind:'hotkey',key:'win+r'},{kind:'type',text:'x',target:'elsewhere'},
    {kind:'type',text:'\0'},{kind:'drag',x:0,y:0,toX:-1,toY:1},{kind:'exec'}])assert.throws(()=>desktopAction(op,screen))
  const studio={tasks:{config:{}}}
  const paste={kind:'paste',text:'好'}
  assert.throws(()=>prepareAction(studio,{clipboard:false},screen,paste))
  const proposed=prepareAction(studio,{clipboard:true},screen,paste)
  assert.equal(proposed.review.writeClipboard,true)
  assert.deepEqual(proposed.action,{action:'type_text',target:{focused:true},text:'好'})
  assert.deepEqual(desktopAction({kind:'hotkey',key:'ctrl+s'},screen).keys,['ctrl','s'])
  assert.equal(desktopAction({kind:'click',x:2,y:3},screen).target.point.space,'capture_px')
})
