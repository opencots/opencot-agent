// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {execFileSync} from 'node:child_process'
import {DatabaseSync} from 'node:sqlite'
import {mkdtemp,rm,readFile} from 'node:fs/promises'
import {join} from 'node:path'
import {tmpdir} from 'node:os'
import {fileURLToPath} from 'node:url'
import {allSources,load,validateSource,validate,platformURL} from '../src/profile.mjs'
import {ChatModels} from '../src/chat-models.mjs'
import {ExpertRuntime} from '../src/expert-runtime.mjs'
import {expertModelMatches} from '../src/project-experts.mjs'
import {Core,selectModel} from '../src/core.mjs'
import {Identity} from '../src/cloud.mjs'
import {Models} from '../src/models.mjs'
import {credentials} from '../src/windows.mjs'
import {createPanel} from '../src/web/models.js'

const ids=['gpt-6-luna','gpt-6.2-sol','gpt-6.3-astra']
const win={skip:process.platform!=='win32'}
const dev={auth:'account',desktop:true,accountId:'payer',name:'dev',model:ids[0],baseUrl:platformURL}
async function temporary(t){
  const root=await mkdtemp(join(tmpdir(),'oc-dev-source-'))
  t.after(()=>rm(root,{recursive:true,force:true,maxRetries:4,retryDelay:50}))
  return root
}

// Run the product CLI with a stub at the native process boundary. Never
// contact a real desktop, Windows service, provider, or credential store.
function stub(){
  return 'data:text/javascript;base64,'+Buffer.from(String.raw`
import childProcess from 'node:child_process'
import {syncBuiltinESMExports} from 'node:module'
import {EventEmitter} from 'node:events'
import {PassThrough} from 'node:stream'
import assert from 'node:assert/strict'
childProcess.execFile=(path,args,o,done)=>{
  assert.ok(path.endsWith('opencot-service.exe'))
  assert.deepEqual(args,['status'])
  queueMicrotask(()=>done(null,JSON.stringify({installed:process.env.SCM==='1',state:'stopped'})))
  return {stdin:new PassThrough()}
}
childProcess.spawn=(path,args,{env})=>{
  assert.ok(path.endsWith('opencot-host-core.exe'))
  assert.equal(env.OPENCOT_CLOUD_LOGIN,'agent')
  assert.equal(env.OPENCOT_DESKTOP_ACCOUNT_HOME,undefined)
  assert.equal(env.OPENCOT_AGENT_API_KEY,undefined)
  const pin=env.OPENCOT_AGENT_DESKTOP_ACCOUNT
  const p=Object.assign(new EventEmitter(),{stdin:new PassThrough(),stdout:new PassThrough(),kill(){throw Error('unexpected kill')}})
  const send=obj=>p.stdout.write(JSON.stringify(obj)+'\n')
  if(!args.length){
    assert.equal(pin,process.env.EXPECTED)
    p.stdin.on('data',frame=>{
      const {id,method}=JSON.parse(frame)
      assert.ok(['transport.ping','workspace.open'].includes(method))
      send({id,result:method==='transport.ping'?{agentAuthority:1,protocolVersion:2,desktopAccount:process.env.OLD?undefined:1}:{workspace:{id:'agent'}}})
    })
    p.stdin.on('end',()=>{p.stdout.end();p.emit('exit',0);p.emit('close',0)})
    return p
  }
  assert.equal(args[0],'--cloud')
  queueMicrotask(()=>{
    if(args[1]==='wallet'){
      assert.deepEqual(args.slice(2),['account','payer'])
      assert.equal(pin,'payer')
      send({desktop:!process.env.OLD,balance:{balance:1}})
    }else{
      assert.deepEqual(args,['--cloud','status'])
      assert.ok(pin===undefined||pin==='payer'||pin==='@discover')
      send({signedIn:true,desktop:!!pin&&!process.env.OLD,accountId:pin?process.env.PAYER||'payer':'agent-id',
        accountModels:['gpt-6-luna','gpt-6.2-sol','gpt-6.3-astra'],access:'fixture-private',refresh:'fixture-private'})
    }
    p.stdout.end();setImmediate(()=>p.emit('close',0))
  })
  return p
}
syncBuiltinESMExports()
`).toString('base64')
}
const cli=fileURLToPath(new URL('../src/cli.mjs',import.meta.url))
function runner(root){
  const home=join(root,'home')
  const run=(args,extra={},fail=false)=>{
    const env={SystemRoot:process.env.SystemRoot,USERPROFILE:root,APPDATA:root,LOCALAPPDATA:root,TMP:root,TEMP:root,
      OPENCOT_AGENT_DESKTOP_ACCOUNT:'inherited-must-not-enable',OPENCOT_DESKTOP_ACCOUNT_HOME:root,OPENCOT_AGENT_API_KEY:'fixture-private',...extra}
    const nodeArgs=['--import',stub(),...(typeof args==='string'?['--input-type=module','-e',args]:[cli,'--home',home,'--json',...args])]
    let data
    try{data=execFileSync(process.execPath,nodeArgs,{windowsHide:true,timeout:15000,encoding:'utf8',env,cwd:root,stdio:['ignore','pipe','pipe']})}
    catch(error){
      assert.doesNotMatch(error.stderr,/fixture-private/)
      if(fail){assert.ok(error.status>0);return error.stderr}
      assert.fail(error.stderr.replace(/data:text\/javascript;base64,\S+/g,'native-test-double'))
    }
    assert.ok(!fail,'expected CLI action to be refused')
    assert.doesNotMatch(data,/fixture-private/)
    return JSON.parse(data)
  }
  const boot=(extra={},fail=false)=>run('import {Core} from '+JSON.stringify(new URL('../src/core.mjs',import.meta.url).href)+
    ';import {load} from '+JSON.stringify(new URL('../src/profile.mjs',import.meta.url).href)+
    ';const h='+JSON.stringify(home)+';const c=new Core(h,await load(h));try{console.log(JSON.stringify(await c.bootstrap()))}finally{await c.close()}',extra,fail)
  return {run,boot,home}
}

