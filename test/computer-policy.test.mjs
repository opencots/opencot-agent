// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {randomUUID} from 'node:crypto'
import {Computer} from '../src/computer.mjs'
import {prepareAction} from '../src/computer-actions.mjs'
import {mkdtemp,readFile,rm,writeFile} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {join,dirname} from 'node:path'

const action={plan:['填写清单'],action:{kind:'set_text',ref:'field',text:'通过'}}
const complete=ctx=>({answer:'完成',evidence:[ctx.latest]})
const accept=ctx=>({checks:[{pass:true,id:ctx.latest,note:'已核对'}]})
async function fixture(t,response=()=>action){
  const db=new DatabaseSync(':memory:')
  const model={name:'test',providerId:'provider',model:'test',auth:'none'}
  const studio={db,profile:'primary',tasks:{config:{workspace:process.cwd()}},plugins:{
    models:{profiles:[model],supported:()=>true,refresh:async()=>{},prepare:async()=>model}}}
  const target={id:'window',app:'Notes',pid:24,title:'验收清单',lanes:['semantic','visual'],focused:true}
  const worker={}
  const runtime={worker:()=>worker,info:()=>({connected:true}),connection:{},hash:'a',dispatched:0,
    async call(op){
      if(op==='windows')return {windows:[target]}
      if(op==='observe')return {root:target.id,lane:'semantic',sha256:this.hash.repeat(64),state:randomUUID(),
        controls:[{ref:'field',name:'正文',value:'清单',actions:['set_text']}]}
      if(op==='act'){
        this.dispatched++
        return {status:this.status||'dispatched'}
      }
    }}
  const pc=new Computer(studio,runtime)
  t.after(()=>{pc.stop();db.close()})
  let count=0
  const core={call:async(method,o)=>{
    assert.equal(method,'computer.infer')
    const ctx=JSON.parse(o.prompt.split('\n').at(-1))
    return {text:JSON.stringify(await response(ctx,++count))}
  }}
  const call=(a,opts={},id)=>pc.command(core,a,id,opts)
  const preview=async()=>{
    await call('windows')
    const f=await call('preview',{root:target.id,lane:'semantic'})
    return {...model,goal:'检查',limit:6,ticket:f.id,confirm:true}
  }
  const start=async opts=>{
    const r=await call('start',{...await preview(),...opts})
    await pc.finished
    return pc.show(r.id)
  }
  const grant=async r=>{
    await call('approve',{confirm:true,ticket:r.pending.ticket},r.id)
    await pc.finished
    return pc.show(r.id)
  }
  return {runtime,studio,core,pc,call,preview,start,grant,target}
}

test('changed window, changed contents, expired ticket and takeover all prevent dispatch',async t=>{
  for(const condition of ['title','hash','expire','takeover','worker']){
    const {pc,runtime,start,grant,target}=await fixture(t)
    const r=await start()
    if(condition==='title')target.title='另一个页面'
    if(condition==='hash')runtime.hash='b'
    if(condition==='worker')runtime.worker=()=>({})
    if(condition==='expire')pc.pending.expires=0
    if(condition==='takeover')pc.stop()
    if(['title','hash'].includes(condition))assert.equal((await grant(r)).state,'paused')
    else await assert.rejects(grant(r))
    assert.equal(runtime.dispatched,0)
    pc.stop()
  }
})

test('uncertain input is never retried, restart drops approvals and preserves budget',async t=>{
  const {pc,runtime,studio,start,grant,core}=await fixture(t)
  runtime.status='uncertain'
  const r=await start()
  const result=await grant(r)
  assert.equal(result.state,'uncertain')
  assert.equal(result.calls,1)
  const next=new Computer(studio,runtime)
  await assert.rejects(next.command(core,'approve',r.id,{ticket:r.pending.ticket,confirm:true}))
  await next.command(core,'windows')
  const frame=await next.command(core,'preview',null,{root:'window',lane:'semantic'})
  const params={...r.model,ticket:frame.id,confirm:true}
  await assert.rejects(next.command(core,'resume',r.id,params),/人工检查/)
  await next.command(core,'resume',r.id,{...params,checked:true})
  await next.finished
  assert.equal(next.show(r.id).calls,2)
  assert.equal(runtime.dispatched,1)
  const restart=new Computer(studio,runtime)
  assert.equal(restart.show(r.id).state,'paused')
  assert.equal(restart.show(r.id).pending,undefined)
  next.stop()
  pc.stop()
})

