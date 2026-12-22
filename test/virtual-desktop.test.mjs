// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {dirname,join} from 'node:path'
import {fileURLToPath,pathToFileURL} from 'node:url'
import {setTimeout as wait} from 'node:timers/promises'
import {once} from 'node:events'
import {readlinkSync,statSync,existsSync,readFileSync} from 'node:fs'
import {randomUUID} from 'node:crypto'

const src=dirname(process.env.TEST_AGENT_CLI||fileURLToPath(new URL('../src/cli.mjs',import.meta.url)))
const {Runner}=await import(pathToFileURL(join(src,'fleet-worker.mjs')))
const {saveVersion,allowSkill,keyOf}=await import(pathToFileURL(join(src,'fleet-skills.mjs')))
const {Computer}=await import(pathToFileURL(join(src,'computer.mjs')))
const {DatabaseSync}=await import('node:sqlite')
const {NativeDesktop,virtualAvailable}=await import(pathToFileURL(join(src,'native-desktop.mjs')))
test('private Xvfb runs an isolated GTK workload with reviewed AT-SPI actions and tears down on EOF',
  {skip:process.env.OPENCOT_X11_FIXTURE!=='1'||process.platform!=='linux'},async t=>{
    assert.equal(virtualAvailable(),true)
    const helper=new NativeDesktop(undefined,true)
    t.after(()=>helper.close())
    assert.equal((await helper.call('health')).ready,true)
    let windows
    for(let i=0;i<20;i++){
      ;({windows}=await helper.call('windows'))
      if(windows[0]?.lanes.includes('semantic'))break
      await wait(150)
    }
    assert.equal(windows.length,1)
    const [{id:root,pid,title,app,lanes}]=windows
    assert.equal(title,'OpenCoT Pad')
    assert.equal(app,'opencot-pad')
    assert.deepEqual(lanes,['visual','semantic'])
    const dir=readlinkSync('/proc/'+pid+'/cwd')
    assert.match(dir,/^\/tmp\/opencot-display-[^/]+$/)
    const env=readFileSync('/proc/'+pid+'/environ','utf8').split('\0')
    assert.ok(env.includes('HOME='+dir))
    assert.ok(env.includes('DBUS_SESSION_BUS_ADDRESS=unix:path='+dir+'/session'))
    assert.ok(env.includes('XAUTHORITY='+join(dir,'authority')))
    if(process.env.DISPLAY)assert.ok(!env.includes('DISPLAY='+process.env.DISPLAY))
    assert.equal(statSync(dir).mode&0o077,0)
    assert.equal(statSync(join(dir,'authority')).mode&0o077,0)
    assert.deepEqual((await helper.call('windows',{pid:process.pid})).windows,[])
    assert.ok((await helper.call('observe',{root,lane:'visual'})).png.length>100)
    const read=()=>helper.call('observe',{root,lane:'semantic'})
    const stale=await read()
    const frame=await read()
    assert.equal(frame.png,undefined)
    const action={action:'set_text',target:{ref:frame.controls.find(x=>x.name==='Note').ref},text:'本机 ✓'}
    assert.equal((await helper.call('act',{action,state:stale.state,key:randomUUID()})).status,'refused')
    const packet={action,state:frame.state,key:randomUUID()}
    assert.equal((await helper.call('act',packet)).status,'dispatched')
    assert.equal((await helper.call('act',packet)).status,'dispatched')
    assert.equal((await helper.call('act',{...packet,key:randomUUID()})).status,'refused')
    await wait(200)
    const next=await read()
    assert.equal(next.controls.find(x=>x.name==='Note').value,action.text)
    const apply=next.controls.find(x=>x.name==='Apply')
    assert.equal((await helper.call('act',{action:{action:'invoke',target:{ref:apply.ref}},
      state:next.state,key:randomUUID()})).status,'dispatched')
    await wait(200)
    assert.ok((await read()).controls.some(x=>x.role==='label'&&x.name===action.text))
    const exit=once(helper.child,'exit')
    helper.child.stdin.end()
    await exit
    assert.equal(existsSync('/proc/'+pid),false)
    assert.equal(existsSync(dir),false)
  })

