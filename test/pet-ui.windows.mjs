// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {execFile} from 'node:child_process'
import {promisify} from 'node:util'
import {writeFile,readFile,copyFile} from 'node:fs/promises'
import {join,dirname,resolve} from 'node:path'
import {sandbox} from './fixture.mjs'

const execute=promisify(execFile)
test('hidden WinForms desktop pet and quick chat: profiles, DPI, model, multiplex and history',
  {skip:process.platform!=='win32',timeout:90000},async t=>{
    const {home,run,init,calls,blocked,release}=await sandbox(t,(data,prompt)=>prompt.includes('test-owner-win')&&data.messages.at(-1).role!=='tool'?
      {role:'assistant',tool_calls:[{index:0,id:'win',type:'function',function:{name:'work_create',arguments:JSON.stringify({path:'checked.md',content:'pet-owner'})}}]}:
      ({role:'assistant',content:prompt.includes('slow-one')?'alpha':'今日进展\n完成了新版安装包的制作。\n\n明日计划\n进行回归测试，重点核对安装、升级与数据保留。' }))
    await run(init)
    await run(['models','add','sol','--model','test-sol','--base-url',init[2],'--auth','none'])
    await run(['start'])
    await writeFile(join(home,'pet-fixture-marker'),'isolated')
    const compiler=join(process.env.WINDIR,'Microsoft.NET','Framework64','v4.0.30319','csc.exe')
    const exe=join(dirname(home),'PetFixture.exe')
    const root=process.env.TEST_AGENT_CLI?dirname(dirname(process.env.TEST_AGENT_CLI)):resolve('.')
    const options={windowsHide:true,timeout:55000}
    const files=['test/pet-ui.cs',...['Art','Controller','Bridge','Chat','Conversation'].map(s=>'windows/Pet'+s+'.cs')]
    await execute(compiler,['/nologo','/platform:x64','/warnaserror+','/codepage:65001','/utf8output',
      '/resource:'+resolve('windows/Ants.png')+',OpenCoT.Ants.png','/reference:System.Web.Extensions.dll','/out:'+exe,...files.map(f=>resolve(f))],options)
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
    assert.deepEqual(calls.slice(0,3).map(c=>c.model),['test-sol','test-model','test-sol'])
    assert.equal(await readFile(join(home,'workspace','checked.md'),'utf8'),'pet-owner')
    const prefs=JSON.parse(await readFile(join(home,'pet.json'),'utf8'))
    assert.equal(prefs.character,'huazhi')
    assert.equal(prefs.session,'pet')
    assert.equal(prefs.enabled,false)
    assert.ok(!JSON.stringify(prefs).includes('做完了安装包'))
})
