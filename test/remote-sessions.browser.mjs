// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {mkdir,readFile,writeFile} from 'node:fs/promises'
import {randomUUID,createHash,createHmac} from 'node:crypto'
import {join} from 'node:path'
import {DatabaseSync} from 'node:sqlite'
import {sandbox} from './fixture.mjs'
import {openConsole} from './web-tls.mjs'
import {request} from '../src/ipc.mjs'
import {remoteCall} from '../src/remote-peer.mjs'

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
const session='wb-'+'a'.repeat(32)
const title='硬件 · COT · 评审协作'
const uid='b'.repeat(25)+'a'
const other='c'.repeat(25)+'4'
const origin='https://agent.dev.opencot.ai/'

async function fixture(t,peer,locale='zh-CN',access){
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  t.after(()=>browser.close())
  const context=await browser.newContext({locale,viewport:{width:390,height:844},isMobile:true,hasTouch:true})
  const page=await context.newPage()
  page.setDefaultTimeout(5000)
  const errors=[],calls=[],auth=[]
  page.on('pageerror',e=>errors.push(e.message))
  const assets={'/':'remote/ui/index.html','/remote/connect.js':'remote/ui/connect.js',
    '/remote/style.css':'remote/ui/style.css','/remote/remote-chat.js':'src/web/remote-chat.js'}
  await page.context().route('**/*',async route=>{
    const req=route.request()
    const {hostname,pathname:path}=new URL(req.url())
    if(path.endsWith('/auth')&&req.method()==='POST')auth.push({hostname,path,device:req.postDataJSON().device,relayOnly:req.postDataJSON().relayOnly})
    const headers={'Access-Control-Allow-Origin':'https://agent.dev.opencot.ai',
      'Access-Control-Allow-Credentials':'true','Access-Control-Allow-Methods':'POST',
      'Access-Control-Allow-Headers':'Content-Type'}
    if(req.method()==='OPTIONS')return route.fulfill({status:204,headers})
    if(path==='/'+uid||path==='/'+other) return route.fulfill({contentType:'text/html; charset=utf-8',
      body:await readFile(new URL('../'+assets['/'],import.meta.url))})
    if(assets[path])return route.fulfill({
      contentType:path==='/'?'text/html; charset=utf-8':path.endsWith('.js')?'text/javascript':'text/css',
      body:await readFile(new URL('../'+assets[path],import.meta.url))})
    if(path.endsWith('/auth')&&access){
      const response=access()
      return route.fulfill({status:response.status||200,headers,json:{device:'fixture',ice:[],...response}})
    }
    const json=path.endsWith('/auth')?{device:'fixture',ice:[]}:
      path.endsWith('/offer')?{id:'fake'}:{sdp:'fake'}
    await route.fulfill({json,headers})
  })
  await page.context().exposeFunction('fakePeer',async body=>{
    calls.push(body)
    return peer(body)
  })
  await page.context().addInitScript(()=>{
    class Data extends EventTarget{
      readyState='open'
      async send(raw){
        const {id,body}=JSON.parse(raw)
        const reply=await window.fakePeer(body)
        const bytes=new TextEncoder().encode(JSON.stringify(reply))
        const data=JSON.stringify({id,chunk:btoa(String.fromCharCode(...bytes)),last:true,status:reply.fixtureStatus||200})
        this.dispatchEvent(new MessageEvent('message',{data}))
      }
    }
    window.RTCPeerConnection=class extends EventTarget{
      iceGatheringState='complete'
      constructor(options){
        super()
        if(window.fixtureFailDirect&&options.iceTransportPolicy!=='relay')this.connectionState='failed'
      }
      createDataChannel(){
        const channel=new Data()
        if(this.connectionState==='failed')channel.readyState='connecting'
        return channel
      }
      createOffer(){return {sdp:'offer'}}
      setLocalDescription(value){this.localDescription=value}
      setRemoteDescription(){}
      getStats(){
        const type=window.fixtureRoute
        if(!type)return new Map()
        return new Map([['pair',{type:'candidate-pair',nominated:true,state:'succeeded',localCandidateId:'here',remoteCandidateId:'peer'}],
          ['here',{candidateType:type}],['peer',{candidateType:'host'}]])
      }
      close(){}
    }
  })
  const selected=()=>page.locator('#sessions').evaluate(s=>[s.value,s.selectedOptions[0]?.text])
  return {page,browser,selected,calls,auth,errors}
}

test('phone displays scrollable text-only tables and copies fenced code without granting guest actions',
  {skip:!driver,timeout:30000},async t=>{
  let guest=false
  const table='| 参数 | 数值 | 备注 | 附加说明 | 版本 | 时间 |\n| :--- | ---: | :---: | --- | --- | --- |\n'+
    '| 波特率 | 115200 | A\\|B | <img src=x onerror=alert(1)> | firmware-device-release | 2026-12-29 |'
  const snippet='  <svg onload=alert(1)>\n\tSerial.begin(115200);\n| a | b |\n| - | - |'
  const messages=[
    {role:'user',text:table},
    {role:'assistant',text:table},
    {role:'assistant',branchId:'branch',text:'**说明**\n```html\n'+snippet+'\n```\n\n项 | 值\n:- | -:\n`速度` | 2\n下一行'},
    {role:'assistant',text:'| A | B |\n| --- |\n| C | D |'}
  ]
  const {page,errors,calls}=await fixture(t,body=>{
    if(body.action==='list')return {guest,sessions:[{name:'main'}]}
    return {busy:false,messages}
  },'zh-CN',()=>({guest}))
  await page.addInitScript(()=>Object.defineProperty(navigator,'clipboard',
    {value:{writeText:async text=>{window.copiedText=text}}}))
  await page.goto(origin+uid)
  const chat=page.locator('#history')
  await chat.locator('table').first().waitFor()
  assert.equal(await chat.locator('table').count(),2)
  assert.equal(await chat.locator('.mine table,img,svg[onload],a,script').count(),0)
  assert.equal(await chat.locator('table').first().locator('td').nth(2).textContent(),'A|B')
  assert.equal(await chat.locator('table').first().locator('td').nth(1).evaluate(el=>getComputedStyle(el).textAlign),'right')
  assert.equal(await chat.locator('table code').textContent(),'速度')
  assert.equal(await chat.locator('.reply-table').first().evaluate(el=>el.scrollWidth>el.clientWidth),true)
  assert.equal(await chat.evaluate(el=>el.scrollWidth===el.clientWidth),true)
  assert.equal(await chat.locator('pre').textContent(),snippet)
  await chat.getByRole('button',{name:'复制代码'}).click()
  assert.equal(await page.evaluate(()=>window.copiedText),snippet)
  guest=true
  await page.reload()
  await chat.locator('table').first().waitFor()
  assert.equal(await chat.locator('.code-tools button,.branch').count(),0)
  assert.equal(calls.some(c=>c.action==='send'),false)
  assert.deepEqual(errors,[])
})

test('owner takeover follows a real hosted desktop turn, withdraws the queue, and starts its replacement exactly once',
  {skip:!driver,timeout:90000},async t=>{
  const f=await sandbox(t)
  await f.run([...f.init,'--auth','none'])
  await f.run(['start'])
  const wb=(action,options)=>request(f.home,'workbench',{action,options})
  const {instance}=await wb('catalog')
  const scope=await wb('open',{instance,folder:'base'})
  const {name}=await wb('create',{...scope,requestId:randomUUID(),title:'跨端接管'})
  const phone=body=>remoteCall(f.home,'beef123456781234',body)
  const list=await phone({action:'list'})
  if(list.recoveryVersion!==1)return t.skip('Requires an Agent kernel with session recovery')
  const {page,calls,errors}=await fixture(t,phone)
  page.setDefaultTimeout(14000)
  const turn={...scope,session:name,requestId:randomUUID(),prompt:'hold-this-turn'}
  try{
    await wb('send',turn)
    await page.goto(origin+uid)
    await page.selectOption('#sessions',name)
    await page.waitForSelector('#queue-send:visible')
    await page.fill('#prompt','不要执行')
    await page.click('#queue-send')
    await page.waitForSelector('#drop-queued:visible')
    assert.equal((await wb('history',{...scope,session:name})).recovery.control.queued,true)
    await page.click('#drop-queued')
    await page.waitForSelector('#stop-send:visible')
    assert.equal(f.calls.length,1)
    await page.fill('#prompt','重新核对')
    await page.click('#stop-send')
    await page.getByText('本地回答 ✓',{exact:true}).waitFor()
    await page.waitForSelector('#prompt:enabled')
    const before=await wb('receipt',turn)
    assert.equal(before.stopped,true)
    await page.evaluate(()=>window.dispatchEvent(new Event('online')))
    await page.waitForSelector('#prompt:enabled')
    const result=await wb('history',{...scope,session:name})
    assert.equal(result.messages.filter(m=>m.text==='重新核对').length,1)
    assert.equal(result.messages.filter(m=>m.text==='不要执行').length,0)
    assert.equal(f.calls.length,2)
    assert.deepEqual(calls.filter(c=>c.action==='control').map(c=>c.mode),['queue','drop','stop-send'])
    assert.ok(!calls.some(c=>c.action==='send'))
    assert.deepEqual(errors,[])
  }finally{f.release.resolve()}
})

test('a review can be stopped or acknowledged after reconnect, without replaying the chat or losing its draft',
  {skip:!driver,timeout:65000},async t=>{
  let token=randomUUID(),state='idle',acknowledged=false
  const {page,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {draftScope:'a'.repeat(64),sessions:[{name:'main',busy:state==='external'}]}
    if(body.action==='control'){
      assert.equal(body.runToken,token)
      assert.equal(body.prompt,undefined)
      if(body.mode==='stop-review')state='aborted'
      else if(body.mode==='ack-review')acknowledged=true
      else assert.fail('unexpected operation')
      return {state:'done'}
    }
    return {busy:state==='external',messages:[],recovery:{version:1,phase:'idle',review:state==='idle'?undefined:{token,state,acknowledged}}}
  })
  page.setDefaultTimeout(12000)
  await page.goto(origin+uid)
  await page.fill('#prompt','保留本地草稿')
  state='external'
  await page.reload()
  assert.equal(await page.isDisabled('#prompt'),true)
  await page.getByText('停止审查',{exact:true}).click()
  await page.getByText('知道了',{exact:true}).waitFor()
  token=randomUUID()
  state='done'
  await page.reload()
  await page.getByText('确认收到',{exact:true}).click()
  await page.locator('#project-review').waitFor({state:'hidden'})
  await page.reload()
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await page.inputValue('#prompt'),'保留本地草稿')
  assert.deepEqual(calls.filter(b=>b.action==='control').map(x=>x.mode),['stop-review','ack-review'])
  assert.equal(calls.some(b=>b.action==='send'),false)
  assert.deepEqual(errors,[])
})

const proposal=()=>({
  token:randomUUID(),state:'pending',acknowledged:false,revision:'7'.repeat(64),
  file:'src/calc.js',instruction:'Fix the total <script>alert(1)</script>',expiresAt:Date.now()+120000,
  diff:'--- a/src/calc.js\n+++ b/src/calc.js\n@@ -1,2 +1,2 @@\n-return a + b\n+return a * b\n // <img src="x">\n'
})

test('required candidate tests prevent applying on mobile but leave rejection available',
  {skip:!driver,timeout:45000},async t=>{
  const change=proposal(),changeEvidence={syntax:'passed',required:true,blocked:true,tests:'regression',review:'not-run',write:'not-written'}
  const {page,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {draftScope:'a'.repeat(64),sessions:[{name:'main',busy:true}]}
    if(body.action==='control'){change.state='rejected';return {state:'done'}}
    return {messages:[],busy:change.state==='pending',recovery:{version:1,phase:'approval',change,changeEvidence}}
  })
  await page.goto(origin+uid)
  await page.getByRole('button',{name:'查看差异',exact:true}).click()
  const sheet=page.locator('#change-sheet')
  assert.match(await sheet.innerText(),/项目测试 · 新增失败.*专家验收 · 未运行/)
  assert.equal(await sheet.getByText('确认写入并验收').isDisabled(),true)
  await sheet.getByText('拒绝修改').click()
  await page.locator('#project-change[data-state="rejected"]').waitFor()
  assert.deepEqual(calls.filter(x=>x.action==='control').map(x=>x.mode),['reject-change'])
  assert.deepEqual(errors,[])
})

