// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {sandbox} from './fixture.mjs'
import {openConsole} from './web-tls.mjs'
import {cases} from '../src/evaluation.mjs'
const driver=process.env.OPENCOT_TEST_PLAYWRIGHT

test('Chrome: explicitly run and retrieve the engine baseline without exposing raw prompts',{skip:!driver,timeout:60000},async t=>{
  const values=cases.map(c=>JSON.stringify(c.answer))
  const {run,init,home,calls}=await sandbox(t,()=>({role:'assistant',content:values.shift()}))
  await run(init);await run(['start'])
  const web=await openConsole(home,0);t.after(()=>web.close())
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(()=>browser.close())
  const p=await browser.newPage({viewport:{width:1340,height:890}})
  p.setDefaultTimeout(14000)
  await p.goto(web.url)
  await p.click('[data-page=market]')
  await p.setViewportSize({width:390,height:820})
  await p.click('[data-do=mk-rt-evaluate]')
  assert.equal(calls.length,0)
  await p.click('dialog [data-do=confirm]')
  await p.getByText('评测结果',{exact:true}).waitFor()
  assert.match(await p.locator('dialog').innerText(),/3\/3/)
  await p.keyboard.press('Escape')
  await p.click('[data-do=mk-rt-history]')
  const history=await p.locator('dialog').innerText()
  assert.ok(history.includes('排序去重')&&!history.includes('A19'))
  assert.equal(calls.length,3)
})

test('Chrome: local dialog and paused goal require independent previews before running or switching',{skip:!driver,timeout:60000},async t=>{
  const {run,init,home,calls}=await sandbox(t)
  await run(init);await run(['start'])
  const web=await openConsole(home,0);t.after(()=>web.close())
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(()=>browser.close())
  const p=await browser.newPage({viewport:{width:1200,height:900}})
  p.setDefaultTimeout(12000)
  const errors=[]
  p.on('pageerror',err=>errors.push(err.message))
  await p.goto(web.url)
  await p.click('[data-page=market]')
  await p.click('[data-do=mk-rt-dialog]')
  await p.fill('#mk-form textarea','verify-local')
  await p.click('#mk-form button[type=submit]')
  await p.waitForSelector('[data-do=mk-rt-turn]')
  assert.equal(calls.length,0)
  await p.click('[data-do=mk-rt-turn]')
  await p.getByText('继续提问',{exact:true}).waitFor()
  await p.keyboard.press('Escape')
  const {id}=await run(['studio','goal'],{input:JSON.stringify({input:'check transfer'})})
  for(let i=0;i<20;i++){
    if((await run(['studio','show',id])).state==='interrupted')break
    await new Promise(resolve=>setTimeout(resolve,150))
  }
  await p.click('[data-page=plugins]')
  await p.click('[data-do=x-tab][data-id=studio]')
  await p.click('[data-do=x-detail][data-id="'+id+'"]')
  if(await p.locator('dialog [data-do=x-detail]').count())await p.click('dialog [data-do=x-detail]')
  await p.click('dialog [data-do=x-route]')
  await p.waitForSelector('.engine-routing select')
  assert.equal(await p.locator('.engine-routing select').count(),3)
  await p.click('#ext-form button')
  await p.waitForSelector('[data-do=x-switch]')
  assert.match(await p.locator('dialog').innerText(),/check transfer/)
  await p.click('[data-do=x-switch]')
  await p.getByText('引擎交接记录',{exact:true}).waitFor()
  assert.equal(calls.length,2)
  assert.deepEqual(errors,[])
})
