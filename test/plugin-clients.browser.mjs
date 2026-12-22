// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {sandbox} from './fixture.mjs'
import {openConsole} from './web-tls.mjs'
import {request} from '../src/ipc.mjs'

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('Chrome: independently review and install a client, configure only from CLI, start, test, stop and remove',{skip:!driver,timeout:90000},async t=>{
  const {home,run,init,calls}=await sandbox(t)
  await run([...init,'--auth','none'])
  await run(['start'])
  const w=await openConsole(home,0)
  t.after(()=>w.close())
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(()=>browser.close())
  const p=await browser.newPage({viewport:{width:1350,height:900}})
  p.setDefaultTimeout(9000)
  const errors=[]
  p.on('pageerror',e=>errors.push(e.message))
  const id='courier'
  const health=()=>request(home,'plugin',{action:'external-client-health',id})
  const button=action=>p.locator('[data-do="mk-'+action+'"][data-id="'+id+'"]')
  const confirm=async action=>{
    await button(action).click()
    await p.click('dialog [data-do=confirm]')
    await p.waitForSelector('dialog[open]',{state:'hidden'})
  }
  try{
    await p.goto(w.url)
    await p.click('[data-page=market]')
    for(const action of ['review','install','client-review','client-install'])await button(action).click()
    await p.getByText('opencot-agent plugin client-configure',{exact:false}).waitFor()
    assert.equal(await button('client-start').count(),0)
    const {revision}=await health()
    await run(['plugin','client-configure',id,'--confirm'],{input:JSON.stringify({revision,owner:'demo-only-owner',conversation:'demo-only-private'})})
    await p.click('dialog [data-do=close]')
    await button('client-health').click()
    await confirm('client-start')
    assert.equal((await health()).status,'running')
    await button('client-health').click()
    assert.doesNotMatch(await p.innerText('dialog[open]'),/demo-only-owner|demo-only-private/)
    await p.fill('#mk-form textarea','test client')
    await p.click('#mk-form button[type=submit]')
    await p.getByText('本地回答 ✓',{exact:false}).waitFor()
    assert.equal(calls.length,1)
    await p.click('dialog [data-do=close]')
    await button('client-health').click()
    await confirm('client-stop')
    assert.equal((await health()).status,'stopped')
    await button('client-health').click()
    await confirm('client-remove')
    assert.equal((await health()).installed,false)
    assert.deepEqual(errors,[])
  }catch(e){
    t.diagnostic(JSON.stringify(errors))
    t.diagnostic((await p.innerText('body')).slice(-750))
    throw e
  }
})