test('project change shows the entire diff before scoped approval and survives a lost reply without resending',
  {skip:!driver,timeout:65000},async t=>{
  let change
  const sample=proposal()
  const {page,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {draftScope:'a'.repeat(64),sessions:[{name:'main',busy:change?.state==='pending'}]}
    if(body.action==='control'){
      if(body.mode==='approve-change'){
        change={token:sample.token,state:'rolled-back',acknowledged:false}
        return {fixtureStatus:500}
      }
      if(body.mode==='ack-change')change.acknowledged=true
      return {state:'done'}
    }
    return {messages:[],busy:change?.state==='pending',recovery:{version:1,phase:'idle',change}}
  })
  page.setDefaultTimeout(12000)
  await page.goto(origin+uid)
  await page.fill('#prompt','本地草稿')
  change=sample
  await page.reload()
  const open=page.getByRole('button',{name:'查看差异',exact:true})
  await open.waitFor()
  assert.equal(await page.locator('#change-sheet').count(),0)
  await open.click()
  const modal=page.locator('#change-sheet')
  assert.match(await modal.innerText(),/专家验收.*自动回滚/)
  assert.deepEqual(await modal.locator('pre span').allTextContents(),sample.diff.split('\n'))
  assert.equal(await modal.locator('img,script').count(),0)
  assert.equal(await modal.evaluate(el=>el.clientWidth===el.scrollWidth),true)
  assert.equal(calls.filter(c=>c.action==='control').length,0)
  await modal.getByText('确认写入并验收').click()
  await page.locator('#project-change').getByText(/已回滚/).waitFor()
  await page.reload()
  await page.locator('#project-change').getByText('知道了').click()
  await page.locator('#project-change').waitFor({state:'hidden'})
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await page.inputValue('#prompt'),'本地草稿')
  const sent=calls.filter(c=>c.action==='control')
  assert.deepEqual(sent.map(({requestId,...rest})=>rest),[
    {action:'control',session:'main',mode:'approve-change',runToken:sample.token,changeRevision:sample.revision},
    {action:'control',session:'main',mode:'ack-change',runToken:sample.token}
  ])
  assert.equal(calls.some(c=>c.action==='send'),false)
  assert.deepEqual(errors,[])
})

test('project change drops stale diffs, prevents guest access and rejects only the new revision',
  {skip:!driver,timeout:65000},async t=>{
  let guest=false
  const change=proposal(),token=change.token
  const {page,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {guest,draftScope:'a'.repeat(64),sessions:[{name:'main',busy:true}]}
    if(body.action==='control'){
      change.state=body.mode==='reject-change'?'rejected':'aborted'
      return {state:'done'}
    }
    return {busy:true,messages:[],recovery:{version:1,phase:'running',change}}
  },'en-US',()=>({guest}))
  page.setDefaultTimeout(12000)
  await page.goto(origin+uid)
  const panel=page.locator('#project-change')
  const sheet=page.locator('#change-sheet')
  await panel.getByText('View diff').click()
  await sheet.getByText('Apply and verify').waitFor()
  change.revision='f'.repeat(64)
  change.diff=change.diff.replace('a * b','b * a')
  await sheet.waitFor({state:'detached'})
  assert.equal(calls.some(c=>c.action==='control'),false)
  await panel.getByText('View diff').click()
  assert.match(await sheet.innerText(),/b \* a/)
  await sheet.getByText('Reject',{exact:true}).click()
  await panel.getByText(/Rejected/).waitFor()
  change.state='external'
  change.token=randomUUID()
  await panel.getByText('Stop change',{exact:true}).click()
  await panel.getByText(/Stopped/).waitFor()
  change.state='pending'
  await panel.getByText('View diff').click()
  guest=true
  await page.evaluate(()=>{window.dispatchEvent(new Event('offline'));window.dispatchEvent(new Event('online'))})
  await sheet.waitFor({state:'detached'})
  await page.locator('#support-heading').waitFor({state:'visible'})
  assert.equal(await panel.isHidden(),true)
  assert.equal(await panel.textContent(),'')
  assert.doesNotMatch(await page.locator('body').textContent(),/calc\.js|b \* a/)
  assert.deepEqual(calls.filter(c=>c.action==='control').map(({requestId,...rest})=>rest),[
    {action:'control',session:'main',mode:'reject-change',runToken:token,changeRevision:change.revision},
    {action:'control',session:'main',mode:'stop-change',runToken:change.token}
  ])
  assert.deepEqual(errors,[])
})

test('project change refuses approval of expired or incomplete previews',
  {skip:!driver,timeout:40000},async t=>{
  const change=proposal()
  change.diff=change.diff.split(' //')[0] // The hunk is missing its last context line.
  const {page,calls,errors}=await fixture(t,body=>body.action==='list'?
    {draftScope:'a'.repeat(64),sessions:[{name:'main',busy:true}]}:
    {busy:true,messages:[],recovery:{version:1,phase:'running',change}})
  page.setDefaultTimeout(10000)
  await page.goto(origin+uid)
  const panel=page.locator('#project-change')
  await panel.getByText(/差异不完整/).waitFor()
  assert.equal(await panel.locator('button').count(),0)
  change.diff=proposal().diff
  change.expiresAt=Date.now()-1000
  await panel.getByText(/已过期/).waitFor()
  assert.equal(await panel.locator('button').count(),0)
  assert.equal(calls.some(c=>c.action==='control'),false)
  assert.deepEqual(errors,[])
})

const changeBatch=()=>{
  const files=['src/total.js','test/total.js'].map((file,i)=>{
    const source=i?'check(total(2,4), 6)\n':'// 合计 <img src="x">\nreturn a + b\n'
    return {file,bytes:Buffer.byteLength(source),sha256:String(i).repeat(64),source}
  })
  const outbound={token:randomUUID(),state:'outbound',revision:'a'.repeat(64),expiresAt:Date.now()+90000,
    expert:'WS Reviewer',instruction:'修正总价与测试',files}
  const pending={...outbound,state:'pending',revision:'b'.repeat(64),files:files.map(({source,...entry},i)=>({
    ...entry,diff:i?'--- a/source\n+++ b/source\n@@ -1,1 +1,1 @@\n-check(total(2,4), 6)\n+check(total(2,4), 8)\n':proposal().diff
  }))}
  return {outbound,pending}
}

test('owner attention reopens the matching diff, retracts on desktop approval and hides stale or guest entries',
  {skip:!driver,timeout:60000},async t=>{
  const {pending}=changeBatch()
  const {revision,expiresAt}=pending
  let change=pending,guest=false
  const {page,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {guest,draftScope:'a'.repeat(64),sessions:guest?[{name:'main'}]:
      [{name:'main'},{name:session,title,busy:change.state==='pending'}],attention:{version:1,checkedAt:Date.now(),
        items:change.state==='pending'?[{kind:'change',state:'pending',session:guest?'main':session,revision,expiresAt},
          {kind:'change',state:'unknown',session:'not-on-roster'}]:[]}}
    return {messages:[],recovery:{version:1,phase:body.session===session&&change.state==='pending'?'approval':'idle',
      ...(body.session===session?{change}:{})}}
  },'zh-CN',()=>({guest}))
  page.setDefaultTimeout(11000)
  await page.goto(origin+uid)
  await page.fill('#prompt','保留原会话草稿')
  const entry=page.locator('#owner-attention')
  await entry.click()
  assert.match(await entry.textContent(),/等我处理 · 1/)
  await page.locator('.attention-list').getByText(title).click()
  const sheet=page.locator('#change-sheet')
  await sheet.waitFor()
  assert.equal(await sheet.locator('pre').count(),2)
  change={state:'done',token:pending.token}
  await entry.waitFor({state:'hidden'})
  await sheet.waitFor({state:'hidden'})
  await page.selectOption('#sessions','main')
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await page.inputValue('#prompt'),'保留原会话草稿')
  change={...pending,revision:'d'.repeat(64)}
  await entry.click()
  await page.locator('.attention-list').getByText(title).click()
  await page.locator('#project-change').getByText('查看差异').waitFor()
  assert.ok(await sheet.isHidden())
  guest=true
  await page.reload()
  await page.waitForSelector('#prompt:enabled')
  assert.ok(await entry.isHidden())
  assert.equal(await entry.textContent(),'')
  assert.equal(calls.some(c=>c.action==='control'||c.action==='send'),false)
  assert.deepEqual(errors,[])
})

test('change audit card follows a long transcript only while reading the latest message',
  {skip:!driver,timeout:70000},async t=>{
  const {outbound,pending}=changeBatch()
  const messages=Array.from({length:22},(_,i)=>({role:i%2?'assistant':'user',text:'Prior turn '+i}))
  const currentDevice={channel:'paired',code:'AABBCCDD'}
  const started={...currentDevice,at:Date.now()}
  let change
  const display=item=>change={...item,audit:{ref:'abcdef123456',state:item.state,started,revision:item.revision.slice(0,12)}}
  const {page}=await fixture(t,body=>{
    if(body.action==='list')return {draftScope:'a'.repeat(64),sessions:[{name:session,title,busy:!!change}]}
    if(body.action==='send'){
      messages.push({role:'user',text:body.prompt})
      display(outbound)
      return {accepted:true}
    }
    if(body.action==='receipt')return {state:'done'}
    return {messages,busy:!!change,recovery:{version:1,phase:change?'approval':'idle',change,currentDevice}}
  })
  page.setDefaultTimeout(12000)
  await page.goto(origin+uid)
  await page.waitForSelector('#prompt:enabled')
  await page.fill('#prompt','让 Codex 修改 `src/total.js`：'+outbound.instruction.repeat(18))
  await page.click('#submit')
  const panel=page.locator('#project-change')
  await panel.getByText('查看发送内容').waitFor()
  await panel.getByText(/AABBCCDD/).first().waitFor()
  await page.locator('#history').getByText(/让 Codex 修改/).waitFor()
  const feed=page.locator('#feed')
  assert.ok(await panel.evaluate(el=>el.getBoundingClientRect().bottom<=document.getElementById('feed').getBoundingClientRect().bottom+1))
  await feed.evaluate(el=>{el.scrollTop=0})
  display(pending)
  await panel.getByText('查看差异').waitFor()
  assert.equal(await feed.evaluate(el=>el.scrollTop),0)
})

