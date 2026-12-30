// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {mkdir,writeFile,rm,mkdtemp,readFile} from 'node:fs/promises'
import vm from 'node:vm'
import {examples} from '../src/plugin-examples.mjs'
import {inspect} from '../src/plugin-bundle.mjs'
import {PluginMarket} from '../src/plugin-market.mjs'
import {lintRegistry} from '../scripts/lint-plugins.mjs'
import {checkUpgrade,expandPackage,readiness} from '../src/plugin-compat.mjs'
import {contracts,contractFor,negotiate,checkReceipt,verifyVersion} from '../src/project-contracts.mjs'

test('offline author registry and runtime use the same signature, digest, dependency and permission rules',async t=>{
  const root=await mkdtemp(join(tmpdir(),'plugin-registry-'))
  t.after(()=>rm(root,{recursive:true,force:true}))
  const bundle=examples[0].bundle
  const item=inspect(bundle)
  const dir=join(root,item.id)
  const row={...item,ref:'github:'+item.repository+'/'+item.id}
  const publish=patch=>writeFile(join(root,'catalog.json'),JSON.stringify([{...row,...patch}]))
  await mkdir(dir)
  await publish({})
  await writeFile(join(dir,'opencot.plugin.json'),JSON.stringify(bundle))
  await assert.rejects(lintRegistry(root))
  await writeFile(join(dir,'CHANGELOG.md'),'## '+item.version+'\nInitial release')
  assert.equal((await lintRegistry(root,{against:root})).entries[0].state,'installable')
  await assert.rejects(lintRegistry(root,{agent:'0.1.0'}),/要求 Agent/)
  await assert.rejects(lintRegistry(root,{capabilities:[]}),/能力/)
  await publish({digest:'a'.repeat(64)})
  await assert.rejects(lintRegistry(root),/摘要/)
  await publish({version:'9.9.9'})
  await assert.rejects(lintRegistry(root),/目录/)
  assert.throws(()=>checkUpgrade({...item,digest:'b'.repeat(64)},item),/同版本/)
  await publish({})
  await writeFile(join(dir,'opencot.plugin.json'),JSON.stringify({...bundle,manifest:{...bundle.manifest,permissions:['global-route']}}))
  await assert.rejects(lintRegistry(root),/权限/)
  const requires={...item.requires,plugins:{[item.id]:item.version}}
  const dep={...item,id:'consumer',steps:['use:'+item.id],requires}
  const validate=m=>expandPackage(m,{agent:'1.0.0',active:true,resolve:()=>({meta:item,enabled:false})})
  assert.equal(readiness(dep,{validate,installed:true,enabled:true}).state,'blocked')
  assert.throws(()=>validate(dep),/启用依赖/)
})
test('offline cold boot explains signed discovery, activation, disablement and damage',async t=>{
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const host={tasks:{profile:'test',db},workers:new Map(),studio:{catalog:new Map()}}
  const offline={fetcher:()=>assert.fail('no network')}
  const market=new PluginMarket(host,offline)
  const {packages}=await market.command('catalog')
  const item=packages[0]
  assert.equal(item.compatibility.state,'installable')
  const {review}=await market.review({ref:item.offline})
  const install=market.install(item.id,{review,author:item.author})
  assert.equal(install.compatibility.state,'authorization')
  market.change('enable',market.row(item.id))
  const restored=new PluginMarket(host,offline)
  assert.equal(restored.list()[0].compatibility.state,'ready')
  restored.change('disable',restored.row(item.id))
  assert.equal(restored.list()[0].compatibility.state,'authorization')
  db.prepare("UPDATE external_packages SET current='{}'").run()
  assert.equal(restored.list()[0].compatibility.state,'blocked')
})
test('shared requests and receipts reject unsupported writes and permit old history; mobile projection is read-only',async()=>{
  const fixtures=JSON.parse(await readFile(new URL('../docs/project-contracts.json',import.meta.url)))
  assert.deepEqual(contracts,fixtures.contracts)
  for(const c of fixtures.cases){
    const {request,receipt,name}=c
    if(name==='legacy'){assert.deepEqual(negotiate(request,{}),{});continue}
    if(name==='projectProgress'){
      verifyVersion(name,receipt.projectProgress.version)
      assert.throws(()=>verifyVersion(name,2),/版本/)
      const code=await readFile(new URL('../remote/ui/connect.js',import.meta.url),'utf8')
      const context=vm.createContext({progressItems:[],progressCompatibility:{},t:s=>s,link:{paired:true},guest:false,
        roster:new Map([['one',{name:'one'}]]),titleOf:()=> 'approved',zh:true,projectLabels:{review:'Review'},countLabels:{review:'Review'}})
      vm.runInContext(code.slice(code.indexOf('function readProjects('),code.indexOf('function showProjects(')),context)
      context.readProjects(receipt.projectProgress)
      assert.equal(context.progressItems.length,1)
      assert.equal(context.progressItems[0].reference.length,8)
      context.readProjects({...receipt.projectProgress,version:2})
      assert.equal(context.progressItems.length,0)
      assert.match(context.progressCompatibility.textContent,/版本/)
      continue
    }
    assert.equal(contractFor(request),name)
    if(!['routeChecks','leadDispatch','accountReconciliation'].includes(name))assert.throws(()=>negotiate({...request,contractVersion:undefined},contracts,true),/版本/)
    assert.deepEqual(negotiate(request,contracts),{contractVersion:1})
    assert.equal(checkReceipt(request,receipt),receipt)
    assert.throws(()=>negotiate(request,{}),/历史/)
    assert.throws(()=>negotiate({...request,contractVersion:2},contracts),/版本/)
    assert.throws(()=>checkReceipt(request,{}),/勿重复/)
  }
})
