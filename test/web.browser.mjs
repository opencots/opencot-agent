// SPDX-License-Identifier: MIT
// Opt in with a path to playwright-core and a Chrome executable. No runtime dependencies.
import test from 'node:test'
import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { createInterface } from 'node:readline'
import { fileURLToPath } from 'node:url'
import { join } from 'node:path'
import { certificate, openConsole } from './web-tls.mjs'
import { sandbox } from './fixture.mjs'

const cli = process.env.TEST_AGENT_CLI || fileURLToPath(new URL('../src/cli.mjs', import.meta.url))
const driver = process.env.OPENCOT_TEST_PLAYWRIGHT
const captures = process.env.OPENCOT_TEST_CAPTURES

test('Chrome: initialize, launch, edit and run a reminder, monitor, back up, stop, sign out', { skip: !driver, timeout: 90000 }, async t => {
  const { home, run } = await sandbox(t)
  const { chromium } = createRequire(import.meta.url)(driver)
  const browser = await chromium.launch({ executablePath: process.env.OPENCOT_TEST_CHROME })
  const env = { ...process.env }
  delete env.OPENCOT_AGENT_API_KEY
  delete env.OPENCOT_AGENT_TELEGRAM_TOKEN
  const child = spawn(process.execPath, [cli, 'web', '--json', '--home', home], { windowsHide: true, env })
  t.after(async () => { child.kill(); await browser.close() })
  const [line] = await once(createInterface({ input: child.stdout }), 'line')
  const page = await browser.newPage({ viewport: { width: 1440, height: 920 } })
  const errors = []
  page.on('pageerror', e => errors.push(e.message))
  page.on('console', e => { if (e.type() === 'error') errors.push(e.text()) })
  page.setDefaultTimeout(7000)
  const capture = async name => {
    if (captures) await page.screenshot({ path: join(captures,name+'.png'), fullPage: true })
  }
  const click = selector => page.locator(selector).first().click()
  const press = action => click('[data-do="'+action+'"]:visible')
  const go = name => click('[data-page="'+name+'"]')
  const ready = async () => {
    await page.locator('body:not([aria-busy])').waitFor()
    assert.equal(await page.locator('#dialog-error:visible, #toast.bad:visible, #notice:visible').count(), 0,
      await page.locator('#dialog-error:visible, #toast.bad:visible, #notice:visible').allTextContents().then(v=>v.join(' ')))
  }
  const visible = sel => page.locator(sel).first().waitFor()
  try {
    await page.goto(JSON.parse(line).url)
    await visible('#config')
    assert.equal(new URL(page.url()).hash, '')
    await capture('setup')
    await click('#config button')
    await visible('[data-do=start]')
    await press('start')
    await visible('[data-do=new]')
    await go('tasks')
    await press('new')
    await page.fill('[name=name]','每日工作提醒')
    await page.selectOption('[name=kind]','message')
    await page.fill('[name=message]','查看工作清单 <img src=x onerror=alert(1)>')
    await capture('new-task')
    await click('#task [type=submit]')
    await ready()
    await press('pause')
    await ready()
    await click('.task-title')
    await visible('dialog .detail')
    assert.equal(await page.locator('dialog img').count(),0)
    await press('edit')
    await page.fill('[name=name]','每日工作清单')
    await page.selectOption('[name=mode]','every')
    await page.fill('[name=every]','2h')
    await click('#task [type=submit]')
    await ready()
    await press('resume')
    await ready()
    await press('run')
    await press('confirm')
    await ready()
    await page.getByText('执行成功',{exact:true}).first().waitFor({timeout:12000})
    await click('.task-title')
    await visible('details pre')
    assert.match(await page.textContent('details pre'),/工作清单/)
    await capture('detail')
    await press('close')
    await run(['task','add','--name','每周项目回顾','--cron','0 17 * * 5','--message','回顾'])
    await run(['task','add','--name','检查报告更新','--every','30m','--watch','report.txt'])
    await press('refresh')
    await ready()
    await page.fill('#query','每日')
    assert.equal(await page.locator('tbody tr').count(),1)
    await page.fill('#query','')
    await go('overview')
    await visible('#plot')
    await capture('overview')
    await page.setViewportSize({width:390,height:844})
    assert.equal(await page.evaluate(()=>document.body.scrollWidth),390)
    await capture('mobile')
    await press('menu')
    await go('health')
    await visible('.info')
    await page.setViewportSize({width:1280,height:870})
    await click('[data-id=workerRss]')
    await page.selectOption('#range','60')
    await capture('monitor')
    await go('maintenance')
    await visible('[data-id=create]')
    await click('[data-id=create]')
    await visible('[data-do=verify]')
    await press('verify')
    await ready()
    await capture('backups')
    await go('settings')
    await ready()
    await visible('#memory')
    await page.fill('#memory [name=clock]','03:12')
    await click('#memory button')
    await ready()
    assert.equal((await run(['status'])).scheduler.memory.clock,'03:12')
    await go('tasks')
    await click('.task-title')
    await press('cancel')
    await press('confirm')
    await ready()
    await visible('td .gray')
    await page.reload()
    await visible('[data-do=stop]')
    await press('stop')
    await press('confirm')
    await visible('[data-do=start]')
    await press('logout')
    await press('confirm')
    await visible('.splash code')
    assert.deepEqual(errors,[])
  } catch (e) {
    await capture('failure')
    console.error(errors, (await page.textContent('body')).trim().slice(-650))
    throw e
  }
})