test('desktop is an explicit Windows-only choice, with a separate provider id and no saved secret',win,async t=>{
  const {run,boot,home}=runner(await temporary(t))
  const add=['models','add','dev','--kind','desktop','--model',ids[0]]
  assert.match(run(add,{},true),/confirm/)
  assert.match(run([...add,'--confirm'],{SCM:'1'},true),/Windows/)
  assert.match(run([...add,'--confirm'],{OLD:'1'},true),/内核/)
  assert.deepEqual(run(['models','desktop','--confirm']),{signedIn:true,accountId:'payer',models:ids})
  assert.equal(run([...add,'--confirm']).profiles[0].kind,'desktop')
  assert.equal(boot({EXPECTED:'payer'}),2)
  assert.match(boot({EXPECTED:'payer',OLD:'1'},true),/内核/)
  assert.equal(run(['balance']).balance.balance,1)
  run(['balance'],{OLD:'1'},true)
  assert.equal(run(['account','status']).accountId,'agent-id')
  const cfg=await load(home)
  assert.equal(cfg.desktop,true)
  assert.equal(cfg.auth,'account')
  assert.equal(cfg.accountId,'payer')
  assert.equal(cfg.baseUrl,platformURL)
  assert.doesNotMatch(await readFile(join(home,'config.json'),'utf8'),/fixture-private|access|refresh|@discover/)
  assert.throws(()=>credentials(cfg,{}),/Windows/)
  assert.throws(()=>new Core(home,cfg,undefined,true),/Windows/)
  assert.throws(()=>validate({...cfg,fallback:'another'}),/备用/)
})

test('old Agent login survives adding, activating and removing a desktop profile; account replacement fails closed',win,async t=>{
  const {run,boot,home}=runner(await temporary(t))
  run(['models','add','personal','--kind','account','--model',ids[0]])
  const previous=await load(home)
  assert.equal(previous.accountId,'agent-id')
  run(['models','add','dev','--kind','desktop','--model',ids[0],'--confirm'])
  assert.equal((await load(home)).providerId,previous.providerId)
  assert.equal(boot(),2)
  const activate=['models','use','dev','--confirm']
  assert.match(run(activate.slice(0,-1),{},true),/confirm/)
  assert.match(run(activate,{PAYER:'different'},true),/原绑定/)
  assert.equal(run(activate).active,'dev')
  const [selected,inactive]=allSources(await load(home))
  assert.ok(selected.desktop)
  assert.equal(inactive.providerId,previous.providerId)
  assert.equal(inactive.desktop,undefined)
  assert.equal(run(['models','use','personal']).active,'personal')
  assert.equal(boot(),2)
  run(['models','remove','dev'])
  assert.deepEqual(await load(home),previous)
})

