// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {join} from 'node:path'
import {randomUUID} from 'node:crypto'
import {sandbox} from './fixture.mjs'
import {openConsole} from '../src/web.mjs'
import {companion} from '../src/pet-bridge.mjs'
const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('independent Web sends, body search, file trays, choices, return to quote and jump to pet draft',{skip:!driver,timeout:65000},async t=>{
  const f=await sandbox(t,(_,prompt)=>({role:'assistant',content:prompt.includes('选择格式')?
    '```opencot-question\n{"question":"希望用什么格式？","choices":["清单","表格"]}\n```':'已记录。'}))
  await f.run([...f.init,'--auth','none']);await f.run(['start'])
  const pet=companion(f.home)
  const send=(session,prompt)=>pet({op:'send',session,prompt,requestId:randomUUID()})
  await send('weekly-alpha','稿件里有独特词语墨蓝鲸。')
  await send('weekly-beta','做另一件事。')
  const app=await openConsole(f.home,0)
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>{f.release.resolve();await browser.close();await app.close()})
  const p=await browser.newPage({viewport:{width:1260,height:830}})
  const errors=[]
  p.setDefaultTimeout(9000)
  p.on('pageerror',e=>errors.push(e.message))
  await p.goto(app.url);await p.click('[data-page=conversation]');await p.waitForSelector('[data-key=weekly-alpha]')
  const ready=()=>p.waitForSelector('#thread-model:enabled')
  const fill=async msg=>{await ready();await p.fill('#compose textarea',msg);await p.press('#compose textarea','Enter')}
  await p.fill('#thread','weekly');await p.press('#thread','Enter')
  await p.waitForSelector('.ib-list mark')
  assert.equal(await p.innerText('#current-name'),'主会话')
  await p.fill('#thread','墨蓝鲸')
  await p.waitForSelector('.ib-list [data-anchor]')
  await p.press('#thread','Enter');await p.waitForSelector('.stream mark')
  assert.equal(await p.innerText('#current-name'),'weekly-alpha')
  await fill('hold-this-turn')
  await f.blocked.promise
  await p.click('[data-key=weekly-beta]')
  await fill('请选择格式')
  await p.waitForSelector('.ib-question')
  await p.locator('.ib-question button').first().click()
  assert.equal(await p.inputValue('#compose textarea'),'补充回答：清单')
  await p.press('#compose textarea','Enter')
  await p.waitForSelector('[data-msg=source]')
  await p.click('[data-msg=source]')
  await p.waitForSelector('.ib-found')
  await p.setInputFiles('#ct-file',['one','two'].map(x=>({name:x+'.txt',mimeType:'text/plain',buffer:Buffer.from(x)})))
  await p.waitForSelector('#ct-preview .upload:nth-child(2)')
  await p.click('[data-key=weekly-alpha]')
  await p.waitForSelector('#ct-live button')
  assert.equal(await p.locator('.upload').count(),0)
  await p.click('#ct-live button')
  await p.click('[data-key=weekly-beta]')
  await ready()
  await p.locator('[data-do=ct-remove]').first().click()
  assert.equal(await p.locator('.upload').count(),1)
  if(process.env.OPENCOT_TEST_CAPTURES)await p.screenshot({path:join(process.env.OPENCOT_TEST_CAPTURES,'parallel.png')})
  f.release.resolve()
  const draftId=randomUUID(),session='weekly-beta',draft='交接验证'
  await p.goto('about:blank')
  await p.goto(app.renew({session,draft,draftId}))
  await ready();await p.reload()
  await ready()
  assert.equal(await p.inputValue('#compose textarea'),draft)
  await p.press('#compose textarea','Enter')
  await p.waitForSelector('.mine:last-of-type, #thread-model:enabled')
  await p.waitForFunction(()=>document.querySelectorAll('.md-reply').length>=4)
  assert.ok((await pet({op:'state',session,draftId})).draftSent)
  assert.deepEqual(errors,[])
})
