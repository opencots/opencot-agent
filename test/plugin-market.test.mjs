// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createPublicKey,generateKeyPairSync,sign} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {PluginMarket} from '../src/plugin-market.mjs'
import {inspect,signedBytes} from '../src/plugin-bundle.mjs'
import {loadPackage,parseRef} from '../src/plugin-source.mjs'
import {examples} from '../src/plugin-examples.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'

const yes={confirm:true}
const key=()=>generateKeyPairSync('ed25519').privateKey
const base=examples[0].bundle.manifest
function signed(privateKey,patch={}){
  const manifest={...base,repository:'example/plugin',name:'Sample',id:'sample',...patch}
  return {manifest,publicKey:createPublicKey(privateKey).export({type:'spki',format:'der'}).toString('base64'),
    signature:sign(null,signedBytes(manifest),privateKey).toString('base64')}
}

function setup(t,options={}){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const host={tasks:{db,profile:'test'},workers:new Map(),studio:{catalog:new Map()}}
  const market=new PluginMarket(host,options)
  const cmd=(action,id,opts=yes)=>market.command(action,id,opts)
  const review=bundle=>cmd('review',null,{bundle})
  const install=async bundle=>{
    const p=await review(bundle)
    return cmd('install',p.id,{...yes,review:p.review,author:p.author})
  }
  return {db,market,cmd,review,install,host}
}

test('signed plugin requires exact reviewed key, keeps pin after uninstall and verifies cached bytes before use',async t=>{
  const {cmd,db,install,review}=setup(t)
  const privateKey=key(),bundle=signed(privateKey)
  const p=await review(bundle)
  await assert.rejects(cmd('install',p.id,{...yes,review:p.review,author:'wrong'}),/指纹/)
  await assert.rejects(cmd('install',p.id,{...yes,review:p.review,author:p.author}),/过期/)
  const approved=await install(bundle)
  assert.equal(approved.enabled,false)
  await assert.rejects(cmd('run',p.id,{...yes,text:'abc'}),/启用/)
  await cmd('enable',p.id)
  assert.equal((await cmd('run',p.id,{...yes,text:' a \na\nb'})).result,'1. a\n2. b')
  const current=JSON.parse(db.prepare('SELECT current FROM external_packages').get().current)
  current.bundle.manifest.steps=['upper']
  db.prepare('UPDATE external_packages SET current=?').run(JSON.stringify(current))
  await assert.rejects(cmd('run',p.id,{...yes,text:'a'}),/签名/)
  await cmd('uninstall',p.id)
  await assert.rejects(review(signed(key())),/固定/)
  assert.deepEqual((await cmd('list')).packages,[])
})

test('sealed reviews cannot cross profiles, mutate after preview, install twice, or replace a pinned version',async t=>{
  const {cmd,review,install,host}=setup(t)
  const author=key(),bundle=signed(author)
  const p=await review(bundle)
  const other=new PluginMarket({...host,tasks:{...host.tasks,profile:'different'}})
  const approve={...yes,review:p.review,author:p.author}
  await assert.rejects(other.command('install',p.id,approve),/过期/)
  bundle.manifest.steps=['upper']
  assert.deepEqual((await cmd('install',p.id,approve)).steps,base.steps)
  await assert.rejects(cmd('install',p.id,approve),/过期/)
  await assert.rejects(install(signed(author,{steps:['upper']})),/同版本/)
  const newer=signed(author,{version:'1.1.0',steps:['upper']})
  const oldReview=await review(newer)
  assert.equal(oldReview.upgrade,true)
  await cmd('enable',p.id)
  await assert.rejects(cmd('install',p.id,{...yes,author:p.author,review:oldReview.review}),/过期/)
  const upgraded=await install(newer)
  assert.equal(upgraded.enabled,false)
  assert.ok(upgraded.rollback)
  const prior=await cmd('rollback',p.id)
  assert.equal(prior.version,'1.0.0')
  assert.equal(prior.enabled,false)
  await assert.rejects(install(signed(author,{version:'1.0.9'})),/低版本/)
  assert.equal((await install(newer)).version,'1.1.0')
})