test('project change via chat creates only a draft, then separately approves source sharing and a whole batch',
  {skip:!driver,timeout:70000},async t=>{
  const {outbound,pending}=changeBatch()
  const projectGroup={key:'c'.repeat(32),label:'硬件'}
  let change
  const {page,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {draftScope:'a'.repeat(64),sessions:[{name:'main'},
      {name:session,shortcut:true,title:'项目新会话',projectGroup,busy:!!change}]}
    if(body.action==='send'){change=outbound;return {accepted:true}}
    if(body.action==='receipt')return {state:'done'}
    if(body.action==='control'){
      if(body.mode==='send-change'){change=pending;return {fixtureStatus:500}}
      if(body.mode==='approve-change')change={state:'done',token:outbound.token}
      return {state:'accepted'}
    }
    return {messages:[],busy:!!change,recovery:{version:1,phase:change?'approval':'idle',change}}
  })
  page.setDefaultTimeout(14000)
  const panel=page.locator('#project-change'),sheet=page.locator('#change-sheet')
  await page.goto(origin+uid)
  await page.waitForSelector('#prompt:enabled')
  assert.ok(await page.locator('#codex-draft').isHidden())
  await page.selectOption('#sessions',session)
  await page.fill('#prompt',outbound.instruction)
  await page.click('#codex-draft')
  const fill=page.getByRole('button',{name:'填入对话'})
  await page.fill('#codex-files','../total.js')
  assert.ok(await fill.isDisabled())
  await page.fill('#codex-files','src/total.js\nSRC/total.js')
  assert.ok(await fill.isDisabled())
  await page.fill('#codex-files','src/total.js\ntest/total.js')
  await fill.click()
  const text='让 Codex 修改 `src/total.js` 和 `test/total.js`：'+outbound.instruction
  assert.equal(await page.inputValue('#prompt'),text)
  assert.ok(!calls.some(c=>['send','control'].includes(c.action)))
  await page.click('#submit')
  await panel.getByText('查看发送内容').click()
  assert.deepEqual(await sheet.locator('pre').allTextContents(),outbound.files.map(f=>f.source))
  assert.deepEqual(await sheet.locator('bdi').allTextContents(),outbound.files.map(f=>f.file))
  assert.match(await sheet.innerText(),/WS Reviewer/)
  assert.equal(await sheet.locator('img,script').count(),0)
  assert.equal(await sheet.getByText('确认写入并验收').count(),0)
  assert.doesNotMatch(await page.evaluate(()=>JSON.stringify(sessionStorage)),/合计/)
  await sheet.getByRole('button',{name:'发送给 Codex'}).click()
  await panel.getByText('查看差异').waitFor()
  await page.reload()
  await panel.getByText('查看差异').click()
  assert.deepEqual(await sheet.locator('bdi').allTextContents(),pending.files.map(f=>f.file))
  for(const [i,file] of pending.files.entries()){
    assert.deepEqual(await sheet.locator('pre').nth(i).locator('span').allTextContents(),file.diff.split('\n'))
  }
  assert.equal(await sheet.locator('img,script').count(),0)
  await sheet.getByRole('combobox').selectOption('1')
  const approve=sheet.getByRole('button',{name:'确认写入并验收'})
  assert.equal(await sheet.evaluate(el=>el.clientWidth===el.scrollWidth),true)
  assert.equal(await approve.evaluate(el=>el.getBoundingClientRect().bottom<=window.innerHeight),true)
  await approve.click()
  await panel.getByText(/验收通过/).waitFor()
  assert.deepEqual(calls.filter(c=>c.action==='send').map(c=>[c.session,c.prompt]),[[session,text]])
  assert.deepEqual(calls.filter(c=>c.action==='control').map(({requestId,...rest})=>rest),[
    {action:'control',session,mode:'send-change',runToken:outbound.token,changeRevision:outbound.revision},
    {action:'control',session,mode:'approve-change',runToken:pending.token,changeRevision:pending.revision}
  ])
  assert.deepEqual(errors,[])
})

test('project change device activity follows confirmed steps across reconnect and acknowledgement without resending',
  {skip:!driver,timeout:55000},async t=>{
  const {pending}=changeBatch()
  const at=Date.now(),currentDevice={channel:'paired',code:'7654BEEF'}
  const audit={ref:'ad0123456789',state:'pending',revision:pending.revision.slice(0,12),
    started:{channel:'desktop',code:'DEADBEEF',at},sent:{channel:'paired',code:'BADF00D0',at:at+1}}
  const older={ref:'d123456789ab',state:'done',choice:'approve-change'}
  let change={...pending,audit}
  const {page,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {sessionActions:true,draftScope:'c'.repeat(64),sessions:[{name:'main'},{name:session,title}]}
    if(body.action==='control'){
      if(body.mode==='approve-change'){
        Object.assign(audit,{state:'done',decision:{...currentDevice,at:at+2},choice:body.mode})
        change={token:pending.token,state:audit.state,audit}
      }else if(body.mode==='ack-change')change.acknowledged=true
      return {state:'done'}
    }
    if(body.session==='main')return {messages:[],recovery:{version:1,phase:'idle',currentDevice,changeAudits:[]}}
    return {messages:[],recovery:{version:1,phase:change.state==='done'?'idle':'approval',
      change,changeAudits:[audit,older],currentDevice}}
  })
  page.setDefaultTimeout(11000)
  const panel=page.locator('#project-change'),sheet=page.locator('#change-sheet'),menu=page.locator('#session-menu')
  await page.goto(origin+uid)
  await page.selectOption('#sessions',session)
  await panel.getByText('任务发起 · 桌面端 DEADBEEF').waitFor()
  await panel.getByText('查看差异').click()
  const record=sheet.locator('.audit-record')
  assert.match(await record.innerText(),/桌面端 DEADBEEF/)
  assert.match(await record.innerText(),/网页 BADF00D0/)
  assert.match(await record.innerText(),/当前网页 7654BEEF/)
  assert.equal(await record.locator('time').count(),2)
  assert.equal(await sheet.evaluate(el=>el.scrollWidth===el.clientWidth),true)
  await sheet.getByRole('button',{name:'确认写入并验收'}).click()
  await panel.getByText('确认写入 · 当前网页 7654BEEF').waitFor()
  await panel.getByText('确认收到').click()
  await panel.waitFor({state:'hidden'})
  await page.reload()
  await page.click('#session-tools')
  await menu.getByRole('button',{name:/操作来源.*当前网页 7654BEEF/}).click()
  const rows=menu.locator('.audit-record')
  assert.equal(await rows.count(),2)
  assert.equal(await rows.first().locator('time').count(),3)
  assert.match(await rows.first().innerText(),/任务 ad0123456789/)
  assert.match(await rows.first().innerText(),/确认写入\s+当前网页 7654BEEF/)
  assert.match(await rows.last().innerText(),/未记录/)
  assert.doesNotMatch(await rows.last().innerText(),/BEEF/)
  assert.equal(await menu.evaluate(el=>el.scrollWidth===el.clientWidth),true)
  assert.doesNotMatch(await page.evaluate(()=>JSON.stringify(sessionStorage)),/DEADBEEF|BADF00D0|7654BEEF/)
  await page.evaluate(()=>window.dispatchEvent(new Event('online')))
  await menu.waitFor({state:'hidden'})
  await page.waitForSelector('#prompt:enabled')
  await page.selectOption('#sessions','main')
  await page.click('#session-tools')
  await menu.getByRole('button',{name:/操作来源/}).click()
  await menu.getByText('暂无代码修改记录。').waitFor()
  assert.doesNotMatch(await page.textContent('body'),/DEADBEEF|BADF00D0/)
  assert.deepEqual(calls.filter(c=>c.action==='control').map(c=>c.mode),['approve-change','ack-change'])
  assert.ok(!calls.some(c=>c.action==='send'))
  assert.deepEqual(errors,[])
})

test('project change device activity is read-only in English and safely filters unexpected metadata',
  {skip:!driver,timeout:30000},async t=>{
  const currentDevice={channel:'paired',code:'55667788'}
  const audit={ref:'d123456789ab',state:'rejected',choice:'reject-change',
    started:{...currentDevice,at:Date.now()},decision:{channel:'desktop',code:'55667788',at:Date.now()}}
  const {page,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {draftScope:'f'.repeat(64),sessions:[{name:'main'}]}
    return {messages:[],recovery:{version:1,phase:'idle',currentDevice,changeAudits:[
      audit,{ref:'do-not-display',state:'done'},
      {ref:'abcabcabcabc',state:'done',started:{channel:'do-not-display',code:'do-not-display',at:1e16}}]}}
  },'en-US')
  await page.setViewportSize({width:320,height:650})
  await page.goto(origin+uid)
  await page.getByRole('button',{name:'Device activity'}).click()
  const menu=page.locator('#session-menu')
  assert.equal(await menu.locator('.audit-record').count(),2)
  assert.match(await menu.innerText(),/Rejected\s+Desktop 55667788/)
  assert.match(await menu.innerText(),/Requested\s+This browser 55667788/)
  assert.doesNotMatch(await menu.innerText(),/\p{Script=Han}|do-not-display|Invalid Date/u)
  assert.equal(await menu.evaluate(el=>el.scrollWidth===el.clientWidth),true)
  assert.ok(!calls.some(c=>['send','control'].includes(c.action)))
  assert.deepEqual(errors,[])
})

test('project change requires intact previews across files and discards stale outbound actions',
  {skip:!driver,timeout:70000},async t=>{
  const {outbound,pending}=changeBatch()
  let change={...outbound,files:outbound.files.map(f=>({...f,source:f.source.slice(1)}))}
  let guest=false
  const {page,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {guest,draftScope:'d'.repeat(64),sessions:[{name:'main',busy:true}]}
    if(body.action==='control'){change={token:outbound.token,state:'rejected'};return {state:'done'}}
    return {busy:true,messages:[],recovery:{version:1,phase:'approval',change}}
  },'en-US',()=>({guest}))
  page.setDefaultTimeout(14000)
  await page.goto(origin+uid)
  const panel=page.locator('#project-change'),sheet=page.locator('#change-sheet')
  await panel.getByText(/Incomplete request/).waitFor()
  assert.equal(await panel.locator('button').count(),0)
  change=outbound
  await panel.getByText('Review request').click()
  await sheet.getByRole('button',{name:'Send to Codex'}).waitFor()
  change={...pending,files:[pending.files[0],{...pending.files[1],diff:'@@'}]}
  await sheet.waitFor({state:'detached'})
  await panel.getByText(/Incomplete diff/).waitFor()
  assert.equal(await panel.locator('button').count(),0)
  assert.ok(!calls.some(c=>c.action==='control'))
  change={...outbound,revision:'c'.repeat(64)}
  await panel.getByText('Review request').click()
  await sheet.getByText('Reject',{exact:true}).click()
  await panel.getByText(/Rejected/).waitFor()
  change=outbound
  await panel.getByText('Review request').click()
  guest=true
  await page.evaluate(()=>{window.dispatchEvent(new Event('offline'));window.dispatchEvent(new Event('online'))})
  await sheet.waitFor({state:'detached'})
  await page.locator('#support-heading').waitFor({state:'visible'})
  assert.ok(await page.locator('#codex-draft').isHidden())
  assert.doesNotMatch(await page.locator('body').textContent(),/src\/total|WS Reviewer|合计/)
  assert.deepEqual(calls.filter(c=>c.action==='control').map(({requestId,...rest})=>rest),[
    {action:'control',session:'main',mode:'reject-change',runToken:outbound.token,changeRevision:'c'.repeat(64)}
  ])
  assert.deepEqual(errors,[])
})

test('owner takeover preserves drafts on unknown outcome without replaying control or sending a regular message',
  {skip:!driver,timeout:30000},async t=>{
  const token=randomUUID()
  let status='accepted'
  const {page,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {draftScope:'f'.repeat(64),sessions:[{name:'main',busy:true}]}
    if(body.action==='control'||body.action==='receipt')return {state:status,queued:true}
    return {busy:true,messages:[],recovery:{version:1,phase:'running',control:{runToken:token,queued:status==='accepted'&&calls.some(c=>c.action==='control')}}}
  })
  await page.goto(origin+uid)
  await page.fill('#prompt','检查后再交付')
  await page.click('#queue-send')
  await page.getByText('一条消息已排队，当前任务结束后发送。',{exact:true}).waitFor()
  status='unknown'
  await page.reload()
  await page.getByText('操作结果未知。请先核对会话，避免重复提交。',{exact:true}).waitFor()
  assert.equal(await page.inputValue('#prompt'),'检查后再交付')
  assert.equal(calls.filter(c=>c.action==='control').length,1)
  assert.ok(!calls.some(c=>c.action==='send'))
  assert.deepEqual(errors,[])
})

