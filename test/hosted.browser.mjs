// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {randomUUID} from 'node:crypto'
import {certificate,openConsole} from './web-tls.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('Chrome: phone follows a live desktop turn, then replies in the same hosted session',{
  skip:!driver,timeout:45000,
},async t=>{
  const finish=Promise.withResolvers()
  t.after(()=>finish.resolve())
  const x=await sandbox(t,(_,prompt)=>(async function*(){
    if(prompt.includes('desktop question')){
      yield {role:'assistant',content:'工作台回复'}
      await finish.promise
      yield {content:'已完成'}
    }else yield {role:'assistant',content:'已接续'}
  })())
  const tls=certificate(t,x.home)
  if(!tls)return
  await x.run(x.init)
  await x.run(['start'])
  const app=await openConsole(x.home,0,{...tls,'allow-workspace':true})
  t.after(app.close)
  const {credential}=await x.run(['web','grant','--name','phone','--role','owner'])
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(()=>browser.close())
  const phone=await browser.newPage({ignoreHTTPSErrors:true,viewport:{width:390,height:844},isMobile:true,hasTouch:true})
  phone.setDefaultTimeout(10000)
  const errors=[]
  phone.on('pageerror',error=>errors.push(error.message))
  await phone.goto(app.url)
  await phone.fill('#login input',credential)
  await phone.click('#login button')
  await phone.click('#bar [data-do=menu]')
  await phone.click('[data-page=conversation]')
  await phone.waitForSelector('#compose textarea')
  const desktop=(action,options)=>request(x.home,'workbench',{action,options})
  const {instance}=await desktop('catalog')
  const scope=await desktop('open',{instance,folder:'base'})
  const {name:session}=await desktop('create',{...scope,title:'跨端测试',requestId:randomUUID()})
  await phone.click('.ib-menu')
  await phone.getByRole('button',{name:/跨端测试/}).click()
  await phone.locator('#current-name').filter({hasText:'跨端测试'}).waitFor()
  const turn={...scope,session,requestId:randomUUID(),prompt:'desktop question'}
  await desktop('send',turn)
  await phone.locator('#ct-live .ct-partial').filter({hasText:'工作台回复'}).waitFor()
  assert.ok(await phone.locator('#compose .primary').isDisabled())
  assert.equal(x.calls.length,1)
  finish.resolve()
  await phone.getByText('工作台回复已完成',{exact:true}).first().waitFor()
  await phone.fill('#compose textarea','phone reply')
  await phone.click('#compose .primary')
  await phone.getByText('已接续',{exact:true}).first().waitFor()
  const {messages}=await desktop('history',turn)
  assert.deepEqual(messages.map(m=>m.text),['desktop question','工作台回复已完成','phone reply','已接续'])
  assert.equal(x.calls.length,2)
  assert.deepEqual(errors,[])
})
