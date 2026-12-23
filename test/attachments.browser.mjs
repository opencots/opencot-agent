// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {sandbox} from './fixture.mjs'
import {openConsole} from './web-tls.mjs'
import {transferredFiles,containsFiles,defaultPrompt} from '../src/attachments.mjs'
import {readAttachment,userText} from '../src/web/chat-tools.js'
import {readUpload} from '../src/live-chat.mjs'

test('file paste fallback and validation across UI and service',async()=>{
  const text=new File(['一段文字'],'memo.txt')
  const item={kind:'file',getAsFile:()=>text}
  const paste={types:['text/plain'],items:[item],files:[]}
  assert.ok(containsFiles(paste))
  assert.equal(transferredFiles(paste)[0],text)
  assert.equal(transferredFiles({...paste,files:[text]}).length,1)
  assert.equal(containsFiles({types:['text/plain'],items:[{kind:'string'}]}),false)
  assert.throws(()=>transferredFiles({items:[{...item,webkitGetAsEntry:()=>({isDirectory:true})}]}),/文件夹/)
  assert.throws(()=>transferredFiles({items:[{...item,getAsFile:()=>null}]}))
  for(const name of ['a.txt','测试.md','log.LOG','config.json','test.csv','hello.ts','main.rs','hello.py','theme.css','app.yaml']){
    const {payload}=await readAttachment(new File(['<hello>'],name))
    assert.match(readUpload([payload]).suffix,/<hello>/)
    assert.doesNotMatch(userText('请查看'+readUpload([payload]).suffix),/<hello>/)
  }
  const large=(await readAttachment(new File(['a'.repeat(16500)],'first.md'))).payload
  assert.throws(()=>readUpload([large,large]),/32 KiB/)
  await assert.rejects(readAttachment(new File(['abc'],'a.exe')),/不支持/)
  const png={name:'图.png',type:'image/png',data:'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='}
  const mixed=readUpload([png,(await readAttachment(text)).payload])
  const visible=userText('看看'+mixed.suffix)
  assert.match(visible,/文本附件 · memo.txt/)
  assert.match(visible,/图片附件 图.png/)
  assert.doesNotMatch(visible,/&quot;text&quot;/)
})
const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
test('Chrome: drop and paste over chat, ordinary text, task gate, confirmation and file-only turn',{skip:!driver,timeout:60000},async t=>{
  const x=await sandbox(t,()=>({role:'assistant',content:'received-file'}))
  await x.run([...x.init,'--auth','none'])
  await x.run(['start'])
  const w=await openConsole(x.home,0)
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>{await browser.close();await w.close()})
  const p=await browser.newPage({viewport:{width:1150,height:830}})
  const errors=[]
  p.on('pageerror',e=>errors.push(e.message))
  p.setDefaultTimeout(7500)
  await p.goto(w.url)
  await p.locator('[data-do=wb-chat]').first().click()
  const input=p.locator('#compose textarea')
  const uploads=p.locator('#ct-preview .upload')
  const work=p.locator('#work-once')
  const send=p.locator('#compose .primary')
  await input.waitFor()
  const dispatch=(event,files,selector='#compose textarea')=>p.evaluate(({event,files,selector})=>{
    const data=new DataTransfer()
    data.setData('text/plain','ordinary paste')
    for(const [name,value] of files)data.items.add(new File([value],name,{type:'text/plain'}))
    const options={bubbles:true,cancelable:true}
    const e=event==='paste'?new ClipboardEvent(event,{...options,clipboardData:data}):new DragEvent(event,{...options,dataTransfer:data})
    document.querySelector(selector).dispatchEvent(e)
    return e.defaultPrevented
  },{event,files,selector})
  assert.equal(await dispatch('paste',[]),false)
  const png=Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=','base64')
  await p.setInputFiles('#ct-file',{name:'large.png',mimeType:'image/png',buffer:Buffer.concat([png,Buffer.alloc(1050000)])})
  await p.locator('#ct-preview').getByText(/已压缩/).waitFor()
  assert.equal(await p.locator('#ct-preview img').count(),1)
  await uploads.first().locator('button').click()
  await work.check()
  assert.equal(await dispatch('paste',[['blocked.txt','blocked']]),true)
  await p.locator('#toast').getByText(/关闭/).waitFor()
  assert.equal(await uploads.count(),0)
  await work.uncheck()
  const files=[['hello.csv','discard-this'],['two.py','second-file']]
  assert.ok(await dispatch('dragover',files,'.stream'))
  await p.locator('.ib-pane.dropping').waitFor()
  assert.ok(await dispatch('drop',files,'.stream'))
  await uploads.nth(1).waitFor()
  assert.equal(await p.locator('.dropping').count(),0)
  assert.equal(await work.isDisabled(),true)
  await dispatch('paste',[['three.json','pasted-content']])
  await uploads.nth(2).waitFor()
  await dispatch('paste',[['invalid.exe','invalid'],['extra.txt','not-sent']])
  await p.waitForFunction(()=>document.querySelector('#toast').innerText.includes('不支持'))
  assert.equal(await uploads.count(),3)
  await uploads.first().locator('button').click()
  assert.equal(await input.inputValue(),'')
  await send.click()
  await p.locator('dialog').getByText(/未填写消息/).waitFor()
  await p.locator('dialog [data-do=close]').first().click()
  assert.equal(x.calls.length,0)
  assert.equal(await uploads.count(),2)
  await input.press('Enter')
  await p.locator('dialog [data-do=confirm]').click()
  await p.locator('.md-body').getByText('received-file').waitFor()
  const prompt=JSON.stringify(x.calls.at(-1).messages)
  assert.ok(prompt.includes(defaultPrompt))
  assert.match(prompt,/second-file/)
  assert.match(prompt,/pasted-content/)
  assert.doesNotMatch(prompt,/discard-this|not-sent/)
  assert.equal(await uploads.count(),0)
  assert.equal(await work.isEnabled(),true)
  assert.deepEqual(errors,[])
})