test('owner takeover displays verified progress, survives a lost queue ack, and stops the next run by its fresh token',
  {skip:!driver,timeout:35000},async t=>{
  const draftScope='b'.repeat(64),epoch=randomUUID(),first=randomUUID(),second=randomUUID(),queueToken=randomUUID()
  let active=first,queued=false,queueId,stopId,releaseAck
  const held=new Promise(resolve=>{releaseAck=resolve})
  t.after(()=>releaseAck())
  const {page,calls,errors}=await fixture(t,async body=>{
    if(body.action==='list')return {draftScope,recoveryVersion:1,sessions:[{name:session,title,busy:!!active}]}
    if(body.action==='control'){
      if(body.mode==='queue'){
        queued=true
        queueId=body.requestId
        await held
        return {state:'accepted',queued:true}
      }
      if(body.mode==='stop'){
        stopId=body.requestId
        active=null
        return {state:'accepted'}
      }
    }
    if(body.action==='receipt'){
      if(body.requestId===stopId)return {state:'done'}
      if(body.requestId===queueId)return active?{state:'accepted',queued}:{state:'failed',stopped:true}
      return {state:'missing'}
    }
    const recovery={version:1,epoch,phase:active?'expert':'idle',cursor:1,revision:'b'.repeat(64),
      budget:{mode:'observe',policy:'auto',calibrationStatus:'warming',samples:5,minSamples:8,
        estimatedInput:1500,actualInput:1418,cacheRead:1370,limit:32000,outputReserve:3200},
      compaction:{status:'saved',tokensBefore:300,tokensAfter:200,savedTokens:100,savedPercent:33.3},
      control:{runToken:active,queued,queueToken:queued?queueToken:undefined},
      work:{completed:['read','read','user-private-path','__proto__'],pending:['review'],blocked:['expert'],
        next:'report',waitingFor:active?'expert':null,status:active?'running':'cancelled'}}
    return {busy:!!active,messages:[{role:'user',text:active===first?'检查原始文件':'补一份清单'}],recovery}
  })
  await page.goto(origin+uid)
  await page.selectOption('#sessions',session)
  await page.waitForSelector('#queue-send:visible')
  assert.match(await page.innerText('#work-summary'),/读取文件 × 2/)
  await page.locator('#budget-summary summary').click()
  const summary=await page.innerText('#budget-summary')
  assert.match(summary,/有效样本 5 \/ 8/)
  assert.match(summary,/1,418 · 其中缓存读取 1,370/)
  assert.match(summary,/300 → 200 tokens · 释放约 100/)
  await page.locator('#budget-summary summary').click()
  assert.match(await page.innerText('#work-summary'),/等待专家回复/)
  assert.match(await page.innerText('#work-summary'),/交付结果/)
  assert.doesNotMatch(await page.innerText('#work-summary'),/user-private-path|__proto__/)
  await page.fill('#prompt','补一份清单')
  await page.evaluate(()=>{const b=document.querySelector('#queue-send');b.click();b.click()})
  await page.waitForSelector('#control-note:visible')
  await page.reload()
  await page.waitForSelector('#drop-queued:visible')
  releaseAck()
  assert.equal(await page.inputValue('#sessions'),session)
  assert.equal(await page.inputValue('#prompt'),'')
  assert.equal(await page.isDisabled('#prompt'),true)
  assert.equal(calls.filter(c=>c.action==='control').length,1)
  assert.equal(calls.find(c=>c.action==='control').runToken,first)
  assert.equal(calls.find(c=>c.action==='control').prompt,'补一份清单')
  queued=false
  active=second
  await page.waitForSelector('#queue-send:visible')
  await page.click('#stop-turn')
  await page.getByText('本轮已停止。',{exact:true}).waitFor()
  await page.waitForSelector('#prompt:enabled')
  assert.deepEqual(calls.filter(c=>c.action==='control').map(c=>[c.mode,c.runToken]),[['queue',first],['stop',second]])
  assert.ok(!calls.some(c=>c.action==='send'))
  assert.equal(await page.locator('#history article').count(),1)
  assert.deepEqual(errors,[])
})

test('owner takeover cancels a phone turn before sending the follow-up and preserves a new draft when control is stale',
  {skip:!driver,timeout:32000},async t=>{
  const epoch=randomUUID(),first=randomUUID(),second=randomUUID(),draftScope='c'.repeat(64)
  let sent,queued,pending=false,active
  const {page,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {draftScope,recoveryVersion:1,sessions:[{name:'main',busy:!!active}]}
    if(body.action==='send'){
      sent=body.requestId
      active=first
      return {accepted:true}
    }
    if(body.action==='control'){
      if(body.mode==='stop-send'){
        queued=body.requestId
        pending=true
        return {state:'accepted',queued:true}
      }
      return {state:'rejected'}
    }
    const recovery={version:1,epoch,phase:active?'running':'idle',cursor:3,revision:'d'.repeat(64),
      control:{runToken:active,queued:pending,stopping:pending},work:{completed:['test'],pending:['deploy'],next:'review'}}
    if(body.action==='receipt'){
      if(body.requestId===sent&&active!==first)return {state:'failed',stopped:true}
      return {state:'accepted',queued:pending&&body.requestId===queued,recovery}
    }
    return {busy:!!active,messages:active===second?[{role:'user',text:'Review only'}]:[],recovery}
  },'en-US')
  await page.goto(origin+uid)
  await page.fill('#prompt','Deploy after testing')
  await page.click('#submit')
  await page.waitForSelector('#stop-send:visible')
  assert.match(await page.innerText('#work-summary'),/Verify/)
  for(const width of [320,390,1024]){
    await page.setViewportSize({width,height:650})
    assert.ok(await page.evaluate(()=>document.querySelector('#queue-send').getBoundingClientRect().right<=innerWidth))
  }
  await page.fill('#prompt','Review only')
  await page.click('#stop-send')
  await page.getByText('Queued. Waiting for the current task to stop.',{exact:true}).waitFor()
  active=second
  pending=false
  await page.getByText('Review only',{exact:true}).waitFor()
  await page.waitForSelector('#queue-send:visible')
  assert.equal(await page.inputValue('#prompt'),'')
  assert.ok(!calls.some(c=>c.action==='history'&&c.requestId===sent))
  await page.fill('#prompt','Keep this draft')
  await page.click('#queue-send')
  await page.getByText('Action could not be completed. Check the current task.',{exact:true}).waitFor()
  assert.equal(await page.inputValue('#prompt'),'Keep this draft')
  assert.equal(calls.filter(c=>c.action==='send').length,1)
  assert.deepEqual(calls.filter(c=>c.action==='control').map(c=>[c.mode,c.runToken]),[['stop-send',first],['queue',second]])
  assert.equal(/\p{Script=Han}/u.test(await page.innerText('body')),false)
  assert.deepEqual(errors,[])
})

test('owner takeover never shows privileged work to guests or enables unsupported peers',
  {skip:!driver,timeout:20000},async t=>{
  let support=true
  const {page,errors,calls}=await fixture(t,body=>{
    if(body.action==='list')return {guest:support,draftScope:'a'.repeat(64),sessions:[{name:'main',busy:true}]}
    return {busy:true,messages:[],recovery:support?
      {version:1,phase:'running',review:{state:'external',token:randomUUID(),acknowledged:false},
        currentDevice:{channel:'paired',code:'ABCD1234'},changeAudits:[{ref:'aaaaaaaaaaaa',state:'done'}],
        change:{token:randomUUID(),state:'done',audit:{ref:'aaaaaaaaaaaa',state:'done'}},
        budget:{actualInput:123},compaction:{status:'saved'},control:{runToken:randomUUID()},work:{pending:['deploy']}}:
      {version:1,phase:'running'}}
  },'zh-CN',()=>({guest:support}))
  await page.goto(origin+uid)
  for(const guest of [true,false]){
    if(!guest){support=false;await page.reload()}
    await page.waitForSelector('#progress:visible')
    assert.equal(await page.isDisabled('#prompt'),true)
    assert.equal(await page.locator('#work-summary:visible,#takeover:visible,#control-note:visible').count(),0)
    assert.equal(await page.textContent('#work-summary'),'')
    assert.equal(await page.textContent('#budget-summary'),'')
    assert.equal(await page.locator('#project-review').isHidden(),true)
    assert.equal(await page.textContent('#project-review'),'')
    assert.equal(await page.textContent('#project-change'),'')
    assert.equal(await page.isVisible('#session-tools'),false)
    assert.doesNotMatch(await page.textContent('body'),/ABCD1234|aaaaaaaaaaaa/)
  }
  assert.ok(!calls.some(c=>c.action==='control'))
  assert.deepEqual(errors,[])
})

test('two tabs share one device without fighting over the transport or replaying a pending write',
  {skip:!driver,timeout:23000},async t=>{
  const lost=Promise.withResolvers()
  const {page,calls,auth,errors}=await fixture(t,async body=>{
    if(body.action==='pair')return {state:'approved'}
    if(body.action==='list')return {sessions:[{name:'main'}],draftScope:'b'.repeat(64)}
    if(body.action==='history')return {messages:[]}
    if(body.action==='send'){await lost.promise;return {accepted:true}}
    if(body.action==='receipt')return {state:'accepted',progress:{status:'running',text:'found original'}}
    throw Error('Unexpected operation')
  },'zh-CN',()=>({phoneVersion:1}))
  await page.goto(origin+uid)
  await page.fill('#prompt','follow one request')
  await page.click('#submit')
  await page.waitForSelector('#pending-message:visible')
  const second=await page.context().newPage()
  second.on('pageerror',e=>errors.push(e.message))
  try{
    await second.goto(origin+uid)
    await second.waitForSelector('#prompt:enabled')
    await page.waitForSelector('#auth:visible')
    assert.equal(await page.isVisible('#chat'),false)
    await page.evaluate(()=>window.dispatchEvent(new Event('online')))
    await page.waitForTimeout(1100)
    assert.equal(auth.length,2)
    await page.click('#retry')
    await second.waitForSelector('#auth:visible')
    await page.getByText('found original').waitFor()
    assert.equal(auth.length,3)
    assert.equal(new Set(auth.map(x=>x.device)).size,1)
    assert.equal(calls.filter(x=>x.action==='send').length,1)
    assert.equal(new Set(calls.filter(x=>x.requestId).map(x=>x.requestId)).size,1)
    assert.deepEqual(errors,[])
  }finally{lost.resolve()}
})