test('only exact signed, enabled local tool dependencies can run; reject unsupported hosts and catalog collisions',async t=>{
  const {cmd,install}=setup(t)
  const author=key(),dep=signed(author,{id:'nested',steps:['upper']})
  const parent=signed(author,{requires:{agent:'0.9.20',plugins:{nested:'1.0.0'}},steps:['use:nested','trim']})
  await assert.rejects(install(parent),/依赖/)
  await install(dep)
  await install(parent)
  await assert.rejects(cmd('enable','sample'),/启用/)
  await cmd('enable','nested')
  await cmd('enable','sample')
  assert.equal((await cmd('run','sample',{...yes,text:' aBc'})).result,'ABC')
  await assert.rejects(cmd('uninstall','nested'),/停用/)
  await cmd('disable','sample')
  await install(signed(author,{id:'nested',version:'2.0.0'}))
  await cmd('enable','nested')
  await assert.rejects(cmd('enable','sample'),/指定版本/)
  await assert.rejects(install(signed(author,{id:'future',requires:{agent:'99.0.0',plugins:{}}})),/更高版本/)
  await assert.rejects(install(signed(author,{id:'feishu'})),/内置/)
})

test('GitHub review pins immutable bytes, no redirects or unbounded fetches, update checks never replace installed code',async t=>{
  let commit='1'.repeat(40)
  const author=key()
  let bundle=signed(author)
  const calls=[]
  const fetcher=async(url,options)=>{
    calls.push(url)
    assert.equal(options.redirect,'error')
    assert.equal(options.credentials,'omit')
    if(url==='https://api.github.com/repos/example/plugin/commits/main')return new Response(commit)
    assert.equal(url,'https://raw.githubusercontent.com/example/plugin/'+commit+'/lib/opencot.plugin.json')
    return Response.json(bundle)
  }
  const {cmd}=setup(t,{fetcher})
  const ref='github:example/plugin/lib@main'
  const p=await cmd('review',null,{ref})
  assert.equal(p.ref,'github:example/plugin/lib@'+commit)
  assert.equal(p.author,inspect(bundle).author)
  commit='2'.repeat(40)
  bundle=signed(author,{version:'1.0.1'})
  const installed=await cmd('install',p.id,{...yes,review:p.review,author:p.author})
  assert.equal(calls.length,2)
  assert.equal(installed.version,'1.0.0')
  assert.equal((await cmd('updates')).updates[0].available,'1.0.1')
  assert.equal((await cmd('list')).packages[0].version,'1.0.0')
  for(const invalid of ['http://127.0.0.1','github:me/repo/../s','github:a/b@v1?','github:x/y/#xyz','github:user:pass@host/repo'])
    assert.throws(()=>parseRef(invalid))
  const pinned='github:example/plugin@'+commit
  await assert.rejects(loadPackage({ref:pinned},async()=>new Response('0'.repeat(65537))),/过大/)
  await assert.rejects(loadPackage({ref:pinned},async()=>Response.json(examples[0].bundle)),/仓库/)
})

for(const stale of [false,true])test('batch review binds bytes and '+(stale?'rolls back a partially applied stale plan':'commits once and leaves updates disabled'),async t=>{
  const author=key()
  let version='1.0.0'
  const fetcher=async url=>{
    if(url.startsWith('https://api.'))return new Response('1'.repeat(40))
    return Response.json(signed(author,{id:url.split('/').at(-2),version}))
  }
  const {cmd}=setup(t,{fetcher})
  for(const id of ['first','second']){
    const p=await cmd('review',null,{ref:'github:example/plugin/'+id+'@main'})
    await cmd('install',id,{...yes,review:p.review,author:p.author})
    await cmd('enable',id)
  }
  version='1.0.1'
  const {ticket,packages}=await cmd('batch-review')
  assert.equal(packages.length,2)
  assert.ok(packages.every(x=>x.digest&&!x.review&&x.previousVersion==='1.0.0'))
  version='1.0.2'
  await assert.rejects(cmd('batch-apply',ticket,{}),/确认/)
  if(stale){
    await cmd('disable','second')
    await assert.rejects(cmd('batch-apply',ticket),/过期/)
    assert.ok((await cmd('list')).packages.every(x=>x.version==='1.0.0'&&!x.rollback))
    assert.equal((await cmd('list')).packages[0].enabled,true)
  }else{
    const result=await cmd('batch-apply',ticket)
    assert.ok(result.packages.every(x=>x.version==='1.0.1'&&!x.enabled&&x.rollback))
    assert.equal((await cmd('rollback','first')).version,'1.0.0')
  }
  await assert.rejects(cmd('batch-apply',ticket),/过期/)
})

