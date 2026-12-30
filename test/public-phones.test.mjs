// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createHmac,randomUUID} from 'node:crypto'
import {mkdtemp,readFile,rmdir,unlink,writeFile} from 'node:fs/promises'
import {join} from 'node:path'
import {tmpdir} from 'node:os'
import {PublicPhones} from '../src/public-phones.mjs'
import {PhoneReminders} from '../src/phone-reminders.mjs'
import {decisionLog,retireDecisions} from '../src/board-notices.mjs'
import {phoneProjectCommand,phoneProjectView} from '../src/phone-projects.mjs'
import {ownerAttention} from '../src/owner-attention.mjs'
import {openPeerBridge} from '../src/remote-peer.mjs'
import {PhoneComputer} from '../src/phone-computer.mjs'
import {request} from '../src/ipc.mjs'
import {sandbox} from './fixture.mjs'

const cfg={agent:'a'.repeat(26),owner:'fixture-only-'+randomUUID(),secret:'1'.repeat(64),enabled:true}
const key='2'.repeat(64),otherKey='3'.repeat(64),device='a'.repeat(16)
function ticket(overrides={},config=cfg){
  const grant={kind:'peer',agent:config.agent,owner:config.owner,device,id:randomUUID().replaceAll('-',''),
    offer:'c'.repeat(64),until:Math.floor(Date.now()/1000)+120,...overrides}
  const body=Buffer.from(JSON.stringify(grant)).toString('base64url')
  return body+'.'+createHmac('sha256',config.secret).update(body).digest('hex')
}
async function setup(t){
  const home=await mkdtemp(join(tmpdir(),'oc-phone-'))
  const dropped=[]
  const remote={config:{...cfg},peer:{disconnect:id=>dropped.push(id)},view:()=>({url:'https://agent.dev.opencot.ai/'+cfg.agent})}
  const phones=new PublicPhones(home,remote)
  t.after(async()=>{phones.close();await unlink(join(home,'public-phones.sqlite'));await rmdir(home)})
  return {home,phones,dropped,remote}
}
function approve(phones,secret){
  const {code}=phones.pair(ticket(),secret)
  const pending=phones.view().find(r=>r.code===code)
  assert.ok(pending&&code)
  phones.manage('approve',pending)
  return pending
}
test('project progress requires one device and one round, strips private data and retires queued grants',async t=>{
  const {phones,dropped}=await setup(t)
  const a=approve(phones,key),b=approve(phones,otherKey),proof=ticket()
  phones.pair(proof,key)
  const grant=phones.authorize(proof,device,'conversation')
  const db=phones.store
  db.exec('CREATE TABLE project_boards(profile,scope,session,body,updated)')
  const board={round:randomUUID(),team:{name:'private-team'},external:['private-terminal'],
    cards:[{id:'private-id',state:'queued',source:'private-code',title:'private-title'},
      {id:'private-id2',state:'queued',after:['private-id']},{id:'private-id3',state:'accepted'}],
    worktrees:[{state:'conflict',file:'private-file'}]}
  db.prepare('INSERT INTO project_boards VALUES(?,?,?,?,?)').run('profile','private-root','chat',JSON.stringify(board),123)
  let archived=false,visible=true,scope='private-root',owner=cfg.owner
  const wb={db,profile:'profile',instance:randomUUID(),getOwnerAccount:()=>owner,
    board:{context:()=>({scope}),row:id=>db.prepare('SELECT * FROM project_boards WHERE scope=?').get(id)},
    inbox:{metadata:()=>({archived,title:'private-session'}),visible:()=>visible}}
  const current=()=>phoneProjectCommand(phones,wb,{},'projects',a).projects
  const share=(p,enabled)=>phoneProjectCommand(phones,wb,{},'project',{...a,...p,enabled,contractVersion:1})
  assert.throws(()=>phoneProjectCommand(phones,wb,{},'project',{...a,enabled:true}),/版本/)
  const view=(device=a.id,list=[{name:'chat'}])=>phoneProjectView(phones,wb,{},device,list)?.items
  const [initial]=current()
  assert.equal(initial.enabled,false)
  assert.deepEqual(view(),[])
  assert.throws(()=>share({...initial,epoch:a.epoch+1},true))
  share(initial,true)
  assert.throws(()=>share(initial,true))
  const [row]=view()
  assert.deepEqual(Object.keys(row).sort(),['conflicts','counts','pending','reference','session','state','updated'])
  assert.deepEqual([row.state,row.counts.queued,row.counts.accepted,row.counts.blocked,row.conflicts],['check',1,1,1,1])
  assert.match(row.reference,/^[a-f0-9]{32}$/)
  assert.doesNotMatch(JSON.stringify(row),/private/)
  assert.deepEqual(view(b.id),[])
  assert.deepEqual(view(a.id,[]),[])
  assert.deepEqual(view(a.id,[{name:'chat',shortcut:true}]),[])
  visible=false;assert.deepEqual(view(),[])
  visible=true;archived=true;assert.deepEqual(view(),[])
  archived=false;scope='different';assert.deepEqual(view(),[])
  scope='private-root';owner='other';assert.equal(view(),undefined)
  owner=cfg.owner
  const lead={id:'private-lead',goal:'private-goal',state:'planning'}
  const showLead=state=>{
    lead.state=state
    const cards=state==='planning'?[]:board.cards.map(c=>({...c,leadId:lead.id,state:'review'}))
    db.prepare('UPDATE project_boards SET body=?').run(JSON.stringify({...board,lead,cards,worktrees:[]}))
    return view()[0]
  }
  assert.equal(showLead('planning').state,'running')
  assert.equal(current()[0].enabled,true)
  assert.equal(showLead('reviewing').counts.review,0)
  assert.equal(showLead('reporting').state,'running')
  assert.equal(showLead('approval').counts.review,1)
  assert.equal(showLead('failed').state,'check')
  assert.equal(showLead('accepted').state,'closed')
  assert.doesNotMatch(JSON.stringify(showLead('accepted')),/private/)
  board.round=randomUUID()
  db.prepare('UPDATE project_boards SET body=?').run(JSON.stringify(board))
  assert.deepEqual(view(),[])
  share(current().find(p=>p.enabled),false)
  assert.equal(dropped.length,1)
  assert.throws(grant.verify)
  share(current()[0],true)
  assert.notEqual(view()[0].reference,row.reference)
  phones.manage('revoke',a)
  assert.equal(view(),undefined)
  assert.equal(db.prepare('SELECT count(*) AS n FROM phone_projects').get().n,0)
})
test('device enrollment binds owner, instance, secret and exchange, survives restart and retires only the revoked device',async t=>{
  const {phones,dropped,remote,home}=await setup(t)
  const pending=ticket()
  assert.deepEqual(phones.pair(ticket({owner:'other'}),key),{state:'denied'})
  assert.deepEqual(phones.pair(ticket({kind:'browser'}),key),{state:'denied'})
  assert.deepEqual(phones.pair(ticket({until:1}),key),{state:'denied'})
  assert.equal(phones.pair(pending,key).state,'pending')
  const [row]=phones.view()
  assert.throws(()=>phones.manage('approve',{...row,code:'BAD'}))
  assert.throws(()=>phones.manage('approve',row,row.created+600000))
  phones.manage('approve',row)
  assert.throws(()=>phones.authorize(pending,device,'conversation'))
  assert.equal(phones.pair(pending,key).state,'denied')
  const a=ticket(),b=ticket()
  assert.equal(phones.pair(a,key).state,'approved')
  // Even an identical user-controlled browser tag cannot claim A's device.
  const other=approve(phones,otherKey)
  assert.equal(phones.pair(b,otherKey).state,'approved')
  const first=phones.authorize(a,device,'chat'),second=phones.authorize(b,device,'conversation')
  assert.equal(first.device,row.id)
  assert.equal(second.device,other.id)
  assert.notEqual(first.device,second.device)
  assert.throws(()=>phones.authorize(a,'0'.repeat(16),'chat'))
  assert.throws(()=>phones.authorize(a,device,'public-remote'))
  assert.throws(()=>phones.manage('revoke',{...row,epoch:other.epoch}))
  assert.doesNotMatch(JSON.stringify(phones.view()),/verifier|secret|22222222222222222222/)
  phones.manage('revoke',row)
  assert.throws(first.verify)
  second.verify()
  assert.equal(dropped.length,1)
  assert.equal(phones.pair(ticket(),key).state,'revoked')
  phones.close()
  assert.throws(second.verify)
  assert.equal(phones.pair(ticket(),otherKey).state,'approved')
  assert.equal(phones.pair(ticket(),key).state,'revoked')
  assert.equal((await readFile(join(home,'public-phones.sqlite'))).includes(key),false)
  remote.config={...cfg,agent:'b'.repeat(25)+'a'}
  assert.deepEqual(phones.view(),[])
  assert.equal(phones.pair(ticket({},remote.config),key).state,'pending')
})