test('Chrome: a failed turn keeps its draft and one successful retry replaces the failed bubble',
  {skip:!driver,timeout:65000},async t=>{
  let failures=2
  const x=await sandbox(t,()=>failures-->0?{fixtureRejected:true}:{role:'assistant',content:'retry-success'})
  await x.run(x.init)
  await x.run(['start'])
  const w=await openConsole(x.home,0)
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>{await browser.close();await w.close()})
  const p=await browser.newPage({viewport:{width:1080,height:810}})
  p.setDefaultTimeout(12000)
  await p.goto(w.renew({session:'retry',draft:'retry-test'}))
  const draft=p.locator('#compose textarea')
  const send=p.locator('#compose .primary')
  const mine=p.locator('.stream article.mine')
  await draft.waitFor()
  for(let i=1;i<=2;i++){
    assert.equal(await draft.inputValue(),'retry-test')
    const sent=p.waitForResponse(r=>r.url().endsWith('/api/conversation')&&r.request().postDataJSON().action==='send')
    await send.click()
    assert.equal((await sent).ok(),false)
    await p.locator('.ib-receipt').getByText(/草稿已保留/).waitFor()
    await mine.locator('small').filter({hasText:/发送失败/}).waitFor()
    assert.equal(await mine.count(),1)
    assert.equal(x.calls.length,i)
    if(i===1)await p.reload()
    await p.waitForFunction(()=>document.querySelector('#compose textarea')?.value==='retry-test')
  }
  await send.click()
  assert.equal(await mine.count(),1)
  await p.locator('.stream article.md-reply').getByText('retry-success',{exact:true}).waitFor()
  assert.equal(await mine.count(),1)
  assert.match(await mine.innerText(),/已送达/)
  assert.equal(await draft.inputValue(),'')
  assert.equal(x.calls.length,3)
})
