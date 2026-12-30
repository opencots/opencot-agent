// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {dirname,join} from 'node:path'
import {existsSync,mkdirSync} from 'node:fs'
import {sandbox} from './fixture.mjs'
import {openConsole} from '../src/web.mjs'
import {request} from '../src/ipc.mjs'

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('local settings choose a project, approve a DM request and unregister without removing files',{skip:!driver,timeout:60000},async t=>{
  const f=await sandbox(t)
  await f.run(f.init);await f.run(['start'])
  const app=await openConsole(f.home,0)
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>{await browser.close();await app.close()})
  const p=await browser.newPage({viewport:{width:1260,height:860}})
  const errors=[]
  p.on('pageerror',err=>errors.push(err.message))
  p.on('dialog',d=>d.accept())
  p.setDefaultTimeout(9000)
  const added=join(dirname(f.home),'项目资料'),other=added+'二'
  mkdirSync(added)
  const plugin=(action,options)=>request(f.home,'plugin',{action,id:'loopback',options})
  await plugin('install');await plugin('configure',{});await plugin('enable');await plugin('probe')
  await plugin('inject',{messageId:'1',text:'把 '+added+' 加入你的工作区目录'})
  await p.goto(app.url);await p.click('[data-page=settings]')
  const action=s=>p.click('[data-folder='+s+']')
  await p.waitForSelector('[data-folder=accept]')
  await action('accept')
  await p.waitForSelector('[data-folder=use]')
  await action('use')
  await p.locator('.folder-item').filter({hasText:'项目资料'}).filter({hasText:'当前使用'}).waitFor()
  await p.fill('#folder-path',other);await action('create')
  await p.locator('.folder-item').filter({hasText:'项目资料二'}).waitFor()
  assert.ok(existsSync(other))
  const workspace=p.locator('.folder-item').filter({hasText:'项目资料二'})
  await workspace.locator('[data-folder=manage]').click()
  const ids=p.locator('#folder-agents code')
  for(let i=1;i<=2;i++){
    await p.fill('#folder-agent-name','同名助手')
    await action('agent-create')
    await ids.nth(i-1).waitFor()
  }
  const uids=await ids.allTextContents()
  assert.equal(new Set(uids).size,2)
  assert.match(uids[0],/^[0-9a-f-]{36}$/)
  await p.setViewportSize({width:380,height:740})
  assert.equal(await p.evaluate(()=>document.documentElement.scrollWidth),380)
  await p.setViewportSize({width:1260,height:860})
  await action('close')
  if(process.env.OPENCOT_TEST_CAPTURES)await p.screenshot({path:join(process.env.OPENCOT_TEST_CAPTURES,'folders.png')})
  await action('remove')
  await p.locator('.folder-item').filter({hasText:'项目资料二'}).waitFor({state:'detached'})
  assert.ok(existsSync(other))
  await p.fill('#folder-path',other);await action('add')
  await p.locator('.folder-item').filter({hasText:'项目资料二'}).waitFor()
  await p.setViewportSize({width:380,height:740})
  assert.equal(await p.evaluate(()=>document.documentElement.scrollWidth),380)
  await p.setViewportSize({width:1260,height:860})
  await p.locator('[data-page=conversation]').first().click()
  const send=async text=>{await p.fill('#compose textarea',text);await p.press('#compose textarea','Control+Enter')}
  await send('切换到 项目资料二 项目')
  await p.locator('#ib-space').filter({hasText:'项目资料二 · 会话绑定'}).waitFor()
  const pet=await request(f.home,'pet',{session:'main'})
  assert.equal(pet.folder,'项目资料二')
  assert.equal(pet.folderBound,true)
  await send('解除工作目录绑定')
  await p.locator('#ib-space').filter({hasText:/项目资料$/}).waitFor()
  assert.equal((await request(f.home,'pet',{session:'main'})).folderBound,false)
  assert.deepEqual(errors,[])
})
