// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {remoteCall} from '../src/remote-peer.mjs'
import {PhoneComputer,computerInstruction} from '../src/phone-computer.mjs'

test('only explicit commands enter computer control; changing identity, session, connection or TTL revokes authority',async()=>{
  for(const text of ['电脑怎么样','看看 /电脑','电脑任务','操作电脑吗','/computerhelp'])assert.equal(computerInstruction(text),undefined)
  for(const text of ['电脑任务：测试','/电脑 测试','/computer:测试'])assert.equal(computerInstruction(text),'测试')
  const uid=randomUUID(),app={agentUid:uid},device='0123456789abcdee'
  const pc={executorConnected:true,sequence:1,runtime:{nativeWorker:{},connection:{}},releasePreview(){}}
  const p=pc.preview={frame:{id:'preview',time:Date.now(),target:{app:'notes'},lane:'semantic'},worker:pc.runtime.nativeWorker,
    connection:pc.runtime.connection,models:[{model:'model',providerId:'test'}]}
  const g=new PhoneComputer(pc,uid),options={...p.models[0],ticket:'preview',confirm:true,minutes:15}
  for(const wrong of [{confirm:false},{ticket:'wrong'},{minutes:0},{minutes:999},{model:'other'}])assert.throws(()=>g.grant({...options,...wrong}))
  const ask=(key,session='main')=>g.command({assistant:{...app,agentUid:key}},device,session,'状态')
  for(const field of ['expires','sequence','connection','worker']){
    g.grant(options)
    assert.match(await ask(randomUUID()),/没有手机/)
    assert.match(await ask(uid),/已授权/)
    g.active.device=device
    g.active.session='main'
    assert.match(await ask(uid,'other'),/其他设备或会话/)
    g.active[field]=0
    assert.equal(g.view(),undefined)
  }
})

test('headless paired chat does not repeat approved actions across reconnects, and never exposes a native ticket',{
  skip:process.platform!=='win32',timeout:60000
},async t=>{
  let acts=0,approval
  const key=randomUUID()
  const f=await sandbox(t,data=>{
    const message=data.messages.at(-1).content
    const prompt=typeof message==='string'?message:message[0].text
    const {latest}=JSON.parse(prompt.split('\n').at(-1))
    const reply=prompt.includes('验收阶段')?{checks:[{pass:true,id:latest,note:'确认最新观察中的状态'}]}:
      acts?{answer:'验收清单已更新',evidence:[latest]}:{plan:['填写清单'],action:{kind:'set_text',ref:'edit',text:'完成验收'}}
    return {role:'assistant',content:JSON.stringify(reply)}
  })
  await f.run([...f.init,'--auth','none'])
  await f.run(['start'])
  const target={id:'window',pid:29,app:'Test',title:'Test document',lanes:['semantic'],focused:true}
  const desktop=(action,id,options)=>request(f.home,'desktop',{action,id,options})
  const call=(action,options,id)=>request(f.home,'computer',{action,id,options})
  const phone=(action,options,device='beef123456781234')=>remoteCall(f.home,device,{action,session:'main',...options})
  async function send(prompt,requestId=randomUUID(),device){
    const packet={prompt,requestId}
    await phone('send',packet,device)
    for(let i=0;i<200;i++){
      const r=await phone('receipt',{requestId},device)
      if(r.state==='done')break
      assert.equal(r.state,'accepted')
      await wait(50)
    }
    const page=await phone('history',{requestId},device)
    assert.equal(page.messages.at(-2).text,prompt)
    return page.messages.at(-1).text
  }
  const {agentUid}=await desktop('discover')
  await assert.rejects(desktop('attach',null,{executor:true,agentUid:randomUUID()}))
  await assert.rejects(request(f.home,'computer',{action:'executor-enable',options:{confirm:true},remote:true}))
  const {id}=await desktop('attach',null,{executor:true,agentUid})
  const pump=(async()=>{
    let receipt
    for(;;){
      const {packet,closed}=await desktop('next',id,receipt)
      if(closed)return
      receipt=undefined
      if(!packet)continue
      assert.ok(['windows','observe','act'].includes(packet.op))
      if(packet.op==='act')acts++
      receipt={seq:packet.seq,ok:true,data:packet.op==='windows'?{windows:[target]}:packet.op==='act'?{status:'dispatched'}:
        {root:target.id,lane:'semantic',state:randomUUID(),sha256:(acts?'b':'a').repeat(64),
          controls:[{ref:'edit',name:'field',value:acts?'完成验收':'',actions:['set_text']}]}}
    }
  })()
  try{
    assert.match(await send('/电脑 状态'),/没有手机/)
    assert.equal(f.calls.length,0)
    const grant=async()=>{
      await call('windows')
      const preview=await call('preview',{root:target.id,lane:'semantic'})
      const {model,providerId}=preview.models[0]
      const {executor}=await call('grant-phone',{confirm:true,minutes:15,ticket:preview.id,model,providerId})
      assert.equal(executor.phone.claimed,false)
      return executor.phone.id
    }
    await grant()
    const first=await send('/电脑 填写验收清单')
    const code=first.match(/批准 (\d{6})/)?.[1]
    assert.ok(code,first)
    assert.equal(acts,0)
    const other='cafe123456781234'
    assert.match(await send('/电脑 批准 '+code,randomUUID(),other),/其他设备或会话/)
    assert.ok(!JSON.stringify(await phone('history',{},other)).includes('完成验收'))
    const run=(await call('list')).current
    assert.ok(run)
    assert.ok(!first.includes((await call('show',{},run)).pending.ticket))
    approval='/电脑 批准 '+code
    const second=await send(approval,key)
    assert.match(second,/分享 \d{6}/)
    assert.equal(await send(approval,key),second)
    assert.match(await send(approval),/失效/)
    assert.equal(acts,1)
    const third=await send(second.match(/\/电脑 分享 \d{6}/)[0])
    assert.match(third,/验收清单已更新/)
    assert.match(await send(third.match(/\/电脑 验收 \d{6}/)[0]),/已验收/)
    assert.equal((await call('list')).executor.phone,undefined)
    assert.equal(acts,1)
    assert.equal(f.calls.length,3)
    const grantId=await grant()
    await call('revoke-phone',{confirm:true},grantId)
    assert.match(await send(approval),/没有手机/)
    assert.equal(acts,1)
    await call('executor-disable',{confirm:true})
    assert.equal((await desktop('discover')).enabled,false)
    await assert.rejects(desktop('attach',null,{executor:true,agentUid}))
  }finally{
    await desktop('detach',id).catch(()=>{})
    await pump.catch(()=>{})
  }
  await f.run(['stop'])
  await f.run(['start'])
  assert.equal((await desktop('discover')).enabled,false)
  assert.equal(await send(approval,key).then(s=>s.includes('分享')),true)
  assert.equal(f.calls.length,3)
})
