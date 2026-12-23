// SPDX-License-Identifier: MIT
import {webview} from '../scripts/webview.mjs'
import test from 'node:test'
import assert from 'node:assert/strict'
import {execFile} from 'node:child_process'
import {promisify} from 'node:util'
import {randomUUID} from 'node:crypto'
import {request} from '../src/ipc.mjs'
import {mkdir,writeFile,readFile,copyFile} from 'node:fs/promises'
import {join,dirname,resolve} from 'node:path'
import {sandbox} from './fixture.mjs'

const execute=promisify(execFile)
test('hidden WinForms desktop pet and quick chat: profiles, DPI, model, multiplex and history',
  {skip:process.platform!=='win32',timeout:90000},async t=>{
    let rejectCount=2
    const {home,run,init,calls,blocked,release}=await sandbox(t,(data,prompt)=>prompt.includes('failed-hello')&&rejectCount-->0?
      {fixtureRejected:true}:prompt.includes('reader-demo')?data.messages.at(-1).role==='tool'?
      {role:'assistant',content:'文件 `sample.js#L2`'}:{role:'assistant',tool_calls:[{index:0,id:'read',type:'function',function:{name:'work_text',arguments:JSON.stringify({input:'read sample.js'})}}]}:
      prompt.includes('test-owner-win')&&data.messages.at(-1).role!=='tool'?
      {role:'assistant',tool_calls:[{index:0,id:'win',type:'function',function:{name:'work_create',arguments:JSON.stringify({path:'checked.md',content:'pet-owner'})}}]}:
      ({role:'assistant',content:prompt.includes('slow-one')?'alpha':'今日进展\n完成了新版安装包的制作。\n\n明日计划\n进行回归测试，重点核对安装、升级与数据保留。' }))
    await run(init)
    await run(['models','add','sol','--model','test-sol','--base-url',init[2],'--auth','none'])
    await run(['start'])
    const path=join(dirname(home),'reader-demo')
    await mkdir(path)
    await writeFile(join(path,'sample.js'),'// test\nconst sample=1;')
    await request(home,'folders',{action:'add',options:{path,confirm:true}})
    await request(home,'chat',{session:'readertest',prompt:'分析一下 reader-demo 项目',requestId:randomUUID()})
    calls.splice(0)
    await writeFile(join(home,'pet-fixture-marker'),'isolated')
    const compiler=join(process.env.WINDIR,'Microsoft.NET','Framework64','v4.0.30319','csc.exe')
    const exe=join(dirname(home),'PetFixture.exe')
    const root=process.env.TEST_AGENT_CLI?dirname(dirname(process.env.TEST_AGENT_CLI)):resolve('.')
    const options={windowsHide:true,timeout:55000}
    const files=['test/pet-ui.cs',...['Art','Controller','Bridge','Chat','Conversation','Reader','Attachments','Setup'].map(s=>'windows/Pet'+s+'.cs')]
    const refs=await webview(dirname(home),dirname(home))
    await execute(compiler,[...refs,'/nologo','/platform:x64','/warnaserror+','/codepage:65001','/utf8output',
      '/resource:'+resolve('windows/Ants.png')+',OpenCoT.Ants.png','/reference:System.Web.Extensions.dll','/reference:System.Xaml.dll',
      ...['WindowsBase','WindowsFormsIntegration','PresentationCore','PresentationFramework'].map(assembly=>'/reference:'+join(process.env.SystemRoot,'Microsoft.NET/Framework64/v4.0.30319/WPF',assembly+'.dll')),'/out:'+exe,...files.map(f=>resolve(f))],options).catch(e=>{throw Error(e.stdout||e.message)})
    const node=process.env.TEST_AGENT_CLI&&process.env.TEST_PET_NODE||process.execPath
    blocked.promise.then(async()=>{
      await writeFile(join(home,'pet-prompt-started'),'ready')
      setTimeout(()=>release.resolve(),1200).unref()
    }).catch(()=>release.resolve())
    try {await execute(exe,[home,node,root],options)}
    finally {release.resolve()}
    if(process.env.TEST_PET_SCREENSHOT==='1'){
      await copyFile(join(home,'pet-sample.png'),resolve('.artifacts/pet33/quick-chat.png'))
      await copyFile(join(home,'pet-empty.png'),resolve('.artifacts/pet33/empty.png'))
    }
    assert.deepEqual(calls.slice(0,6).map(c=>c.model),
      ['test-sol','test-model','test-model','test-model','test-model','test-sol'])
    for(const call of calls.slice(2,5)){
      assert.equal(call.messages.filter(m=>m.role==='user').length,1)
      assert.match(JSON.stringify(call.messages),/failed-hello/)
    }
    assert.equal(await readFile(join(home,'workspace','checked.md'),'utf8'),'pet-owner')
    const sent=JSON.stringify(calls.at(-1).messages)
    assert.match(sent,/paste-snapshot/)
    assert.match(sent,/image_url|image\/png/)
    assert.doesNotMatch(sent,/拖放.csv|not part of the snapshot/)
    assert.ok(!sent.includes(JSON.stringify(home).slice(1,-1)))
    const prefs=JSON.parse(await readFile(join(home,'pet.json'),'utf8'))
    assert.equal(prefs.character,'huazhi')
    assert.equal(prefs.session,'pet')
    assert.equal(prefs.enabled,false)
    assert.ok(!JSON.stringify(prefs).includes('做完了安装包'))
})
