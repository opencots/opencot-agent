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
