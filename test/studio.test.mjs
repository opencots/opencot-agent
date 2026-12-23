import test from 'node:test'
import assert from 'node:assert/strict'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {join} from 'node:path'
import {writeFile,mkdir} from 'node:fs/promises'
import {prepareExtension} from '../src/connections.mjs'
import {Pairing,server} from '../src/wechat.mjs'
import {skillCatalog} from '../src/studio.mjs'
import {operation,permitted} from '../src/web-access.mjs'

async function until(fn){
  for(let i=0;i<120;i++){const value=await fn();if(value)return value;await wait(125)}
  assert.fail('fixture timed out')
}
const start=async(t,respond)=>{
  const f=await sandbox(t,respond)
  await f.run([...f.init,'--auth','none'])
  await f.run(['start'])
  return {...f,studio:(action,id,options)=>request(f.home,'studio',{action,id,options})}
}

test('reviewed skill lifecycle with independent trial and team sessions',async t=>{
  const {home,run,studio,calls}=await start(t)
  const initial=await studio('list')
  assert.ok(initial.skills.some(s=>s.id==='weekly-report'))
  await assert.rejects(studio('install','weekly-report',{version:'1.0.0',review:'x'}))
  await run(['studio','install','weekly-report'])
  await assert.rejects(studio('run','weekly-report',{input:'项目'}))
  await studio('enable','weekly-report')
  assert.match((await studio('run','weekly-report',{input:'项目'})).result,/本地回答/)
  const spec={id:'draft-demo',name:'简报',description:'提炼',example:'试跑文本',steps:['分析 {{input}}','复核 {{previous}}']}
  assert.throws(()=>skillCatalog([spec,spec]))
  assert.throws(()=>skillCatalog([{...spec,command:'hidden'}]))
  const saved=await studio('save',null,spec)
  assert.equal(saved.enabled,false)
  assert.match(saved.trial,/本地回答/)
  assert.ok(JSON.stringify(calls.at(-1).messages).includes('复核 本地回答'))
  await studio('save',null,{...spec,version:'1.2.0'})
  await studio('rollback',spec.id)
  await studio('enable',spec.id)
  const team=await studio('team',null,{tasks:[{role:'writer',goal:'draft'},{role:'reviewer',goal:'review'}]})
  assert.equal(team.results.length,2)
  assert.equal(team.partial,false)
  assert.match(team.summary,/本地回答/)
  assert.ok(calls.every(c=>!c.tools.length))
  await run(['stop'])
  await run(['start'])
  const data=await studio('list')
  assert.equal(data.jobs.length,8)
  assert.equal(data.skills.find(x=>x.id===spec.id).installed,'1.0.0')
  await studio('remove',spec.id)
  await assert.rejects(request(home,'studio',{action:'list',remote:true}))
  for(const op of ['studio.save','studio.list','work.forward','plugin.pair','plugin.bind'])assert.equal(permitted('owner',op),false)
  assert.equal(operation('studio',{action:'list'}),'studio.list')
})

test('memory opt in, quotes, review and correction',async t=>{
  let seq=0
  const {home,run,studio,calls}=await start(t,(_,prompt)=>{
    if(!prompt.includes('仅主人'))return {role:'assistant',content:'记录收到'}
    const quote=++seq===1?'用蓝色':'改为黄色'
    const item={seq:1,kind:'project',subject:'项目配色',quote,note:quote}
    return {role:'assistant',content:JSON.stringify([item,{...item,quote:'没有说过',note:'错误信息'}])}
  })
  const facts=(action='list',id)=>request(home,'fact',{action,id})
  await run(['chat','普通对话'])
  assert.equal((await studio('list')).memory.pending,0)
  await studio('auto')
  await run(['chat','验证码为 1234'])
  await run(['chat','这个项目用蓝色'])
  assert.equal((await studio('list')).memory.pending,1)
  assert.equal((await studio('reflect')).added,1)
  const old=(await facts()).find(x=>x.quote==='用蓝色')
  assert.equal(old.state,'review')
  await facts('private',old.id)
  await run(['chat','更正，改为黄色'])
  assert.equal((await studio('reflect')).added,1)
  const newer=(await facts()).find(x=>x.quote==='改为黄色')
  await facts('private',newer.id)
  assert.equal((await facts()).find(x=>x.id===old.id).state,'superseded')
  await studio('pause')
  assert.equal(calls.filter(c=>JSON.stringify(c.messages).includes('仅主人')).length,2)
})

