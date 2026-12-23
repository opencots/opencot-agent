// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {spawn} from 'node:child_process'
import {once} from 'node:events'
import {createInterface} from 'node:readline'
import {createRequire} from 'node:module'
import {join,dirname,resolve} from 'node:path'
import {readFile,access} from 'node:fs/promises'
import {randomUUID} from 'node:crypto'
import {sandbox} from './fixture.mjs'
import {companion} from '../src/pet-bridge.mjs'

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('companion → authenticated Web → original thread, draft copy, file approval and receipt',{skip:!driver,timeout:85000},async t=>{
  const {home,run,init}=await sandbox(t,data=>!data.tools?.length||data.messages.some(m=>m.role==='tool')
    ?{role:'assistant',content:'本次工作已经结束。'}
    :{role:'assistant',tool_calls:[{index:0,id:'handoff-test',type:'function',
      function:{name:'work_create',arguments:JSON.stringify({path:'weekly.md',content:'本周完成了安装测试。'})}}]})
  await run([...init,'--auth','none'])
  await run(['start'])
  const pet=companion(home)
  const root=process.env.TEST_AGENT_CLI?dirname(dirname(process.env.TEST_AGENT_CLI)):resolve('.')
  const shell=spawn(process.execPath,[join(root,'windows','shell.mjs'),'console'],{
    env:{...process.env,OPENCOT_AGENT_HOME:home},windowsHide:true,stdio:['pipe','pipe','ignore']})
  const output=createInterface({input:shell.stdout})
  const open=async command=>{
    const next=once(output,'line')
    shell.stdin.write(command+'\n')
    return (await next)[0]
  }
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>{await browser.close();shell.stdin.end();if(shell.exitCode===null)await once(shell,'close')})
  const errors=[]
  const tab=async url=>{
    const page=await browser.newPage({viewport:{width:1400,height:880}})
    page.on('pageerror',e=>errors.push(e.message))
    page.setDefaultTimeout(14000)
    await page.goto(url)
    return page
  }
  const other=await tab(await open('open'))
  await other.click('[data-page=conversation]')
  await other.fill('#compose textarea','网页原有的内容')
  const session='pet-'+randomUUID().replaceAll('-',''),draft='明天继续讨论。'
  const task=pet({op:'send',session,execute:true,requestId:randomUUID(),prompt:'生成本周周报'})
  task.catch(()=>{})
  let pending
  for(let i=0;i<80&&!pending?.approvalId;i++){
    pending=await pet({op:'state',session})
    if(!pending.approvalId)await new Promise(ok=>setTimeout(ok,100))
  }
  assert.ok(pending.approvalId&&pending.taskId)
  const link={session,draft,review:true,taskId:pending.taskId,approvalId:pending.approvalId}
  const url=await open('chat '+Buffer.from(JSON.stringify(link)).toString('base64'))
  assert.match(url,/^http:\/\/127\.0\.0\.1:\d+\/#[a-f0-9]{64}$/)
  const page=await tab(url)
  await page.waitForSelector('[data-work=approve]')
  assert.equal(new URL(page.url()).hash,'')
  assert.equal(await page.inputValue('#compose textarea'),draft)
  assert.match(await page.innerText('.work-review'),/weekly\.md/)
  assert.equal((await pet({op:'state',session})).workState,'waiting')
  const workspace=JSON.parse(await readFile(join(home,'config.json'),'utf8')).workspace
  await assert.rejects(access(join(workspace,'weekly.md')))
  if(process.env.OPENCOT_TEST_CAPTURES)await page.screenshot({path:join(process.env.OPENCOT_TEST_CAPTURES,'handoff.png')})
  await page.click('[data-work=approve]')
  await task
  assert.equal(await readFile(join(workspace,'weekly.md'),'utf8'),'本周完成了安装测试。')
  await page.locator('.stream').getByText('本次工作已经结束。',{exact:true}).waitFor()
  assert.equal((await pet({op:'state',session})).workState,'completed')
  assert.equal(await other.inputValue('#compose textarea'),'网页原有的内容')
  await page.waitForSelector('[data-msg=work]')
  const expired=await tab(await open('chat '+Buffer.from(JSON.stringify(link)).toString('base64')))
  await expired.getByText('原审批已处理或失效，请以本次记录为准。').waitFor()
  assert.equal(await expired.locator('[data-work=approve]').count(),0)
  await expired.close()
  await page.click('[data-ib=edit]')
  await page.fill('.ib-edit input','本周周报')
  await page.click('.ib-edit .primary')
  await page.getByRole('button',{name:'本周周报',exact:true}).waitFor()
  assert.ok((await pet({op:'sessions'})).items.some(x=>x.id===session&&x.title.includes('本周周报')))
  await page.click('[data-ib=new]:visible')
  await page.fill('#compose textarea','另一份草稿')
  await page.click('[data-key="'+session+'"]')
  assert.equal(await page.inputValue('#compose textarea'),draft)
  await page.reload()
  await page.locator('.ib-pane #current-name[title]').waitFor()
  assert.equal(await page.inputValue('#compose textarea'),draft)
  assert.equal(await page.innerText('#current-name'),'本周周报')
  await page.locator('#thread-model:enabled').waitFor()
  await page.press('#compose textarea','Shift+Enter')
  assert.match(await page.inputValue('#compose textarea'),/\n/)
  await page.fill('#compose textarea','请接着聊')
  await page.press('#compose textarea','Enter')
  await page.waitForFunction(()=>document.querySelectorAll('.stream .md-reply').length>=2)
  assert.ok((await pet({op:'history',session})).messages.some(m=>m.text==='请接着聊'))
  await page.setViewportSize({width:360,height:750})
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth),360)
  await page.click('.ib-menu')
  await page.click('[data-ib=channels]')
  await page.getByText('暂无已安装渠道').waitFor()
  await page.click('[data-ib=mine]')
  await page.click('[data-key=main]')
  await page.locator('#thread-model:enabled').waitFor()
  assert.equal(await page.inputValue('#compose textarea'),'')
  assert.deepEqual(errors,[])
})
