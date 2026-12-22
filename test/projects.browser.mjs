// SPDX-License-Identifier: MIT
import {createRequire} from 'node:module'
import test from 'node:test'
import assert from 'node:assert/strict'
import {sandbox} from './fixture.mjs'
import {openConsole} from './web-tls.mjs'
import {request} from '../src/ipc.mjs'

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('Chrome: create, schedule, authorize an exact DM, revoke, sleep and wake a project',{skip:!driver,timeout:80000},async t=>{
  const {run,init,home,calls}=await sandbox(t)
  await run([...init,'--auth','none'])
  await run(['start'])
  const channel=(action,options)=>request(home,'plugin',{action,id:'loopback',options})
  for(const a of ['install','configure','enable','probe'])await channel(a,{})
  await channel('inject',{text:'start'})
  const w=await openConsole(home,0)
  t.after(()=>w.close())
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(()=>browser.close())
  const p=await browser.newPage()
  p.setDefaultTimeout(9800)
  const click=op=>p.click('[data-do=dq-pr-'+op+']')
  const submit=async()=>{
    await p.click('#dq-form button[type=submit]')
    await p.locator('dialog').waitFor({state:'hidden'})
  }
  const confirm=async()=>{
    await p.click('dialog [data-do=confirm]')
    await p.locator('dialog').waitFor({state:'hidden'})
  }
  await p.goto(w.url)
  await p.click('[data-page=dispatch]')
  await click('create')
  await p.fill('#dq-form [name=name]','研究<em>材料</em>')
  await p.fill('#dq-form [name=note]','未公开的计划')
  await submit()
  await click('show')
  assert.equal(await p.locator('dialog pre em').count(),0)
  await click('schedule')
  await p.fill('[name=steps]','先了解情况')
  await p.fill('[name=due]',new Date(Date.now()+3*86400000).toISOString().slice(0,16))
  await submit()
  await click('show')
  await click('grant')
  assert.ok(!(await p.locator('dialog').innerText()).includes('未公开的计划'))
  await p.fill('[name=excerpt]','明天接力')
  await p.check('[name=relay]')
  await submit()
  await p.setViewportSize({width:390,height:840})
  await click('show')
  await p.locator('dialog').getByText('明天接力',{exact:false}).waitFor()
  assert.equal(await p.locator('dialog').evaluate(el=>el.scrollWidth>el.clientWidth+2),false)
  await click('revoke')
  await confirm()
  await click('show')
  await click('pause')
  await submit()
  await click('show')
  await click('wake')
  await confirm()
  const {projects}=await run(['project','list'])
  assert.equal(projects[0].phase,'open')
  assert.equal(projects[0].items.length,1)
  assert.equal((await run(['project','show',projects[0].id])).grants.length,0)
  assert.ok(calls.length<=1)
})
