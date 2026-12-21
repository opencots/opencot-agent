// SPDX-License-Identifier: MIT
// Requires a built OpenCoT source checkout. Only temporary profiles are used.
import test from 'node:test'
import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { createHash, X509Certificate } from 'node:crypto'
import { readFile, writeFile, mkdir } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'
import { sandbox } from './fixture.mjs'
import { certificate, openConsole } from './web-tls.mjs'

const {OPENCOT_TEST_PLAYWRIGHT:driver, OPENCOT_TEST_ELECTRON:executablePath,
  OPENCOT_TEST_DESKTOP:entry, OPENCOT_TEST_CAPTURES:shots} = process.env
const cli=process.env.TEST_AGENT_CLI||fileURLToPath(new URL('../src/cli.mjs',import.meta.url))

test('Electron: local → TLS → standalone with isolated user data and one persistent worker',
  {skip:!driver||!entry||!executablePath,timeout:150000},async t=>{
  let electron
  t.after(async()=>{
    if (electron) {
      await electron.close().catch(()=>{})
    }
  })
  const {home,run,init}=await sandbox(t)
  const tls=certificate(t,home)
  if (!tls) return
  await run(init)
  const {kernelPid}=await run(['start'])
  assert.ok(kernelPid)
  await run(['chat','desktop-fixture'])
  await run(['task','add','--name','desktop-task','--message','desktop-reminder','--every','2h'])
  const root=join(dirname(home),'desktop')
  const prefs=join(root,'agent-connection.json')
  await mkdir(root)
  await writeFile(prefs,JSON.stringify({mode:'local',home}))
  const env={...process.env,OPENCOT_USER_DATA:root,OPENCOT_AGENT_CLI:cli,OPENCOT_AGENT_HOME:home}
  for (const key of ['ELECTRON_RUN_AS_NODE','ELECTRON_RENDERER_URL','OPENCOT_AGENT_API_KEY','OPENCOT_AGENT_TELEGRAM_TOKEN']) delete env[key]
  const remote=await openConsole(home,'0',{...tls,'allow-workspace':true})
  t.after(remote.close)
  const {credential}=await run(['web','grant','--name','desktop','--role','owner'])
  const pin=createHash('sha256').update(new X509Certificate(await readFile(tls.cert)).publicKey.export({format:'der',type:'spki'})).digest('base64')
  const {_electron}=createRequire(import.meta.url)(driver)
  const launch=async (trust=false)=>{
    electron=await _electron.launch({executablePath,env,args:[...(trust?['--ignore-certificate-errors-spki-list='+pin]:[]),entry],timeout:30000})
    // The harness launches the next process itself so it can observe each step.
    await electron.evaluate(({app})=>{app.relaunch=()=>{}})
    const win=await electron.firstWindow({timeout:30000})
    win.setDefaultTimeout(12000)
    return win
  }
  const switchTo=async(page,mode,origin)=>{
    const next=electron.waitForEvent('window',{timeout:8000})
    await electron.evaluate(({BrowserWindow})=>{
      const win=BrowserWindow.getAllWindows()[0]
      win.focus()
      for(const type of ['keyDown','keyUp']) win.webContents.sendInputEvent({type,keyCode:'M',modifiers:['control','alt']})
    })
    const dialog=await next
    await dialog.check('[value="'+mode+'"]')
    if(origin)await dialog.fill('[name=origin]',origin)
    if(shots) await dialog.screenshot({path:join(shots,'mode-'+mode+'.png')})
    const closed=electron.waitForEvent('close',{timeout:12000})
    await dialog.click('button',{noWaitAfter:true}).catch(()=>{})
    await closed
    const actual=JSON.parse(await readFile(prefs,'utf8'))
    assert.deepEqual(actual,origin?{mode,origin}:{mode})
    electron=null
  }
  const checkWorker=async()=>{
    assert.equal((await run(['status'])).kernelPid,kernelPid)
    assert.ok(!existsSync(join(root,'opencot.db')))
  }
  const isolated=async page=>assert.equal(await page.evaluate(()=>!!(window.require||window.process||window.opencot||window.opencotMode)),false)
  const local=await launch()
  await local.waitForSelector('[data-page=conversation]')
  await isolated(local)
  const localURL=local.url()
  await local.click('[data-page=conversation]')
  await local.getByText('desktop-fixture',{exact:true}).waitFor()
  await local.fill('#compose textarea','desktop-local')
  await local.click('#compose button')
  await local.locator('.stream article:not(.mine)').nth(1).waitFor()
  await local.click('[data-page=tasks]')
  await local.getByText('desktop-task',{exact:true}).first().waitFor()
  await checkWorker()
  await switchTo(local,'remote',new URL(remote.url).origin)
  await assert.rejects(fetch(localURL,{signal:AbortSignal.timeout(2000)}))
  await checkWorker()
  // Without a test pin, Chromium must reject the self-signed endpoint.
  const rejected=await launch()
  await rejected.getByText('未能连接智能体').waitFor()
  await electron.close()
  electron=null
  await checkWorker()
  const device=await launch(true)
  await device.waitForSelector('#login')
  await isolated(device)
  await device.fill('#login input',credential)
  await device.click('#login button')
  await device.click('[data-page=conversation]')
  await device.getByText('desktop-local',{exact:true}).waitFor()
  await checkWorker()
  await switchTo(device,'standalone')
  const standalone=await launch()
  await standalone.waitForFunction(()=>!!window.opencotMode)
  await standalone.evaluate(()=>window.opencotMode.open())
  const modal=electron.windows().find(page=>page!==standalone)??await electron.waitForEvent('window')
  await modal.waitForSelector('input[value=standalone]:checked')
  assert.ok(existsSync(join(root,'opencot.db')))
  await electron.close()
  electron=null
  assert.equal((await run(['status'])).kernelPid,kernelPid)
})
