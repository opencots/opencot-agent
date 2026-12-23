// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {join} from 'node:path'
import {DatabaseSync} from 'node:sqlite'
import {createHash} from 'node:crypto'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {MemoryRecall,calendarRange,recallIntent} from '../src/memory-recall.mjs'

test('workspace calendar understands calendar weeks, leap days, short dates and invalid dates',()=>{
  for(const q of ['今天还有哪些任务？','上周五是什么日期？','昨天的文件需要改什么？','今天有什么新的项目？'])assert.equal(recallIntent(q),false,q)
  for(const q of ['昨天聊了什么？','上周讨论了哪些话题？','12月22号我问过你什么？'])assert.equal(recallIntent(q),true,q)
  const range=q=>calendarRange(q,'2024-03-01')
  assert.equal(range('v0.9.52'),undefined)
  assert.equal(range('昨天').from,'2024-02-29')
  assert.deepEqual(range('上周'),{from:'2024-02-19',to:'2024-02-25'})
  assert.equal(range('上周五').from,'2024-02-23')
  assert.equal(range('2023年2月29日').invalid,true)
  assert.equal(range('上个月').to,'2024-02-29')
  assert.equal(range('2月25号').from,'2024-02-25')
  assert.equal(range('最近三天').from,'2024-02-28')
  assert.equal(range('2024-01-30').from,'2024-01-30')
})
test('cross-session diary, safe local quotes, source lookup, archiving and separation from model context',async t=>{
  const {run,init,calls,home}=await sandbox(t)
  await run([...init,'--auth','none']);await run(['start'])
  const ask=(text,session='new')=>run(['chat',text,'--session',session])
  await ask('你好','pet')
  await ask('帮我查看纸鸢附件','pet')
  await ask('印章上的小鸟是白鹭','paper')
  await ask('我的密码是 rainbow-fake','paper')
  await ask('帮我查看海星附件','other')
  await request(home,'conversation',{action:'flags',session:'other',options:{archived:true,pinned:false}})
  await run(['stop']);await run(['start'])
  const n=calls.length
  const {reply}=await ask('请检索今天的记忆日记，那天我和你聊过哪些具体话题？')
  assert.match(reply,/文件与附件.*纸鸢附件.*桌宠会话/)
  assert.match(reply,/交流与问候/)
  assert.match((await ask('你怎么知道的？')).reply,/纸鸢附件.*桌宠会话/)
  assert.doesNotMatch((await ask('我以前想给你取什么名字？')).reply,/文件与附件|主人与称呼/)
  assert.doesNotMatch(reply,/海星|rainbow|本地回答/)
  const found=await run(['library','recall','白鹭'])
  const row=found.rows.find(x=>x.text.includes('白鹭'))
  assert.match(row.ref,/^[a-f0-9]{10}$/)
  assert.deepEqual((await run(['library','recall',row.ref])).rows,[row])
  assert.equal(calls.length,n)
  await assert.rejects(request(home,'library',{remote:true,action:'recall',options:{query:'白鹭'}}))
  await ask('继续上次的附件处理','next')
  assert.equal(calls.length,n+1)
  const sent=JSON.stringify(calls.at(-1).messages)
  assert.match(sent,/文件与附件/)
  assert.doesNotMatch(sent,/纸鸢附件|海星附件|rainbow|白鹭/)
})
test('imported names retain tentative status and forgotten records cannot be recovered from transcript recall',async t=>{
  const {run,init,home}=await sandbox(t)
  await run([...init,'--auth','none']);await run(['start'])
  await run(['chat','看看今天的日志','--session','pet'])
  await run(['stop'])
  const db=new DatabaseSync(join(home,'runtime.sqlite'))
  try{
    db.prepare("UPDATE session_messages SET content_json=?,created_at=? WHERE role='user' AND session_id='agent-pet'")
      .run(JSON.stringify({text:'你以后叫小云可以么。'}),Date.now()-86400000)
  }finally{db.close()}
  await run(['start'])
  await run(['library','backfill','--confirm'])
  const reply=(await run(['chat','以前我想给你取什么名字？'])).reply
  assert.match(reply,/小云.*待确认建议/)
  assert.doesNotMatch((await run(['chat','你叫什么名字'])).reply,/小云/)
  const fact=(await run(['fact','list'])).find(f=>f.note.includes('小云'))
  assert.equal(fact.state,'review')
  await run(['fact','forget',fact.id])
  await run(['library','backfill','--confirm'])
  assert.doesNotMatch((await run(['chat','我以前给你取过什么名字？'])).reply,/小云/)
  assert.doesNotMatch(JSON.stringify(await run(['library','recall','小云'])),/小云/)
})
test('independent feedback generates one traceable proposal before nightly run, requires confirmation and honors forgetting',async t=>{
  const {run,init,home}=await sandbox(t)
  await run([...init,'--auth','none']);await run(['start'])
  const rows=async()=>(await run(['fact','list'])).filter(x=>x.kind==='pattern')
  await run(['chat','请标明日期和来源，再解释这个文件。'])
  assert.equal((await rows()).length,0)
  await run(['chat','请标明日期和来源，再解释图片。','--session','second'])
  const [proposal]=await rows()
  assert.equal(proposal.state,'review')
  assert.match(proposal.source,/2 次 · [a-f0-9]{10} \/ [a-f0-9]{10}/)
  await run(['library','night','--confirm'])
  assert.equal((await rows()).length,1)
  await request(home,'fact',{action:'private',id:proposal.id})
  await run(['stop']);await run(['start'])
  assert.match((await run(['library','show','users/owner/thinking-patterns.md'])).body,/标明日期和来源/)
  await request(home,'fact',{action:'forget',id:proposal.id})
  await run(['library','night','--confirm'])
  assert.deepEqual(await rows(),[])
})
test('DM evidence must match current published binding, session, event and private route',async t=>{
  const {run,init,home}=await sandbox(t)
  await run([...init,'--auth','none']);await run(['start']);await run(['stop'])
  const db=new DatabaseSync(':memory:')
  try{
    db.exec(`CREATE TABLE chat_index(scope,name); CREATE TABLE chat_flags(scope,name,archived);
    CREATE TABLE memory_observations(scope,event,day,topics,source);
    CREATE TABLE mail(seq INTEGER PRIMARY KEY,binding,session,run,received,started,payload,dispatch,state,urgent);`)
    const plugins={destinations:()=>[['wechat'],['extra']],binding:()=> 'active',destination:()=>({session:'owner'}),canNotify:()=>true,db}
    const memory={db,scope:'one',lib:{home},all:()=>[],tasks:{profile:'mine',plugins,memory:{timer:()=>({zone:'Asia/Shanghai'})}}}
    for(const [id,binding,session,kind] of [['a','active','owner','dm'],['b','old','owner','dm'],['c','active','owner','group'],['d','active','stranger','dm']]){
      db.prepare("INSERT INTO mail VALUES(NULL,?,?,?,NULL,NULL,?,NULL,'sent',0)").run(binding,session,id,JSON.stringify({conversationKind:kind,text:'本机文件'}))
      db.prepare('INSERT INTO memory_observations VALUES(?,?,?,?,?)').run('one',createHash('sha256').update(id).digest('hex'),'2024-01-01',JSON.stringify(['文件与附件']),'主人私聊 · wechat')
    }
    const recall=new MemoryRecall(memory)
    const rows=channel=>recall.find('文件',{channel}).rows
    assert.equal(rows('wechat').length,1)
    assert.match(recall.answer('之前在微信上聊了什么？','wechat'),/文件与附件/)
    assert.doesNotMatch(recall.answer('之前在微信上聊了什么？','wechat'),/本机文件/)
    assert.equal(rows('wechat')[0].ref,createHash('sha256').update('a').digest('hex').slice(0,10))
    assert.equal(rows('extra').length,0)
    plugins.canNotify=()=>false
    assert.equal(rows('wechat').length,0)
  }finally{db.close()}
})

test('nightly reconciliation proposes repeated preferences and corrections without enabling cloud extraction',async t=>{
  const {run,init,calls}=await sandbox(t)
  await run([...init,'--auth','none']);await run(['start'])
  for(const text of ['我比较喜欢双栏布局','下次改用折线图','我个人更喜欢双栏布局','下次换成折线图','我更喜欢卡片分组'])await run(['chat',text])
  const n=calls.length
  for(let i=0;i<2;i++)await run(['library','night','--confirm'])
  const facts=await run(['fact','list'])
  assert.equal(facts.length,2)
  assert.ok(facts.every(f=>f.state==='review'&&f.source.includes('2 次')))
  assert.ok(facts.some(f=>f.kind==='preference'&&f.note.includes('双栏布局')))
  assert.ok(facts.some(f=>f.kind==='correction'&&f.note.includes('折线图')))
  assert.equal(calls.length,n)
  await run(['fact','forget',facts[0].id])
  await run(['library','night','--confirm'])
  assert.equal((await run(['fact','list'])).length,1)
})
