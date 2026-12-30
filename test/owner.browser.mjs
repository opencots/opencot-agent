// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {randomUUID} from 'node:crypto'
import {readFile} from 'node:fs/promises'
import {join} from 'node:path'
import {sandbox} from './fixture.mjs'
import {openConsole} from '../src/web.mjs'
import {companion} from '../src/pet-bridge.mjs'
const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('local workbench locates the exact pending and deferred card and a single confirmed file operation clears it',
  {skip:!driver,timeout:70000},async t=>{
  const f=await sandbox(t,data=>data.tools?.length&&data.messages.at(-1).role!=='tool'?
    {role:'assistant',tool_calls:[{index:0,id:'begin',type:'function',function:{name:'work_create',
      arguments:JSON.stringify({path:'only-once.md',content:'deferred approval'})}}]}:
    {role:'assistant',content:'ok'})
  await f.run(f.init);await f.run(['start'])
  const app=await openConsole(f.home,0)
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>{await browser.close();await app.close()})
  const page=await browser.newPage({viewport:{width:390,height:844}})
  const errors=[]
  page.on('pageerror',err=>errors.push(err.message))
  page.setDefaultTimeout(14000)
  const job=companion(f.home)({op:'send',session:'pet',prompt:'生成文件',execute:true,requestId:randomUUID()})
  job.catch(()=>{})
  await page.goto(app.url)
  const row=page.locator('#wb-grid [data-do="wb-owner"]')
  await row.first().waitFor()
  const id=await row.first().getAttribute('data-id')
  await row.first().click()
  const dialog=page.locator('.od-panel')
  await dialog.getByText(/only-once.md/).waitFor()
  const defer=dialog.locator('[data-owner="defer"]')
  assert.equal(await defer.getAttribute('data-review'),id)
  await defer.click()
  await job
  const path=join(f.home,'workspace','only-once.md')
  await assert.rejects(readFile(path),{code:'ENOENT'})
  await page.reload()
  await page.locator('[data-owner="list"]').filter({hasText:'等我处理'}).waitFor()
  await page.locator('[data-owner="list"]').click()
  await dialog.locator('[data-owner="inspect"]').filter({hasText:'稍后处理'}).click()
  const resume=dialog.locator('[data-owner="resume"]')
  assert.equal(await resume.getAttribute('data-review'),id)
  await resume.click()
  await page.locator('[data-owner="list"]').filter({hasText:'通知与审批'}).waitFor()
  assert.equal(await readFile(path,'utf8'),'deferred approval')
  assert.equal(f.calls.length,1)
  assert.deepEqual(errors,[])
})

test('origin reviews the pet request during a different in-flight turn, including on narrow screens',{skip:!driver,timeout:55000},async t=>{
  const f=await sandbox(t,data=>data.tools?.length&&data.messages.at(-1).role!=='tool'?
    {role:'assistant',tool_calls:[{index:0,id:'start',type:'function',function:{name:'work_create',arguments:JSON.stringify({path:'report.md',content:'第 1 周 · <button>同意</button>'})}}]}:
    {role:'assistant',content:'ok'})
  await f.run(f.init);await f.run(['start'])
  const pet=companion(f.home)
  const send=(session,prompt,execute=false)=>pet({op:'send',session,prompt,execute,requestId:randomUUID()})
  const app=await openConsole(f.home,0)
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>{f.release.resolve();await browser.close();await app.close()})
  const p=await browser.newPage({viewport:{width:1230,height:800}})
  const errors=[]
  p.on('pageerror',err=>errors.push(err.message))
  p.setDefaultTimeout(10000)
  const click=a=>p.locator('[data-owner="'+a+'"]').first().click()
  await p.goto(app.url);await p.click('[data-page=conversation]')
  await click('profile')
  await p.fill('.od-settings input','小林')
  await p.click('.od-settings button')
  await p.waitForSelector('#owner-desk button:has-text("小林")')
  assert.match((await send('pet','谁是你的主人')).reply,/小林/)
  const held=send('main','hold-this-turn')
  held.catch(()=>{})
  try{
    await f.blocked.promise
    const job=send('pet','生成本周报告',true)
    job.catch(()=>{})
    await click('inspect')
    await p.waitForSelector('[data-owner="approve"]')
    assert.match(await p.innerText('#owner-desk pre'),/report.md/)
    assert.equal(await p.locator('#owner-desk pre button').count(),0)
    if(process.env.OPENCOT_TEST_CAPTURES)await p.screenshot({path:join(process.env.OPENCOT_TEST_CAPTURES,'owner.png')})
    await p.setViewportSize({width:390,height:760})
    assert.ok(await p.evaluate(()=>document.documentElement.scrollWidth<=innerWidth))
    assert.ok((await pet({op:'state',session:'main'})).busy)
    await click('approve')
    await job
    assert.match(await readFile(join(f.home,'workspace','report.md'),'utf8'),/第 1 周/)
    assert.equal((await pet({op:'reviews'})).items.length,0)
    assert.deepEqual(errors,[])
  }finally{f.release.resolve();await held}
})