test('foreground probe retires a stalled peer, rejects late denial, falls back to relay and never resends an uncertain write',
  {skip:!driver,timeout:23000},async t=>{
  const lost=Promise.withResolvers(),stale=Promise.withResolvers()
  let stall=false
  const {page,calls,auth,errors}=await fixture(t,async body=>{
    if(body.action==='pair')return {state:'approved'}
    if(body.action==='list'){
      if(stall){stall=false;await stale.promise;return {fixtureStatus:403,phone:true,error:'Retired peer'}}
      return {sessions:[{name:'main'}],draftScope:'a'.repeat(64)}
    }
    if(body.action==='history')return {messages:[]}
    if(body.action==='send'){await lost.promise;return {accepted:true}}
    if(body.action==='receipt')return {state:'missing'}
    throw Error('Unexpected write')
  },'zh-CN',()=>({phoneVersion:1}))
  await page.goto(origin+uid)
  await page.fill('#prompt','one uncertain write')
  await page.click('#submit')
  await page.waitForSelector('#pending-message:visible')
  stall=true
  try{
    await page.evaluate(()=>{
      window.fixtureFailDirect=true
      window.fixtureRoute='relay'
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await page.waitForFunction(()=>document.querySelector('#mode').dataset.path==='relay'&&
      document.querySelector('#state').textContent.includes('提交结果未知'))
  }finally{lost.resolve();stale.resolve()}
  await page.waitForTimeout(100)
  assert.equal(await page.isVisible('#auth'),false)
  assert.equal(await page.inputValue('#prompt'),'one uncertain write')
  assert.deepEqual(auth.map(a=>a.relayOnly),[false,false,true])
  const sends=calls.filter(c=>c.action==='send')
  assert.equal(sends.length,1)
  assert.deepEqual(calls.filter(c=>c.action==='receipt').map(c=>c.requestId),[sends[0].requestId])
  assert.deepEqual(errors,[])
})

test('100 browser reconnects preserve one request through alternating direct and TURN routes',
  {skip:!driver,timeout:220000},async t=>{
  const epoch=randomUUID(),draftScope='1'.repeat(64)
  let attempt=0,finished=false,submitted=false
  const metrics={list:[],receipt:[]}
  const lost=Promise.withResolvers()
  const {page,calls,auth,errors}=await fixture(t,async body=>{
    if(body.action==='list')return {recoveryVersion:1,draftScope,sessions:[{name:session,title,busy:submitted&&!finished}]}
    if(body.action==='send'){
      submitted=true
      // The server accepted this request, but the first channel never saw the ack.
      await lost.promise
      return {accepted:true}
    }
    if(body.action==='receipt'){
      if(finished)return {state:'done'}
      const phase=attempt%2?'expert':'approval'
      return {state:'accepted',progress:{status:'running',text:'live-'+attempt},
        recovery:{version:1,phase,epoch,cursor:attempt,revision:'2'.repeat(64)}}
    }
    return {messages:finished?[{role:'user',text:'review'},{role:'assistant',text:'reviewed once'}]:[]}
  })
  await page.goto(origin+uid)
  await page.selectOption('#sessions',session)
  await page.fill('#prompt','review')
  await page.click('#submit')
  await page.waitForFunction(()=>!!document.querySelector('#pending-message').textContent)
  try{
    for(attempt=1;attempt<=100;attempt++){
      await page.evaluate(n=>{
        window.fixtureRoute=n%2?'host':'relay'
        window.dispatchEvent(new Event('offline'))
        window.dispatchEvent(new Event('online'))
      },attempt)
      await page.waitForFunction(({n,name})=>
        document.querySelector('#mode').dataset.path===(n%2?'direct':'relay')&&
        document.querySelector('#sessions').value===name&&
        document.querySelector('#state').textContent===(n%2?'专家处理中':'等待审批')&&
        document.querySelector('#partial').textContent==='live-'+n,{n:attempt,name:session})
      const times=await page.evaluate(()=>['list','receipt'].map(k=>performance.getEntriesByName('opencot.resume.'+k)[0]?.duration))
      for(const [i,key] of ['list','receipt'].entries()){
        assert.ok(Number.isFinite(times[i]))
        metrics[key].push(times[i])
      }
      if(attempt===1)lost.resolve()
    }
  }finally{lost.resolve()}
  finished=true
  await page.getByText('reviewed once',{exact:true}).waitFor()
  assert.equal(await page.locator('#history article').count(),2)
  assert.equal(auth.length,101)
  const sent=calls.filter(c=>c.action==='send')
  assert.equal(sent.length,1)
  assert.ok(calls.filter(c=>c.action==='receipt').length>=100)
  assert.ok(calls.filter(c=>c.requestId).every(c=>c.requestId===sent[0].requestId&&c.session===session))
  for(const [key,values] of Object.entries(metrics)){
    values.sort((a,b)=>a-b)
    t.diagnostic('Chromium simulated reconnects '+key+' (100 samples) P50 '+values[49].toFixed(1)+'ms P95 '+values[94].toFixed(1)+'ms')
  }
  assert.deepEqual(errors,[])
})

test('account-scoped phone drafts survive reload and oversized paste, reset cursors on restart, never follow an account change',
  {skip:!driver,timeout:45000},async t=>{
  let scope='1'.repeat(64),epoch=randomUUID(),revision='2'.repeat(64),reply='first'
  const {page,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {draftScope:scope,recoveryVersion:1,sessions:[{name:session,title}]}
    const recovery={epoch,version:1,cursor:7,revision,phase:'idle'}
    if(body.resume?.epoch===epoch)return {unchanged:true,recovery}
    return {messages:[{role:'assistant',text:reply}],recovery}
  })
  await page.goto(origin+uid)
  await page.selectOption('#sessions',session)
  await page.waitForSelector('#prompt:enabled')
  await page.evaluate(()=>{
    const clipboardData=new DataTransfer()
    clipboardData.setData('text/plain','X'.repeat(12001))
    document.querySelector('#prompt').dispatchEvent(new ClipboardEvent('paste',{clipboardData,cancelable:true}))
  })
  assert.equal((await page.inputValue('#prompt')).length,12001)
  assert.equal(await page.isDisabled('#submit'),true)
  assert.match(await page.innerText('#length'),/拆分/)
  await page.reload()
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await page.inputValue('#sessions'),session)
  assert.equal((await page.inputValue('#prompt')).length,12001)
  await page.fill('#prompt','unsent')
  const old=epoch
  epoch=randomUUID()
  revision='3'.repeat(64)
  reply='restarted'
  await page.evaluate(()=>window.dispatchEvent(new Event('online')))
  await page.getByText('restarted',{exact:true}).waitFor()
  assert.ok(calls.some(c=>c.resume?.epoch===old))
  assert.equal(await page.inputValue('#prompt'),'unsent')
  scope='4'.repeat(64)
  await page.reload()
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await page.inputValue('#sessions'),'main')
  assert.equal(await page.inputValue('#prompt'),'')
  assert.ok(!calls.some(c=>c.action==='send'))
  assert.deepEqual(errors,[])
})

test('support is a single durable conversation, including earlier messages, mobile reconnect and immediate revocation',
  {skip:!driver,timeout:30000},async t=>{
  const before=randomUUID()
  let revoked=false,sent=false
  const {page,calls,errors}=await fixture(t,body=>{
    if(revoked)return {fixtureStatus:403}
    if(body.action==='list')return {guest:true,instanceName:'维特',sessions:[{name:'main',updated:sent?2:1}]}
    if(body.action==='send'){sent=true;return {accepted:true}}
    if(body.action==='receipt')return {state:sent?'done':'missing'}
    if(body.before)return {messages:[{role:'user',text:'上一页的提问'}]}
    return {before,messages:sent?[{role:'user',text:'请继续'},{role:'assistant',text:'检查指示灯'}]:
      [{role:'assistant',text:'检查充电器',branchId:'no-branch'}]}
  },'zh-CN',()=>({guest:true}))
  await page.goto(origin+uid)
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await page.title(),'维特 · 在线客服')
  assert.equal(await page.innerText('#support-name'),'维特')
  assert.equal(await page.getAttribute('#prompt','maxlength'),'4000')
  assert.match(await page.innerText('#support-note'),/记录/)
  for(const width of [1024,320,390]){
    await page.setViewportSize({width,height:720})
    assert.equal(await page.locator('#toggle:visible,#quick-new:visible,#session-tools:visible,#rail:visible,#sessions:visible,#suggestions:visible,#templates:visible,.branch:visible').count(),0)
    assert.ok(await page.evaluate(()=>document.querySelector('#submit').getBoundingClientRect().right<=innerWidth))
  }
  await page.click('#earlier')
  await page.getByText('上一页的提问').waitFor()
  assert.equal(calls.find(c=>c.before).before,before)
  assert.deepEqual(await page.locator('#history article > span[dir]').allTextContents(),['上一页的提问','检查充电器'])
  assert.equal(await page.isVisible('#earlier'),false)
  await page.fill('#prompt','请继续')
  await page.click('#submit')
  await page.waitForFunction(()=>document.querySelector('#pending-message').textContent==='请继续')
  await page.evaluate(()=>window.dispatchEvent(new Event('online')))
  await page.getByText('检查指示灯').waitFor()
  assert.equal(calls.filter(c=>c.action==='send').length,1)
  assert.ok(calls.every(c=>c.action==='list'||(c.session==='main'&&['history','send','receipt'].includes(c.action))))
  await page.fill('#prompt','这条草稿应当被清理')
  revoked=true
  await page.click('#earlier')
  await page.getByRole('heading',{name:'访问已结束'}).waitFor()
  assert.equal(await page.isVisible('#chat'),false)
  assert.equal(await page.isVisible('#rail'),false)
  assert.equal(await page.inputValue('#prompt'),'')
  assert.equal(await page.textContent('#history'),'')
  assert.doesNotMatch(await page.textContent('body'),/维特|检查指示灯|这条草稿/)
  assert.deepEqual(errors,[])
})

test('slow history stays single-flight while new metadata invalidates a late response',
  {skip:!driver,timeout:45000},async t=>{
  let reads=0,lists=0
  const first=Promise.withResolvers()
  const {page,errors}=await fixture(t,async body=>{
    if(body.action==='list')return {sessions:[{name:'main',metadataRev:Math.min(++lists,2)}]}
    if(body.action==='history'&&++reads===1){
      await first.promise
      return {messages:[{role:'assistant',text:'已失效历史'}],metadataRev:1}
    }
    return {messages:[{role:'assistant',text:'已刷新历史'}],metadataRev:2}
  })
  try{
    await page.goto(origin+uid)
    await page.waitForSelector('#chat:visible')
    for(let n=0;n<120&&lists<2;n++)await new Promise(resolve=>setTimeout(resolve,100))
    assert.ok(lists>=2)
    assert.equal(reads,1)
  }finally{first.resolve()}
  await page.getByText('已刷新历史').waitFor()
  assert.equal(await page.getByText('已失效历史').count(),0)
  assert.equal(reads,2)
  assert.deepEqual(errors,[])
})

async function createPhoneBoard(home,owner){
  const call=(action,options)=>request(home,'workbench',{action,options})
  const {instance,assistantUid}=await call('catalog')
  const projectRoot=join(home,'..','test-private-project'),projectId=randomUUID(),root=join(projectRoot,'.opencot')
  await mkdir(root,{recursive:true})
  await writeFile(join(root,'workspace.json'),JSON.stringify({id:projectId,registrationId:randomUUID(),rootPath:projectRoot}))
  const base={instance,folder:'base',workspaceId:'agent',agentUid:assistantUid,projectRoot,projectId}
  const {name:session}=await call('create-project',{...base,requestId:randomUUID()})
  // Seed the owner-scoped board without a cloud login. The production
  // board editor intentionally rejects a missing desktop account on Windows.
  const db=new DatabaseSync(join(home,'tasks.sqlite'))
  try{
    const {profile}=db.prepare('SELECT profile FROM workbench_threads WHERE name=?').get(session)
    const directory=db.prepare('SELECT p.project,d.path,d.fingerprint,d.registration FROM workbench_thread_roots d JOIN workbench_thread_projects p ON p.thread=d.thread WHERE d.thread=?').get(session)
    const scope=createHash('sha256').update(JSON.stringify([profile,instance,owner,assistantUid,directory])).digest('hex')
    const board={round:randomUUID(),team:{name:'验证',objective:'private-objective'},
      cards:[{id:randomUUID(),state:'queued',title:'private-card'}],external:[],attempts:[]}
    db.prepare('INSERT INTO project_boards VALUES(?,?,?,?,?,?)').run(profile,scope,session,randomUUID(),JSON.stringify(board),Date.now())
  }finally{db.close()}
}
test('public phone pairs through the real local security console, drops revoked data and requires a fresh code',
  {skip:!driver,timeout:90000},async t=>{
  const f=await sandbox(t)
  await f.run([...f.init,'--auth','none'])
  const config={owner:'fixture-'+randomUUID(),secret:'3'.repeat(64),agent:uid,enabled:true}
  await writeFile(join(f.home,'public-remote.json'),JSON.stringify(config))
  await f.run(['start'])
  await createPhoneBoard(f.home,config.owner)
  const device='d'.repeat(16)
  let proof
  const {page,browser,calls,errors}=await fixture(t,async body=>{
    if(body.action==='pair'){
      const g={kind:'peer',agent:uid,owner:config.owner,offer:'f'.repeat(64),device,id:randomUUID().replaceAll('-',''),
        until:Math.floor(Date.now()/1000)+300}
      const data=Buffer.from(JSON.stringify(g)).toString('base64url')
      proof=data+'.'+createHmac('sha256',config.secret).update(data).digest('hex')
      return request(f.home,'phone-entry',{remote:true,channel:'paired',proof,key:body.key})
    }
    try{return await remoteCall(f.home,device,body,(h,m,p)=>request(h,m,{...p,proof}))}
    catch{return {fixtureStatus:403,phone:true,error:'Denied'}}
  },'zh-CN',()=>({phoneVersion:1}))
  page.setDefaultTimeout(14000)
  await page.goto(origin+uid)
  await page.waitForSelector('#auth:visible')
  assert.deepEqual(calls.map(c=>c.action),['pair'])
  const code=(await page.innerText('#auth p')).match(/[A-F0-9]{8}/)?.[0]
  assert.ok(code)
  const server=await openConsole(f.home,0)
  t.after(()=>server.close())
  const desk=await browser.newPage({viewport:{width:1180,height:900}})
  desk.on('pageerror',e=>errors.push(e.message))
  desk.setDefaultTimeout(15000)
  await desk.goto(server.url)
  await desk.click('[data-page=security]')
  await desk.getByText('登记码 '+code,{exact:true}).waitFor()
  await desk.click('[data-do=phone-approve]')
  await desk.click('[data-do=confirm]')
  await desk.waitForSelector('[data-do=phone-approve]',{state:'detached'})
  await page.click('#retry')
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await page.isVisible('#project-progress'),false)
  await desk.click('[data-do=phone-projects]')
  await desk.locator('#dialog').getByText(/test-private-project/).waitFor()
  await desk.click('[data-do=phone-project]')
  await desk.click('[data-do=confirm]')
  await page.click('#project-progress')
  const shown=await page.innerText('.project-list')
  assert.match(shown,/待开始 1/)
  assert.doesNotMatch(shown,/private-card|private-objective|[A-Z]:\\/)
  assert.equal(await page.locator('.project-list button').count(),0)
  await desk.click('[data-do=phone-projects]')
  await desk.getByText('停止共享',{exact:true}).click()
  await desk.click('[data-do=confirm]')
  await desk.waitForSelector('[data-do=confirm]',{state:'detached'})
  // The fixture routes IPC directly, so explicitly simulate the closed peer.
  await page.evaluate(()=>{window.dispatchEvent(new Event('offline'));window.dispatchEvent(new Event('online'))})
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await page.isVisible('#project-progress'),false)
  assert.equal(await page.isVisible('.project-list'),false)
  await page.fill('#prompt','草稿不可泄露')
  await desk.click('[data-do=phone-revoke]')
  await desk.click('[data-do=confirm]')
  await desk.waitForSelector('[data-do=phone-revoke]',{state:'detached'})
  await page.waitForSelector('#auth:visible')
  assert.equal(await page.isVisible('#chat'),false)
  assert.equal(await page.inputValue('#prompt'),'')
  await page.click('#retry')
  await page.getByText(/权限已撤销/).waitFor()
  await page.click('#retry')
  await page.getByText(/登记码 [A-F0-9]{8}/).waitFor()
  assert.equal((await page.innerText('#auth p')).includes(code),false)
  assert.notEqual(calls.at(-1).key,calls[0].key)
  assert.deepEqual(errors,[])
})

