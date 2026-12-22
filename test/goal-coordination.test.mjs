// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as wait} from 'node:timers/promises'
import {Tasks} from '../src/tasks.mjs'
import {Plugins} from '../src/plugins.mjs'
import {Studio} from '../src/studio.mjs'
import {StudioRuns} from '../src/studio-runs.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {operation,permitted} from '../src/web-access.mjs'

const roles=[{role:'风险分析',task:'排查风险',level:'complex'},{role:'进度分析',task:'核对时间',level:'simple'}]
const plan=overrides=>JSON.stringify({steps:[{title:'交付',task:'综合意见',level:'simple',method:'逐条检查'}],checks:['有依据'],...overrides})
const pass=JSON.stringify({results:[{pass:true,note:'证据齐全',quote:'已完成'}]})
const defaultAnswer=prompt=>prompt.startsWith('【规划】')?plan():prompt.startsWith('【复核】')?pass:'已完成'
function setup(t,reply=defaultAnswer){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const pushed=[],invoked=[],calls=[],dest={binding:'dm-owner',session:'dm-one'}
  const config={workspace:process.cwd(),providerId:'p',telegram:{id:'tg-owner'}}
  const telegram={push:(binding,dispatch,body)=>pushed.push({binding,dispatch,body}),delivery:()=>undefined}
  const tasks=new Tasks(db,config,()=>null,()=>telegram)
  const profiles=['default','expert','fallback'].map(name=>({providerId:'test-'+name,name,model:'model-'+name}))
  const plugins={home:process.cwd(),models:{primary:profiles[0],refresh:async()=>{},prepare:async(_,s)=>s,profiles,supported:()=>true},
    list:()=>['browser','loopback','search'].map(id=>({id,state:'ready',installed:'1.0.0'})),
    row:id=>({meta:id+'-v1'}),command:async(action,id,options)=>{
      invoked.push({action,id,options})
      return {result:'已确认的材料-'+id}
    },
    destinations:()=>[['loopback','本机模拟']],destination:()=>dest,binding:()=>dest.binding,...telegram}
  const studio=new Studio(tasks,plugins)
  tasks.goalNotices=studio.notices
  studio.ask=async(core,role,prompt,signal,route)=>{
    calls.push({role,prompt,route:route.name})
    return reply(prompt,route.name,signal)
  }
  const {runs,notices}=studio
  const preview=options=>runs.goal({input:'私人目标正文',...options},null,true)
  const submit=options=>runs.command('submit',null,{ticket:options.ticket})
  const start=async options=>submit(await preview(options))
  return {db,tasks,studio,runs,notices,plugins,dest,invoked,pushed,calls,preview,submit,start}
}

test('dynamic roles run concurrently and persist a successful peer across failure, restart and resume',async t=>{
  const gate=Promise.withResolvers(),ready=Promise.withResolvers()
  let fails=true
  const {runs,studio,calls,start}=setup(t,async prompt=>{
    if(prompt.startsWith('【规划】'))return plan({roles})
    if(prompt.startsWith('【分工】')){
      if(prompt.includes('进度分析')){
        ready.resolve()
        if(fails)throw Error('private network diagnostic')
        return '周五完成'
      }
      await gate.promise
      return '联调风险'
    }
    return defaultAnswer(prompt)
  })
  const {id}=await start({teamwork:true,expert:'expert',continuous:true})
  const job=runs.tick({})
  await ready.promise
  assert.equal(runs.show(id).roles[0].state,'running')
  gate.resolve()
  await job
  assert.equal(runs.show(id).state,'interrupted')
  assert.equal(runs.show(id).roles[0].result,'联调风险')
  assert.equal(runs.show(id).roles[1].state,'pending')
  assert.ok(!JSON.stringify(runs.show(id)).includes('private network diagnostic'))
  const restored=new StudioRuns(studio)
  fails=false
  restored.command('resume',id)
  await restored.tick({})
  assert.equal(restored.show(id).state,'completed')
  assert.equal(calls.filter(c=>c.prompt.startsWith('【分工】')&&c.prompt.includes('风险分析')).length,1)
  const analyses=calls.filter(c=>c.prompt.startsWith('【分工】'))
  assert.equal(analyses.find(c=>c.prompt.includes('风险分析')).route,'expert')
  assert.ok(analyses.every(c=>!c.prompt.includes('联调风险')))
  for(const c of calls.slice(-2)){
    assert.match(c.prompt,/联调风险/)
    assert.match(c.prompt,/周五完成/)
  }
})

