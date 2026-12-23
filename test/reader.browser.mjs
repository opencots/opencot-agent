// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {join,dirname} from 'node:path'
import {mkdir,writeFile} from 'node:fs/promises'
import {request} from '../src/ipc.mjs'
import {sandbox} from './fixture.mjs'
import {openConsole} from './web-tls.mjs'

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('Chrome: project Markdown, fold, jump to exact line, safe links and narrow screens',{skip:!driver,timeout:65000},async t=>{
  const reply='## 项目\n\n> 进展\n\n- [x] **读取**\n\n|名称|类型|内容|时间|版本|来源|\n|---|---|---|---|---|---|\n|一|二|三|四|五|六|\n\n`sample.js#L2`\n\n```js\nconst data=1\n```\n\n[官网](https://example.org/)\n\n'+('段落文字'.repeat(18)+'\n\n').repeat(26)
  const f=await sandbox(t,data=>data.messages.at(-1).role==='tool'?{role:'assistant',content:reply}:
    {role:'assistant',tool_calls:[{index:0,id:'read1',type:'function',function:{name:'work_text',arguments:JSON.stringify({input:'read sample.js'})}}]})
  await f.run(f.init);await f.run(['start'])
  const root=join(dirname(f.home),'Demo')
  await mkdir(root)
  await writeFile(join(root,'sample.js'),'// example\nconst data=1\n')
  await request(f.home,'folders',{action:'add',options:{path:root,confirm:true}})
  const w=await openConsole(f.home,0)
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>{await browser.close();await w.close()})
  const p=await browser.newPage({viewport:{width:1300,height:910}})
  const errors=[]
  await p.addInitScript(()=>Object.defineProperty(navigator,'clipboard',{value:{writeText:async s=>{window.copied=s}}}))
  p.on('pageerror',e=>errors.push(e.message))
  p.setDefaultTimeout(12500)
  await p.goto(w.url)
  await p.locator('[data-do=wb-chat]').first().click()
  await p.fill('#compose textarea','分析一下 Demo 项目')
  await p.click('#compose .primary')
  await p.locator('article[data-project] .md-body strong').waitFor()
  await p.click('[data-rd-fold]')
  await p.locator('.md-scroll td').first().waitFor()
  assert.equal(await p.locator('.hljs-keyword').first().innerText(),'const')
  await p.click('[data-rd-copy]')
  assert.equal(await p.evaluate(()=>window.copied),'const data=1')
  await p.click('.md-body [data-source]')
  await p.locator('.rd-panel .rd-target').waitFor()
  assert.equal(await p.locator('.rd-target').innerText(),'const data=1')
  await p.click('.rd-panel header button')
  await p.click('.rd-tools summary')
  await p.locator('.rd-tools [data-source]').waitFor()
  await p.click('[data-external]')
  await p.locator('.rd-panel .rd-content').waitFor()
  assert.equal(browser.contexts()[0].pages().length,1)
  await p.click('.rd-panel header button')
  await p.setViewportSize({width:390,height:780})
  assert.equal(await p.evaluate(()=>document.body.scrollWidth<=innerWidth),true)
  assert.deepEqual(errors,[])
})