test('private reminder rechecks owner binding, quiet hours, device and current attention on dispatch, with restart deduplication',async t=>{
  const {phones,remote}=await setup(t)
  const a=approve(phones,key),sent=[]
  const wb={getOwnerAccount:()=>cfg.owner,published:()=>[]}
  const p={channel:'fixture',mode:'notice',binding:'b1',dm:'owner'}
  const desk={scope:'isolated',profile:()=>p,tasks:{workbench:wb},matches:()=>true,
    dest:()=>({push:(id,body)=>{sent.push({id,body});return true}})}
  const items=[{session:'private-project-identifier',kind:'change',state:'pending',revision:'private-revision'}]
  const service=()=>new PhoneReminders(phones,desk,()=>({sessionRecovery:true}),()=>({items}))
  const reminders=service()
  const noon=new Date();noon.setHours(12,0,0,0)
  const now=+noon
  reminders.configure({enabled:true,quiet:'22:00-08:00'})
  reminders.tick(now-9*3600000)
  assert.equal(sent.length,0)
  reminders.tick(now)
  const [{id,body}]=sent
  assert.equal(body,'OpenCoT 有待处理事项，请打开手机入口重新核对。\n'+remote.view().url)
  assert.equal(reminders.policy(id,now),'send')
  assert.equal(reminders.policy(id,now+11*3600000),'hold')
  phones.close()
  const restarted=service()
  restarted.tick(now+20000)
  assert.equal(sent.length,1)
  p.binding='b2'
  assert.equal(restarted.policy(id,now),'cancel')
  p.binding='b1'
  items[0].state='failed'
  assert.equal(restarted.policy(id,now),'cancel')
  restarted.tick(now+40000)
  assert.equal(sent.length,2)
  phones.manage('revoke',a)
  assert.equal(restarted.policy(sent[1].id,now+45000),'cancel')
  restarted.configure({enabled:false})
  assert.equal(restarted.view().enabled,false)
})

