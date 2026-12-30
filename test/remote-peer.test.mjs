// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import {createHash,createHmac,randomUUID} from 'node:crypto'
import {mkdtemp,readFile,rmdir,unlink,writeFile} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {setImmediate as nextTick} from 'node:timers/promises'
import test from 'node:test'
import {openPeerBridge} from '../src/remote-peer.mjs'
import {PublicRemote} from '../src/public-remote.mjs'
import {sandbox} from './fixture.mjs'

const config={agent:'a'.repeat(26),owner:'fixture-owner',secret:'1'.repeat(64)}
const device='a'.repeat(16)

function ticket(overrides={}){
  const claim={kind:'peer',agent:config.agent,owner:config.owner,device,id:'b'.repeat(32),offer:'c'.repeat(64),until:Math.floor(Date.now()/1000)+60,...overrides}
  const body=Buffer.from(JSON.stringify(claim)).toString('base64url')
  return body+'.'+createHmac('sha256',config.secret).update(body).digest('hex')
}

function call(bridge,token,body,signal){
  return fetch(bridge.url,{method:'POST',signal,headers:{Authorization:'Bearer '+bridge.token,'X-OpenCoT-Peer':token},body:JSON.stringify(body)})
}

test('enrollment requires the current instance account and a matching browser approval',async t=>{
  const home=await mkdtemp(join(tmpdir(),'agent-link-'))
  let who={signedIn:false}
  const identity={command:async()=>who}
  const controller=await PublicRemote.open(home,identity,async()=>{throw Error('test')})
  const file=join(home,'public-remote.json')
  t.after(async()=>{await controller.close();await unlink(file).catch(()=>{});await rmdir(home)})
  await assert.rejects(controller.link('prepare'),/登录/)
  who={signedIn:true,accountId:'first'}
  const first=await controller.link('prepare')
  assert.deepEqual(await controller.link('prepare'),first)
  who={signedIn:true,accountId:'second'}
  await assert.rejects(controller.link('finish'),/变化/)
  const link=await controller.link('prepare')
  assert.notEqual(first.code,link.code)
  assert.match(link.code,/^[a-z2-7]{25}[aeimquy4]$/)
  assert.equal(controller.view().approvalUrl,undefined)
  await assert.rejects(controller.link('finish',async()=>({status:403})),/确认/)
  await assert.rejects(readFile(file))
  const remote=await controller.link('finish',async(url,init)=>{
    assert.equal(url,'https://dev.opencot.ai/remote/link/finish')
    const {secret,agent,owner}=JSON.parse(init.body)
    const hash=s=>createHash('sha256').update(s).digest('hex')
    assert.equal(owner,'second')
    assert.equal(link.approvalUrl,'https://dev.opencot.ai/remote/link#'+agent+'.'+hash(secret)+'.'+hash(agent+'\n'+owner))
    return {status:204}
  })
  assert.equal(remote.url,'https://agent.dev.opencot.ai/'+link.code)
  assert.equal(JSON.parse(await readFile(file)).enabled,true)
  await assert.rejects(controller.link('prepare'),/不可重复/)
})

test('public remote management persists the switch and reports current routes without exposing enrollment credentials',async t=>{
  const home=await mkdtemp(join(tmpdir(),'opencot-remote-'))
  const file=join(home,'public-remote.json')
  const peers=[]
  const launch=async(_home,_config,_identity,report)=>{
    const exit=Promise.withResolvers()
    const peer={report,done:exit.promise,close:async()=>{peer.closed=true;exit.resolve()}}
    peers.push(peer)
    return peer
  }
  await writeFile(file,JSON.stringify({...config,enabled:false}))
  const controller=await PublicRemote.open(home,{},launch)
  t.after(async()=>{await controller.close();await unlink(file);await rmdir(home)})
  controller.start()
  assert.equal(controller.view().state,'off')
  assert.equal(peers.length,0)
  await Promise.all([controller.set(true),controller.set(true)])
  await nextTick()
  assert.equal(peers.length,1)
  peers[0].report({online:true,direct:1,relay:1})
  assert.deepEqual(controller.view(),{state:'connected',enabled:true,url:'https://agent.dev.opencot.ai/'+config.agent,direct:1,relay:1})
  await controller.set(false)
  peers[0].report({online:true,direct:1,relay:1})
  assert.equal(controller.view().state,'off')
  assert.equal(controller.view().direct+controller.view().relay,0)
  assert.equal(peers[0].closed,true)
  assert.equal(JSON.parse(await readFile(file,'utf8')).enabled,false)
  const restarted=await PublicRemote.open(home,{},launch)
  restarted.start()
  assert.equal(peers.length,1)
  await restarted.close()
})