test('Chrome: local device enrollment, remote login, limited controls, audit and revocation', {
  skip: !driver, timeout: 90000,
}, async t => {
  const { home, run, init } = await sandbox(t)
  const tls = certificate(t, home)
  if (!tls) return
  await run(init)
  await run(['start'])
  await run(['task','add','--name','private-title','--message','private-detail','--every','2h'])
  const local = await openConsole(home)
  t.after(local.close)
  const child = spawn(process.execPath, [cli, 'web', '--remote', '--listen', tls.listen, '--port', '0',
    '--cert', tls.cert,'--key', tls.key,'--home',home,'--json'], {windowsHide:true})
  t.after(()=>child.kill())
  const [line] = await once(createInterface({input:child.stdout}),'line')
  const { url } = JSON.parse(line)
  assert.match(url,/^https:\/\/127\.0\.0\.1:\d+\/$/)
  const { chromium } = createRequire(import.meta.url)(driver)
  const browser = await chromium.launch({ executablePath: process.env.OPENCOT_TEST_CHROME })
  t.after(()=>browser.close())
  const desktop = await browser.newPage({viewport:{width:1440,height:940}})
  // A fresh browser context only visits the local fixture's ephemeral certificate.
  // The Node HTTPS tests separately validate the certificate chain and hostname.
  const device = await browser.newPage({ignoreHTTPSErrors:true,viewport:{width:390,height:844}})
  const errors=[]
  for(const page of [desktop,device]) {
    page.on('pageerror',e=>errors.push(e.message))
    page.setDefaultTimeout(9000)
  }
  const shot=async(page,name)=>{
    if(captures) await page.screenshot({path:join(captures,name+'.png')})
  }
  await desktop.goto(local.url)
  await desktop.click('[data-page=security]')
  await desktop.click('[data-do=grant]')
  await desktop.fill('#grant [name=name]','随身笔记本')
  await desktop.selectOption('#grant [name=role]','operator')
  await shot(desktop,'authorize')
  await desktop.click('#grant [type=submit]')
  const credential=await desktop.inputValue('.secret textarea')
  await desktop.click('dialog [data-do=close]')
  await desktop.waitForSelector('.secret',{state:'detached'})
  await desktop.waitForSelector('[data-do=revoke]')
  await device.goto(url)
  await device.waitForSelector('#login')
  await shot(device,'login')
  await device.fill('#login input','incorrect')
  await device.click('#login button')
  await device.waitForSelector('#login-error:visible')
  await device.fill('#login input',credential)
  await device.click('#login button')
  await device.waitForSelector('#plot')
  assert.equal(await device.evaluate(()=>document.body.scrollWidth),390)
  assert.equal(await device.evaluate(()=>sessionStorage.length+localStorage.length),0)
  assert.equal(await device.evaluate(()=>document.cookie),'')
  assert.equal(await device.locator('[data-do=stop],[data-page=settings],[data-page=security],[data-do=new],[data-do=detail]').count(),0)
  assert.doesNotMatch(await device.textContent('body'),/private-title|private-detail/)
  await device.reload()
  await device.waitForSelector('#plot')
  await shot(device,'operator')
  await device.click('#bar [data-do=menu]')
  await device.click('[data-page=tasks]')
  await device.click('[data-do=pause]')
  await device.waitForSelector('[data-do=resume]')
  await desktop.click('[data-do=latest]')
  await desktop.getByText('暂停任务',{exact:true}).first().waitFor()
  await shot(desktop,'audit')
  await desktop.selectOption('#outcome','denied')
  await desktop.waitForSelector('#audit-table td .red')
  await desktop.click('[data-do=revoke]')
  await desktop.click('[data-do=confirm]')
  await desktop.getByText('已撤销',{exact:true}).first().waitFor()
  await device.click('[data-do=refresh]')
  await device.waitForSelector('#login')
  assert.equal(await device.locator('tbody tr').count(),0)
  assert.equal((await run(['task','list'])).tasks[0].state,'paused')
  assert.deepEqual(errors,[])
})
