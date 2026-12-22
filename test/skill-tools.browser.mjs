// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {setTimeout as delay} from 'node:timers/promises'
import {writeFileSync,mkdirSync,realpathSync} from 'node:fs'
import {dirname,join} from 'node:path'
import {sandbox} from './fixture.mjs'
import {openConsole} from './web-tls.mjs'
import {request} from '../src/ipc.mjs'
import {sha} from '../src/workflow-proof.mjs'

async function waitFor(check){
  for(let i=0;i<100;i++){
    if(await check())return
    await delay(175)
  }
  assert.fail('Timed out waiting for an isolated workflow.')
}
const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('Chrome + CLI: enroll, inspect automatic trial, adopt, strengthen, reuse and roll back',{skip:!driver,timeout:90000},async t=>{
  const {home,run,init,calls}=await sandbox(t)
  const root=join(realpathSync.native(dirname(home)),'data')
  const csv='privatecolumn\n5.50\n'
  const spec={title:'私有标题',steps:[{id:'a',op:'file',path:'privatefile.csv'},
    {id:'b',op:'sum',column:'privatecolumn',after:['a']}]}
  mkdirSync(root)
  writeFileSync(join(root,'privatefile.csv'),csv)
  await run([...init,'--auth','none','--workspace',root])
  await run(['start'])
  const w=await openConsole(home,0)
  t.after(()=>w.close())
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(()=>browser.close())
  const p=await browser.newPage()
  p.setDefaultTimeout(8500)
  const click=op=>p.click('[data-do=dq-ts-'+op+']')
  const confirm=async()=>{
    await p.click('dialog [data-do=confirm]')
    await p.locator('dialog').waitFor({state:'hidden'})
  }
  const cli=(...args)=>run(['tool-skill',...args])
  const ipc=(action,id,options)=>request(home,'dispatch',{action,id,options})
  const list=()=>ipc('tool-skill-list')
  await p.goto(w.url)
  await p.click('[data-page=dispatch]')
  await click('enable')
  await confirm()
  assert.equal((await cli('list')).enabled,true)
  for(let i=0;i<3;i++)await ipc('flow-create',null,{confirm:true,spec})
  await waitFor(async()=> (await list()).items[0]?.tested)
  const {id}=(await list()).items[0]
  assert.equal((await cli('show',id)).canAdopt,true)
  await p.reload()
  await p.click('[data-page=dispatch]')
  await click('show')
  assert.doesNotMatch(await p.innerText('dialog'),/私有标题|privatefile|privatecolumn/)
  await click('adopt')
  await confirm()
  await click('show')
  await click('strict')
  await click('adopt')
  await confirm()
  assert.equal((await cli('show',id)).active,2)
  await click('show')
  await click('preview')
  spec.steps[0].sha256=sha(csv)
  spec.steps[1].expected='5.50'
  await p.fill('#dq-form textarea[name=spec]',JSON.stringify(spec))
  await p.click('#dq-form button[type=submit]')
  await p.locator('dialog pre').filter({hasText:'privatefile.csv'}).waitFor()
  await confirm()
  await waitFor(async()=> (await ipc('tool-skill-show',id)).stats[1].rate===1)
  const {revision}=await cli('show',id)
  const back=await cli('rollback',id,revision,'--confirm')
  assert.equal(back.active,1)
  assert.equal(calls.length,0)
})