test('team hints require explicit permission, group new items only, and retire with the actual task or authority',async t=>{
  const {phones,remote}=await setup(t)
  const device=approve(phones,key),sent=[],session='private-session'
  const review={session,state:'review',token:'private-card',revision:'private-review',label:'private-title'}
  const question={...review,state:'clarification',token:'private-question'}
  const failed={...review,state:'failed',token:'private-failure'}
  const terminal={...review,state:'waiting',token:'private-terminal'}
  const p={channel:'fixture',mode:'notice',binding:'b1',dm:'owner'}
  const core={sessionRecovery:true}
  let owner=cfg.owner,active=[review,question,terminal],visible=true,archived=false,bound=true
  const wb={instance:randomUUID(),profile:'test',getOwnerAccount:()=>owner,published:()=>[{name:session}],
    inbox:{visible:()=>visible,metadata:()=>({archived})},board:{attention:()=>active}}
  const desk={scope:'test',profile:()=>p,tasks:{workbench:wb},matches:()=>bound,
    dest:()=>({push:(id,body)=>{sent.push({id,body});return true}}),delivery:()=> 'sent'}
  const service=()=>new PhoneReminders(phones,desk,()=>core,()=>({items:[]}))
  const start=new Date().setHours(12,0,0,0),quiet='22:00-08:00'
  const first=service()
  first.tick(start-10*3600000)
  assert.equal(sent.length,0)
  first.configure({enabled:true,quiet})
  first.tick(start-9*3600000)
  assert.equal(sent.length,0)
  first.tick(start)
  assert.equal(sent.length,1)
  const [{id,body}]=sent
  assert.match(id,/^phone-team-/)
  assert.equal(body,'OpenCoT 有团队待办，请回到电脑的「等我处理」核对。')
  assert.equal(first.view().teamDelivery,'sent')
  assert.equal(first.view().delivery,undefined)
  assert.equal(first.policy(id,start+11*3600000),'hold')
  assert.equal(first.policy(id,start+86400000),'cancel')
  const rows=phones.store.prepare('SELECT * FROM phone_team_notices').all()
  assert.equal(rows.length,2)
  assert.doesNotMatch(JSON.stringify([rows,sent,first.view()]),/private-|https?:/)
  phones.close()
  const r=service()
  r.configure({enabled:true,quiet:''})
  active=[terminal,question,review]
  r.tick(start+11000)
  active=[terminal,review]
  r.tick(start+22000)
  assert.equal(sent.length,1)
  assert.equal(r.policy(id,start+23000),'send')
  active=[terminal]
  r.tick(start+33000)
  assert.equal(sent.length,1)
  assert.equal(r.policy(id,start+34000),'cancel')
  active=[failed]
  r.tick(start+44000)
  active=[{...failed,revision:'private-new'}]
  r.tick(start+55000)
  assert.equal(sent.length,3)
  assert.equal(new Set(sent.map(x=>x.id)).size,3)
  assert.equal(r.policy(sent[1].id,start+56000),'cancel')
  const check=()=>r.policy(sent[2].id,start+56000)
  assert.equal(check(),'send')
  for(const deny of [
    () => {owner='unrelated'},()=>{visible=false},()=>{archived=true},()=>{core.sessionRecovery=false},
    ()=>{p.binding='b2'},()=>{p.mode='none'},()=>{bound=false},()=>{remote.peer=undefined}
  ]){
    const peer=remote.peer
    deny()
    assert.equal(check(),'cancel')
    owner=cfg.owner;visible=true;archived=false;core.sessionRecovery=true
    p.binding='b1';p.mode='notice';bound=true;remote.peer=peer
    assert.equal(check(),'send')
  }
  phones.manage('revoke',device)
  assert.equal(check(),'cancel')
  r.configure({enabled:false})
  assert.equal(r.view().teamDelivery,undefined)
  assert.equal(phones.store.prepare('SELECT COUNT(*) AS n FROM phone_team_notices').get().n,0)
})

