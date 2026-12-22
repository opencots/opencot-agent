// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import test from 'node:test'
import {join,dirname} from 'node:path'
import {fileURLToPath,pathToFileURL} from 'node:url'
import {execFileSync} from 'node:child_process'

const src=dirname(process.env.TEST_AGENT_CLI||fileURLToPath(new URL('../src/cli.mjs',import.meta.url)))
const {NativeDesktop,nativeAvailable,desktopType}=await import(pathToFileURL(join(src,'native-desktop.mjs')))
if(process.platform==='darwin'&&process.arch==='arm64'){
  test('macOS helper probes permission without prompting and refuses unbound input',async()=>{
    assert.equal(desktopType,'mac')
    assert.equal(nativeAvailable(),true)
    const helper=new NativeDesktop()
    try{
      assert.equal(typeof (await helper.call('health')).ready,'boolean')
      await assert.rejects(helper.call('observe',{lane:'semantic',root:'missing'}))
      const refused=await helper.call('act',{state:'missing',key:'no-window',action:{action:'click'}}).catch(()=>null)
      assert.ok(!refused||refused.status==='refused')
    }finally{helper.close()}
  })
}
if(process.platform==='linux'){
  test('Linux remote, Wayland and headless sessions never start the X11 helper',()=>{
    assert.equal(desktopType,'x11')
    const old=process.env
    try{
      for(const overrides of [{DISPLAY:''},{DISPLAY:'localhost:10'},{WAYLAND_DISPLAY:'wayland-0'},{SSH_CONNECTION:'remote'}]){
        process.env={...old,DISPLAY:':125',...overrides}
        assert.equal(nativeAvailable(),false)
        assert.throws(()=>new NativeDesktop())
      }
    }finally{process.env=old}
  })
  if(process.env.OPENCOT_X11_FIXTURE==='1')test('isolated Xvfb fixture exercises the installed visual controller',()=>{
    assert.equal(nativeAvailable(),true)
    execFileSync('/usr/bin/python3',['-I','-S','-B','test/x11-fixture.py',join(src,'../portable/desktop-x11.py')],
      {stdio:'inherit',timeout:20000})
  })
}

// Render both families even when the test host has no interactive session.
test('desktop panel advertises only portable actions and preserves the Windows controls',async()=>{
  const {computerPanel}=await import(pathToFileURL(join(src,'web/computer.js')))
  for(const type of ['mac','x11','windows']){
    const windows=type==='windows'
    let dialog=''
    const panel=computerPanel({open:(_,html)=>{dialog=html},esc:String,action:(_name,label)=>label,
      api:async()=>({displays:[],windows:[{id:'a',pid:3,app:'example',lanes:windows?['semantic','visual']:['visual']}]})})
    const info={runs:[],supported:true,desktopType:type,desktopHint:'permissions',nativeAvailable:true}
    const first=panel.page(info)
    assert.ok(first.includes('启动原生控制器'))
    assert.equal(first.includes('NOCA'),windows)
    assert.equal(panel.page({...info,connected:true}).includes('打开应用'),windows)
    await panel.click('windows','')
    assert.equal(dialog.includes('切换窗口'),windows)
    assert.equal(dialog.includes('控件预览'),windows)
    assert.ok(dialog.includes('截图预览'))
  }
})
