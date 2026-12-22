// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {openConsole} from './web-tls.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('Chrome: review a repeat suggestion, try it, adopt, schedule, cancel',{skip:!driver,timeout:90000},async t=>{
  const {run,home,init,calls}=await sandbox(t)
  await run([...init,'--auth','none'])
  await run(['start'])
  const w=await openConsole(home,0)
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>{await browser.close();w.close()})
  const page=await browser.newPage({viewport:{width:1280,height:920}})
  page.setDefaultTimeout(12000)
  const errors=[]
  page.on('pageerror',e=>errors.push(e.message))
  const click=key=>page.click('[data-do=x-'+key+']')
  const confirm=()=>page.click('dialog [data-do=confirm]')
  const submit=()=>page.click('#ext-form .dialog-actions button')
  try{
    await page.goto(w.url)
    await page.click('[data-page=plugins]')
    await page.click('[data-do=x-tab][data-id=studio]')
    await click('offer')
    await confirm()
    await page.getByText('关闭建议',{exact:true}).waitFor()
    await click('processes')
    await confirm()
    await page.getByText('关闭流程学习',{exact:true}).waitFor()
    assert.equal((await request(home,'studio',{action:'learning'})).processes,true)
    await click('processes')
    await confirm()
    await page.getByText('开启流程学习',{exact:true}).waitFor()
    assert.equal((await request(home,'studio',{action:'learning'})).processes,false)
    for(let i=0;i<3;i++)await request(home,'chat',{session:'main',prompt:'请帮我整理项目周报 '+i})
    await page.click('[data-do=x-tab][data-id=studio]')
    await click('workflow')
    await page.waitForSelector('#ext-form [name=example]')
    assert.equal(calls.length,3)
    await submit()
    await page.waitForSelector('.studio-run[data-state=completed]')
    await click('detail')
    await click('adoptTrial')
    await confirm()
    const active=page.locator('[data-do=x-enable][data-id^="flow-"]')
    await active.waitFor()
    assert.equal(calls.length,5)
    await active.click()
    if(await page.locator('dialog [data-do=confirm]').isVisible())await confirm()
    await click('routine')
    await page.fill('#ext-form textarea[name=input]','周报示例')
    await submit()
    await click('stopRoutine')
    await confirm()
    await page.getByText(/主人已结束计划/).waitFor()
    assert.equal(calls.length,5)
    assert.deepEqual(errors,[])
  }catch(e){
    const detail=await page.locator('#dialog-error').textContent({timeout:500}).catch(()=>'')
    assert.fail([e.message,detail,...errors].join(' '))
  }
})