test('an unqueued phone hint survives a long outage and cannot starve another Lead report',async t=>{
  const {phones}=await setup(t)
  approve(phones,key)
  const reports=[],attempts=[],queued=[]
  const session='project',core={sessionRecovery:true},start=Date.now()
  const wb={instance:randomUUID(),profile:'test',getOwnerAccount:()=>cfg.owner,published:()=>[{name:session}],
    inbox:{visible:()=>true,metadata:()=>({})},board:{attention:()=>reports}}
  const desk={scope:'test',profile:()=>({channel:'test',mode:'notice',binding:'b',dm:'owner'}),tasks:{workbench:wb},
    matches:()=>true,dest:()=>({push:id=>{
      attempts.push(id)
      if(attempts.length<=2)return false
      queued.push(id)
      return true
    }})}
  const r=new PhoneReminders(phones,desk,()=>core,()=>({items:[]}))
  r.configure({enabled:true,quiet:''})
  reports.push({state:'review',token:'first',revision:'a',session})
  r.tick(start)
  const [original]=attempts
  reports.push({state:'review',token:'second',revision:'b',session})
  r.tick(start+11000)
  assert.equal(queued.length,1)
  assert.notEqual(queued[0],original)
  const late=start+86400000+12000
  assert.equal(r.policy(original,late),'cancel')
  r.tick(late)
  assert.equal(queued[1],original)
  assert.equal(r.policy(original,late),'send')
  r.tick(late+11000)
  assert.equal(queued.length,2)
  reports.length=0
  assert.equal(r.policy(original,late+12000),'cancel')
})

