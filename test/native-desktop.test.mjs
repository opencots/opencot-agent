// SPDX-License-Identifier: MIT
// The optional fixture is the helper's own window. The test switch disables
// ordinary window discovery, so these tests never enumerate a user's apps.
import assert from 'node:assert/strict'
import {spawn} from 'node:child_process'
import {createHash,randomUUID} from 'node:crypto'
import {once} from 'node:events'
import {createInterface} from 'node:readline'
import test from 'node:test'
import {setTimeout as wait} from 'node:timers/promises'
import {fileURLToPath} from 'node:url'

const win=process.platform==='win32'&&process.arch==='x64'
const fixture=process.env.OPENCOT_DESKTOP_FIXTURE==='1'
const executable=process.env.TEST_DESKTOP_EXE||fileURLToPath(new URL('../runtime/opencot-desktop.exe',import.meta.url))
function helper(t,interactive=false){
  const env={}
  for(const key of ['SystemRoot','WINDIR','TEMP','TMP','ProgramFiles','SystemDrive'])if(process.env[key])env[key]=process.env[key]
  const child=spawn(executable,interactive?['--test-window']:[],{env,stdio:['pipe','pipe','pipe'],windowsHide:true})
  const lines=createInterface({input:child.stdout,crlfDelay:Infinity})[Symbol.asyncIterator]()
  const exited=once(child,'exit')
  const timeout=setTimeout(()=>child.kill(),35000).unref()
  t.after(async()=>{
    child.stdin.end()
    const [status]=await exited
    clearTimeout(timeout)
    assert.equal(status,0)
  })
  let seq=0
  async function call(op,fields={},fail=false){
    const id=++seq
    child.stdin.write(JSON.stringify({id,op,...fields})+'\n')
    const response=await lines.next()
    assert.equal(response.done,false,'missing controller reply')
    const reply=JSON.parse(response.value)
    assert.equal(reply.id,id)
    assert.equal(reply.ok,!fail,reply.error)
    return reply.data
  }
  return {call,pid:child.pid}
}
test('native desktop helper reports availability and rejects unknown or stale requests without dispatch',{skip:!win},async t=>{
  const {call}=helper(t)
  assert.equal(typeof (await call('health')).ready,'boolean')
  await call('exec',{},true)
  await call('observe',{root:'not-a-window',lane:'semantic'},true)
  await call('windows',{pid:-1},true)
  const key=randomUUID()
  const action={action:'key_press',target:{focused:true},key:'enter'}
  assert.deepEqual(await call('act',{state:randomUUID(),action,key}),{status:'refused'})
  assert.deepEqual(await call('act',{state:randomUUID(),action,key}),{status:'refused'})
})

test('opt-in native desktop fixture: isolated UIA, image bounds, input and idempotency',{skip:!win||!fixture,timeout:38000},async t=>{
  const {call,pid}=helper(t,true)
  assert.ok((await call('health')).ready,'An unlocked interactive desktop is required.')
  await wait(400)
  const {windows,displays}=await call('windows',{pid})
  assert.equal(windows.length,1)
  assert.ok(displays.length>0&&displays.some(d=>d.primary&&d.scale>0))
  const {id:root,title}=windows[0]
  assert.equal(title,'OpenCoT controller fixture')
  assert.equal((await call('windows',{pid:1})).windows.length,0)
  const read=lane=>call('observe',{root,lane})
  const tree=()=>read('semantic')
  const shot=()=>read('visual')
  const field=(frame,name='Note')=>frame.controls.find(c=>c.name===name)
  const act=async(s,action,key=randomUUID())=>(await call('act',{state:s.state,action,key})).status
  const base=await tree()
  assert.ok(field(base).actions.includes('set_text'))
  assert.ok(field(base,'Check').actions.includes('invoke'))
  const image=await shot()
  assert.equal(image.sha256,createHash('sha256').update(Buffer.from(image.png,'base64')).digest('hex'))
  assert.equal(image.width,460)
  assert.equal(image.height,200)
  const target={focused:true}
  const text=(s,value)=>({action:'set_text',target:{ref:field(s).ref},text:value})
  const click=(x,y)=>({action:'click',button:'left',count:1,target:{point:{space:'capture_px',x,y}}})
  assert.equal(await act(base,text(base,'stale')),'refused')
  const a=await tree()
  assert.equal(await act(a,text(a,'控件输入')),'dispatched')
  await wait(100)
  const b=await tree()
  assert.equal(field(b).value,'控件输入')
  assert.notEqual(a.sha256,b.sha256)
  assert.notEqual(field(a).ref,field(b).ref)
  assert.equal(await act(b,text(a,'stale ref')),'refused')
  const c=await tree()
  const key=randomUUID(),press={action:'invoke',target:{ref:field(c,'Check').ref}}
  assert.equal(await act(c,press,key),'dispatched')
  assert.equal(await act(c,press,key),'dispatched')
  assert.equal(await act(c,text(c,'different'),key),'refused')
  assert.equal(await act(c,press),'refused')
  await wait(200)
  assert.equal(field(await tree()).value,'ok 1')
  assert.equal(await act(await shot(),click(-1,12)),'refused')
  assert.equal(await act(await shot(),{action:'hotkey',target,keys:['alt','f4']}),'refused')
  assert.equal(await act(await shot(),click(52,90)),'dispatched')
  await wait(200)
  assert.equal(field(await tree()).value,'ok 2')
  const f=await tree()
  assert.equal(await act(f,{action:'focus',target:{ref:field(f).ref}}),'dispatched')
  await wait(150)
  assert.equal(await act(await shot(),{action:'hotkey',target,keys:['ctrl','a']}),'dispatched')
  await wait(100)
  assert.equal(await act(await shot(),{action:'type_text',target,text:'原生输入 23'}),'dispatched')
  await wait(150)
  assert.equal(field(await tree()).value,'原生输入 23')
  const loc=(x,y)=>({point:{space:'capture_px',x,y}})
  assert.equal(await act(await shot(),{action:'scroll',target:loc(55,34),direction:'down',amount:1}),'dispatched')
  await wait(100)
  assert.equal(await act(await shot(),{action:'drag',from:loc(55,34),to:loc(92,34),button:'left',duration_ms:600}),'dispatched')
  await wait(100)
  async function invoke(name){
    const view=await tree()
    assert.equal(await act(view,{action:'invoke',target:{ref:field(view,name).ref}}),'dispatched')
  }
  await invoke('Change')
  await wait(100)
  const old=await tree()
  await wait(1100)
  assert.equal(await act(old,text(old,'stale mutation')),'refused')
  assert.equal(field(await tree()).value,'fixture changed')
  await invoke('Protect')
  await wait(150)
  await call('observe',{root,lane:'semantic'},true)
  await call('observe',{root,lane:'visual'},true)
})