test('concurrent role failures cannot overspend a shared budget, including fallback attempts',async t=>{
  const {runs,start,calls}=setup(t,prompt=>{
    if(prompt.startsWith('【规划】'))return plan({roles:[...roles,{role:'合规',task:'核对限制',level:'simple'}]})
    if(prompt.startsWith('【分工】'))throw Error('offline')
    return defaultAnswer(prompt)
  })
  await assert.rejects(start({teamwork:true,limit:4}))
  const {id}=await start({teamwork:true,fallback:'fallback',limit:6})
  await runs.tick({})
  assert.equal(calls.length,6)
  assert.equal(runs.show(id).calls.length,6)
  assert.equal(runs.show(id).state,'interrupted')
  assert.ok(!calls.some(c=>c.prompt.startsWith('【执行】')))
})

test('a new tool is proposed only after the previous receipt is shared, with a fresh decision at each stage',async t=>{
  const {runs,invoked,calls,start,studio}=setup(t,prompt=>{
    if(prompt.startsWith('【规划】'))return plan({tool:{name:'search',input:'query'}})
    if(prompt.startsWith('【推进】')){
      assert.match(prompt,/已确认的材料-search/)
      return JSON.stringify({tool:prompt.includes('已确认的材料-browser')?null:{name:'browser',input:'https://example.org/info'}})
    }
    return defaultAnswer(prompt)
  })
  const {id}=await start({tools:true,continuous:true})
  await runs.tick({})
  assert.equal(invoked.length,0)
  const first=runs.show(id).tool.ticket
  await runs.command('approve',id,{ticket:first})
  assert.equal(calls.length,1)
  const release=runs.show(id).tool.ticket
  runs.command('share',id,{ticket:release})
  const restored=new StudioRuns(studio)
  await restored.tick({})
  assert.equal(invoked.length,1)
  const second=restored.show(id)
  assert.equal(second.state,'approval')
  assert.equal(second.toolHistory.length,1)
  assert.equal(second.tool.name,'browser')
  assert.throws(()=>restored.command('approve',id,{ticket:first}))
  await restored.command('approve',id,{ticket:second.tool.ticket})
  assert.throws(()=>restored.command('share',id,{ticket:release}))
  assert.equal(calls.length,2)
  restored.command('share',id,{ticket:restored.show(id).tool.ticket})
  await restored.tick({})
  assert.equal(restored.show(id).state,'completed')
  assert.equal(calls.length,5)
  assert.match(calls[3].prompt,/已确认的材料-browser/)
  assert.match(calls[3].prompt,/已确认的材料-search/)
  assert.deepEqual(invoked.map(x=>x.id),['search','browser'])
})

test('a coordinator cannot repeat an operation and reserves the final drafting and review calls',async t=>{
  const tool={name:'search',input:'query'}
  const {runs,invoked,start}=setup(t,p=>p.startsWith('【规划】')?plan({tool}):p.startsWith('【推进】')?JSON.stringify({tool}):defaultAnswer(p))
  for(const limit of [3,6]){
    const {id}=await start({tools:true,continuous:true,limit})
    await runs.tick({})
    await runs.command('approve',id,{ticket:runs.show(id).tool.ticket})
    runs.command('share',id,{ticket:runs.show(id).tool.ticket})
    await runs.tick({})
    assert.equal(runs.show(id).state,limit===3?'completed':'interrupted')
    assert.equal(runs.show(id).calls.length,limit===3?3:2)
  }
  assert.equal(invoked.length,2)
})

test('only explicit continuous goals restart at clean checkpoints, never with a started call or from plain mode',async t=>{
  const {studio,db,runs,calls,start}=setup(t)
  const safe=await start({continuous:true})
  const ambiguous=await start({continuous:true})
  const normal=await runs.goal({input:'普通目标'})
  const r=runs.read(ambiguous.id).request
  r.calls.push({step:0,status:'started'})
  db.prepare("UPDATE studio_runs SET state='running',request=? WHERE id=?").run(JSON.stringify(r),ambiguous.id)
  const restored=new StudioRuns(studio)
  assert.equal(restored.show(ambiguous.id).state,'interrupted')
  assert.equal(restored.show(normal.id).state,'interrupted')
  assert.equal(restored.show(safe.id).state,'queued')
  await restored.tick({})
  assert.equal(calls.length,3)
  assert.equal(restored.show(safe.id).state,'completed')
})