const spec={id:'private-pad',kind:'window',app:'opencot-pad',name:'Private desktop',
  lane:'semantic',goal:'Write a note',limit:6}
const skill=saveVersion(null,spec,'local')
const model={name:'test',model:'mock',providerId:'mock',auth:'none'}
const options={model,title:'OpenCoT Pad',hash:skill.hash,peer:true,virtual:true,returnText:true}
test('a private desktop skill requires explicit local approval and a free capable node',()=>{
  for(const invalid of [{virtual:false},{title:'Other'},{resultFile:'test.txt'},{attachments:true}])
    assert.throws(()=>allowSkill({},skill,{...options,...invalid}))
  const granted=allowSkill({},skill,options)
  const state={}
  const runner=new Runner({pc:{runtime:{info:()=>state}},rows:()=>[granted]})
  assert.deepEqual(runner.available(true),[])
  state.virtualAvailable=true
  assert.deepEqual(runner.available(true),[keyOf(granted)])
  state.connected=true
  assert.deepEqual(runner.available(true),[])
  state.connected=false
  granted.grant.peer=false
  assert.deepEqual(runner.available(true),[])
  assert.deepEqual(runner.available(false),[keyOf(granted)])
  granted.grant.virtual=false
  assert.deepEqual(runner.available(false),[])
})

test('a private desktop node starts only after handoff and closes on lease revocation',
  {skip:process.env.OPENCOT_X11_FIXTURE!=='1'||process.platform!=='linux'},async t=>{
    const db=new DatabaseSync(':memory:')
    const studio={db,profile:'fixture',tasks:{config:{workspace:'/tmp'}},plugins:{home:'/tmp',workers:new Map(),
      models:{profiles:[model],refresh:async()=>{},supported:()=>true,prepare:async()=>model}}}
    const pc=new Computer(studio)
    const granted=allowSkill(studio,skill,options)
    const runner=new Runner({pc,studio,get:k=>k==='skill'?granted:null,rows:()=>[granted],put:()=>{}})
    t.after(async()=>{runner.halt();await pc.close();db.close()})
    const core={call:async(method,o)=>{
      assert.equal(method,'computer.infer')
      const ctx=JSON.parse(o.prompt.split('\n').at(-1))
      return {text:JSON.stringify({plan:['Write'],action:{
        kind:'set_text',text:'ready',ref:ctx.controls.find(x=>x.name==='Note').ref}})}
    }}
    const lease=randomUUID()
    const receive=data=>runner.receive(core,{lease,...data},true)
    const offer={id:randomUUID(),lease,key:keyOf(granted)}
    await receive({offer})
    assert.equal(pc.runtime.info().connected,false)
    await receive({start:{}})
    await runner.task
    await pc.finished
    assert.equal(pc.runtime.info().backend,'virtual')
    await receive({})
    assert.equal(runner.job.state,'approval')
    assert.equal(pc.frame.controls.find(x=>x.name==='Note').value,'')
    await assert.rejects(pc.command(core,'open',null,{confirm:true,app:'notepad'}))
    await assert.rejects(pc.command(core,'start',null,{confirm:true,files:true}))
    await receive({control:{action:'approve',ticket:runner.job.pending.ticket}})
    await pc.finished
    await receive({})
    assert.equal(runner.job.state,'receipt')
    assert.equal(pc.frame.controls.find(x=>x.name==='Note').value,'ready')
    const pid=pc.frame.target.pid
    const exit=once(pc.runtime.nativeWorker.child,'exit')
    await receive({close:true})
    await exit
    assert.equal(pc.runtime.info().connected,false)
    assert.equal(existsSync('/proc/'+pid),false)
    assert.equal(pc.current,null)
  })
