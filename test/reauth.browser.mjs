// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {join} from 'node:path'
import {sandbox} from './fixture.mjs'
import {pathToFileURL} from 'node:url'
const {openConsole}=await import(process.env.TEST_AGENT_CLI?new URL('web.mjs',pathToFileURL(process.env.TEST_AGENT_CLI)):'../src/web.mjs')

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('pet login opens the dedicated consent page once and returns to the initiating console',{
  skip:!driver||process.platform!=='win32', timeout:60000
},async t=>{
  let app,browser
  t.after(async()=>{app?.close();await browser?.close()})
  const {home,run,init}=await sandbox(t)
  await run([...init,'--auth','none'])
  app=await openConsole(home)
  browser=await createRequire(import.meta.url)(driver).chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})

  const other=await browser.newPage()
  const page=await browser.newPage()
  page.setDefaultTimeout(9000)
  await other.goto(app.url)
  await other.locator('#nav [data-page=models]').waitFor()
  const site=process.env.OPENCOT_TEST_AGENT_PORTAL
  const portal='https://dev.opencot.ai/agent/authorize'
  await page.route(/^https:/, r=>{
    const url=new URL(r.request().url())
    const type=({'/agent/authorize':'html','/agent/authorize.js':'js','/agent/authorize.css':'css'})[url.pathname]
    if(url.origin!=='https://dev.opencot.ai'||!type)return r.abort()
    if(site)return r.fulfill({path:join(site,'authorize.'+type)})
    return r.fulfill({contentType:'text/html',body:'<a id="deny">取消</a>'})
  })
  const link=app.renew(undefined,true)
  let result
  await page.route('**/api/cloud',async r=>{
    if(r.request().postDataJSON()?.action!=='login')return r.continue()
    const response=await r.fetch()
    result=await response.json()
    return r.fulfill({response})
  })
  await page.goto(link)
  await page.waitForURL(url=>url.origin+url.pathname===portal)
  await page.locator('#deny').waitFor()
  const url=new URL(result.loginUrl)
  assert.equal(url.origin+url.pathname,portal)
  const params=new URLSearchParams(url.hash.slice(1))
  assert.equal(params.get('client_id'),'opencot-agent')
  assert.equal(params.get('scope'),'openid profile offline_access')
  const back=new URL(params.get('redirect_uri'))
  back.search=new URLSearchParams({error:'access_denied',iss:'https://auth.opencot.ai/realms/opencot-dev',state:params.get('state')})
  if(site){
    assert.equal(await page.locator('#offline').isVisible(),true)
    assert.equal(new URL(await page.locator('#approve').getAttribute('href')).searchParams.get('scope'),params.get('scope'))
    assert.equal(await page.locator('#deny').getAttribute('href'),back.href)
  }else await page.locator('#deny').evaluate((a,href)=>{a.href=href},back.href)
  const poll=page.waitForResponse(r=>r.url().endsWith('/api/cloud')&&r.request().postDataJSON()?.action==='poll')
  await page.click('#deny')
  await page.waitForURL(new URL(app.url).origin+'/')
  assert.equal((await (await poll).json()).cancelled,true)
  await page.locator('#nav [data-page=models][aria-current=page]').waitFor()
  await other.reload()
  await other.locator('#nav [data-page=models]').waitFor()
  await other.goto(app.renew())
  await other.locator('#nav [data-page=models]').waitFor()
  if(site){
    for(const scope of ['openid profile','openid profile offline_access extra']){
      params.set('scope',scope)
      await page.goto('about:blank')
      await page.goto(portal+'#'+params)
      assert.equal(await page.locator('#permissions').isVisible(),scope==='openid profile')
      assert.equal(await page.locator('#offline').isVisible(),false)
    }
  }
})
