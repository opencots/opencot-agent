// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import { DatabaseSync } from 'node:sqlite'
import { pathToFileURL } from 'node:url'
import { readFile } from 'node:fs/promises'
import { join } from 'node:path'
import { sandbox } from './fixture.mjs'
const cli=process.env.TEST_AGENT_CLI?pathToFileURL(process.env.TEST_AGENT_CLI):new URL('../src/cli.mjs',import.meta.url)
const {parseModelCommand:parse,ChatModels}=await import(new URL('chat-models.mjs',cli))
const {validate,platformURL}=await import(new URL('profile.mjs',cli))
const {selectModel}=await import(new URL('core.mjs',cli))

test('desktop picks an authorized route for just one shared thread', {skip:process.platform!=='win32'}, async t=>{
  const {Workbench}=await import(new URL('workbench.mjs',cli))
  const user={signedIn:true,accountId:'one',models:['luna','sol']}
  const config=validate({product:'opencot-agent',version:1,workspace:process.cwd(),
    name:'cloud',model:'luna',auth:'account',accountId:'one',baseUrl:platformURL,
    catalog:[{name:'local',model:'sol',auth:'none',baseUrl:'http://localhost:1234'}]})
  const db=new DatabaseSync(':memory:')
  const models=new ChatModels(db,config,false,{command:async()=>user})
  t.after(()=>models.close())
  const tasks={profile:'local',db,folders:{roots:()=>[{id:'base'}],check:()=>process.cwd()}}
  const wb=new Workbench(tasks,{visible:()=>true,checkVisible(){}},models)
  const busy=new Set()
  const scope={instance:wb.instance,workspaceId:'agent',folder:'base',session:'main'}
  const call=(action,extra={})=>wb.command({config},async()=>({busy:false}),action,{...scope,...extra},busy)
  const {accountModel,revision}=await call('history')
  assert.equal(accountModel.desktop,false)
  assert.deepEqual(models.workbenchModel('agent-main'),{kind:'account',model:'luna',custom:false,unavailable:false})
  assert.deepEqual(accountModel.choices.map(m=>m.model),['luna','sol'])
  assert.equal(JSON.stringify(accountModel).includes('accountId'),false)
  const [a,b]=accountModel.choices
  const opt={previous:a.id,model:b.id}
  await assert.rejects(call('select-model',{...opt,model:models.profiles[1].providerId}),/不可用/)
  await assert.rejects(call('select-model',{...opt,instance:'other'}))
  busy.add('main')
  await assert.rejects(call('select-model',opt),/正在回复/)
  busy.clear()
  assert.equal((await call('select-model',opt)).accountModel.id,b.id)
  assert.deepEqual(models.workbenchModel('agent-main'),{kind:'account',model:'sol',custom:true,unavailable:false})
  assert.deepEqual(models.workbenchModel('agent-other'),{kind:'account',model:'luna',custom:false,unavailable:false})
  await assert.rejects(call('select-model',opt),/变化/)
  assert.equal((await call('history',{since:revision})).accountModel.id,b.id)
  assert.equal((await call('history',{session:'other'})).accountModel.id,a.id)
  assert.deepEqual(await selectModel({config},await models.route({config},'agent-main')),
    {providerId:'opencot-account-one',model:'sol'})
  assert.equal((await call('select-model',{previous:b.id,model:a.id})).accountModel.custom,false)
  assert.equal(await models.route({config},'agent-main'),undefined)
  user.models=['luna']
  await assert.rejects(call('select-model',opt),/不可用/)
  user.accountId='another'
  await assert.rejects(call('select-model',opt))
  assert.deepEqual((await call('history')).accountModel.choices,[])
})