test('support authentication shows sign-in and waiting states with explicit retry and handles transient errors',
  {skip:!driver,timeout:30000},async t=>{
  let status=401
  const {page,calls,auth,errors}=await fixture(t,body=>body.action==='list'?
    {guest:true,instanceName:'Support',sessions:[{name:'main'}]}:{messages:[]},
  'en-US',()=>({status,guest:true}))
  await page.goto(origin+uid)
  await page.getByRole('heading',{name:'Sign in to continue'}).waitFor()
  assert.equal(await page.isVisible('#login'),true)
  status=403
  await page.click('#retry')
  await page.getByRole('heading',{name:'Awaiting access'}).waitFor()
  assert.equal(await page.isVisible('#login'),false)
  assert.equal(await page.isVisible('#chat'),false)
  assert.equal(calls.length,0)
  assert.equal(auth.length,2)
  status=503
  await page.click('#retry')
  await page.getByText('Disconnected · Reconnecting').waitFor()
  status=200
  await page.waitForSelector('#prompt:enabled',{timeout:7000})
  assert.equal(await page.innerText('#welcome-title'),'How can I help?')
  assert.match(await page.innerText('#support-note'),/recorded/)
  assert.equal(await page.isVisible('#suggestions'),false)
  assert.equal(await page.isVisible('#auth'),false)
  assert.deepEqual(errors,[])
})

test('a changed grant clears stale drafts and contents before showing a new account or the original owner',
  {skip:!driver,timeout:30000},async t=>{
  let asGuest=false
  const {page,errors}=await fixture(t,body=>{
    if(body.action==='list')return asGuest?{guest:true,instanceName:'维特',sessions:[{name:'main'}]}:
      {sessionActions:true,instanceName:'维特',sessions:[{name:'main'},{name:session,title}]}
    return {messages:[{role:'assistant',text:asGuest?'客户回复':'私人回复'}]}
  },'zh-CN',()=>({guest:asGuest}))
  await page.setViewportSize({width:1080,height:720})
  await page.goto(origin+uid)
  await page.getByText('私人回复').waitFor()
  await page.fill('#prompt','设备草稿')
  asGuest=true
  await page.evaluate(()=>window.dispatchEvent(new Event('online')))
  await page.getByText('客户回复').waitFor()
  assert.equal(await page.inputValue('#prompt'),'')
  assert.equal(await page.isVisible('#rail'),false)
  assert.doesNotMatch(await page.textContent('body'),/私人回复|评审协作/)
  await page.fill('#prompt','客服草稿')
  asGuest=false
  await page.evaluate(()=>window.dispatchEvent(new Event('online')))
  await page.getByText('私人回复').waitFor()
  assert.equal(await page.inputValue('#prompt'),'')
  assert.equal(await page.isVisible('#rail'),true)
  assert.equal(await page.isVisible('#templates'),true)
  assert.equal(await page.getAttribute('#prompt','maxlength'),'12000')
  assert.equal(await page.isVisible('#support-heading'),false)
  assert.equal(await page.isVisible('#support-note'),false)
  assert.deepEqual(errors,[])
})

test('paired instance stays visible with the drawer closed, reconnects and never leaks to another link',
  {skip:!driver,timeout:30000},async t=>{
  let instanceName='维特',held
  const {page,errors,calls}=await fixture(t,async body=>{
    if(body.action==='list'){
      if(held)await held.promise
      return {instanceName,sessions:[{name:session,title}]}
    }
    return {messages:[]}
  })
  const compact=page.locator('#compact-agent'),railName=page.locator('#agent-name')
  await page.goto(origin+uid)
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await compact.innerText(),'维特')
  assert.equal(await page.title(),'维特 · 远程会话')
  assert.equal(await page.getAttribute('#prompt','placeholder'),'发消息给 维特…')
  await page.selectOption('#sessions',session)
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await page.innerText('#active-name'),title)
  assert.equal(await compact.innerText(),'维特')
  await page.click('#toggle')
  assert.equal(await railName.innerText(),'维特')
  await page.click('#dismiss')
  await page.fill('#prompt','草稿')
  held=Promise.withResolvers()
  try{
    await page.evaluate(()=>window.dispatchEvent(new Event('online')))
    await page.waitForSelector('#prompt:disabled')
    assert.equal(await compact.innerText(),'维特')
  }finally{held.resolve();held=undefined}
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await page.inputValue('#prompt'),'草稿')
  instanceName='默认'
  held=Promise.withResolvers()
  try{
    await page.goto(origin+other)
    await compact.waitFor()
    assert.ok(!(await page.title()).includes('维特'))
    assert.equal(await compact.innerText(),'Agent · '+other.slice(-6))
  }finally{held.resolve();held=undefined}
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await compact.innerText(),'默认实例')
  await page.setViewportSize({width:1024,height:750})
  await railName.waitFor()
  assert.equal(await railName.innerText(),'默认实例')
  assert.equal(await compact.isVisible(),false)
  await page.click('#toggle')
  assert.equal(await compact.innerText(),'默认实例')
  assert.ok(calls.every(c=>['list','history'].includes(c.action)))
  assert.deepEqual(errors,[])
})

test('English headers localize only the default instance and handle legacy or long agent names',
  {skip:!driver,timeout:30000},async t=>{
  let instanceName='默认'
  const {page,errors}=await fixture(t,body=>body.action==='list'?{instanceName,sessions:[]}:{messages:[]},'en-US')
  await page.setViewportSize({width:320,height:640})
  for(const [raw,name] of [['默认','Default instance'],['维特'.repeat(16),'维特'.repeat(16)],[undefined,'Agent · '+uid.slice(-6)]]){
    instanceName=raw
    await page.goto(origin+uid)
    await page.waitForSelector('#prompt:enabled')
    assert.equal(await page.title(),name+' · Remote chat')
    assert.equal(await page.innerText('#compact-agent'),name)
    assert.equal(await page.getAttribute('#prompt','placeholder'),'Message '+name+'…')
    assert.ok(await page.evaluate(()=>document.querySelector('#session-tools').getBoundingClientRect().right<=innerWidth))
    await page.click('#toggle')
    assert.equal(await page.innerText('#agent-name'),name)
    assert.ok(await page.evaluate(()=>document.querySelector('#dismiss').getBoundingClientRect().right<=innerWidth))
  }
  assert.deepEqual(errors,[])
})

test('project trees keep identical folder names separate and preserve collapse during list updates',
  {skip:!driver,timeout:30000},async t=>{
  const left={key:'1'.repeat(32),label:'硬件'},right={key:'2'.repeat(32),label:'硬件'}
  const newLeft='wb-'+'c'.repeat(32),newRight='wb-'+'e'.repeat(32)
  const rows=[
    {name:newLeft,shortcut:true,title:'＋ 硬件 · 111111 · 新会话（接续项目）',projectGroup:left},
    {name:newRight,shortcut:true,title:'＋ 硬件 · 222222 · 新会话（接续项目）',projectGroup:right},
    {name:session,title,projectGroup:left},
    {name:'wb-'+'b'.repeat(32),title:'另一个评审',projectGroup:right},
    {name:'personal',title:'硬件 · 我自己的笔记'}
  ]
  const {page,selected,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {sessions:rows,sessionActions:true}
    if(body.action==='history')return {messages:[]}
    return {fixtureStatus:400}
  })
  await page.setViewportSize({width:1040,height:780})
  await page.goto(origin+uid)
  const tree=code=>page.locator('.project-tree').filter({hasText:code})
  const first=tree('111111'),second=tree('222222')
  await first.locator('.thread').waitFor()
  assert.equal(await first.locator('.thread').innerText(),'COT · 评审协作')
  assert.equal(await second.locator('.thread').innerText(),'另一个评审')
  assert.equal(await page.locator('#threads > .thread[title="硬件 · 我自己的笔记"]').count(),1)
  await first.locator('.thread').click()
  await page.waitForSelector('#prompt:enabled')
  assert.deepEqual(await selected(),[session,title])
  await first.locator('.project-toggle').click()
  assert.equal(await first.locator('.thread').isVisible(),false)
  assert.equal(await second.locator('.thread').isVisible(),true)
  assert.equal((await selected())[0],session)
  rows[2].title='独立标题'
  await page.waitForFunction(()=>document.querySelector('#active-name').textContent==='独立标题',null,{timeout:11000})
  assert.equal(await first.locator('.thread').isVisible(),false)
  await page.fill('#search','独立标题')
  assert.equal(await first.locator('.thread').isVisible(),true)
  assert.equal(await second.count(),0)
  await page.fill('#search','')
  assert.equal(await first.locator('.thread').isVisible(),false)
  await first.locator('.project-add').click()
  await page.waitForSelector('#prompt:enabled')
  assert.equal((await selected())[0],newLeft)
  assert.equal(await first.locator('.thread').isVisible(),true)
  await page.setViewportSize({width:360,height:730})
  await page.click('#toggle')
  await second.locator('.project-toggle').click()
  assert.equal(await page.isVisible('#rail'),true)
  assert.equal((await selected())[0],newLeft)
  await first.locator('.thread').click()
  assert.equal(await page.isVisible('#rail'),false)
  assert.deepEqual(await selected(),[session,'独立标题'])
  assert.ok(calls.every(c=>['list','history'].includes(c.action)))
  assert.deepEqual(errors,[])
})

