// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createHash} from 'node:crypto'
import {realpath,writeFile} from 'node:fs/promises'
import {dirname,join} from 'node:path'
import {createRequire} from 'node:module'
import {sandbox} from './fixture.mjs'
import {openConsole} from './web-tls.mjs'
const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('Chrome: review a registered MCP tool, call it once and inspect escaped results locally',{skip:!driver,timeout:60000},async t=>{
  const {run,init,home,calls}=await sandbox(t)
  await run(init);await run(['start'])
  const entry=join(await realpath(dirname(home)),'example.mjs')
  const source=`
    import {createInterface} from 'node:readline'
    for await(const line of createInterface({input:process.stdin})){
      const {id,method,params}=JSON.parse(line)
      if(!id)continue
      const result=method==='initialize'?{protocolVersion:'2025-11-25',capabilities:{tools:{}}}:
        method==='tools/list'?{tools:[{name:'sample',inputSchema:{type:'object',properties:{x:{type:'string'}}}}]}:
        {content:[{type:'text',text:params.arguments.x}]}
      console.log(JSON.stringify({id,jsonrpc:'2.0',result}))
    }`
  await writeFile(entry,source)
  const sha256=createHash('sha256').update(source).digest('hex')
  await run(['mcp','register','test','--confirm'],{input:JSON.stringify({entry,sha256,tools:['sample']})})
  const w=await openConsole(home,0);t.after(()=>w.close())
  const {chromium}=createRequire(import.meta.url)(driver)
  const b=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(()=>b.close())
  const p=await b.newPage()
  p.setDefaultTimeout(9500)
  await p.goto(w.url)
  await p.click('[data-page=market]')
  await p.click('[data-do=mk-mcp-enable]')
  await p.click('dialog [data-do=confirm]')
  await p.waitForSelector('[data-do=mk-mcp-disable]')
  await p.click('[data-do=mk-mcp-info]')
  await p.click('[data-do=mk-mcp-review]')
  await p.fill('#mk-form textarea',JSON.stringify({x:'<strong>test</strong>'}))
  await p.click('#mk-form button[type=submit]')
  await p.waitForSelector('[data-do=mk-mcp-call]')
  assert.ok((await p.locator('dialog').innerText()).includes(sha256))
  await p.click('[data-do=mk-mcp-call]')
  await p.getByText('MCP 工具回执',{exact:true}).waitFor()
  assert.equal(await p.locator('dialog pre').innerText(),'<strong>test</strong>')
  assert.equal(await p.locator('dialog pre strong').count(),0)
  assert.equal(calls.length,0)
})