test('owner hands off exactly one review to a bound DM, approved extension queues delivery',async t=>{
  const {run,home}=await start(t,(data,prompt)=>{
    if(!data.tools?.length||data.messages.some(m=>m.role==='tool'))return {role:'assistant',content:'done'}
    const team=prompt.includes('collaborate')
    const input=JSON.stringify(team?{tasks:[{role:'A',goal:'one'},{role:'B',goal:'two'}]}:{channel:'loopback',text:'完成通知'})
    return {role:'assistant',tool_calls:[{index:0,id:'inv',type:'function',function:{name:'work_extension',
      arguments:JSON.stringify({action:team?'team':'channel_send',input})}}]}
  })
  const call=(action,options)=>request(home,'plugin',{id:'loopback',action,options})
  for(const a of ['install','configure','enable','probe'])await call(a,{})
  await call('inject',{text:'hello'})
  const sent=async match=>(await call('queue')).messages.find(m=>m.state==='sent'&&match.test(m.reply))
  await until(()=>sent(/done/))
  const job=run(['chat','--execute','notify']).catch(e=>e.message)
  const pending=async session=>(await request(home,'work',{action:'status',session})).pending
  const p=await until(()=>pending('main'))
  assert.equal(p.details.action,'channel_send')
  await run(['work','forward',p.id,'loopback'])
  const confirmation=(await until(()=>sent(/\/approve /))).reply.match(/\/approve [a-f0-9-]{36}/)[0]
  await call('inject',{text:confirmation,senderId:'untrusted'})
  await call('inject',{text:confirmation,conversationId:'other'})
  await until(()=>sent(/审批未转交/))
  assert.equal((await pending('main')).id,p.id)
  await call('inject',{text:confirmation})
  const result=await job
  assert.equal(result.execution?.state,'completed',JSON.stringify(result))
  await until(()=>sent(/完成通知/))
  const second=run(['chat','--session','multi','--execute','collaborate']).catch(e=>e.message)
  const p2=await until(()=>pending('multi'))
  await run(['work','approve',p2.id,'--session','multi'])
  const r=await second
  assert.equal(r.execution?.state,'completed',JSON.stringify(r))
})

test('work mode proposes the exact package; local owner installs but does not enable it',async t=>{
  const {run,home}=await start(t,data=>data.messages.some(m=>m.role==='tool')?{role:'assistant',content:'done'}:
    {role:'assistant',tool_calls:[{index:0,id:'install',type:'function',function:{name:'work_extension',
      arguments:JSON.stringify({action:'plugin_install',input:'{"id":"tools"}'})}}]})
  const job=run(['chat','--execute','安装文本工具']).catch(e=>e.message)
  const p=await until(async()=>(await request(home,'work',{action:'status',session:'main'})).pending)
  assert.match(p.details.plugin.sha256,/^[a-f0-9]{64}$/)
  await run(['work','approve',p.id])
  assert.equal((await job).execution?.state,'completed')
  assert.equal((await run(['plugin','list'])).plugins.find(x=>x.id==='tools').state,'disabled')
  const next=await request(home,'plugin',{action:'setup-state',session:'main'})
  assert.equal(next.card.id,'tools')
  assert.equal(next.card.state,'review')
})

test('file egress rechecks the reviewed file and forces the current bound owner',async t=>{
  const {home}=await sandbox(t)
  const workspace=join(home,'workspace')
  await mkdir(workspace,{recursive:true})
  const path=join(workspace,'demo.txt')
  await writeFile(path,'reviewed')
  const sent=[],worker={state:'ready',request:async(method,p)=>{sent.push(p);return 'ack'}}
  const plugins={tasks:{config:{workspace}},workers:new Map([['feishu',worker]]),binding:()=>'binding',
    destination:()=>({session:'dm-session',payload:JSON.stringify({conversationId:'owner-dm'})})}
  const make=()=>prepareExtension(plugins,'office',{action:'send_file',path:'demo.txt',conversationId:'other',data:'unapproved'})
  assert.throws(()=>prepareExtension(plugins,'office',{action:'send_file',path:'../demo.txt'}))
  const before=make()
  await writeFile(path,'different')
  await assert.rejects(before.run(new AbortController().signal))
  assert.equal(sent.length,0)
  await make().run(new AbortController().signal)
  assert.equal(sent[0].conversationId,'owner-dm')
  assert.equal(Buffer.from(sent[0].data,'base64').toString(),'different')
})

test('WeChat pairing keeps bot credentials in host, requires local identity confirmation',async()=>{
  const replies=[{qrcode:'opaque',qrcode_img_content:'https://example.org/qr'},{status:'need_verifycode'},
    {status:'confirmed',bot_token:'fixture-token',ilink_user_id:'owner'}]
  const pairing=new Pairing(async(url,options)=>{
    assert.equal(options.redirect,'error')
    if(replies.length===1)assert.ok(url.includes('verify_code=123456'))
    return {ok:true,json:async()=>replies.shift()}
  })
  const plugin={row:()=>({meta:true}),command:(action,id,config)=>({action,id,config})}
  const cmd=(action,args)=>pairing.command(plugin,action,args)
  const {ticket,matrix}=await cmd('pair')
  assert.ok(matrix.length>20)
  assert.equal((await cmd('poll',{ticket})).status,'pin')
  assert.deepEqual(await cmd('poll',{ticket,pin:'123456'}),{status:'confirmed',owner:'owner'})
  await assert.rejects(cmd('bind',{ticket,owner:'other'}))
  assert.equal((await cmd('bind',{ticket,owner:'owner'})).config.token,'fixture-token')
  await assert.rejects(cmd('bind',{ticket,owner:'owner'}))
  assert.throws(()=>server('https://weixin.qq.com.example.org'))
})