test('phone drawer, personal drafts, project shortcuts and quick prompts are read-only until send',
  {skip:!driver,timeout:30000},async t=>{
  const project='wb-'+'d'.repeat(32)
  const {page,selected,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {sessionActions:true,sessions:[
      {name:project,title:'＋ 硬件 · 新会话（接续项目）',shortcut:true},{name:session,title}]}
    if(body.action==='history')return {messages:body.session===session?[{role:'assistant',
      text:'## Notes\n**Hello** <img src=x>\n```js\n'+ 'x'.repeat(220)+'\n```'}]:[]}
    return {fixtureStatus:400}
  })
  await page.goto(origin+uid)
  await page.waitForSelector('#welcome')
  await page.click('#suggestions button:nth-child(2)')
  const draft=await page.inputValue('#prompt')
  assert.match(draft,/优先级/)
  await page.click('#toggle')
  await page.fill('#search','评审')
  assert.equal(await page.locator('.thread').count(),1)
  await page.click('.thread')
  await page.waitForSelector('#history pre')
  assert.equal(await page.locator('#history img').count(),0)
  assert.equal(await page.isVisible('#rail'),false)
  assert.deepEqual(await selected(),[session,title])
  await page.click('#quick-new')
  await page.click('#projects button')
  await page.waitForSelector('#prompt:enabled')
  assert.equal((await selected())[0],project)
  await page.click('#toggle')
  await page.click('#create')
  await page.waitForSelector('#prompt:enabled')
  const [fresh,newTitle]=await selected()
  assert.match(fresh,/^chat-[a-f0-9]{32}$/)
  assert.equal(newTitle,'新会话')
  await page.fill('#prompt','稍后继续')
  await page.selectOption('#sessions','main')
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await page.inputValue('#prompt'),draft)
  await page.selectOption('#sessions',fresh)
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await page.inputValue('#prompt'),'稍后继续')
  await page.click('#quick-new')
  await page.fill('#name','old-id')
  await page.click('#new button')
  await page.waitForSelector('#prompt:enabled')
  assert.deepEqual(await selected(),['old-id','old-id'])
  for(const [width,height] of [[320,620],[390,475],[1024,730]]){
    await page.setViewportSize({width,height})
    await page.waitForFunction(h=>document.querySelector('.client').clientHeight===h,height)
    assert.equal(await page.isVisible('#rail'),width>760)
    const {scroll,composer}=await page.evaluate(()=>({scroll:document.documentElement.scrollWidth,
      composer:document.getElementById('submit').getBoundingClientRect().bottom}))
    assert.equal(scroll,width)
    assert.ok(composer<=height)
  }
  await page.click('#toggle')
  assert.equal(await page.isVisible('#rail'),false)
  assert.ok(calls.every(c=>['list','history'].includes(c.action)))
  assert.deepEqual(errors,[])
})

test('public phone keeps the pending session selected through reload, slow list and completion',
  {skip:!driver,timeout:30000},async t=>{
  let finished=false,held,currentTitle=title
  const {page,selected,calls,auth,errors}=await fixture(t,async body=>{
    switch(body.action){
      case 'list':
        if(held)await held.promise
        return {sessions:[{name:session,title:currentTitle,busy:!finished}]}
      case 'send':return {accepted:true}
      case 'receipt':return finished?{state:'done'}:{state:'accepted',progress:{status:'running',text:'Reviewer active'}}
      case 'history':return {messages:finished?[{role:'assistant',text:'Review finished'}]:[],busy:false}
    }
  })
  await page.goto(origin+uid)
  await page.selectOption('#sessions',session)
  await page.fill('#prompt','review this')
  await page.click('#send button')
  await page.getByText('Reviewer active').waitFor()
  assert.deepEqual(await selected(),[session,title])
  held=Promise.withResolvers()
  await page.reload()
  await page.waitForSelector('#chat')
  try{
    assert.deepEqual(await selected(),[session,title])
    assert.equal(await page.isDisabled('#prompt'),true)
    await page.getByText('Reviewer active').waitFor()
  }finally{held.resolve();held=undefined}
  await page.waitForFunction(()=>document.querySelector('#sessions').options.length>1)
  // Both paths share an origin. Even a fixture that reuses the same server
  // device id must not see the other enrollment's pending submission.
  await page.goto(origin+other)
  await page.waitForSelector('#chat')
  assert.deepEqual(await selected(),['main','主会话'])
  assert.equal(auth.at(-1).hostname,'dev.opencot.ai')
  assert.equal(auth.at(-1).path,'/remote/client/'+other+'/auth')
  assert.notEqual(auth.at(-1).device,auth[0].device)
  await page.goto(origin+uid)
  await page.getByText('Reviewer active').waitFor()
  assert.equal(auth.at(-1).device,auth[0].device)
  assert.equal(auth.at(-1).path,'/remote/client/'+uid+'/auth')
  // An old page persisted only the request and the session, without a label.
  const key='remote-chat-v1:'+uid+':fixture'
  await page.evaluate(key=>{
    const pending=JSON.parse(sessionStorage.getItem(key))
    for(const turn of pending)delete turn.title
    sessionStorage.setItem(key,JSON.stringify(pending))
  },key)
  currentTitle='新标题 · 评审协作'
  await page.reload()
  await page.waitForFunction(expected=>document.querySelector('#sessions').selectedOptions[0]?.text===expected,currentTitle)
  assert.deepEqual(await selected(),[session,currentTitle])
  await page.selectOption('#sessions','main')
  await page.selectOption('#sessions',session)
  await page.getByText('Reviewer active').waitFor()
  finished=true
  await page.getByText('Review finished').waitFor()
  assert.deepEqual(await selected(),[session,currentTitle])
  assert.equal(await page.isEnabled('#prompt'),true)
  assert.equal(await page.evaluate(key=>sessionStorage.getItem(key),key),null)
  const sends=calls.filter(c=>c.action==='send')
  assert.equal(sends.length,1)
  assert.ok(calls.some(c=>c.action==='receipt'))
  assert.ok(calls.filter(c=>c.requestId).every(c=>c.requestId===sends[0].requestId&&c.session===session))
  assert.deepEqual(errors,[])
})

test('desktop management reaches the existing phone and console, preserving selection, drafts and archive scope',
  {skip:!driver,timeout:80000},async t=>{
  const f=await sandbox(t)
  await f.run([...f.init,'--auth','none'])
  await f.run(['start'])
  const wb=(action,options)=>request(f.home,'workbench',{action,options})
  const {instance}=await wb('catalog')
  const scope=await wb('open',{instance,folder:'base'})
  const {name}=await wb('create',{...scope,requestId:randomUUID(),title:'硬件'})
  const sessionRow=async()=>(await wb('list',scope)).sessions.find(r=>r.name===name)
  const manage=async delta=>{
    const {agentUid,metadataRev}=await sessionRow()
    return wb('manage-session',{...scope,session:name,agentUid,metadataRev,requestId:randomUUID(),...delta})
  }
  let held
  const {page,browser,selected,calls,errors}=await fixture(t,async body=>{
    if(held&&body.action==='list')await held.promise
    return remoteCall(f.home,'beef123456781234',body)
  })
  const server=await openConsole(f.home,0)
  t.after(()=>server.close())
  const consolePage=await browser.newPage({viewport:{width:1300,height:900}})
  consolePage.on('pageerror',e=>errors.push(e.message))
  consolePage.setDefaultTimeout(9500)
  const waitForGroup=group=>page.waitForFunction(([key,label])=>{
    const s=document.querySelector('#sessions')
    return s.value===key&&s.selectedOptions[0]?.parentElement.label===label
  },[name,group],{timeout:12000})
  await consolePage.goto(server.url)
  await consolePage.click('[data-page=conversation]')
  await consolePage.click('[data-key="'+name+'"]')
  await consolePage.waitForFunction(key=>document.querySelector('#current-name').title===key,name)
  await page.goto(origin+uid)
  await page.selectOption('#sessions',name)
  await page.fill('#prompt','保留这个草稿')
  await page.selectOption('#sessions','main')
  assert.equal(await page.inputValue('#prompt'),'')
  await page.selectOption('#sessions',name)
  assert.equal(await page.inputValue('#prompt'),'保留这个草稿')
  await consolePage.click('[data-ib=edit]')
  await consolePage.fill('.ib-edit input','已过期的修改')
  const updated='项目复核 · '+'标题'.repeat(19)
  await manage({title:updated})
  await manage({pinned:true})
  await waitForGroup('置顶')
  assert.deepEqual(await selected(),[name,updated])
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth),390)
  await consolePage.waitForFunction(label=>document.querySelector('#current-name').textContent===label,updated)
  // A stale inline editor cannot overwrite a change made in another client.
  await consolePage.click('.ib-edit .primary')
  await consolePage.waitForSelector('.ib-edit',{state:'hidden'})
  assert.equal((await sessionRow()).title,updated)
  await manage({archived:true})
  await waitForGroup('已归档 · 只读')
  await page.waitForSelector('#session-notice')
  await consolePage.waitForSelector('#compose',{state:'hidden'})
  assert.equal(await page.isDisabled('#prompt'),true)
  await page.locator('#send').evaluate(form=>form.requestSubmit())
  assert.equal(calls.filter(c=>c.action==='send').length,0)
  held=Promise.withResolvers()
  try{
    await page.evaluate(()=>{window.dispatchEvent(new Event('offline'));window.dispatchEvent(new Event('online'))})
    await page.waitForFunction(()=>document.querySelector('#mode').textContent.includes('已连接'))
    assert.deepEqual(await selected(),[name,updated])
    assert.equal(await page.isDisabled('#prompt'),true)
  }finally{held.resolve();held=undefined}
  await consolePage.click('[data-ib=hide]')
  await consolePage.waitForSelector('#compose')
  await waitForGroup('会话')
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await page.inputValue('#prompt'),'保留这个草稿')
  await consolePage.click('[data-ib=edit]')
  await consolePage.fill('.ib-edit input','更名后继续')
  await consolePage.click('.ib-edit .primary')
  await consolePage.waitForSelector('.ib-edit',{state:'hidden'})
  await consolePage.click('[data-ib=pin]')
  await waitForGroup('置顶')
  assert.deepEqual(await selected(),[name,'更名后继续'])
  assert.equal(f.calls.length,0)
  await page.click('#send button')
  await page.getByText('本地回答 ✓').waitFor({timeout:12000})
  assert.equal(f.calls.length,1)
  assert.deepEqual(calls.filter(c=>c.action==='send').map(c=>c.session),[name])
  assert.ok(calls.every(c=>['list','history','send','receipt'].includes(c.action)))
  assert.deepEqual(errors,[])
})

test('phone verifies a missed submission after a failed roster read and honors a more recent archived history',
  {skip:!driver,timeout:25000},async t=>{
  const requestId=randomUUID()
  let reads=0,sent=false
  const {page,selected,calls,errors}=await fixture(t,body=>{
    switch(body.action){
      case 'list':return ++reads===1?{fixtureStatus:503,error:'transient'}:
        {sessions:[{name:session,title,metadataRev:0}]}
      case 'receipt':return {state:sent?'done':'missing'}
      case 'send':sent=true;return {accepted:true}
      case 'history':return {messages:[{role:'assistant',text:'confirmed'}],busy:false,
        title:'已核验',metadataRev:1,pinned:false,archived:true}
    }
  })
  await page.addInitScript(({key,requestId,session,title})=>{
    sessionStorage.setItem(key,JSON.stringify([{session,title,requestId,prompt:'must recover'}]))
  },{key:'remote-chat-v1:'+uid+':fixture',requestId,session,title})
  await page.goto(origin+uid)
  await page.waitForSelector('#chat')
  assert.deepEqual(await selected(),[session,title])
  await page.getByText('confirmed').waitFor({timeout:14000})
  assert.equal(await page.isDisabled('#prompt'),true)
  assert.deepEqual(await selected(),[session,'已核验'])
  assert.deepEqual(calls.filter(c=>c.action==='send').map(c=>c.requestId),[requestId])
  assert.deepEqual(errors,[])
})