test('team decision versions survive retries, rerouting, revocation and restart without claiming a device receipt',async t=>{
  const {phones}=await setup(t)
  const device=approve(phones,key),core={sessionRecovery:true},start=Date.now()
  const sent=[],scope='private-workspace',round='private-round'
  const item={scope,round,session:'source',state:'confirmation',token:'private-card',revision:'v1',updated:start}
  let active=[item],response,online=false
  const wb={db:phones.store,instance:randomUUID(),profile:'test',getOwnerAccount:()=>cfg.owner,
    published:()=>[{name:'source'},{name:'other'}],inbox:{visible:()=>true,metadata:()=>({})},board:{attention:()=>active}}
  const desk={scope:'test',profile:()=>({channel:'test',mode:'notice',binding:'b',dm:'owner'}),tasks:{workbench:wb},
    matches:()=>true,dest:()=>({push:id=>{sent.push(id);return online}}),delivery:()=>response}
  const service=()=>new PhoneReminders(phones,desk,()=>core,()=>({items:[]}))
  const r=service()
  const log=()=>decisionLog(wb.db,scope,round)
  r.configure({enabled:true,quiet:''})
  r.tick(start)
  assert.equal(log()[0].channel,'retry')
  assert.equal(log()[0].next,start+10000)
  const next=service()
  next.tick(start+5)
  assert.equal(sent.length,1)
  next.tick(start+11000)
  assert.equal(log()[0].next,start+31000)
  online=true
  active=[{...item,originSession:item.session,session:'other'}]
  next.tick(start+22000)
  assert.equal(sent.length,2)
  next.tick(start+33000)
  assert.equal(log()[0].channel,'queued')
  assert.equal(log()[0].attempts,3)
  assert.equal(new Set(sent).size,1)
  response='sent'
  next.tick(start+44000)
  assert.equal(log()[0].channel,'sent')
  assert.equal(log()[0].device,'unknown')
  for(const [i,state] of ['write','clarification','budget','interrupted','failed','failed','review'].entries()){
    const updated=start+55000+i*11000
    const version={...item,state,updated,revision:'rev-'+i}
    active=[version,version]
    next.tick(updated)
    assert.equal(log()[0].action,state)
    assert.equal(log()[0].device,'unknown')
    assert.equal(log().filter(v=>!v.closed).length,1)
  }
  assert.equal(log().length,8)
  assert.equal(new Set(sent).size,8)
  assert.doesNotMatch(JSON.stringify(log()),/private-|source|other|phone-team-/)
  const when=start+140000
  retireDecisions({db:wb.db},scope,{round,lead:{id:'lead',reportCard:item.token,state:'accepted',updated:when}})
  assert.equal(log()[0].outcome,'handled')
  assert.equal(next.policy(sent.at(-1),when),'cancel')
  service().tick(when)
  assert.equal(new Set(sent).size,8)
  phones.manage('revoke',device)
  active=[{...item,revision:'new'}]
  next.tick(when+11000)
  assert.equal(log().length,8)
})