test('rejected operations can replan, fabricated assessment IDs are rejected, and the cap cannot be reset',async t=>{
  const {runtime,start,grant}=await fixture(t,(ctx,i)=>i===1?action:i===2?complete(ctx):i===3?{checks:[{pass:true,note:'假证据',id:'fake'}]}:
    i===4?complete(ctx):accept(ctx))
  runtime.status='refused'
  const done=await grant(await start({auto:true}))
  assert.equal(done.state,'review')
  assert.equal(done.calls,5)
  assert.equal(runtime.dispatched,1)
  assert.ok(done.events.some(e=>e.what==='重新规划'))
  const f=await fixture(t,()=>({answer:'不应成功',evidence:['fake']}))
  const limited=await f.start({limit:2})
  assert.equal(limited.state,'exhausted')
  assert.equal(limited.calls,2)
  await assert.rejects(f.call('resume',await f.preview(),limited.id))
})

test('takeover in a model request drops a late answer before a second call or approval',async t=>{
  const block=Promise.withResolvers()
  const started=Promise.withResolvers()
  const {pc,call,preview,runtime}=await fixture(t,async()=>{started.resolve();return block.promise})
  const r=await call('start',await preview())
  await started.promise
  await call('stop')
  block.resolve(action)
  await pc.finished
  assert.equal(pc.show(r.id).state,'paused')
  assert.equal(pc.show(r.id).pending,undefined)
  assert.equal(runtime.dispatched,0)
})

test('service bridge scopes, local chat and a restart during dispatch prevent replay',async t=>{
  const {studio,core,runtime,pc,start}=await fixture(t)
  const r=await start()
  pc.db.prepare("UPDATE computer_runs SET state='dispatch' WHERE id=?").run(r.id)
  const service=new Computer(studio,runtime,true)
  assert.equal(service.show(r.id).state,'uncertain')
  for(const a of ['install','launch','open','focus','remove'])await assert.rejects(service.command(core,a,null,{confirm:true}))
  await assert.rejects(service.command(core,'start',null,{files:true}),/系统服务/)
  await assert.rejects(service.command(core,'resume',r.id,{tools:true}),/系统服务/)
  assert.equal((await service.localPrompt('电脑任务：校对一句话')).draft,'校对一句话')
  assert.equal(await service.localPrompt('摘要中提到了立即接管'),undefined)
  assert.equal(runtime.dispatched,0)
})

test('visual clipboard operations recheck focus and do not paste unrelated contents',{skip:process.platform!=='win32'},async t=>{
  await Promise.all([true,false].map(async loseFocus=>{
    const {pc,call,grant,runtime,target}=await fixture(t,()=>({plan:['输入已确认文字'],action:{kind:'paste',text:'测试文本'}}))
    const log=[]
    const original=runtime.call.bind(runtime)
    runtime.clipboard=async text=>{
      log.push(['clipboard',text])
      if(loseFocus)target.focused=false
    }
    runtime.call=async(op,opts)=>{
      if(op==='observe')return {root:target.id,lane:'visual',state:randomUUID(),width:10,height:10,sha256:'a'.repeat(64)}
      if(op==='act')log.push([opts.action.action,opts.action.text])
      return original(op,opts)
    }
    await call('windows')
    const f=await call('preview',{root:target.id,lane:'visual'})
    const r=await call('start',{...f.models[0],goal:'输入',limit:5,ticket:f.id,confirm:true})
    await pc.finished
    const pending=pc.show(r.id)
    assert.equal(pending.pending.review.params.writeClipboard,true)
    assert.deepEqual(log,[])
    const done=await grant(pending)
    assert.deepEqual(log[0],['clipboard','测试文本'])
    if(loseFocus){
      assert.equal(log.length,1)
      assert.equal(done.state,'uncertain')
    }else{
      assert.deepEqual(log[1],['type_text','测试文本'])
      assert.equal(done.state,'receipt')
    }
  }))
})

