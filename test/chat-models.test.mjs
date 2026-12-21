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