test('desktop discovery pins three allowed expert routes and cannot supply an Agent owner or route another payer',win,async t=>{
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const root=await temporary(t)
  const {desktop,...local}=dev
  const account=validateSource({...local,name:'agent'})
  const cfg=validate({product:'opencot-agent',version:1,workspace:root,...dev,catalog:[account]})
  assert.notEqual(cfg.providerId,account.providerId)
  const found=[],owners=[]
  let user='payer',allowed=ids
  const identity=new Identity(root,false,async(home,service,args,input,onURL,signal,options)=>{
    assert.equal(service,false)
    assert.deepEqual(args,['status'])
    assert.equal(input,undefined)
    assert.ok(['payer','@discover'].includes(options.desktop))
    found.push(options.desktop)
    return {signedIn:true,desktop:true,accountId:user,accountModels:allowed,accountInputs:{[ids[1]]:['text','image']},access:'fixture-private'}
  })
  const models=new ChatModels(db,cfg,false,identity)
  models.onAccount=id=>owners.push(id)
  await models.refresh()
  assert.deepEqual(owners,[null])
  assert.deepEqual(models.profiles.map(s=>s.model),ids)
  assert.equal(models.supported(account),false)
  assert.equal(models.accountPicker('s').choices.length,3)
  assert.equal(models.accountPicker('s').desktop,true)
  assert.equal(models.workbenchModel('s').kind,'desktop')
  assert.deepEqual(models.view('s').choices[1].inputs,['text','image'])
  const experts=new ExpertRuntime({db,profile:'p'},models)
  const dir={project:'p',registration:'r',fingerprint:'f'}
  const member={read:true,revision:'v',agentUid:'hw'}
  for(const [i,s] of models.profiles.entries()){
    assert.equal(s.desktop,true)
    experts.save(dir,member,{model:s.providerId,access:'read',memory:false,skills:[]})
    member.runtime=experts.settings(dir,member)
    const route=experts.source(member,cfg,expertModelMatches)
    assert.deepEqual(await selectModel({config:cfg},await models.prepare({config:cfg},route)),
      {model:ids[i],providerId:'opencot-account-payer'})
  }
  await assert.rejects(selectModel({config:cfg},account))
  await assert.rejects(selectModel({config:cfg},{...cfg,accountId:'next'}))
  await assert.rejects(selectModel({config:account},cfg))
  assert.throws(()=>new ChatModels(db,cfg,true,identity),/Windows/)
  allowed=ids.slice(0,2)
  await models.refresh(true)
  assert.equal(experts.source(member,cfg,expertModelMatches),undefined)
  user='other'
  await models.refresh(true)
  assert.equal(models.accountPicker('s').choices.length,0)
  assert.equal(models.current('s').unavailable,true)
  assert.equal(experts.source({...member,runtime:{model:''}},cfg,expertModelMatches),undefined)
  assert.equal(found.length,3)
  const manager=new Models(root,identity,{registration:async()=>({installed:false})})
  await assert.rejects(manager.command({action:'add',kind:'desktop',name:'test',model:ids[0],expectedAccount:'old',confirm:true}),/账号已变化/)
})

test('local desktop settings read models only on explicit action and pin the account seen when confirming',async()=>{
  const requests=[]
  const controls=Object.fromEntries(['model','sourceType','storage','baseUrl','secret'].map(name=>
    [name,{value:'',closest:()=>({}),querySelector:()=>({})}]))
  const fields={'#model-add':{elements:controls}}
  const $=name=>fields[name]??={}
  const data={platform:'win32',instance:{state:'stopped'}}
  let options,confirm
  const panel=createPanel({$,esc:String,btn:()=>'',tool:()=>'',field:()=>'',save:()=>'',blank:()=>'',heading:()=>'',icon:()=>'',
    open(){},select:(text,name,value,choices)=>{
      if(name==='sourceType')options=choices
      return ''
    },dialog:{close(){}},notify(){},refresh(){},confirmAction:(title,text,action)=>{confirm={text,action}},
    api:async(route,body)=>{
      requests.push(body)
      if(route==='cloud')return {signedIn:false}
      if(body.action==='list')return {active:null,profiles:[],revision:null}
      if(body.action==='desktop')return {signedIn:true,accountId:'payer',models:ids}
      assert.equal(body.action,'add')
    }})
  await panel.load(data.instance)
  panel.page(data,{installed:false})
  await panel.click('m-new',null,data)
  assert.ok(options.desktop)
  controls.sourceType.value='desktop'
  controls.secret.value='must-discard'
  panel.fields(true)
  assert.equal(controls.secret.value,'')
  assert.equal(controls.storage.disabled,true)
  assert.equal(controls.baseUrl.disabled,true)
  assert.equal($('#desktop-fetch').hidden,false)
  const draft={sourceType:'desktop',name:'dev',model:ids[1],baseUrl:'ignored',secret:'ignored'}
  await assert.rejects(panel.submit(draft),/先读取/)
  assert.deepEqual(requests.map(x=>x.action),['list','status'])
  await panel.click('m-desktop-fetch')
  assert.deepEqual(requests.at(-1),{action:'desktop',confirm:true})
  assert.ok($('#model-ids').innerHTML.includes(ids[1]))
  await panel.submit(draft)
  assert.match(confirm.text,/payer/)
  assert.equal(requests.at(-1).action,'desktop')
  await confirm.action()
  assert.deepEqual(requests.at(-1),{action:'add',kind:'desktop',revision:null,name:'dev',model:ids[1],workspace:undefined,expectedAccount:'payer',confirm:true})
  panel.page(data,{installed:true})
  await panel.click('m-new',null,data)
  assert.equal(options.desktop,undefined)
})

test('desktop source rejects an arbitrary path, environment key, gateway and discovery placeholder',()=>{
  for(const patch of [{desktop:'directory'},{desktop:false},{auth:'env'},{baseUrl:'https://elsewhere.example/v1'},
    {accountId:'@discover'},{accountId:''},{slot:'a'.repeat(32)}])assert.throws(()=>validateSource({...dev,...patch}))
})