test('channel plugins preview first, validate the same bound DM again and consume the send token once',async t=>{
  const {cmd,host,install}=setup(t)
  const events=[]
  let address={session:'a',binding:'b',run:'first'}
  host.destination=()=>address
  host.push=(binding,dispatch,text)=>{events.push({binding,dispatch,text});return true}
  const p=await install(examples[2].bundle)
  await cmd('enable',p.id)
  const preview=()=>cmd('run',p.id,{...yes,text:'one\ntwo'})
  assert.equal((await preview()).available,false)
  host.workers.set('loopback',{state:'ready'})
  const first=await preview()
  assert.equal(first.result,'- one\n- two')
  assert.equal(events.length,0)
  address={...address,run:'second'}
  await assert.rejects(cmd('send',p.id,{...yes,delivery:first.delivery}),/绑定/)
  const {delivery}=await preview()
  await cmd('send',p.id,{...yes,delivery,text:'changed'})
  await assert.rejects(cmd('send',p.id,{...yes,delivery}),/过期/)
  assert.equal(events.length,1)
  assert.equal(events[0].text,first.result)
  assert.match(events[0].dispatch,/^owner-/)
})

test('catalog refresh is passive, filters unexpected origins and binds previews to the advertised digest',async t=>{
  const author=key()
  let bundle=signed(author),requests=0
  const {cmd,market}=setup(t,{fetcher:async()=>{
    requests++
    return Response.json(bundle)
  }})
  const ref='github:example/plugin@'+'a'.repeat(40)
  const item={...inspect(bundle),ref}
  market.sync([null,{...item,id:'other',ref:'file:///ignored'},{...item,script:'ignored'}])
  const listings=(await cmd('catalog')).packages
  assert.equal(listings.length,examples.length+1)
  assert.equal(requests,0)
  assert.equal(listings.at(-1).script,undefined)
  assert.equal((await cmd('review',null,{ref})).author,item.author)
  bundle=signed(author,{version:'1.1.0'})
  await assert.rejects(cmd('review',null,{ref}),/目录/)
})

test('real CLI and chat load reviewed examples and isolated model skill without author code or tools',async t=>{
  const {home,init,run,calls}=await sandbox(t)
  await run(init)
  await run(['start'])
  const catalog=await run(['plugin','catalog'])
  assert.ok(catalog.packages.some(p=>p.id==='tidy-notes'))
  const install=async(index,ref)=>{
    const {bundle}=examples[index]
    const p=ref?await run(['plugin','review',ref]):await run(['plugin','review'],{input:JSON.stringify(bundle)})
    assert.equal(p.author,inspect(bundle).author)
    const {id,author,review}=p
    await run(['plugin','external-install',id,'--confirm'],{input:JSON.stringify({author,review})})
    await run(['plugin','external-enable',id,'--confirm'])
    return id
  }
  const id=await install(0,'builtin:tidy-notes')
  const result=await run(['plugin','external-run',id,'a\na','--confirm'])
  assert.equal(result.result,'1. a')
  assert.equal((await run(['chat','/plugin tidy-notes t\nt'])).reply,'1. t')
  assert.equal(calls.length,0)
  const skill=await install(1)
  await run(['plugin','external-run',skill,'local text','--confirm'])
  assert.equal(calls.length,1)
  assert.deepEqual(calls[0].tools,[])
  await run(['stop'])
  await run(['start'])
  const after=(await request(home,'plugin',{action:'external-list'})).packages
  assert.equal(after.length,2)
  assert.ok(after.every(p=>p.enabled))
})
