// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {readFile,writeFile} from 'node:fs/promises'
import {join} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {certificate,openConsole} from './web-tls.mjs'
import {desktopFixture,png} from './computer-fixture.mjs'
import {request} from '../src/ipc.mjs'
import {postNode} from '../src/fleet-worker.mjs'
const service=home=>(action,id,o={})=>request(home,'fleet',{action,id,options:{confirm:true,...o}}).catch(e=>{throw Error(action+' '+e.message)})
async function fixture(t){
  const x=await sandbox(t,()=>({role:'assistant',content:'{"report":"QA 12 units"}'}))
  await x.run([...x.init,'--auth','none'])
  await x.run(['start'])
  return {...x,api:service(x.home)}
}
async function until(fn,check,max=15000){
  const start=Date.now()
  while(Date.now()-start<max){
    const row=await fn()
    if(check(row))return row
    await wait(180)
  }
  throw Error('Timed out waiting for '+check.toString())
}
test('only authorized owner DMs can dispatch an approved skill and get its result once',{timeout:40000},async t=>{
  const {run,api,home,calls}=await fixture(t)
  const channel=(action,options)=>request(home,'plugin',{action,id:'loopback',options})
  await channel('install')
  await channel('configure',{groups:['room']})
  await channel('enable')
  await channel('probe')
  const file='summary.txt'
  await writeFile(join((await run(['status'])).workspace,file),'12 units')
  const {hash}=await api('save',null,{spec:transfer})
  const opts={hash,file,channel:'loopback',returnText:true}
  await assert.rejects(api('enable',transfer.id,opts))
  const text='电脑执行 sample'
  await channel('inject',{text:'电脑技能',messageId:'initial'})
  await api('enable',transfer.id,opts)
  await channel('inject',{text,senderId:'intruder',messageId:'reject'}).catch(()=>{})
  await channel('inject',{text,messageId:'run-1'})
  await channel('inject',{text,messageId:'run-1'})
  const sent=async()=>(await channel('queue')).messages.filter(m=>m.state==='sent'&&m.reply?.includes('12 units'))
  await until(sent,m=>m.length>0,22000)
  assert.equal((await sent()).length,1)
  const {jobs}=await api('list')
  assert.equal(jobs.length,1)
  assert.equal(jobs[0].state,'completed')
  assert.equal(calls.length,0)
  const reply=await request(home,'chat',{session:'test',prompt:'电脑进度 '+jobs[0].id})
  assert.match(reply.reply,/12 units/)
})
const transfer={id:'sample',goal:'Return the approved text',kind:'transfer',name:'测试材料'}
test('two instances over HTTPS transfer scoped data, reject disabled routes and revoke node access',{timeout:50000},async t=>{
  const a=await fixture(t),b=await fixture(t)
  const tls=certificate(t,a.home)
  if(!tls)return
  const ca=await readFile(tls.cert,'utf8')
  const grant=await a.api('grant',null,{name:'test VM',kind:'vm',days:2,skills:['sample']})
  const closed=await openConsole(a.home,0,tls)
  try{await assert.rejects(postNode({url:closed.url,ca,credential:grant.credential},{}))}finally{await closed.close()}
  const web=await openConsole(a.home,0,{...tls,'allow-fleet':true})
  t.after(()=>web.close())
  const link={url:web.url,ca,credential:grant.credential}
  const row=await a.api('save',null,{spec:transfer})
  await a.api('enable',transfer.id,{hash:row.hash,moreInput:true,attachments:true})
  const bundle=await a.api('export',transfer.id)
  await assert.rejects(b.api('import',null,{...bundle,spec:{...transfer,goal:'tampered'}}))
  await b.api('import',null,bundle)
  const source=Buffer.from('%PDF-1.7\n%test-only\n%%EOF\n')
  await writeFile(join((await b.run(['status'])).workspace,'summary.pdf'),source)
  await b.api('enable',transfer.id,{hash:row.hash,peer:true,moreInput:true,returnText:true,attachments:true,resultFile:'summary.pdf'})
  await b.api('join',null,link)
  const peers=(await until(()=>a.api('list'),s=>s.nodes.some(n=>n.id===grant.id&&n.online))).nodes
  assert.doesNotMatch(JSON.stringify(peers),/credential|secret|\.pem/)
  const item={skill:transfer.id,hash:row.hash,input:'QA message'}
  const batch=await a.api('run',null,{items:[{...item,target:grant.id},{...item,target:'local',input:'local node'}]})
  const res=await until(()=>a.api('group',batch.group),s=>s.completed)
  assert.equal(res.results.find(r=>r.node===grant.id).output,item.input)
  assert.equal(res.results.find(r=>r.node==='local').output,'local node')
  assert.equal(res.calls,0)
  const job=await a.api('show',batch.ids[0])
  assert.equal(job.file.name,'summary.pdf')
  assert.deepEqual(Buffer.from((await a.api('attachment',job.id)).data,'base64'),source)
  const output={sha256:job.sha256,path:'test-report.txt'}
  assert.equal((await a.api('write',job.id,output)).verified,true)
  await assert.rejects(a.api('write',job.id,output))
  await a.api('revoke',grant.id)
  await assert.rejects(postNode(link,{protocol:1,instance:(await b.api('list')).home,keys:[],stats:{memory:100,total:200,cpus:1,load:0,platform:'win32'}}))
  await b.api('leave')
})
test('remote visual review returns only the authorized current image and consumes the ticket once',{timeout:49000},async t=>{
  const a=await fixture(t)
  const b=await desktopFixture(t,{visual:true})
  if(!b)return
  const tls=certificate(t,a.home)
  if(!tls)return
  const web=await openConsole(a.home,0,{...tls,'allow-fleet':true})
  t.after(()=>web.close())
  const node=await a.api('grant',null,{name:'Window fixture',kind:'vm',days:1,skills:['check']})
  const api=service(b.home)
  const [model]=await api('models')
  const [window]=(await b.call('windows')).windows
  const spec={id:'check',goal:'核对清单',name:'清单',kind:'window',app:window.app,lane:'visual',limit:5}
  const {hash}=await a.api('save',null,{spec})
  await api('import',null,await a.api('export',spec.id))
  await api('enable',spec.id,{hash,model,title:window.title,screens:true,peer:true,returnText:true})
  await api('join',null,{url:web.url,ca:await readFile(tls.cert,'utf8'),credential:node.credential})
  await a.api('enable',spec.id,{hash,local:false,target:node.id,screens:true})
  const {ids:[id]}=await a.api('run',null,{skill:spec.id,hash})
  const get=()=>a.api('show',id)
  const review=await until(get,j=>j.state==='review'&&j.image,24000)
  const proof={ticket:review.pending.ticket}
  await assert.rejects(a.api('frame',id,{ticket:'wrong'}))
  assert.equal((await a.api('frame',id,proof)).png,png)
  await a.api('decide',id,proof)
  await assert.rejects(a.api('decide',id,proof))
  const done=await until(get,j=>j.state==='completed')
  assert.equal(done.output,'验收清单已更新')
  assert.equal(done.calls,2)
  await assert.rejects(a.api('frame',id,proof))
  assert.equal(b.actions.length,0)
  await api('enable',spec.id,{hash,model,title:window.title,peer:true,finish:true,returnText:false})
  const {ids:[second]}=await a.api('run',null,{skill:spec.id,hash})
  const unattended=await until(()=>a.api('show',second),j=>j.state==='completed',21000)
  assert.doesNotMatch(unattended.output,/清单已更新/)
  assert.equal((await api('result',second)).output,'验收清单已更新')
  const [latest]=(await b.call('list')).runs
  await assert.rejects(api('learn',latest.id,{skill:'other',name:'Automatic'}))
  assert.equal((await api('list')).habits[0].count,1)
})
test('restoring an isolated snapshot suspends schedules, devices, queued work and skill grants',{timeout:42000},async t=>{
  const {api,run}=await fixture(t)
  const {hash}=await api('save',null,{spec:transfer})
  const node=await api('grant',null,{kind:'pc',name:'QA',days:1,skills:[transfer.id]})
  const item={hash,skill:transfer.id,target:node.id}
  await api('enable',transfer.id,{...item,schedule:true,local:false})
  await api('schedule',null,{...item,zone:'UTC',cron:'0 17 * * 5'})
  await api('run',null,item)
  await run(['stop'])
  const snapshot=await run(['backup','create'])
  await run(['backup','restore',snapshot.id,'--confirm'])
  await run(['start'])
  const list=await api('list')
  assert.equal(list.skills[0].enabled,false)
  assert.equal(list.nodes.length,1)
  assert.equal(list.schedules[0].enabled,false)
  assert.equal(list.jobs[0].state,'uncertain')
  await assert.rejects(api('run',null,item))
})
test('pinned report reads selected text, inactive versions cannot reuse grants or schedules',{timeout:35000},async t=>{
  const {api,run,calls}=await fixture(t)
  const [model]=await api('models')
  const spec={id:'weekly',kind:'report',name:'周报',goal:'汇总'}
  const first=await api('save',null,{spec})
  const entry={hash:first.hash,skill:spec.id}
  await assert.rejects(api('run',null,entry))
  const {workspace}=await run(['status'])
  await writeFile(join(workspace,'weekly.txt'),'metric 12')
  const file={file:'weekly.txt'}
  const {sha256}=await api('material',null,file)
  await api('enable',spec.id,{...entry,model,schedule:true,moreInput:true})
  const tick=await api('schedule',null,{...entry,zone:'Asia/Shanghai',cron:'0 17 * * 5'})
  assert.ok(tick.next>Date.now())
  const {ids}=await api('run',null,{...entry,...file,sha256})
  const r=await until(()=>api('show',ids[0]),s=>s.state==='completed')
  assert.equal(r.calls,1)
  assert.equal(r.output,'QA 12 units')
  assert.ok(JSON.stringify(calls[0]).includes('metric 12'))
  await writeFile(join(workspace,'weekly.txt'),'changed')
  await assert.rejects(api('run',null,{...entry,...file,sha256}))
  const second=await api('save',null,{spec:{...spec,goal:'改进周报'}})
  assert.equal((await api('list')).schedules[0].enabled,false)
  await api('rollback',spec.id,{hash:second.hash,version:first.hash})
  const history=await api('history',spec.id)
  assert.equal(history.hash,first.hash)
  assert.equal(history.enabled,false)
  assert.equal(history.history.length,2)
  await assert.rejects(api('run',null,entry))
  await api('unschedule',tick.id)
})
test('only accepted desktop runs teach a skill, each requested action still requires fresh approval',{timeout:45000},async t=>{
  let startAt=0
  const f=await desktopFixture(t,{respond:(ctx,prompt)=>prompt.includes('验收阶段')?
    {checks:[{pass:true,id:ctx.latest,note:'checked'}]}:f.actions.length===startAt?
    {plan:['填写清单'],action:{kind:'set_text',ref:'field',text:'完成验收'}}:{answer:'ok',evidence:[ctx.latest]}})
  if(!f)return
  const {call,home,poll,actions}=f
  const api=service(home)
  const [w]=(await call('windows')).windows
  const preview=await call('preview',{root:w.id,lane:'semantic'})
  const model=preview.models[0]
  const run=await call('start',{...model,ticket:preview.id,confirm:true,auto:true,limit:6,goal:'核对清单'})
  const draft={skill:'check',name:'清单'}
  await assert.rejects(api('learn',run.id,draft))
  for(const [state,op] of [['approval','approve'],['review','accept']]){
    const r=await poll(run.id,[state])
    await call(op,{confirm:true,ticket:r.pending.ticket},run.id)
  }
  const spec=await api('learn',run.id,draft)
  assert.equal(spec.spec.steps[0].kind,'set_text')
  assert.doesNotMatch(JSON.stringify(spec),/完成验收|DO_NOT_EXPOSE|ticket|providerId/)
  await api('save',null,spec)
  await api('enable',draft.skill,{hash:spec.hash,model,title:w.title,auto:true,navigation:true})
  startAt=actions.length
  const {ids}=await api('run',null,{skill:draft.skill,hash:spec.hash})
  const get=()=>api('show',ids[0])
  const proposal=await until(get,s=>s.state==='approval')
  assert.equal(actions.length,1)
  await assert.rejects(api('decide',ids[0],{ticket:'incorrect'}))
  const grant={ticket:proposal.pending.ticket}
  await api('decide',ids[0],grant)
  await assert.rejects(api('decide',ids[0],grant))
  const review=await until(get,s=>s.state==='review')
  assert.equal(actions.length,2)
  await api('decide',ids[0],{ticket:review.pending.ticket})
  await until(get,s=>s.state==='completed')
  assert.equal((await api('list')).habits[0].count,2)
})
