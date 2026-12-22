// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createHash} from 'node:crypto'
import {mkdtemp,readFile,rm} from 'node:fs/promises'
import {dirname,join,resolve} from 'node:path'
import {pathToFileURL} from 'node:url'
import {tmpdir} from 'node:os'
import {prepareExtension} from '../src/connections.mjs'
import {Work} from '../src/work.mjs'
import {DatabaseSync} from 'node:sqlite'

const signal=new AbortController().signal
const url='https://fixture.invalid/'
const sha=bytes=>createHash('sha256').update(bytes).digest('hex')
const click={action:'click',role:'button',name:'Submit',post:'/submit',receipt:{selector:'#result',value:'ID-42'}}
const approved={url,allowPost:true,steps:[click]}
const read={action:'read',selector:'p'}
const mock=(request,home,installed='1.2.0')=>({
  home,list:()=>[{id:'browser',installed,state:'ready'}],binding:()=>null,
  workers:new Map([['browser',{state:'ready',request}]])
})
const prepare=(plugins,input)=>prepareExtension(plugins,'browser_flow',input)
async function fixture(t){
  const parent=resolve(tmpdir()),dir=await mkdtemp(join(parent,'oc-browser-proof-'))
  assert.equal(dirname(dir),parent)
  t.after(()=>rm(dir,{force:true,recursive:true,maxRetries:3}))
  return dir
}

test('browser approval is exact, single-use and rejects ambiguous targets before dispatch',async()=>{
  let calls=0
  const plugins=mock(async()=>{calls++})
  for(const input of [
    {url:'https://user@fixture.invalid/',steps:[read]},
    {url:'https://127.0.0.1/',steps:[read]},
    {url:'https://fixture.invalid:4433/',steps:[read]},
    {url,steps:[{action:'open',tab:'main',value:'/second'}]},
    {url,steps:[{action:'switch',tab:'missing'}]},
    {url,steps:[{action:'download',value:'//else.invalid'}]},
    {url,steps:[{action:'fill',selector:'input[type=password]',value:'blocked'}]},
    {url,steps:[{action:'read',role:'button',selector:'button',name:'Submit'}]},
    {url,steps:[click]},
    {...approved,steps:[click,click]},
    {...approved,steps:[{...click,receipt:{}}]},
    {...approved,steps:[{...click,post:'//else.invalid/submit'}]},
    {...approved,headers:{Cookie:'x'}},
    {...approved,steps:[read]},
  ])assert.throws(()=>prepare(plugins,input))
  assert.throws(()=>prepare(mock(null,null,'1.1.0'),approved),/1\.2\.0/)
  const action=prepare(plugins,approved)
  assert.equal(action.review.destination,url+'submit')
  action.review.parameters.steps[0].post='/changed'
  await assert.rejects(action.run(signal))
  assert.equal(calls,0)
})

test('the host verifies download bytes and expected hash before saving a fresh file',async t=>{
  const home=await fixture(t)
  const bytes=Buffer.from('a,b\n1,2')
  const sha256=sha(bytes)
  const args={url,steps:[{action:'download',value:'/export',sha256}]}
  const receipts=[{action:'download',status:200,step:0,tab:'main',sha256,bytes:bytes.length}]
  const fake=b=>mock(async()=>({status:'completed',verified:true,receipts,download:b.toString('base64'),results:[]}),home)
  await assert.rejects(prepare(fake(Buffer.from('a,b\n1,3')),args).run(signal))
  await assert.rejects(prepare(fake(bytes),{url,steps:[{...args.steps[0],sha256:sha('other')}]}).run(signal))
  const download=prepare(fake(bytes),args)
  const result=await download.run(signal)
  assert.equal(result.download.sha256,sha256)
  assert.equal(result.download.size,bytes.length)
  assert.deepEqual(await readFile(result.download.file),bytes)
  await assert.rejects(download.run(signal))
})

test('missing receipt, wrong receipt or lost connection after POST cannot report success',async()=>{
  for(const receipt of [[],[{action:'post',id:'ID-41',status:201,step:0,sha256:sha('rsp')}],null]){
    let calls=0
    const op=prepare(mock(async()=>{
      calls++
      if(!receipt)throw Error('network')
      return {status:'completed',verified:true,results:[],receipts:receipt}
    }),approved)
    const reply=await op.run(signal)
    assert.equal(reply.status,'uncertain')
    assert.equal(reply.retry,false)
    await assert.rejects(op.run(signal))
    assert.equal(calls,1)
  }
})

test('local execution stops at the first unconfirmed browser submission',async t=>{
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const plugins=mock(async()=>{throw Error('lost')})
  plugins.catalog=new Map()
  plugins.studio={prepare:(core,action,args)=>prepareExtension(plugins,action,args),visible:()=>'',catalog:new Map()}
  const home=await fixture(t)
  const work=new Work({profile:'test',config:{workspace:home},db},plugins)
  const core={home}
  const turn=work.start(core,'main','thread','demo')
  const packet={toolName:'work_extension',runId:turn.id,invocationId:'post-1',
    scope:{workspaceId:'agent',sessionId:'thread'},arguments:{action:'browser_flow',input:JSON.stringify(approved)}}
  const done=work.invoke(core,packet)
  work.command('approve','main',turn.pending.view.id)
  assert.equal((await done).ok,false)
  assert.equal(turn.stop,'uncertain')
  await assert.rejects(work.invoke(core,{...packet,invocationId:'post-2'}))
  work.finish(turn,'completed')
  assert.equal(work.status('main').state,'uncertain')
})

test('browser cancellation targets only the matching temporary session',async()=>{
  const control=new AbortController(),pending=Promise.withResolvers()
  const calls=[]
  const task=prepare(mock(async(type,v)=>{
    if(type==='flow'){calls.push(v.token);return pending.promise}
    assert.equal(type,'cancelFlow')
    calls.push(v)
    pending.reject(Error('cancelled'))
  }),approved)
  const done=task.run(control.signal)
  control.abort()
  assert.equal((await done).status,'uncertain')
  assert.equal(calls.length,2)
  assert.equal(calls[0],calls[1])
})

const sdk=process.env.OPENCOT_TEST_CHANNEL_SDK
test('host and browser adapter verify same-origin draft, digest and download together',
  {skip:!sdk||!process.env.OPENCOT_TEST_CHROME},async t=>{
    const home=await fixture(t)
    const {flow}=await import(pathToFileURL(join(sdk,'plugins','browser.mjs')))
    const bytes=Buffer.from('id,amount\n100,6.00')
    const html='<label>Note<input></label>'
    const plugins=mock(async(type,input)=>flow(input,async u=>u.pathname==='/data'?
      {responseCode:200,body:bytes.toString('base64')}:
      {responseCode:200,responseHeaders:[{name:'Content-Type',value:'text/html'}],body:Buffer.from(html).toString('base64')}),home)
    const op=prepare(plugins,{url,steps:[
      {action:'fill',role:'textbox',name:'Note',value:'draft'},
      {action:'verify',selector:'input',value:'draft'},
      {action:'download',value:'/data',sha256:sha(bytes)}
    ]})
    const result=await op.run(signal)
    assert.equal(result.verified,true)
    assert.equal(result.receipts.length,2)
    assert.deepEqual(await readFile(result.download.file),bytes)
  })