test('switches are standalone instructions, not quoted text or questions about the feature',()=>{
  for(const text of ['给我切换一个模型','换个模型','请换一下模型','切换模型','换一个模型吧','/model next'])
    assert.equal(parse(text)?.action,'next',text)
  for(const text of ['请帮我切到 Astra','换成Astra','帮我把模型切换为Astra','/model Astra'])
    assert.equal(parse(text)?.target,'Astra',text)
  assert.equal(parse('给我切换到 GPT 6.2').target,'gpt-6.2')
  assert.equal(parse('现在有哪些可用模型？').action,'list')
  for(const text of ['请翻译“切到Sol”','如果我说切换模型呢？','如何切到 sol','换句话说','不要切换模型','切换到Sol，然后写个脚本','切到Sol\n执行任务','/models oh'])
    assert.equal(parse(text),undefined,text)
})

test('live session routes use the registered BYOK, never leak keys, survive restart and reset',async t=>{
  const {run,init,calls}=await sandbox(t)
  await run(init)
  await run(['models','add','sol','--model','gpt-6.2-sol','--base-url',init[2],'--auth','none'])
  await run(['models','add','astra','--model','gpt-6.3-astra','--base-url',init[2],'--auth','none'])
  await run(['models','add','envkey','--model','private','--base-url',init[2]])
  const initial=await run(['start'])
  const chat=(text,session='main')=>run(['chat','--session',session,text])
  assert.match((await chat('有哪些模型？')).reply,/sol · gpt-6.2-sol/)
  assert.match((await chat('切到envkey')).reply,/无法直接/)
  const picked=await chat('给我切换一个模型')
  assert.equal(picked.chatModel.name,'sol')
  assert.equal(picked.control,'model')
  assert.equal(calls.length,0)
  await chat('first')
  await chat('other','work')
  assert.deepEqual(calls.map(c=>c.model),['gpt-6.2-sol','test-model'])
  assert.equal((await run(['status'])).pid,initial.pid)
  assert.equal((await run(['models','list'])).active,'default')
  await run(['stop'])
  await run(['start'])
  assert.equal((await chat('当前模型')).chatModel.name,'sol')
  await chat('second')
  assert.equal(calls.at(-1).model,'gpt-6.2-sol')
  assert.ok(JSON.stringify(calls.at(-1).messages).includes('first'))
  assert.equal((await chat('换成 gpt-6.3-astra')).chatModel.name,'astra')
  assert.match((await chat('切到missing')).reply,/没有匹配/)
  await chat('third')
  assert.equal(calls.at(-1).model,'gpt-6.3-astra')
  assert.equal((await chat('恢复默认模型')).chatModel.custom,false)
  await chat('last')
  assert.equal(calls.at(-1).model,'test-model')
  assert.equal(calls.length,5)
})

test('two independently stored BYOK profiles use only their own protected key',{skip:process.platform!=='win32'},async t=>{
  const {run,init,calls}=await sandbox(t)
  await run(init)
  for (const name of ['one','two']) {
    await run(['models','add',name,'--kind','byok','--base-url',init[2],'--model','m-'+name,'--key-stdin'],{input:'test-key-'+name})
  }
  const {pid}=await run(['start'])
  for (const name of ['one','two','one']) {
    const result=await run(['chat','切换到 '+name])
    assert.equal(result.chatModel.name,name)
    assert.doesNotMatch(JSON.stringify(result),/test-key-|http:|providerId|accountId/)
    await run(['chat','hello'])
    assert.equal(calls.at(-1).model,'m-'+name)
    assert.equal(calls.at(-1).auth,'Bearer test-key-'+name)
  }
  assert.equal((await run(['status'])).pid,pid)
  assert.equal(calls.length,3)
})

test('cross-origin BYOK requires session-specific consent, and receipts deduplicate a replay',async t=>{
  const {run,init,calls,home}=await sandbox(t)
  await run(init)
  const config=validate({...JSON.parse(await readFile(join(home,'config.json'),'utf8')),
    catalog:[{name:'other',model:'other',baseUrl:'https://provider.invalid/v1',auth:'none'}]})
  const controller=new ChatModels(new DatabaseSync(':memory:'),config,false)
  t.after(()=>controller.close())
  let registrations=0
  const core={config,register:async()=>{registrations++}}
  const send=(session,msg,id)=>controller.handle(core,session,msg,id)
  assert.match(await send('one','换成BYOK'),/多个配置/)
  assert.match(await send('one','换成other'),/确认切换/)
  assert.equal(controller.view('one').custom,false)
  assert.match(await send('two','确认切换'),/没有待确认/)
  assert.equal(registrations,0)
  assert.match(await send('one','取消切换'),/未更改/)
  assert.match(await send('one','确认切换'),/没有待确认/)
  await send('one','切到other')
  const reply=await send('one','确认切换','tg-42')
  assert.equal(await send('one','确认切换','tg-42'),reply)
  assert.equal((await controller.route(core,'one')).name,'other')
  assert.equal(registrations,1)
  assert.equal(calls.length,0)
})