test('on reconnect renew only explicitly cancelled envelopes for a current authorized action, never uncertain sends',async t=>{
  const {phones,remote}=await setup(t)
  approve(phones,key)
  const sent=[],status=new Map(),start=Date.now(),peer=remote.peer
  const scope='scope',round='round',session='project'
  const active=['first','second'].map(token=>({scope,round,session,state:'review',token,revision:'v1',updated:start}))
  const wb={db:phones.store,instance:'instance',profile:'profile',getOwnerAccount:()=>cfg.owner,
    published:()=>[{name:session}],inbox:{visible:()=>true,metadata:()=>({})},board:{attention:()=>active}}
  const desk={scope:'test',profile:()=>({channel:'test',mode:'notice',binding:'b',dm:'owner'}),tasks:{workbench:wb},
    matches:()=>true,dest:()=>({push:id=>{sent.push(id);return true}}),delivery:({dispatch})=>status.get(dispatch)}
  const r=new PhoneReminders(phones,desk,()=>({sessionRecovery:true}),()=>({items:[]}))
  r.configure({enabled:true,quiet:''})
  r.tick(start)
  status.set(sent[0],'cancelled')
  remote.peer=undefined
  r.tick(start+11000)
  assert.equal(sent.length,1)
  active.pop()
  remote.peer=peer
  r.tick(start+22000)
  assert.equal(sent.length,2)
  assert.equal(r.policy(sent[0],start+22001),'cancel')
  assert.equal(r.policy(sent[1],start+22001),'send')
  status.set(sent[1],'uncertain')
  r.tick(start+33000)
  r.tick(start+60000)
  assert.equal(sent.length,2)
  const log=decisionLog(wb.db,scope,round)
  assert.equal(log.filter(x=>x.channel==='uncertain'&&x.attempts===2).length,1)
  assert.equal(log.length,2)
})

test('different failed deliveries share the phone projection but retire the old dispatch without an empty poll',async t=>{
  const {phones}=await setup(t)
  approve(phones,key)
  const sent=[],deliveries=new Map(),core={sessionRecovery:true},db=phones.store
  db.exec(`CREATE TABLE project_changes(profile,session,ack,state,updated,id);
    CREATE TABLE project_review_delivery(profile,id,session,ack);
    CREATE TABLE project_reviews(profile,id,session,state)`)
  const wb={instance:randomUUID(),profile:'one',db,inbox:{visible:()=>true},scope:()=>undefined,
    tasks:{plugins:{projectChanges:{delivery:()=>null},projectReviews:{delivery:(_,name)=>deliveries.get(name)}}},
    getOwnerAccount:()=>cfg.owner,published:()=>[{name:'other'}]}
  let delivery='queued'
  const desk={profile:()=>({channel:'test',mode:'notice',binding:'test',dm:'owner'}),scope:'isolated',matches:()=>true,
    tasks:{workbench:wb},dest:()=>({push:id=>{sent.push(id);return true}}),delivery:()=>delivery}
  const remind=()=>new PhoneReminders(phones,desk,()=>core)
  const start=Date.now()
  const fail=(session,id,at)=>{
    db.prepare("INSERT INTO project_reviews VALUES('one',?,?,'failed')").run(id,session)
    db.prepare("INSERT INTO project_review_delivery VALUES('one',?,?,NULL)").run(id,session)
    deliveries.set(session,{token:id,state:'failed',updated:start+at})
    return ownerAttention(wb,core,[{name:'main'}]).items
  }
  const r=remind()
  r.configure({enabled:true})
  const a=fail('main','first-private',0)
  r.tick(start)
  assert.equal(r.view().delivery,'queued')
  db.exec('UPDATE project_review_delivery SET ack=1')
  const b=fail('main','second-private',2500)
  assert.deepEqual(a,b)
  assert.doesNotMatch(JSON.stringify(b),/private|token|revision/)
  assert.equal(r.policy(sent[0],start+3500),'cancel')
  r.tick(start+10100)
  assert.equal(sent.length,2)
  assert.notEqual(sent[0],sent[1])
  assert.equal(r.policy(sent[1],start+10101),'send')
  fail('other','third-private',3500)
  r.tick(start+20200)
  assert.equal(sent.length,3)
  db.exec("UPDATE project_review_delivery SET rowid=rowid+100 WHERE session='main'")
  remind().tick(start+30300)
  assert.equal(sent.length,3)
  delivery='sent'
  assert.equal(r.view().delivery,'sent')
  db.exec('UPDATE project_review_delivery SET ack=1')
  assert.equal(r.policy(sent[2],start+30301),'cancel')
})

