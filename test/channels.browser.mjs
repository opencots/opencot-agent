// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {join} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {openConsole} from '../src/web.mjs'
import {request} from '../src/ipc.mjs'

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('channel center isolates drafts, escapes content, searches, confirms destination and shows sent receipts',{skip:!driver,timeout:60000},async t=>{
  const f=await sandbox(t)
  await f.run(f.init);await f.run(['start'])
  const plugin=(action,options)=>request(f.home,'plugin',{action,id:'loopback',options})
  await plugin('install');await plugin('configure',{groups:['team']});await plugin('enable');await plugin('probe')
  await plugin('inject',{messageId:'1',text:'明天上午几点开会？'})
  await plugin('inject',{messageId:'2',text:'周报 <img src=x onerror=alert(1)>',group:true,conversationId:'team',topic:'weekly'})
  for(let i=0;i<80;i++){
    if((await plugin('inbox')).threads.filter(t=>t.status==='sent').length===2)break
    await wait(120)
  }
  const app=await openConsole(f.home,0)
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>{await browser.close();await app.close()})
  const p=await browser.newPage({viewport:{width:1220,height:814}})
  const errors=[]
  p.on('pageerror',err=>errors.push(err.message))
  p.setDefaultTimeout(10000)
  const snap=async name=>{if(process.env.OPENCOT_TEST_CAPTURES)await p.screenshot({path:join(process.env.OPENCOT_TEST_CAPTURES,'inbox-'+name+'.png')})}
  await p.goto(app.url);await p.click('[data-page=conversation]')
  await p.fill('#compose textarea','仅个人会话')
  await p.click('[data-ib=channels]')
  const open=term=>p.locator('.ch-list button').filter({hasText:term}).click()
  await open('群聊')
  await p.locator('.ch-in').filter({hasText:'周报'}).waitFor()
  assert.equal(await p.locator('.ch-in img').count(),0)
  await p.fill('.ch-editor textarea','群聊草稿')
  await open('私聊')
  await p.locator('.ch-in').filter({hasText:'几点'}).waitFor()
  assert.equal(await p.inputValue('.ch-editor textarea'),'')
  await p.fill('#ch-query','明天');await p.waitForSelector('.ch-stream mark')
  await p.fill('#ch-query','');await p.waitForSelector('.ch-stream mark',{state:'hidden'})
  await p.fill('.ch-editor textarea','明天上午十点，会前我会再提醒你。')
  let target
  p.once('dialog',async d=>{target=d.message();await d.dismiss()})
  await p.click('[data-ch=send]');assert.match(target,/私聊/)
  assert.equal((await plugin('queue')).messages.length,2)
  p.once('dialog',d=>d.accept())
  await p.click('[data-ch=send]')
  await p.locator('.ch-manual').filter({hasText:'已发送'}).waitFor()
  assert.equal((await plugin('queue')).messages.length,3)
  await snap('wide')
  await p.setViewportSize({width:375,height:744})
  await snap('mobile')
  assert.equal(await p.evaluate(()=>document.documentElement.scrollWidth),375)
  await p.click('.ch-menu');await open('群聊')
  await p.waitForSelector('.ch-editor textarea:enabled')
  assert.equal(await p.inputValue('.ch-editor textarea'),'群聊草稿')
  await p.click('.ch-menu');await p.click('[data-ib=mine]')
  await p.click('.ib-close-list')
  assert.equal(await p.inputValue('#compose textarea'),'仅个人会话')
  assert.deepEqual(errors,[])
})
