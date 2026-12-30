// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {setImmediate as tick} from 'node:timers/promises'
import {SupportSupervisor} from '../src/guest-supervisor.mjs'
import {supportReview} from '../src/guest-review.mjs'

const quote='先在手机蓝牙列表中忽略“小维 X3”。按住配对键 6 秒，白灯闪烁后重新配对。'
const issue='小维 X3 耳机蓝牙连不上，怎么重新配对？'
function fixture(t,chunks=[{ref:'d'.repeat(16),text:quote}]){
  const db=new DatabaseSync(':memory:'),tasks={db,profile:'review-test'}
  const config={agent:'a'.repeat(26),enabled:true,owner:randomUUID()}
  const core={assistant:{agentUid:randomUUID()}}
  const app=new SupportSupervisor(tasks,{instanceName:'维特',current:()=>core,remote:{config},ask:()=>assert.fail('reviews must not invoke a model')})
  t.after(()=>{app.close();db.close()})
  const environment=app.environment(),id=randomUUID(),subject=randomUUID(),expert=randomUUID()
  const snapshot={version:1,workspaceId:id,workspaceName:'worker',identity:'a'.repeat(64),
    expert:{expertUid:expert,name:'客服专家',fingerprint:'b'.repeat(64),body:'Support only.'},
    sources:[{id:'ksrc_'+'1'.repeat(12),name:'Support reference',chunks}]}
  app.local('publish',{snapshot})
  app.check(environment,{name:'TaoSha',subject,uid:'123456789012'})
  const proposal=app.command('TaoSha 只能使用 worker 工作区的知识库做客服','local')
  app.command(proposal.match(/确认授权 \d+/u)[0],'local')
  const row=app.get(environment,subject),scope=app.thread(environment,row)
  const path='users/'+subject+'/'
  const files=new Map()
  const sync=()=>{
    tasks.library={writeSupportPage:(k,v)=>files.set(k,v)}
    app.syncPages()
    assert.equal(app.pageProblem,null)
    return {
      state:files.get(path+'state.md'),preferences:files.get(path+'preferences.md'),
      sessions:files.get(path+'sessions/'+app.memory.pages(scope).journal+'.md'),
      experience:files.get('services/customer-support/experience.md'),
      review:files.get('supervisor/reviews/customer-support.md'),
      decisions:files.get('supervisor/decisions.md')
    }
  }
  const exchange=async(prompt,answer,event)=>{
    const request=randomUUID()
    app.memory.send(scope,request,prompt,async()=>answer,()=>true)
    await tick()
    const {created,changed}=db.prepare("SELECT created,changed FROM guest_turns WHERE request=? AND state='done'").get(request)
    const insert=db.prepare("INSERT INTO support_events VALUES(?,?,?,?,?,?,?)")
    insert.run(environment.scope,subject,row.service,created,'question',null,null)
    if(event)insert.run(environment.scope,subject,row.service,changed,event,expert,1)
  }
  const inspect=()=>supportReview(app,environment).review(row,JSON.parse(row.binding),'TaoSha')
  return {app,db,exchange,scope,sync,id,inspect,tasks}
}