test('English phone branches at a specific reply, handles a lost acknowledgement and manages Recently deleted',
  {skip:!driver,timeout:55000},async t=>{
  const main={name:'main',title:'主会话',metadataRev:0}
  const parent={name:session,title:'QA · <script>',metadataRev:3}
  const child={name:'wb-'+'d'.repeat(32),title:'',metadataRev:0,branchOf:session}
  let grant=false,created=false,purged=false
  const a={role:'assistant',text:'First reply',branchId:'message-one'}
  const b={role:'assistant',text:'Second reply',branchId:'message-two'}
  const {page,selected,calls,errors}=await fixture(t,body=>{
    switch(body.action){
      case 'list':return {sessionActions:grant,sessions:[main,parent,...created&&!child.deleted&&!purged?[child]:[]],
        deletedSessions:!purged&&child.deleted?[child]:[]}
      case 'history':return {busy:false,messages:body.session==='main'?[]:body.session===session?[a,b]:[a]}
      case 'branch':
        if(!created){
          created=true
          child.title=body.title
          return {fixtureStatus:503,error:'lost acknowledgement'}
        }
        return {name:child.name}
      case 'trash':case 'restore':case 'purge':
        if(body.action==='purge')purged=true
        else Object.assign(child,{deleted:body.action==='trash',metadataRev:child.metadataRev+1,deletedAt:Date.now()})
        return {name:child.name}
    }
  },'en-US')
  await page.goto(origin+uid)
  await page.waitForSelector('#prompt:enabled')
  assert.deepEqual(await selected(),['main','Main chat'])
  assert.equal(await page.isVisible('#session-tools'),false)
  assert.equal(await page.locator('html').getAttribute('lang'),'en')
  grant=true
  await page.selectOption('#sessions',session)
  await page.waitForSelector('#session-tools:enabled')
  const manage=()=>page.click('#session-tools')
  const action=label=>page.getByRole('button',{name:label,exact:true}).click()
  const ok=()=>page.click('#session-menu .sheet-buttons button:last-child')
  const synced=()=>page.waitForSelector('#prompt:enabled')
  await page.fill('#prompt','original draft')
  await manage()
  await action('Branch from last reply')
  assert.equal(await page.textContent('blockquote'),'Second reply')
  await action('Cancel')
  await page.locator('.branch').first().click()
  assert.equal(await page.textContent('blockquote'),'First reply')
  assert.equal(await page.inputValue('#session-menu input'),'Branch · '+parent.title)
  await page.fill('#session-menu input','Parallel review')
  await ok()
  await page.getByText('Could not confirm the change.',{exact:false}).waitFor()
  await ok()
  await page.waitForSelector('#session-source:enabled')
  assert.deepEqual(await selected(),[child.name,'Parallel review'])
  assert.equal(await page.inputValue('#prompt'),'')
  assert.equal(await page.locator('#history article').count(),1)
  const attempts=calls.filter(c=>c.action==='branch')
  assert.equal(attempts.length,2)
  assert.deepEqual(attempts[0],attempts[1])
  assert.equal(attempts[0].messageId,a.branchId)
  assert.equal(attempts[0].metadataRev,3)
  assert.equal(attempts[0].session,session)
  await page.click('#session-source')
  await synced()
  assert.equal(await page.inputValue('#prompt'),'original draft')
  await page.selectOption('#sessions',child.name)
  await synced()
  await page.fill('#prompt','child draft')
  await manage()
  await action('Move to Recently deleted')
  await ok()
  await page.waitForSelector('#send',{state:'hidden'})
  assert.equal(await page.locator('#history article').count(),0)
  await manage()
  await action('Recently deleted (1)')
  await action('Restore')
  await ok()
  await synced()
  assert.equal(await page.inputValue('#prompt'),'child draft')
  await manage()
  await action('Move to Recently deleted')
  await ok()
  await page.waitForSelector('#send',{state:'hidden'})
  await page.selectOption('#sessions','main')
  await synced()
  await manage()
  assert.equal(await page.getByRole('button',{name:'Move to Recently deleted'}).isDisabled(),true)
  await action('Recently deleted (1)')
  await action('Delete permanently')
  assert.equal(await page.locator('body').innerText().then(s=>/\p{Script=Han}/u.test(s)),false)
  await action('Cancel')
  assert.equal(purged,false)
  await manage()
  await action('Recently deleted (1)')
  await action('Delete permanently')
  await ok()
  await synced()
  await manage()
  await action('Recently deleted (0)')
  assert.ok(purged)
  assert.deepEqual(calls.filter(c=>['trash','restore','purge'].includes(c.action))
    .map(c=>[c.action,c.session,c.metadataRev,!!c.confirm]),[
    ['trash',child.name,0,false],['restore',child.name,1,false],['trash',child.name,2,false],['purge',child.name,3,true]])
  assert.equal(calls.some(c=>c.action==='send'),false)
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth),390)
  assert.deepEqual(errors,[])
})

test('desktop trash, restore and purge block a stale Chinese phone confirmation and a queued send',
  {skip:!driver,timeout:35000},async t=>{
  const row={name:session,title,metadataRev:0}
  let gone=false
  const {page,selected,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {sessionActions:true,sessions:row.deleted||gone?[]:[row],deletedSessions:row.deleted&&!gone?[row]:[]}
    if(body.action==='history')return {messages:body.session===session?[{role:'assistant',text:'保留原记录',branchId:'msg'}]:[]}
  })
  await page.goto(origin+uid)
  await page.selectOption('#sessions',session)
  await page.waitForSelector('#prompt:enabled')
  await page.fill('#prompt','不能误发')
  await page.click('#session-tools')
  await page.getByRole('button',{name:'移到最近删除'}).click()
  Object.assign(row,{metadataRev:1,deleted:true})
  await page.waitForSelector('#session-menu .destructive:disabled',{timeout:11000})
  await page.getByRole('button',{name:'取消'}).click()
  await page.locator('#send').evaluate(form=>form.requestSubmit())
  assert.equal(await page.locator('#history article').count(),0)
  assert.equal(await page.isVisible('#send'),false)
  assert.deepEqual(await selected(),[session,'会话已删除'])
  await page.evaluate(()=>{window.dispatchEvent(new Event('offline'));window.dispatchEvent(new Event('online'))})
  await page.waitForSelector('#session-tools:enabled')
  assert.equal(await page.isVisible('#send'),false)
  Object.assign(row,{metadataRev:2,deleted:false})
  await page.waitForSelector('#prompt:enabled',{timeout:11000})
  assert.equal(await page.inputValue('#prompt'),'不能误发')
  assert.deepEqual(await selected(),[session,title])
  gone=true
  await page.waitForSelector('#send',{state:'hidden',timeout:11000})
  assert.equal(await page.locator('#history article').count(),0)
  assert.deepEqual(await selected(),[session,'会话不可用'])
  assert.ok(calls.every(c=>['list','history'].includes(c.action)))
  assert.deepEqual(errors,[])
})


test('phone and real workbench share a split, deleted and restored history without a second model call',
  {skip:!driver,timeout:85000},async t=>{
  const f=await sandbox(t)
  await f.run([...f.init,'--auth','none'])
  await f.run(['start'])
  const wb=(action,options)=>request(f.home,'workbench',{action,options})
  const {instance}=await wb('catalog')
  const scope=await wb('open',{instance,folder:'base'})
  const list=()=>wb('list',scope)
  if(!(await list()).sessionActions)return t.skip('Session actions require a compatible Agent kernel')
  const {name}=await wb('create',{...scope,requestId:randomUUID(),title:'Source'})
  const {page,selected,calls,errors}=await fixture(t,body=>remoteCall(f.home,'beef123456781234',body),'en-GB')
  const synced=()=>page.waitForSelector('#prompt:enabled',{timeout:14000})
  const manage=()=>page.click('#session-tools')
  const action=label=>page.getByRole('button',{name:label,exact:true}).click()
  const ok=()=>page.click('#session-menu .sheet-buttons button:last-child')
  await page.goto(origin+uid)
  await page.selectOption('#sessions',name)
  await synced()
  for(const [index,prompt] of ['First question','Second question'].entries()){
    await page.fill('#prompt',prompt)
    await page.click('#send button')
    // The composer may accept a draft before a reply is ready to branch.
    await page.locator('.branch:enabled').nth(index).waitFor({state:'attached',timeout:14000})
    await synced()
  }
  if(process.env.OPENCOT_TEST_RECOVERY==='1'){
    const history=await wb('history',{...scope,session:name})
    assert.equal(history.recovery?.version,1)
    assert.equal(history.recovery.phase,'idle')
    await page.evaluate(()=>window.dispatchEvent(new Event('online')))
    await synced()
    await page.evaluate(()=>window.dispatchEvent(new Event('online')))
    await synced()
    assert.ok(calls.some(c=>c.resume?.cursor===history.recovery.cursor&&c.resume.epoch===history.recovery.epoch))
  }
  assert.equal(await page.locator('.branch').count(),2)
  await page.locator('.branch').first().click()
  await page.fill('#session-menu input','Only the first reply')
  await ok()
  await page.waitForSelector('#session-source:enabled')
  await synced()
  const [child,title]=await selected()
  assert.notEqual(child,name)
  assert.equal(title,'Only the first reply')
  assert.equal((await list()).sessions.find(s=>s.name===child).branchOf,name)
  const history=session=>wb('history',{...scope,session})
  assert.equal((await history(name)).messages.length,4)
  assert.deepEqual((await history(child)).messages.map(m=>m.text),['First question','本地回答 ✓'])
  await manage()
  await action('Move to Recently deleted')
  await ok()
  await page.waitForSelector('#send',{state:'hidden'})
  const deleted=(await list()).deletedSessions.find(s=>s.name===child)
  assert.ok(deleted.deleted)
  const desktop=async(action,item)=>wb(action,{...scope,session:item.name,agentUid:item.agentUid,
    requestId:randomUUID(),metadataRev:item.metadataRev})
  await desktop('restore',deleted)
  await synced()
  assert.deepEqual(await selected(),[child,title])
  await desktop('trash',(await list()).sessions.find(s=>s.name===child))
  await page.waitForSelector('#send',{state:'hidden',timeout:12000})
  await manage()
  await action('Restore chat')
  await ok()
  await synced()
  assert.equal((await history(child)).messages.length,2)
  assert.equal((await list()).deletedSessions.length,0)
  await manage()
  await action('Move to Recently deleted')
  await ok()
  await page.waitForSelector('#send',{state:'hidden'})
  await manage()
  await action('Recently deleted (1)')
  await action('Delete permanently')
  await ok()
  await page.waitForFunction(()=>document.querySelector('#session-notice').textContent.includes('no longer available'))
  const after=await list()
  assert.ok(![...after.sessions,...after.deletedSessions].some(row=>row.name===child))
  assert.equal((await history(name)).messages.length,4)
  assert.equal(f.calls.length,2)
  assert.equal(calls.filter(c=>c.action==='send').length,2)
  assert.deepEqual(errors,[])
})
test('restoring a removed chat never replays a pending send left in a different chat',
  {skip:!driver,timeout:27000},async t=>{
  const deviceKey='remote-chat-v1:'+uid+':fixture'
  const row={name:session,title,metadataRev:2}
  let deleted=true
  const {page,calls,errors}=await fixture(t,body=>{
    if(body.action==='list')return {sessionActions:true,sessions:deleted?[]:[row],deletedSessions:deleted?[{...row,deleted:true}]:[]}
    if(body.action==='history')return {messages:[]}
    if(body.action==='receipt')return {state:body.session==='main'?'unknown':'missing'}
    if(body.action==='send')return {accepted:true}
  })
  await page.addInitScript(({deviceKey,session})=>{
    const entry=name=>({session:name,requestId:crypto.randomUUID(),prompt:'offline draft'})
    sessionStorage.setItem(deviceKey,JSON.stringify([entry(session),entry('main')]))
  },{deviceKey,session})
  await page.goto(origin+uid)
  await page.waitForSelector('#session-tools:enabled')
  deleted=false
  await page.waitForFunction(name=>[...document.querySelector('#sessions').options].some(o=>o.value===name),session,{timeout:12000})
  await page.selectOption('#sessions',session)
  await page.waitForSelector('#prompt:enabled')
  assert.equal(await page.inputValue('#prompt'),'offline draft')
  assert.ok(!calls.some(c=>c.action==='send'))
  assert.deepEqual(errors,[])
})
