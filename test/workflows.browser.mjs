// SPDX-License-Identifier: MIT
import {createRequire} from 'node:module'
import test from 'node:test'
import assert from 'node:assert/strict'
import {writeFileSync,mkdirSync,readFileSync,realpathSync} from 'node:fs'
import {dirname,join} from 'node:path'
import {sandbox} from './fixture.mjs'
import {openConsole} from './web-tls.mjs'

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('Chrome: generate a draft, inspect the graph, approve one write and inspect evidence',{skip:!driver,timeout:60000},async t=>{
  const spec={title:'季度汇总',steps:[{id:'a',op:'file',path:'sales.csv'},
    {id:'b',op:'sum',after:['a'],column:'金额'},{id:'c',op:'write',path:'out.json',after:['b']}]}
  const {home,run,init}=await sandbox(t,()=>({role:'assistant',content:JSON.stringify(spec)}))
  const root=join(realpathSync.native(dirname(home)),'data')
  mkdirSync(root)
  writeFileSync(join(root,'sales.csv'),'金额\n0.1\n0.2\n')
  await run([...init,'--auth','none','--workspace',root])
  await run(['start'])
  const w=await openConsole(home,0)
  t.after(()=>w.close())
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(()=>browser.close())
  const p=await browser.newPage()
  p.setDefaultTimeout(11000)
  const click=op=>p.click('[data-do=dq-flow-'+op+']')
  const submit=()=>p.click('#dq-form button[type=submit]')
  const closed=()=>p.locator('dialog').waitFor({state:'hidden'})
  await p.goto(w.url)
  await p.click('[data-page=dispatch]')
  await click('create')
  await p.fill('#dq-form [name=prompt]','汇总表格')
  await submit()
  await p.locator('#dq-form [name=spec]').waitFor()
  assert.ok((await p.inputValue('#dq-form [name=spec]')).includes('sales.csv'))
  await submit()
  await closed()
  await p.getByText('核对单步操作',{exact:false}).waitFor()
  await click('show')
  await p.setViewportSize({width:390,height:844})
  assert.ok((await p.innerText('dialog')).includes('0.30'))
  assert.equal(await p.locator('dialog').evaluate(el=>el.scrollWidth>el.clientWidth+2),false)
  await click('approve')
  await p.click('dialog [data-do=confirm]')
  await closed()
  await click('show')
  await p.locator('dialog .focus-entry').first().getByText('执行成功',{exact:false}).waitFor()
  assert.equal(JSON.parse(readFileSync(join(root,'out.json'),'utf8')).sum,'0.30')
})