test('multi-channel status omits contents and rechecks quiet windows, mute, rebind and dismissal before actual delivery',async t=>{
  const {runs,notices,dest,tasks,preview,submit,pushed,studio}=setup(t)
  const options={channels:['telegram','loopback'],quiet:'22:00-08:00'}
  const old=await preview(options)
  assert.ok(!JSON.stringify(old.routes).includes('dm-owner'))
  dest.session='changed'
  assert.throws(()=>submit(old),/重新核对/)
  assert.equal(runs.list().length,0)
  const current=await preview(options)
  const {id}=submit(current)
  await runs.tick({})
  const when=Date.now()
  studio.db.prepare("UPDATE goal_routes SET zone='UTC'").run()
  const night=Date.UTC(2026,0,2,23),day=night+10*3600000
  studio.db.prepare("UPDATE studio_runs SET updated=? WHERE id=?").run(night,id)
  notices.tick(night)
  assert.equal(pushed.length,0)
  notices.tick(day)
  notices.tick(day+4000)
  assert.equal(pushed.length,2)
  assert.equal(new Set(pushed.map(p=>p.dispatch)).size,2)
  assert.ok(pushed.every(p=>p.body.includes(id.slice(0,8))&&!/私人目标|已完成复核正文|主机密钥|dm-owner/.test(p.body)))
  const tg=pushed.find(p=>p.binding==='tg-owner').dispatch
  const dm=pushed.find(p=>p.binding==='dm-owner').dispatch
  assert.equal(tasks.pushPolicy(tg,day),'send')
  assert.equal(tasks.pushPolicy(tg,night),'hold')
  assert.equal(tasks.pushPolicy(dm,day),'send')
  dest.binding='new-owner'
  assert.equal(tasks.pushPolicy(dm,day),'cancel')
  const [notice]=studio.focus.list(when)
  studio.focus.mark('dismiss',id,notice)
  assert.equal(tasks.pushPolicy(tg,day),'cancel')
  notices.mute(id)
  assert.ok(runs.show(id).routes.every(r=>r.state==='muted'))
})

test('a lost enqueue reply reuses the same delivery key, and a superseded approval cannot be delivered',async t=>{
  const {plugins,notices,runs,tasks,pushed,start}=setup(t,p=>p.startsWith('【规划】')?plan({tool:{name:'search',input:'test'}}):defaultAnswer(p))
  const {id}=await start({tools:true,channels:['loopback']})
  await runs.tick({})
  const original=plugins.push
  plugins.push=(...args)=>{original(...args);throw Error('lost response')}
  const now=Date.now()
  notices.tick(now)
  plugins.push=original
  notices.tick(now+12000)
  assert.equal(pushed.length,2)
  assert.equal(pushed[0].dispatch,pushed[1].dispatch)
  assert.equal(tasks.pushPolicy(pushed[0].dispatch),'send')
  await runs.command('approve',id,{ticket:runs.show(id).tool.ticket})
  assert.equal(tasks.pushPolicy(pushed[0].dispatch),'cancel')
  notices.tick(now+15000)
  assert.equal(pushed.length,3)
  assert.notEqual(pushed[2].dispatch,pushed[0].dispatch)
  assert.match(pushed[2].body,/核对工具回执/)
  notices.mute(id)
  assert.equal(tasks.pushPolicy(pushed[2].dispatch),'cancel')
})

test('an opted-in goal stops after three tools and shares no unapproved receipt',async t=>{
  let index=0
  const {start,runs,calls,invoked}=setup(t,p=>{
    const tool={name:'search',input:'topic '+index}
    if(p.startsWith('【规划】'))return plan({tool})
    if(p.startsWith('【推进】'))return JSON.stringify({tool})
    return defaultAnswer(p)
  })
  const {id}=await start({tools:true,continuous:true,limit:10})
  for(index=1;index<=3;index++){
    await runs.tick({})
    const before=runs.show(id)
    assert.equal(before.state,'approval')
    await runs.command('approve',id,{ticket:before.tool.ticket})
    assert.equal(calls.length,index)
    runs.command('share',id,{ticket:runs.show(id).tool.ticket})
  }
  await runs.tick({})
  assert.equal(invoked.length,3)
  assert.equal(runs.show(id).toolHistory.length,2)
  assert.equal(runs.show(id).state,'completed')
  assert.equal(calls.filter(c=>c.prompt.startsWith('【推进】')).length,2)
})

