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
