// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {join} from 'node:path'
import {mkdir} from 'node:fs/promises'
import {sandbox} from './fixture.mjs'
import {openConsole} from './web-tls.mjs'
import {request} from '../src/ipc.mjs'
import {examples} from '../src/plugin-examples.mjs'
import {inspect} from '../src/plugin-bundle.mjs'

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
const captures=process.env.OPENCOT_TEST_CAPTURES
test('Chrome: verify, install, enable and run an offline signed package without sending model data',{skip:!driver,timeout:90000},async t=>{
  const {home,run,init,calls}=await sandbox(t)
  await run([...init,'--auth','none'])
  await run(['start'])
  const w=await openConsole(home,0)
  t.after(()=>w.close())
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>browser.close())
  const p=await browser.newPage({viewport:{width:1350,height:900}})
  const errors=[]
  p.on('pageerror',e=>errors.push(e.message))
  p.setDefaultTimeout(12000)
  if(captures)await mkdir(captures,{recursive:true})
  const capture=name=>captures&&p.screenshot({path:join(captures,'v20-market-'+name+'.png'),fullPage:true})
  const {id,author}=inspect(examples[0].bundle)
  const list=async()=>(await request(home,'plugin',{action:'external-list'})).packages
  const confirm=()=>p.click('dialog [data-do=confirm]')
  try{
    await p.goto(w.url)
    await p.click('[data-page=market]')
    const button=action=>p.locator('[data-do="mk-'+action+'"][data-id="'+id+'"]')
    await button('review').waitFor()
    await capture('catalog')
    await p.setViewportSize({width:390,height:844})
    assert.ok(await p.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth))
    await capture('mobile')
    await p.setViewportSize({width:1350,height:900})
    await button('review').click()
    await p.waitForSelector('[data-do=mk-install]')
    assert.ok((await p.locator('dialog').innerText()).includes(author))
    assert.deepEqual(await list(),[])
    await capture('review')
    await p.click('[data-do=mk-install]')
    await button('enable').waitFor()
    assert.equal((await list())[0].enabled,false)
    await button('enable').click()
    await confirm()
    await button('run').click()
    assert.equal((await list())[0].enabled,true)
    await p.fill('#mk-form textarea[name=text]','  汇总\n汇总\n复核\n<img src=x>')
    await p.click('#mk-form .dialog-actions .primary')
    await p.waitForSelector('dialog pre.ext-output')
    assert.equal(await p.locator('dialog pre.ext-output').first().textContent(),'1. 汇总\n2. 复核\n3. <img src=x>')
    assert.equal(await p.locator('dialog img').count(),0)
    await capture('output')
    assert.equal(calls.length,0)
    assert.deepEqual(errors,[])
  }catch(e){
    const detail=await p.locator('#dialog-error').textContent({timeout:500}).catch(()=>'')
    assert.fail([e.message,detail,...errors].join(' '))
  }
})
