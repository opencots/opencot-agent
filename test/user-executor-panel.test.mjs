// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {computerPanel} from '../src/web/computer.js'

const connected={connected:true,backend:'native',supported:true,runs:[],executor:{enabled:true,online:true}}
const target={app:'编辑器',title:'草稿 <img src=x>',id:'window-1',pid:345,lanes:['semantic','visual']}
const models=[{name:'小模型',providerId:'a',model:'model-1'},{name:'大模型',providerId:'b',model:'model-2',vision:true}]
function fixture(){
  const history=[]
  const ui={history}
  const esc=s=>String(s).replaceAll('<','&lt;').replaceAll('>','&gt;')
  const panel=computerPanel({
    action:(a,label,id)=>'<button data-do="'+a+'" data-id="'+id+'">'+label+'</button>',
    esc,form:(name,id,fields,label)=>'<form id="'+name+'" data-id="'+id+'">'+fields+label+'</form>',
    api:async (name,body)=>{
      assert.equal(name,'computer')
      history.push(body)
      if(body.action==='windows')return {windows:[target],displays:[]}
      if(body.action==='preview')return {id:'frame',target,models,controls:[]}
      return {}
    },
    open:(title,body)=>{ui.dialog=title+body},
    close:()=>{ui.dialog=undefined},
    confirmAction:(title,hint,act)=>{ui.confirm=act},
    notify:value=>{ui.notice=value},
    refresh:async()=>{},
  })
  return Object.assign(ui,panel)
}

for(const service of [false,true])test('phone grant is explicit, time limited and scoped to the preview, service='+service,async()=>{
  const ui=fixture()
  const page=ui.page({...connected,service})
  assert.match(page,/pc-choose-phone/)
  assert.match(page,/pc-executor-disable/)
  assert.doesNotMatch(page,/pc-open|pc-disconnect/)
  await ui.click('choose-phone','')
  assert.doesNotMatch(ui.dialog,/pc-focus|<img/)
  await ui.click('semantic','0')
  assert.match(ui.dialog,/pc-phone/)
  assert.match(ui.dialog,/value="15".*value="60".*value="240"/)
  assert.match(ui.dialog,/name="consent" required/)
  assert.match(ui.dialog,/首条 .*任务内容.*绑定.*手机和会话/)
  assert.match(ui.dialog,/仅限一项任务.*验收后自动失效/)
  assert.doesNotMatch(ui.dialog,/name="(goal|files|tools|auto)"/)
  assert.deepEqual(ui.history.map(x=>x.action),['windows','preview'])
  const data={model:'1',minutes:'60',consent:'on'}
  await assert.rejects(ui.submit('pc-phone','other',data))
  await assert.rejects(ui.submit('pc-phone','frame',{...data,consent:undefined}))
  await assert.rejects(ui.submit('pc-phone','frame',{...data,minutes:'6000'}))
  await assert.rejects(ui.submit('pc-phone','frame',{...data,model:'9'}))
  await assert.rejects(ui.submit('pc-phone','frame',{...data,model:''}))
  await ui.submit('pc-phone','frame',{...data,tools:'on',files:'on',auto:'on'})
  assert.equal(ui.history.length,3)
  assert.deepEqual(ui.history[2],{action:'grant-phone',id:undefined,options:{
    confirm:true,ticket:'frame',providerId:'b',model:'model-2',minutes:60,
  }})
  await assert.rejects(ui.submit('pc-phone','frame',data))
  assert.equal(ui.history.length,3)
  await ui.click('windows','')
  await ui.click('visual','0')
  assert.match(ui.dialog,/pc-start/)
  assert.doesNotMatch(ui.dialog,/pc-phone|name="(files|tools)"/)
})

test('screenshot grants only include models with vision support',async()=>{
  const ui=fixture()
  ui.page(connected)
  await ui.click('choose-phone','')
  await ui.click('visual','0')
  assert.doesNotMatch(ui.dialog,/model-1/)
  assert.match(ui.dialog,/model-2/)
  await ui.submit('pc-phone','frame',{model:'0',minutes:'15',consent:'on'})
  assert.equal(ui.history.at(-1).options.model,'model-2')
})

test('phone grant can be revoked, stopped or disabled without authorizing another instance',async()=>{
  const ui=fixture()
  const phone={id:'grant-id',model:'model <unsafe>',claimed:true,expires:Date.now()+600000,target,lane:'semantic'}
  const render=expires=>ui.page({...connected,current:'task',executor:{...connected.executor,phone:{...phone,expires}}})
  const page=render(phone.expires)
  assert.match(page,/已绑定发起任务的手机/)
  assert.match(page,/切换执行器.*重启.*接管.*撤销后需重新授权/)
  assert.match(page,/\/电脑 停止/)
  assert.match(page,/pc-revoke-phone/)
  assert.match(page,/x-pc-stop/)
  assert.doesNotMatch(page,/pc-choose-phone|<img|<unsafe>/)
  assert.match(render(Date.now()-1),/授权已失效/)
  await ui.click('revoke-phone',phone.id)
  assert.deepEqual(ui.history[0],{action:'revoke-phone',id:'grant-id',options:{confirm:true}})
  await ui.click('executor-disable','')
  assert.equal(ui.history.length,1)
  await ui.confirm()
  assert.equal(ui.history[1].action,'executor-disable')
  assert.equal(ui.history[1].options.confirm,true)
})

test('manual controller, older daemons and logged-out users have no phone grant shortcut',()=>{
  const ui=fixture()
  const offline={connected:false,runs:[],supported:true,nativeAvailable:true}
  assert.match(ui.page({...offline,service:true}),/computer bridge/)
  assert.match(ui.page(offline),/pc-launch/)
  assert.match(ui.page({...offline,executor:{enabled:false,online:false}}),/pc-executor-enable/)
  assert.doesNotMatch(ui.page({...offline,executor:{enabled:true,online:false}}),/pc-choose-phone|pc-launch/)
  assert.doesNotMatch(ui.page({...connected,executor:undefined}),/pc-choose-phone|pc-executor/)
})