test('managed HTTP bridge and isolated headless service gate list, history, controls, receipt and send on a live device',{timeout:90000},async t=>{
  const f=await sandbox(t)
  await f.run([...f.init,'--auth','none'])
  await writeFile(join(f.home,'public-remote.json'),JSON.stringify(cfg))
  await f.run(['start'])
  const remote=await openPeerBridge(f.home,cfg,{managed:true,identity:{command:async()=>({signedIn:true,accountId:cfg.owner})}})
  t.after(remote.close)
  const call=(proof,body)=>fetch(remote.url,{method:'POST',headers:{Authorization:'Bearer '+remote.token,
    'X-OpenCoT-Peer':proof},body:JSON.stringify(body)})
  const local=(action,options)=>request(f.home,'public-remote',{action,options})
  const pair=async(proof,key)=>(await call(proof,{action:'pair',key})).json()
  const grant=async key=>{
    const initial=ticket(),result=await pair(initial,key)
    assert.equal(result.state,'pending')
    const row=(await local('devices')).devices.find(r=>r.code===result.code)
    assert.equal((await call(initial,{action:'list'})).status,403)
    const {code,id,epoch}=row
    await local('approve',{code,id,epoch})
    assert.equal((await call(initial,{action:'list'})).status,403)
    const proof=ticket()
    assert.equal((await pair(proof,key)).state,'approved')
    return {id,epoch,proof}
  }
  const a=await grant(key),b=await grant(otherKey)
  assert.equal((await call(a.proof,{action:'list'})).status,200)
  assert.equal((await call(a.proof,{action:'history',session:'main'})).status,200)
  await assert.rejects(request(f.home,'public-remote',{action:'devices',remote:true,channel:'paired',device,proof:a.proof}))
  const requestId=randomUUID(),ref={requestId,session:'main'},body={...ref,action:'send',prompt:'hold-this-turn'}
  try{
    const first=await call(a.proof,body)
    assert.equal(first.status,200)
    await Promise.race([f.blocked.promise,new Promise((_,reject)=>setTimeout(()=>reject(Error('turn not started')),9000).unref())])
    const next=ticket()
    assert.equal((await pair(next,key)).state,'approved')
    assert.equal((await (await call(next,{...ref,action:'receipt'})).json()).state,'accepted')
    assert.equal((await call(next,body)).status,200)
    await local('revoke',{id:a.id,epoch:a.epoch})
    for(const proof of [a.proof,next])for(const payload of [body,{...ref,action:'receipt'},
        {action:'list'},{action:'history',session:'main'},{...ref,action:'control',mode:'stop',runToken:randomUUID()}]){
      assert.equal((await call(proof,payload)).status,403)
    }
    assert.equal((await pair(ticket(),key)).state,'revoked')
    assert.equal((await call(b.proof,{action:'list'})).status,200)
    assert.equal((await pair(ticket(),'4'.repeat(64))).state,'pending')
    assert.equal(f.calls.length,1)
  }finally{f.release.resolve()}
})

test('revocation stops only the temporary computer grant claimed by this host-assigned device',async t=>{
  const {phones}=await setup(t)
  let stops=0
  const phone=new PhoneComputer({current:{id:'claimed'},stop(){stops++}},'fixture')
  phones.getComputer=()=>phone
  const a=approve(phones,key),b=approve(phones,otherKey)
  const proof=ticket()
  phones.pair(proof,key)
  const claimed=phones.authorize(proof,device,'chat').device
  phone.active={device:claimed,run:'claimed'}
  phones.manage('revoke',b)
  assert.equal(phone.active.device,a.id)
  assert.equal(stops,0)
  phones.manage('revoke',a)
  assert.equal(phone.active,null)
  assert.equal(stops,1)
})