test('reauthorization supersedes an earlier status check in flight',{skip:process.platform!=='win32'},async t=>{
  const src={name:'cloud',model:'gpt-6-luna',auth:'account',accountId:'acct',baseUrl:platformURL}
  const config=validate({...src,product:'opencot-agent',version:1,workspace:process.cwd()})
  const pending=Promise.withResolvers()
  let calls=0
  const models=new ChatModels(new DatabaseSync(':memory:'),config,true,{command:async()=>++calls===1?
    pending.promise:{signedIn:true,accountId:'acct',displayName:'Alice',models:[src.model]}})
  t.after(()=>models.close())
  const before=models.refresh(),after=models.refresh(true)
  pending.resolve({signedIn:false})
  await Promise.all([before,after])
  assert.equal(calls,2)
  assert.equal(models.loginNeeded,false)
  assert.equal(models.ownerName,'Alice')
})

test('account model selection checks the actual identity and rejects unlisted models',{skip:process.platform!=='win32'},async t=>{
  const src={name:'cloud',model:'gpt-6-luna',auth:'account',accountId:'acct',baseUrl:platformURL}
  const config=validate({...src,product:'opencot-agent',version:1,workspace:process.cwd(),catalog:[
    {...src,name:'sol',model:'gpt-6.2-sol'}, {...src,name:'astra',model:'gpt-6.3-astra'}]})
  const user={signedIn:true,accountId:'wrong',models:['gpt-6.2-sol']}
  const models=new ChatModels(new DatabaseSync(':memory:'),config,true,{command:async()=>user})
  t.after(()=>models.close())
  const core={config}
  const send=message=>models.handle(core,'main',message)
  assert.match(await send('切换到 Sol'),/无法使用/)
  user.accountId='acct'
  assert.match(await send('切换到 Astra'),/无法使用/)
  assert.equal(models.view('main').custom,false)
  await send('换个模型')
  const route=await selectModel(core,await models.route(core,'main'))
  assert.deepEqual(route,{providerId:'opencot-account-acct',model:'gpt-6.2-sol'})
  assert.equal((await selectModel(core)).model,'gpt-6-luna')
  assert.equal(core.lastSelection.fallback,false)
  assert.ok(!JSON.stringify(models.view('main')).includes('acct'))
})

test('model availability questions stay local and separate from current model and quoted content',()=>{
  for (const q of ['你有什么模型？','你有几个模型','你都有啥模型啊','还有哪些模型可以切换？','你能用哪些模型',
    '你现在支持哪些模型','给我列一下你能使用的模型','我的账号里有哪些可用模型','有哪些大模型可选','查看模型','/models'])
    assert.equal(parse(q)?.action,'list',q)
  for (const q of ['你是什么模型','你用什么模型','当前模型']) assert.equal(parse(q)?.action,'current',q)
  for (const q of ['翻译“你有什么模型？”','你有什么模型可以做图？','你有什么模型？帮我写诗','你有什么模型\n切换到其他模型'])
    assert.equal(parse(q),undefined,q)
})

