// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {join} from 'node:path'
import {sandbox} from './fixture.mjs'
import {openConsole} from '../src/web.mjs'
import {companion} from '../src/pet-bridge.mjs'
import {qr} from '../src/qr.mjs'

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('web and pet share the local owner card without copying QR or keys into chat',{skip:!driver,timeout:60000},async t=>{
  const f=await sandbox(t)
  await f.run(f.init);await f.run(['start'])
  const pet=companion(f.home),app=await openConsole(f.home,0)
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>{await browser.close();await app.close()})
  const p=await browser.newPage({viewport:{width:1220,height:820}})
  const errors=[]
  p.on('pageerror',err=>errors.push(err.message))
  p.setDefaultTimeout(9000)
  await p.goto(app.url);await p.click('[data-page=conversation]')
  const send=async q=>{
    await p.fill('#compose textarea',q)
    await p.click('#compose .primary')
    await p.waitForSelector('[data-step="review"]')
  }
  const snap=async name=>{if(process.env.OPENCOT_TEST_CAPTURES)await p.screenshot({path:join(process.env.OPENCOT_TEST_CAPTURES,'channel-'+name+'.png')})}
  await send('帮我连一下微信。')
  const card=(await pet({op:'setup-state',session:'main'})).card
  assert.equal(card.id,'wechat')
  await snap('review')
  await p.click('[data-step=cancel]')
  await p.waitForSelector('[data-stage=cancelled]')
  await p.click('[data-step=close]')
  await p.waitForSelector('#channel-setup',{state:'hidden'})
  await send('连接回环')
  await p.click('[data-step=review]')
  await p.waitForSelector('[data-stage=done]')
  assert.match(await p.innerText('#channel-setup'),/进程就绪/)
  await send('连接钉钉')
  await p.click('[data-step=review]')
  await p.fill('[data-field=clientSecret]','fixture-secret')
  assert.equal(await p.getAttribute('[data-field=clientSecret]','type'),'password')
  assert.ok(!await p.evaluate(()=>JSON.stringify(sessionStorage).includes('fixture-secret')))
  await p.click('[data-step=cancel]')
  await p.waitForSelector('[data-stage=cancelled]')
  await p.setViewportSize({width:390,height:760})
  // Mock the owner-only status response for layout. No login request leaves the machine.
  await p.route('**/api/plugin',async route=>{
    if(route.request().postDataJSON().action!=='setup-state')return route.continue()
    await route.fulfill({json:{card:{...card,state:'qr',text:'请用本人微信扫码并在手机上确认。',qr:qr('https://example.org/test-only').map(row=>row.map(Number).join('')),buttons:[{op:'refresh',label:'刷新二维码'},{op:'cancel',label:'取消'}]}}})
  })
  await p.reload()
  await p.waitForSelector('#channel-setup canvas')
  await snap('qr')
  assert.ok(await p.evaluate(()=>document.documentElement.scrollWidth<=innerWidth))
  assert.deepEqual(errors,[])
})