test('tool pins and file hashes are rechecked immediately before dispatch',async t=>{
  for(const kind of ['browser','read']){
    const root=await mkdtemp(join(tmpdir(),'pc-changed-'))
    t.after(async()=>{if(dirname(root)===tmpdir())await rm(root,{recursive:true,force:true})})
    const path='notes.txt'
    await writeFile(join(root,path),'original')
    const op=kind==='read'?{kind,path}:{kind,input:'https://example.org/'}
    const {studio,start,grant}=await fixture(t,()=>({plan:['核对资料'],action:op}))
    studio.tasks.config.workspace=root
    let executed=0
    const meta={version:'1'}
    Object.assign(studio.plugins,{home:root,list:()=>[{id:'browser',state:'ready'}],row:()=>({meta}),
      command:async()=>{executed++;return {result:'demo'}}})
    const pending=await start({tools:true,files:true})
    assert.equal(pending.state,'approval')
    meta.version='2'
    await writeFile(join(root,path),'changed')
    const paused=await grant(pending)
    assert.equal(paused.state,'paused')
    assert.equal(paused.events.some(e=>e.key),false)
    assert.equal(executed,0)
  }
})

test('a shared file can inform a new window observation until takeover without entering the task log',async t=>{
  const root=await mkdtemp(join(tmpdir(),'pc-flow-'))
  t.after(async()=>{if(dirname(root)===tmpdir())await rm(root,{recursive:true,force:true})})
  const path='check.txt'
  await writeFile(join(root,path),'private-test-body')
  const contexts=[]
  const {studio,pc,call,start,grant,preview}=await fixture(t,(ctx,i)=>{
    contexts.push(ctx)
    if(i===1)return {plan:['核对资料'],action:{kind:'read',path}}
    if(i===2)return {plan:['返回窗口'],action:{kind:'observe'}}
    return action
  })
  studio.tasks.config.workspace=root
  const receipt=await grant(await start({files:true,limit:8}))
  assert.equal(receipt.state,'receipt')
  assert.equal(contexts.length,1)
  const share=async row=>{
    await call('share',{confirm:true,ticket:row.pending.ticket},row.id)
    await pc.finished
    return pc.show(row.id)
  }
  const observed=await share(receipt)
  assert.equal(observed.pending.review.kind,'observation')
  assert.equal(contexts[1].receipt.output,'private-test-body')
  const next=await share(observed)
  assert.equal(next.state,'approval')
  assert.match(contexts[2].shared[0].excerpt,/private-test-body/)
  await call('stop')
  assert.doesNotMatch(JSON.stringify(pc.show(receipt.id)),/private-test-body/)
  await call('resume',await preview(),receipt.id)
  await pc.finished
  assert.equal(pc.show(receipt.id).files,false)
  assert.deepEqual(contexts[3].shared,[])
})

test('work files use host verification and tools cannot exceed the selected scope',async t=>{
  const root=await mkdtemp(join(tmpdir(),'pc-work-'))
  t.after(async()=>{if(dirname(root)===tmpdir())await rm(root,{recursive:true,force:true})})
  const studio={tasks:{config:{workspace:root}}}
  const op={kind:'create',path:'summary.txt',content:'核对完成'}
  const signal=new AbortController().signal
  assert.throws(()=>prepareAction(studio,{files:false},{},op))
  assert.throws(()=>prepareAction(studio,{tools:[]},{},{kind:'command',command:'unknown'}))
  assert.throws(()=>prepareAction(studio,{files:true},{},{...op,path:'../outside.txt'}))
  const run={files:true}
  const create=prepareAction(studio,run,{},op)
  assert.equal((await create.run(signal)).verified,true)
  assert.equal(await readFile(join(root,op.path),'utf8'),op.content)
  await assert.rejects(create.run(signal))
  const read=prepareAction(studio,run,{},{kind:'read',path:op.path})
  await writeFile(join(root,op.path),'changed')
  await assert.rejects(read.run(signal))
})