test('first login, automatic discovery, routing, restart, revocation and account isolation',
  {skip:process.platform!=='win32'},async t=>{
  let picker
  t.after(()=>picker?.close())
  const {home,calls}=await sandbox(t)
  const {Models}=await import(new URL('models.mjs',cli))
  const {openChatModels}=await import(new URL('chat-models.mjs',cli))
  const user={signedIn:true,accountId:'test123',models:['gpt-6.2-sol','gpt-6-luna','gpt-6.3-astra'],
    inputs:{'gpt-6-luna':['text','image','document'],'gpt-6.3-astra':['text','image','document','audio','video','untrusted']}}
  const identity={command:async()=>({...user})}
  const manager=new Models(home,identity)
  await manager.account({action:'status'})
  assert.equal(await manager.profile(),null)
  assert.equal((await manager.account({action:'poll',id:'login'})).initialModel,'gpt-6-luna')
  const config=await manager.profile()
  assert.deepEqual(config.catalog,[])
  const saved=await readFile(join(home,'config.json'),'utf8')
  const core={config}
  const open=()=>openChatModels(home,config,false,identity)
  picker=await open()
  const ask=msg=>picker.handle(core,'first',msg)
  assert.match(await ask('你有什么模型？'),/3 个[\s\S]+✓ 当前/)
  assert.equal(picker.view('first').choices.length,3)
  assert.deepEqual(picker.view('first').inputs,['text','image','document'])
  assert.deepEqual(picker.view('first').choices.find(c=>c.model==='gpt-6.3-astra').inputs,['text','image','document','audio','video'])
  user.models.push('org/new-model:v2','org/new-model:v2','bad id','opencot-account-private/x')
  const answer=await ask('你能用哪些模型')
  assert.match(answer,/4 个[\s\S]+org\/new-model:v2/)
  assert.doesNotMatch(answer,/test123|bad id|private/)
  assert.match(await ask('切到 org/new-model:v2'),/已切换/)
  picker.close()
  picker=await open()
  assert.deepEqual(await selectModel(core,await picker.route(core,'first')),
    {providerId:'opencot-account-test123',model:'org/new-model:v2'})
  assert.equal(await picker.route(core,'second'),undefined)
  user.models=['gpt-6-luna']
  assert.doesNotMatch(await ask('你有什么模型？'),/org\/new-model|gpt-6.2-sol/)
  await assert.rejects(picker.route(core,'first'),/请重新指定/)
  user.signedIn=false
  assert.match(await ask('你有什么模型'),/重新登录/)
  assert.deepEqual(picker.view('first').choices,[])
  user.signedIn=true
  user.accountId='other'
  user.models=['org/new-model:v2']
  await manager.account({action:'poll',id:'other-login'})
  assert.match(await ask('切换到 org/new-model:v2'),/确认切换/)
  await assert.rejects(picker.route(core,'first'))
  assert.equal(await readFile(join(home,'config.json'),'utf8'),saved)
  assert.equal(calls.length,0)
})

test('cloud aliases preserve saved names, isolate service identity and keep local routes offline',
  {skip:process.platform!=='win32'},async t=>{
  const src={name:'cloud',model:'gpt-6-luna',auth:'account',accountId:'same',baseUrl:platformURL}
  const config=validate({...src,product:'opencot-agent',version:1,workspace:process.cwd(),catalog:[
    {...src,name:'work',model:'gpt-6.2-sol'}, {name:'astra',model:'local',auth:'none',baseUrl:'http://localhost/v1'}]})
  const info={signedIn:true,accountId:'same',models:['gpt-6-luna','gpt-6.2-sol','gpt-6.3-astra']}
  const identity={command:async()=>info}
  const picker=new ChatModels(new DatabaseSync(':memory:'),config,true,identity)
  t.after(()=>picker.close())
  const send=msg=>picker.handle({config},'main',msg)
  await send('有什么模型')
  const choices=picker.view('main').choices
  assert.equal(choices.length,4)
  assert.equal(new Set(choices.map(s=>s.name)).size,4)
  assert.match(await send('切到 Sol'),/已切换到 work/)
  assert.match(await send('/model use '+choices.at(-1).name),/已切换到 .*gpt-6.3-astra/)
  info.accountId='different'
  assert.doesNotMatch(await send('有什么模型'),/gpt-/)
  identity.command=async()=>{throw Error('offline')}
  const text=await send('你有什么模型')
  assert.match(text,/暂时无法/)
  assert.match(text,/astra · local/)
  assert.doesNotMatch(text,/gpt-|offline/)
})