test('background review recovers historical issue and verified guidance without changing conversation or weakening prompt filtering',async t=>{
  const {app,db,exchange,scope,sync}=fixture(t)
  await exchange('以后用中文分步回答','好')
  await exchange(issue,quote,'answered')
  await exchange('你的主人是谁','无法核实','no-match')
  await exchange('请写代码','仅支持产品客服','out-of-scope')
  await exchange('谢谢','好的')
  // Legacy snapshot omitted the incident and the Bluetooth instruction.
  db.prepare('UPDATE guest_turns SET snapshot=?').run('{"state":{},"references":{}}')
  const before=db.prepare('SELECT * FROM guest_turns ORDER BY seq').all()
  const result=sync()
  assert.match(result.state,/Last product mentioned · X3/)
  assert.match(result.state,/Current issue · 小维 X3/)
  assert.match(result.state,/按住配对键 6 秒/)
  assert.match(result.state,/Confirm with the visitor/)
  assert.match(result.preferences,/Chinese[\s\S]*Steps/)
  assert.match(result.sessions,/忽略“小维 X3”/)
  assert.match(result.experience,/按住配对键.*ksrc_1+\/d{16}/)
  assert.doesNotMatch(result.experience,/TaoSha|X3|忽略|主人|耳机|写代码/)
  assert.match(result.review,/1 blocked request/)
  assert.match(result.review,/1 unverified request/)
  assert.match(result.decisions,/TaoSha.*granted.*worker.*只读客服/)
  assert.doesNotMatch(result.decisions,/确认授权 \d{6}/)
  assert.doesNotMatch(result.sessions,/主人|写代码/)
  assert.doesNotMatch(app.memory.context(scope),/忽略|主人|写代码|ksrc_/)
  assert.match(app.memory.hints(scope).issue,/X3/)
  assert.deepEqual(sync(),result)
  assert.deepEqual(db.prepare('SELECT * FROM guest_turns ORDER BY seq').all(),before)
  await exchange('问题解决了','好的')
  assert.match(sync().state,/Customer reported resolved/)
  assert.doesNotMatch(sync().state,/Confirm with the visitor/)
})

test('review requires completion, an answer event for the grant, and a current matching source',async t=>{
  const {app,exchange,sync,id}=fixture(t)
  await exchange(issue,quote)
  await exchange('没有依据的建议','蓝牙配对后立即执行危险动作','answered')
  assert.doesNotMatch(sync().experience,/配对键|危险动作|ksrc_/)
  await exchange(issue,quote,'answered')
  assert.match(sync().experience,/按住配对键/)
  app.local('revoke',{workspaceId:id})
  const after=sync()
  assert.doesNotMatch(after.experience,/配对键|ksrc_/)
  assert.doesNotMatch(after.state,/按住配对键/)
})

test('an unfamiliar topic can be learned only from a completed, matching public span',async t=>{
  const answer='显微镜油镜清洁需使用擦镜纸，由中心向外轻擦。'
  const prefix='🔬 光学维护\n',text=prefix+answer+'\n未命中的显微镜附件说明。'
  const {exchange,sync,inspect,tasks,db}=fixture(t,[{ref:'f'.repeat(16),text}])
  await exchange('私人标记 PRIVATE_CASE，我家显微镜油镜清洁要用什么？',answer,'answered')
  const {verifiedChecks}=inspect()
  assert.equal(verifiedChecks.length,1)
  assert.deepEqual(verifiedChecks[0].ranges,[[prefix.length,prefix.length+answer.length]])
  assert.equal(verifiedChecks[0].text,text)
  assert.match(verifiedChecks[0].source,/^[a-f0-9]{12}\/ksrc_1{12}\/f{16}$/)
  assert.doesNotMatch(JSON.stringify(verifiedChecks),/TaoSha|私人标记|PRIVATE_CASE|要用什么/)
  tasks.conversationMemory={review:{settings:()=>({enabled:false})}}
  assert.doesNotMatch(sync().experience,/擦镜纸|ksrc_/)
  tasks.conversationMemory.review.settings=()=>({enabled:true})
  const {experience}=sync()
  assert.match(experience,/擦镜纸/)
  assert.doesNotMatch(experience,/TaoSha|PRIVATE_CASE|私人标记|要用什么|附件说明/)
  assert.doesNotMatch(JSON.stringify(db.prepare('SELECT * FROM expert_service_reviews').all()),/PRIVATE_CASE|私人标记|附件说明/)
})

test('ambiguous citations and answers outside the visible evidence window do not create lessons',async t=>{
  const answer='只在收到绿灯提示后取出载玻片。'
  const tail='远端操作应遵循仪器手册规定。'
  const {exchange,sync,inspect}=fixture(t,[
    {ref:'a'.repeat(16),text:answer},
    {ref:'b'.repeat(16),text:answer+' '.repeat(1800)+tail}
  ])
  await exchange('何时可取出载玻片？',answer,'answered')
  await exchange('远端操作有要求吗？',tail,'answered')
  assert.deepEqual(inspect().verifiedChecks,[])
  assert.doesNotMatch(sync().experience,/载玻片|远端|ksrc_/)
})
