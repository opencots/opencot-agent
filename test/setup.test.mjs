// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {setImmediate as tick} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {companion} from '../src/pet-bridge.mjs'
import {permitted} from '../src/web-access.mjs'
import {Setup} from '../src/setup.mjs'
import {Pairing} from '../src/wechat.mjs'
import {official} from '../src/plugin-store.mjs'

test('ordinary chat plans only, pet approves local loopback, restart recovers without replay',{timeout:90000},async t=>{
  const x=await sandbox(t)
  await x.run(x.init)
  await x.run(['start'])
  const pet=companion(x.home),session='main'
  const say=(prompt,extra={})=>request(x.home,'chat',{session,prompt,requestId:randomUUID(),...extra})
  const state=async()=>(await pet({op:'setup-state',session})).card
  const act=(c,decision)=>pet({op:'setup-act',session,decision,challenge:c.proof})
  for(const op of ['plugin.setup-act','plugin.setup-state'])assert.equal(permitted('owner',op),false)
  await assert.rejects(request(x.home,'plugin',{remote:true,action:'setup-state',session}))
  const data={requestId:randomUUID()}
  assert.equal((await say('帮我连一下微信。',data)).control,'plugin')
  const qr=await state()
  assert.equal(qr.state,'review')
  assert.equal((await say('帮我连一下微信。',data)).replayed,true)
  assert.equal((await state()).proof,qr.proof)
  assert.equal((await act(qr,'cancel')).card.state,'cancelled')
  assert.equal((await request(x.home,'plugin',{action:'list'})).plugins.find(p=>p.id==='wechat').installed,null)
  assert.equal((await say('帮我安装本地回环插件')).control,'plugin')
  const c=await state()
  await assert.rejects(pet({op:'setup-act',session:'elsewhere',decision:'review',challenge:c.proof}))
  assert.equal((await request(x.home,'conversation',{action:'history',session})).hasSetup,true)
  const both=await Promise.allSettled([act(c,'review'),act(c,'review')])
  assert.equal(both.filter(x=>x.status==='fulfilled').length,1)
  assert.equal((await state()).state,'done')
  assert.match((await say('检查回环')).reply,/进程就绪/)
  await say('帮我安装浏览器插件',{execute:true})
  const old=await state()
  assert.equal(old.id,'browser')
  await x.run(['stop'])
  await x.run(['start'])
  assert.equal((await state()).state,'retry')
  await assert.rejects(act(old,'review'))
  assert.equal((await act(await state(),'retry')).card.state,'review')
  assert.equal((await request(x.home,'plugin',{action:'list'})).plugins.find(p=>p.id==='browser').installed,null)
})