test('a held notification cannot delay a later channel notification',async t=>{
  const {db}=setup(t)
  db.exec('CREATE TABLE mail(seq INTEGER PRIMARY KEY,binding TEXT,state TEXT,dispatch TEXT,body TEXT,payload TEXT,run TEXT,route TEXT,part INTEGER,receipt TEXT)')
  for(const dispatch of ['goal-hold','goal-send'])db.prepare("INSERT INTO mail VALUES(NULL,'b','reply',?,?,'{}',?,NULL,0,NULL)").run(dispatch,dispatch,dispatch)
  const deliveries=[]
  const worker={binding:{id:'b',channel:'loopback'},request:async(_,p)=>{deliveries.push(p.message.text);return 'sent-id'}}
  const host={db,tasks:{pushPolicy:key=>key==='goal-hold'?'hold':'send'},workers:new Map([['loopback',worker]]),vault:{open:()=>({})}}
  await Plugins.prototype.pump.call(host,{call:async()=>({authorized:true})},worker)
  assert.deepEqual(deliveries,['goal-send'])
  assert.deepEqual(db.prepare('SELECT state FROM mail ORDER BY seq').all().map(m=>m.state),['reply','sent'])
})

test('declining extra permissions prevents unrequested roles, notifications or restart',async t=>{
  const {runs,notices,pushed,calls,preview}=setup(t,()=>plan({roles}))
  await assert.rejects(runs.goal({input:'test',channels:['telegram']}),/预览/)
  await assert.rejects(runs.goal({input:'test',continuous:true}),/预览/)
  await assert.rejects(preview({channels:['telegram','telegram']}))
  await assert.rejects(preview({channels:['not-a-channel']}))
  const {id}=await runs.goal({input:'test'})
  await runs.tick({})
  notices.tick()
  assert.equal(runs.show(id).state,'interrupted')
  assert.equal(calls.length,1)
  assert.deepEqual(pushed,[])
})

test('real local loopback delivers a single status, denies remote changes and does not leak goal or role content',async t=>{
  const {run,home,init,calls}=await sandbox(t,(_,p)=>({role:'assistant',content:p.includes('【规划】')?plan({roles}):
    p.includes('【复核】')?pass.replace('已完成','私有分工结果'):'私有分工结果'}))
  await run([...init,'--auth','none'])
  await run(['start'])
  const channel=(action,options)=>request(home,'plugin',{action,id:'loopback',options})
  await channel('install')
  await channel('configure',{groups:['room']})
  await channel('enable')
  await channel('probe')
  const preview=()=>run(['studio','preview'],{input:JSON.stringify({input:'本机私有目标',teamwork:true,channels:['loopback']})})
  await channel('inject',{text:'ping',messageId:'14',group:true,conversationId:'room'})
  await assert.rejects(preview())
  await channel('inject',{text:'ping',messageId:'15'})
  const review=await preview()
  const {id}=await run(['studio','submit',review.ticket])
  const sent=async()=> (await channel('queue')).messages.filter(m=>m.reply?.includes(id.slice(0,8))&&m.state==='sent')
  for(let i=0;i<120&&!(await sent()).length;i++)await wait(150)
  const [delivery]=await sent()
  assert.match(delivery.reply,/完成复核/)
  assert.doesNotMatch(delivery.reply,/私有|联调|角色|ticket|分工/)
  assert.equal((await run(['studio','show',id])).routes[0].state,'sent')
  assert.equal(permitted('owner',operation('studio',{action:'mute'})),false)
  await assert.rejects(request(home,'studio',{action:'mute',id,remote:true}))
  await run(['stop'])
  await run(['start'])
  await channel('probe')
  await wait(1800)
  assert.equal((await sent()).length,1)
  assert.equal(calls.length,7)
  await run(['studio','mute',id])
  assert.equal((await run(['studio','show',id])).routes[0].state,'muted')
})
