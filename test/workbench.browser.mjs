// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {join} from 'node:path'
import {mkdir} from 'node:fs/promises'
import {sandbox} from './fixture.mjs'
import {openConsole} from './web-tls.mjs'
import {readAttachment,markdown} from '../src/web/chat-tools.js'

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
const captures=process.env.OPENCOT_TEST_CAPTURES
const png=Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=','base64')

test('Markdown produces fixed markup only and validates attachment bytes',async()=>{
  const raw='## 本周工作\n- **第一项**\n- *第二项*\n\n```html\n<img src=x onerror=alert(1)>\n```\n![x](https://example.invalid/a)\n<svg onload=x>\n|值|说明|\n|---|---|\n|2|ok|'
  const html=markdown(raw)
  assert.match(html,/<strong>第一项<\/strong>/)
  assert.match(html,/<table>/)
  assert.doesNotMatch(html,/<(?:a |img|svg|script|iframe)/)
  await assert.rejects(readAttachment(new File(['text'],'fake.png')))
  await assert.rejects(readAttachment(new File(['x'.repeat(32769)],'big.md')))
  await assert.rejects(readAttachment(new File([Uint8Array.of(255)],'invalid.txt')))
  await assert.rejects(readAttachment(new File(['x'],'../file.md')))
  const file=await readAttachment(new File(['中文内容'],'memo.md'))
  assert.equal(Buffer.from(file.payload.data,'base64').toString(),'中文内容')
})

test('Chrome: local workbench, Markdown, voice stubs, attachments, live status and cancellation',{skip:!driver,timeout:90000},async t=>{
  const reply='## 工作进度\n- **已完成**\n- 代码 `demo`\n\n<img src="invalid" onerror="window.invalid=true">'
  const x=await sandbox(t,()=>({role:'assistant',content:reply}))
  await x.run([...x.init,'--auth','none'])
  await x.run(['start'])
  await x.run(['task','add','--name','日报检查','--every','15m','--message','已完成'])
  const w=await openConsole(x.home,0)
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>{await browser.close();await w.close()})
  const p=await browser.newPage({viewport:{width:1350,height:900}})
  const errors=[]
  p.on('pageerror',e=>errors.push(e.message))
  p.setDefaultTimeout(12000)
  await p.addInitScript(()=>{
    window.SpeechRecognition=class {
      start(){this.onstart();this.onresult({results:[Object.assign([{transcript:'待检查的草稿'}],{isFinal:true})]})}
      stop(){this.onend()}
      abort(){}
    }
    window.speechSynthesis.speak=u=>{window.readReply=u.text;u.onend({type:'end'})}
  })
  if(captures)await mkdir(captures,{recursive:true})
  const capture=name=>captures&&p.screenshot({path:join(captures,'v20-'+name+'.png'),fullPage:true})
  const mobile=async name=>{
    await p.setViewportSize({width:390,height:844})
    await capture(name)
    assert.equal(await p.evaluate(()=>document.body.scrollWidth<=innerWidth),true)
    await p.setViewportSize({width:1350,height:900})
  }
  const action=a=>p.locator('[data-do="'+a+'"]').first().click()
  const send=()=>p.locator('#compose .primary').click()
  const input=p.locator('#compose textarea')
  try{
    await p.goto(w.url)
    await p.waitForSelector('#wb-home')
    await capture('board')
    await mobile('mobile')
    await action('wb-chat')
    await input.waitFor()
    await action('ct-dictate')
    await action('confirm')
    await p.waitForFunction(()=>document.querySelector('#compose textarea').value==='待检查的草稿')
    assert.equal(x.calls.length,0)
    await action('ct-dictate')
    await p.setInputFiles('#ct-file',{name:'report.md',mimeType:'text/markdown',buffer:Buffer.from('第一季度完成验收')})
    await p.locator('#ct-preview pre').waitFor()
    assert.ok(await p.locator('#work-once').isDisabled())
    assert.equal(x.calls.length,0)
    await send()
    await action('confirm')
    await p.locator('.md-body strong').first().waitFor()
    assert.match(JSON.stringify(x.calls.at(-1).messages),/第一季度完成验收/)
    assert.match(await p.locator('.mine details summary').first().textContent(),/report.md/)
    assert.equal(await p.locator('.stream img').count(),0)
    await action('ct-speak')
    await action('confirm')
    await p.waitForFunction(()=>window.readReply?.includes('工作进度'))
    await p.setInputFiles('#ct-file',{name:'test.png',mimeType:'image/png',buffer:png})
    await p.locator('#ct-preview img').waitFor()
    await input.fill('核对图片')
    await capture('chat')
    await mobile('chat-mobile')
    await send()
    await action('confirm')
    await p.waitForFunction(()=>document.querySelectorAll('.md-body').length>=2)
    assert.match(JSON.stringify(x.calls.at(-1).messages),/image_url|image\/png/)
    await input.fill('hold-this-turn')
    await send()
    await p.locator('#ct-live li').first().waitFor()
    await capture('live')
    await action('ct-stop')
    await p.waitForFunction(()=>!document.querySelector('#compose .primary').disabled)
    x.release.resolve()
    const plan=await x.run(['plan','add','整理本次验收','核对结果'])
    await p.click('#nav [data-page=workbench]')
    await p.locator('#wb-grid [data-do=wb-chat][data-id=main].wb-row').waitFor()
    await p.locator('#wb-grid [data-id="'+plan.id+'"]').first().click()
    await p.locator('dialog').getByText('工作交接',{exact:true}).waitFor()
    await action('close')
    assert.deepEqual(errors,[])
  }catch(e){
    await capture('failure')
    console.error(errors,(await p.textContent('body')).trim().slice(-600))
    throw e
  }finally{x.release.resolve()}
})