function fixture(t,replies){
  const db=new DatabaseSync(':memory:'),rows=new Map(),calls=[],requests=[]
  const host={tasks:{profile:'scope'},db,catalog:official,workers:new Map(),conflicts:new Set(),row:id=>rows.get(id),
    list:()=>[...official.values()].map(p=>({...p,installed:rows.get(p.id)?.meta&&p.version,state:rows.get(p.id)?.enabled?'ready':rows.has(p.id)?'disabled':'available',configured:!!rows.get(p.id)?.config})),
    destination:()=>null,
    async command(op,id,payload){
      calls.push(op)
      if(op==='install')rows.set(id,{meta:true})
      if(op==='configure')Object.assign(rows.get(id),{binding:randomUUID(),profile:'scope',config:true})
      if(op==='enable')rows.get(id).enabled=true
      if(op==='probe')return {connected:true}
    }}
  const setup=new Setup(host,()=>new Pairing(async url=>{
    requests.push(url)
    const next=replies.shift()
    return {ok:true,json:async()=>next}
  }))
  t.after(()=>{setup.close();db.close()})
  const view=()=>setup.view('main').card
  const act=(op,values,proof=view().proof)=>setup.command('main',{proof,op,values})
  return {setup,db,act,view,calls,requests,rows}
}
const qr={qrcode:'hidden-ticket',qrcode_img_content:'https://example.org/authorize'}
const success={status:'confirmed',bot_token:'sensitive-fixture',ilink_user_id:'wx-sample-owner'}
test('QR, private PIN, separate bind approval, refresh and single use',async t=>{
  const gate=Promise.withResolvers()
  const x=fixture(t,[qr,gate.promise,qr,{status:'need_verifycode'},success])
  const y=fixture(t,[])
  for(const f of [x,y])f.setup.plan('main','连接微信')
  await assert.rejects(y.act('review',{},x.view().proof))
  await x.act('review')
  const old=x.view()
  assert.ok(old.qr.length>20&&old.qr.every(s=>/^[01]+$/.test(s)))
  await x.act('refresh')
  gate.resolve(success)
  await tick()
  assert.equal(x.view().state,'pin')
  await assert.rejects(x.act('pin',{pin:'123456'},old.proof))
  await assert.rejects(x.act('pin',{pin:'abcdefgh'}))
  await x.act('pin',{pin:'123456'})
  await tick()
  const card=x.view()
  assert.equal(card.state,'confirm')
  assert.ok(x.requests.at(-1).includes('verify_code=123456'))
  assert.deepEqual(x.calls,['install'])
  assert.equal(card.qr,undefined)
  assert.ok(!JSON.stringify(card).includes('sensitive-fixture'))
  await x.act('confirm')
  await assert.rejects(x.act('confirm',{},card.proof))
  assert.deepEqual(x.calls,['install','configure','enable','probe'])
  assert.equal(x.view().state,'done')
  for(const table of ['setup_events','setup_cards'])assert.doesNotMatch(JSON.stringify(x.db.prepare('select * from '+table).all()),/sensitive|123456|hidden-ticket|example.org|sample-owner/)
})
test('late confirmation and configuration changes invalidate outstanding grants',async t=>{
  const gate=Promise.withResolvers(),x=fixture(t,[qr,gate.promise])
  x.setup.plan('main','连接微信')
  await x.act('review')
  await x.act('cancel')
  gate.resolve(success)
  await tick()
  assert.equal(x.view().state,'cancelled')
  assert.deepEqual(x.calls,['install'])
  x.setup.plan('main','连接飞书')
  await x.act('review')
  assert.equal(x.view().state,'fields')
  const values={owner:'someone',appId:'app',appSecret:'fixture'}
  await assert.rejects(x.act('fields',{...values,groups:['bad']}))
  x.rows.get('feishu').binding='another-owner'
  await assert.rejects(x.act('fields',values))
  assert.equal(x.view().state,'retry')
  x.setup.plan('main','连接企微')
  await x.act('review')
  await x.act('fields',{botId:'demo',secret:'demo',owner:'demo'})
  assert.equal(x.view().state,'done')
})

test('two independent instances do not exchange review proofs or channel credentials',async t=>{
  const first=fixture(t,[qr,success]),second=fixture(t,[qr,{status:'expired'}])
  for(const x of [first,second])x.setup.plan('main','绑定微信')
  await Promise.all([first.act('review'),second.act('review')])
  await tick()
  assert.equal(first.view().state,'confirm')
  assert.equal(second.view().state,'retry')
  await assert.rejects(second.act('confirm',{},first.view().proof))
  assert.match(first.setup.plan('elsewhere','连接微信'),/另一个会话/)
  await first.act('cancel')
  assert.equal(first.view().qr,undefined)
  assert.deepEqual(first.calls,['install'])
  assert.deepEqual(second.calls,['install'])
})

test('recheck already enabled channels and recover a failed probe without installing twice',async t=>{
  const x=fixture(t,[])
  x.setup.plan('main','安装搜索插件')
  const real=x.setup.plugins.command
  x.setup.plugins.command=(op,...args)=>op==='probe'?{connected:false}:real(op,...args)
  await x.act('review')
  assert.equal(x.view().state,'retry')
  x.setup.plugins.command=real
  await x.act('retry')
  assert.equal(x.view().state,'done')
  assert.equal(x.calls.filter(c=>c==='install').length,1)
  assert.match(x.setup.plan('main','连接搜索插件'),/进程就绪/)
  assert.equal(x.setup.plan('main','不要重绑微信'),undefined)
})