test('remote peer bridge rejects another owner, the browser token, expiry and other actions',async t=>{
  const identity={command:async()=>({signedIn:true,accountId:config.owner})}
  const accessed=[]
  const bridge=await openPeerBridge('fixture',config,{identity,call:async(...args)=>{accessed.push(args);return {accepted:true}}})
  t.after(bridge.close)
  const body={action:'send',session:'main',prompt:'hello',requestId:randomUUID()}
  for(const grant of [ticket({owner:'other'}),ticket({kind:'browser'}),ticket({until:1}),ticket().slice(0,-2)+'zz']){
    assert.equal((await call(bridge,grant,body)).status,403)
  }
  assert.equal((await call(bridge,ticket(),{...body,action:'cancel'})).status,400)
  assert.equal((await call(bridge,ticket(),{...body,device:'d'.repeat(16)})).status,400)
  assert.equal((await call(bridge,ticket(),body)).status,200)
  assert.deepEqual(accessed,[['fixture','chat',{session:'main',requestId:body.requestId,prompt:'hello',remote:true,device,channel:'paired'}]])
  const change={session:'test',requestId:randomUUID(),metadataRev:1}
  assert.equal((await call(bridge,ticket(),{...change,action:'purge'})).status,400)
  assert.equal((await call(bridge,ticket(),{...change,action:'branch',messageId:'m',workspaceId:'other'})).status,400)
  identity.command=async()=>({signedIn:true,accountId:'another-owner'})
  assert.equal((await call(bridge,ticket(),{session:'main',action:'control',mode:'stop',requestId:randomUUID(),runToken:randomUUID()})).status,403)
  assert.equal((await call(bridge,ticket(),{...change,action:'trash'})).status,403)
  assert.equal(accessed.length,1)
})

test('a new authorized peer recovers the same turn after the first peer disconnects',{timeout:90000},async t=>{
  const x=await sandbox(t)
  await x.run(x.init)
  await x.run(['start'])
  const bridge=await openPeerBridge(x.home,config,{identity:{command:async()=>({signedIn:true,accountId:config.owner})}})
  t.after(bridge.close)
  const body={session:'main',requestId:randomUUID()}
  const prompt='hold-this-turn'
  const before=new AbortController()
  const first=call(bridge,ticket(),{...body,action:'send',prompt},before.signal).catch(error=>({error}))
  try{
    await x.blocked.promise
    before.abort()
    await first
    const after=ticket({id:'d'.repeat(32)})
    const list=await (await call(bridge,after,{action:'list'})).json()
    assert.match(list.draftScope,/^[a-f0-9]{64}$/)
    if(process.env.OPENCOT_TEST_RECOVERY==='1')assert.equal(list.recoveryVersion,1)
    for(let n=0;n<100;n++){
      const grant=ticket({id:randomUUID().replaceAll('-','')})
      const item=await (await call(bridge,grant,{...body,action:'receipt'})).json()
      assert.equal(item.state,'accepted')
      if(list.recoveryVersion===1)assert.equal(item.recovery.phase,'running')
      else assert.equal(item.recovery,undefined)
    }
    const receipt=await call(bridge,after,{...body,action:'receipt'})
    assert.equal((await receipt.json()).state,'accepted')
    const duplicate=await call(bridge,after,{...body,action:'send',prompt})
    assert.deepEqual(await duplicate.json(),{accepted:true})
    assert.equal(x.calls.length,1)
    x.release.resolve()
    let result
    for(let i=0;i<35;i++){
      const response=await call(bridge,after,{...body,action:'receipt'})
      result=await response.json()
      if(result.state==='done')break
      await new Promise(resolve=>setTimeout(resolve,100))
    }
    assert.deepEqual(result,{state:'done'})
    const history=await call(bridge,after,{...body,action:'history'})
    assert.deepEqual((await history.json()).messages.map(row=>row.text),[prompt,'本地回答 ✓'])
    if(list.recoveryVersion===1){
      const read=async resume=>(await call(bridge,ticket(),{action:'history',session:'main',resume})).json()
      const latest=await read()
      assert.equal(latest.recovery.phase,'idle')
      const {epoch,cursor,revision}=latest.recovery
      const cached=await read({epoch,cursor,revision})
      assert.equal(cached.unchanged,true)
      assert.equal(cached.messages,undefined)
      assert.deepEqual((await read({epoch:randomUUID(),cursor,revision})).messages,latest.messages)
    }
    assert.equal(x.calls.length,1)
  }finally{x.release.resolve()}
})
