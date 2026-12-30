// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import {fork} from 'node:child_process'
import {once} from 'node:events'
import {pathToFileURL} from 'node:url'
import test from 'node:test'
import {sandbox} from './fixture.mjs'

const cli=process.env.TEST_AGENT_CLI
const entry=new URL('./desktop-console.mjs',cli?pathToFileURL(cli):new URL('../src/cli.mjs',import.meta.url))

function manager(home,name,profile){
  const env={...process.env,OPENCOT_AGENT_HOME:home}
  for(const key of ['OPENCOT_AGENT_API_KEY','OPENCOT_AGENT_FALLBACK_API_KEY','OPENCOT_AGENT_TELEGRAM_TOKEN'])delete env[key]
  const child=fork(entry,[name,profile],{env,execArgv:[],windowsHide:true,stdio:['ignore','ignore','ignore','ipc']})
  const closed=once(child,'exit')
  let serial=0
  return {
    async call(route,body={},ok=true){
      const id=++serial
      const next=once(child,'message',{signal:AbortSignal.timeout(10000)})
      child.send({id,route,body})
      const [reply]=await next
      assert.equal(reply.id,id)
      assert.equal(reply.ok,ok,route)
      return ok?reply.result:reply
    },
    async close(){
      if(child.connected)child.disconnect()
      const timer=setTimeout(()=>child.kill(),5000)
      try{assert.equal((await closed)[0],0)}finally{clearTimeout(timer)}
    },
  }
}

test('desktop IPC binds a single profile, audits local changes and refuses stale sessions',{timeout:50000},async t=>{
  const {home,run,init}=await sandbox(t)
  const peer=await run(['instance','create','IPC peer','--confirm'])
  await run([...init,'--auth','none'])
  await run([...init,'--auth','none','--instance',peer.name])
  await run(['start'])
  const host=manager(home,'默认','default'),other=manager(home,peer.name,peer.id)
  try{
    assert.equal((await host.call('overview')).instance.name,'默认')
    assert.deepEqual(await host.call('library',{action:'support-index'}),{disabled:true})
    await host.call('library',{action:'support-show',id:'../../profile.md'},false)
    assert.equal((await other.call('overview')).instance.name,peer.name)
    for(const route of ['agent-center','session','login','node','../overview']){
      const denied=await host.call(route,{action:'list'},false)
      assert.equal(denied.status,400)
    }
    assert.equal((await host.call('notes',{action:'add',text:'x'.repeat(66000)},false)).status,413)
    await host.call('notes',{action:'add',text:'private-ipc-note'})
    assert.match(JSON.stringify(await host.call('notes',{action:'list'})),/private-ipc-note/)
    const device=await host.call('grant',{name:'sandbox device',role:'viewer',days:1})
    assert.equal((await other.call('devices')).devices.length,0)
    await other.call('revoke',{id:device.id},false)
    assert.equal((await run(['web','devices'])).devices[0].revoked,null)
    assert.equal((await host.call('revoke',{id:device.id})).revoked,true)
    assert.ok((await run(['web','devices'])).devices[0].revoked)
    await host.call('revoke',{id:device.id},false)
    const {events}=await host.call('audit',{limit:100})
    for(const op of ['notes.add','grant','revoke']){
      assert.ok(events.some(e=>e.operation===op&&e.actor==='local'&&e.status===200),op)
    }
    assert.ok(events.some(e=>e.operation==='revoke'&&e.target===device.id&&e.status===400))
    assert.doesNotMatch(JSON.stringify(events),/private-ipc-note|oca_|credential|fingerprint/)
    await run(['instance','archive',peer.name,'--confirm'])
    await other.call('devices',{},false)
    assert.equal((await host.call('overview')).instance.name,'默认')
  }finally{
    await Promise.all([host.close(),other.close()])
  }
})
