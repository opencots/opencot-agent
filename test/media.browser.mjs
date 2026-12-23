// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import test from 'node:test'
import {createRequire} from 'node:module'
import {randomUUID} from 'node:crypto'
import {request} from '../src/ipc.mjs'
import {readUpload} from '../src/live-chat.mjs'
import {readAttachment} from '../src/web/chat-tools.js'
import {mediaTypes,recommend} from '../src/attachments.mjs'
import {sandbox} from './fixture.mjs'
import {openConsole} from './web-tls.mjs'

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
const astra={name:'astra',model:'gpt-6.3-astra',kind:'account',inputs:['text','image','video','document','audio']}
const luna={name:'luna',model:'gpt-6-luna',kind:'account',inputs:['text','image','document']}
const view=selected=>({...selected,primary:luna.model,choices:[luna,astra],custom:selected!==luna})
const sample=(ext,signature)=>({name:'样例.'+ext,type:mediaTypes[ext],data:Buffer.from(signature,'latin1').toString('base64')})
const video=sample('mp4','0000ftypisom')
const wav=sample('wav','RIFF0000WAVE')
const pdf=sample('pdf','%PDF-1.7')
test('media input validation and capability-driven suggestion',async()=>{
  for(const ext of Object.keys(mediaTypes)){
    const file=sample(ext,['doc','ppt','xls'].includes(ext)?'\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1':ext.endsWith('x')?'PK\x03\x04':
      ({pdf:'%PDF-',wav:'RIFF0000WAVE',mp3:'ID3',ogg:'OggS',mp4:'0000ftypisom',m4a:'0000ftypM4A '})[ext])
    const bytes=Buffer.from(file.data,'base64')
    const {payload}=await readAttachment(new File([bytes],file.name))
    assert.deepEqual(payload,file)
    assert.equal(readUpload([file]).media[0].mimeType,file.type)
    assert.throws(()=>readUpload([{...file,data:'YQ=='}]))
  }
  const files=[pdf,video,wav]
  assert.equal(recommend(view(luna),files).target,astra)
  assert.equal(recommend(view(astra),files),null)
  assert.equal(recommend(view(luna),[pdf]),null)
  assert.equal(recommend({...view(luna),choices:[]},files).target,undefined)
  const next={...astra,name:'example',model:'future'}
  assert.equal(recommend({...view(luna),choices:[next]},files).target,next)
  assert.throws(()=>readUpload([video,video]))
  assert.throws(()=>readUpload([{...wav,path:'C:/private.wav'}]))
  assert.throws(()=>readUpload([{...video,data:Buffer.alloc(10485761).toString('base64')}]))
  assert.equal(readUpload(files).media.length,3)
  assert.ok(!readUpload(files).suffix.includes(video.data))
})
test('service never sends to unsupported, changed or remote targets',async t=>{
  const x=await sandbox(t)
  await x.run(x.init)
  await x.run(['start'])
  const send=extra=>request(x.home,'chat',{session:'main',prompt:'please check',requestId:randomUUID(),attachment:[video],...extra})
  await assert.rejects(send({}),/当前模型无法接收视频/)
  await assert.rejects(send({execute:true}),/仅限本机普通对话/)
  await assert.rejects(send({remote:true}),/仅限本机普通对话/)
  await assert.rejects(send({attachment:[{name:'a.md',type:'text/markdown',data:'YWJj'}],attachmentModel:'other|model'}),/模型已变化/)
  assert.equal(x.calls.length,0)
})
test('Chrome: MP4, audio and PDF remain in draft on switch until confirmation',{skip:!driver,timeout:60000},async t=>{
  const x=await sandbox(t)
  await x.run(x.init)
  await x.run(['start'])
  const w=await openConsole(x.home,0)
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(async()=>{await browser.close();await w.close()})
  const p=await browser.newPage({viewport:{width:1080,height:810}})
  p.setDefaultTimeout(9000)
  let current=luna
  const sent=[]
  await p.route('**/api/conversation',async r=>{
    const input=r.request().postDataJSON()
    if(input.action==='history'){
      const actual=await r.fetch()
      return r.fulfill({response:actual,json:{...await actual.json(),chatModel:view(current)}})
    }
    if(input.action==='send'){
      sent.push(input)
      if(input.prompt==='/model use astra')current=astra
      return r.fulfill({json:{session:input.session,reply:'ok',control:'model',chatModel:view(current)}})
    }
    return r.continue()
  })
  await p.goto(w.url)
  await p.locator('[data-do=wb-chat]').first().click()
  await p.locator('#compose textarea').fill('概括内容')
  // Three synthetic 64x48 H.264 frames. No recording devices or external files.
  const clip=Buffer.from('AAAAIGZ0eXBpc29tAAACAGlzb21pc28yYXZjMW1wNDEAAAMVbW9vdgAAAGxtdmhkAAAAAAAAAAAAAAAAAAAD6AAAAlgAAQAAAQAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAj90cmFrAAAAXHRraGQAAAADAAAAAAAAAAAAAAABAAAAAAAAAlgAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAAEAAAAAwAAAAAAAkZWR0cwAAABxlbHN0AAAAAAAAAAEAAAJYAAAAAAABAAAAAAG3bWRpYQAAACBtZGhkAAAAAAAAAAAAAAAAAAAoAAAAGABVxAAAAAAALWhkbHIAAAAAAAAAAHZpZGUAAAAAAAAAAAAAAABWaWRlb0hhbmRsZXIAAAABYm1pbmYAAAAUdm1oZAAAAAEAAAAAAAAAAAAAACRkaW5mAAAAHGRyZWYAAAAAAAAAAQAAAAx1cmwgAAAAAQAAASJzdGJsAAAAnnN0c2QAAAAAAAAAAQAAAI5hdmMxAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAAEAAMABIAAAASAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAGP//AAAAJGF2Y0MBQsAU/+EADWdCwBSMjUI5APCIRqABAARozjyAAAAAFGJ0cnQAAAAAAAAGGAAABhgAAAAYc3R0cwAAAAAAAAABAAAAAwAACAAAAAAUc3RzcwAAAAAAAAABAAAAAQAAABxzdHNjAAAAAAAAAAEAAAABAAAAAwAAAAEAAAAgc3RzegAAAAAAAAAAAAAAAwAAACQAAAApAAAAKAAAABRzdGNvAAAAAAAAAAEAAANFAAAAYnVkdGEAAABabWV0YQAAAAAAAAAhaGRscgAAAAAAAAAAbWRpcmFwcGwAAAAAAAAAAAAAAAAtaWxzdAAAACWpdG9vAAAAHWRhdGEAAAABAAAAAExhdmY1OC43Ni4xMDAAAAAIZnJlZQAAAH1tZGF0AAAAIGW4AAQAAAniMUAARP44AAgBxwABA6k5OTrrrrqSuuvAAAAAJWHgAEAAvkCfG4oAAgTxwABADjgACB1ifE+J895/P5/PJn8/n8AAAAAkYeAAgAE+QP8bigACIZHAAEBOOAAIMmJ8T4nz+fz+fzyZ/P5/','base64')
  const wave=Buffer.alloc(1644)
  wave.write('RIFF');wave.writeUInt32LE(1636,4);wave.write('WAVEfmt ',8)
  wave.writeUInt32LE(16,16);wave.writeUInt16LE(1,20);wave.writeUInt16LE(1,22)
  wave.writeUInt32LE(8000,24);wave.writeUInt32LE(16000,28);wave.writeUInt16LE(2,32);wave.writeUInt16LE(16,34)
  wave.write('data',36);wave.writeUInt32LE(1600,40)
  await p.setInputFiles('#ct-file',[{name:'test.mp4',mimeType:video.type,buffer:Buffer.from(clip)},{name:'sample.wav',mimeType:wav.type,buffer:wave},{name:pdf.name,mimeType:pdf.type,buffer:Buffer.from(pdf.data,'base64')}])
  await p.waitForFunction(()=>['video','audio'].every(tag=>document.querySelector('#ct-preview '+tag)?.readyState>=1))
  assert.equal(sent.length,0)
  await p.locator('[data-do=ct-switch]').click()
  await p.waitForFunction(()=>document.querySelector('#thread-model')?.value==='astra')
  assert.equal(sent.length,1)
  assert.ok(!sent[0].attachment)
  assert.equal(await p.locator('#compose textarea').inputValue(),'概括内容')
  assert.equal(await p.locator('#ct-preview .upload').count(),3)
  await p.locator('#compose .primary').click()
  await p.locator('dialog').getByText(/最多 120 秒、12 帧/).waitFor()
  assert.equal(sent.length,1)
  await p.locator('dialog [data-do=confirm]').click()
  await p.waitForFunction(()=>!document.querySelector('#ct-preview .upload'))
  assert.equal(sent.length,2)
  assert.equal(sent[1].attachmentModel,'astra|gpt-6.3-astra')
  assert.deepEqual(sent[1].attachment.map(f=>f.type),[video.type,wav.type,pdf.type])
  assert.equal(x.calls.length,0)
})