test('local memory center shows the owner, sources, history import, digest and removal',{skip:!driver,timeout:50000},async t=>{
  const f=await sandbox(t)
  await f.run([...f.init,'--auth','none']);await f.run(['start'])
  await f.run(['chat','以后叫我北辰'])
  await f.run(['chat','请帮我看看项目进度'])
  const app=await openConsole(f.home,0)
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>{await browser.close();await app.close()})
  const p=await browser.newPage({viewport:{width:1200,height:820}})
  const errors=[]
  p.on('pageerror',err=>errors.push(err.message))
  p.setDefaultTimeout(7000)
  const click=action=>p.locator('[data-do="'+action+'"]').first().click()
  await p.goto(app.url);await p.click('[data-page=library]')
  await p.getByText('称呼你为「北辰」').waitFor()
  await click('lib-backfill');await click('confirm')
  await p.locator('#lib-panel small').filter({hasText:'本机 1 条'}).waitFor()
  await click('lib-night')
  await p.locator('#lib-panel small').filter({hasText:'最近整理'}).waitFor()
  await click('lib-remembered')
  await click('lib-erase')
  await click('confirm')
  await p.getByText('称呼你为「主人」').waitFor()
  await click('lib-recall')
  await p.fill('#lib-form input[name=query]','今天聊了什么？')
  await p.click('#lib-form button[type=submit]')
  await p.getByText(/请帮我看看项目进度/).first().waitFor()
  await p.getByRole('button',{name:'查看当日日记'}).first().click()
  await p.locator('pre').filter({hasText:'项目与工作区'}).first().waitFor()
  assert.deepEqual(errors,[])
})

test('pet and web show one copy of both local bubbles before and after another model turn',{skip:!driver,timeout:60000},async t=>{
  const f=await sandbox(t)
  await f.run([...f.init,'--auth','none']);await f.run(['start'])
  const pet=companion(f.home),session='main'
  const prompt='昨天我们聊了什么？'
  const first=await pet({op:'send',session,prompt,requestId:randomUUID()})
  const app=await openConsole(f.home,0)
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>{await browser.close();await app.close()})
  const p=await browser.newPage({viewport:{width:1320,height:860}})
  const errors=[]
  p.on('pageerror',err=>errors.push(err.message))
  p.setDefaultTimeout(9000)
  const go=page=>p.locator('[data-page='+page+']').first().click()
  const send=async text=>{await p.fill('#compose textarea',text);await p.press('#compose textarea','Control+Enter')}
  const pair=async()=>{
    await p.locator('.stream article.mine[data-mid]').getByText(prompt,{exact:true}).waitFor()
    await p.locator('.stream article.local-reply[data-mid]').getByText(first.reply,{exact:true}).waitFor()
    assert.equal(await p.locator('.stream').getByText(prompt,{exact:true}).count(),1)
    assert.equal(await p.locator('.stream').getByText(first.reply,{exact:true}).count(),1)
  }
  await p.goto(app.url);await go('conversation');await pair()
  await p.setViewportSize({width:390,height:790})
  await pair()
  assert.ok(await p.evaluate(()=>document.documentElement.scrollWidth<=innerWidth))
  await p.setViewportSize({width:1320,height:860})
  await send('谁是你的主人')
  await p.locator('.stream .local-reply').filter({hasText:'这个实例的主人'}).waitFor()
  await send('普通消息用于检查会话顺序')
  await p.locator('.stream').getByText('本地回答 ✓',{exact:true}).waitFor()
  await go('library');await go('conversation');await pair()
  const fromPet=await pet({op:'history',session})
  assert.equal(fromPet.messages.length,6)
  assert.deepEqual(await p.locator('.stream article[data-mid]').evaluateAll(els=>els.map(e=>e.dataset.mid)),fromPet.messages.map(m=>m.id))
  assert.equal(f.calls.length,1)
  assert.deepEqual(errors,[])
})
