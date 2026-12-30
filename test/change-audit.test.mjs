// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {ChangeAudit,changeDevice,projectAudit} from '../src/change-audit.mjs'
import {projectRecovery} from '../src/chat-recovery.mjs'

const browser=changeDevice('instance','paired','0123456789abcdef')
const desktop=changeDevice('instance','desktop','0123456789abcdef')
function setup(t){
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  db.exec('CREATE TABLE project_changes(profile TEXT,id TEXT,session TEXT,scope TEXT,state TEXT,revision TEXT,decision TEXT,PRIMARY KEY(profile,id))')
  const add=(id,session='s',scope='bound',profile='p')=>
    db.prepare('INSERT INTO project_changes VALUES(?,?,?,?,?,?,?)').run(profile,id,session,scope,'done','a'.repeat(64),'approve-change')
  return {db,add}
}

test('device codes follow the registration, not the request or the display name',()=>{
  assert.deepEqual(changeDevice('instance','paired','0123456789abcdef'),browser)
  assert.match(browser.code,/^[A-F0-9]{8}$/)
  assert.notEqual(browser.code,desktop.code)
  assert.notEqual(changeDevice('other','paired','0123456789abcdef').code,browser.code)
  assert.equal(changeDevice('instance','guest','0123456789abcdef'),undefined)
  assert.equal(changeDevice('instance','paired',''),undefined)
})

test('a legacy receipt retains its verdict without attributing it to the device reading it',t=>{
  const {db,add}=setup(t)
  add('legacy')
  const audit=new ChangeAudit(db,'p')
  const old=projectAudit(audit.recent('s','bound').get('legacy'))
  assert.deepEqual(old,{ref:old.ref,state:'done',revision:'aaaaaaaaaaaa',choice:'approve-change'})
  for(let i=0;i<21;i++)audit.record(String(i),'started',browser,()=>add(String(i)))
  add('unrelated','other')
  add('migrated','s','previous')
  add('sibling','s','bound','p2')
  const list=new ChangeAudit(db,'p').recent('s','bound')
  assert.equal(list.size,20)
  assert.deepEqual([...list.keys()],Array.from({length:20},(_,i)=>String(20-i)))
  assert.equal(list.get('20').started.code,browser.code)
  assert.equal(audit.recent('s','bound','0').get('0').started.code,browser.code)
  assert.equal(audit.recent('s','bound','migrated').size,0)
  assert.equal(audit.recent('s','bound','sibling').size,0)
})

test('failed attribution rolls back the transition, and a second actor cannot replace the first',t=>{
  const {db,add}=setup(t)
  const audit=new ChangeAudit(db,'p')
  audit.record('task','started',browser,()=>add('task'))
  const mutate=()=>db.exec("UPDATE project_changes SET state='rejected'")
  assert.throws(()=>audit.record('task','started',desktop,mutate))
  assert.throws(()=>audit.record('task','decision',undefined,mutate))
  assert.throws(()=>audit.record('task','sent',browser,()=>{mutate();throw Error('stale')}))
  const item=audit.recent('s','bound').get('task')
  assert.equal(item.state,'done')
  assert.equal(item.started.code,browser.code)
  assert.equal(item.decision,undefined)
  assert.equal(item.sent,undefined)
})

test('only typed origin fields enter recovery, without embedding raw source or device IDs',()=>{
  const raw={available:true,status:'idle',epoch:randomUUID(),cursor:5,tools:[],tasks:[],activeRuns:[]}
  const device={...desktop,privateId:'private'}
  const audit={ref:'123456abcdef',state:'done',started:{...device,at:22},sent:{...device,at:-1},
    revision:'private',choice:'private',peer:'private',decision:{...device,channel:'private',at:5}}
  const change={token:randomUUID(),state:'done',audit,acknowledged:true}
  const v=projectRecovery(raw,{currentDevice:device,change,changeAudits:Array(50).fill(audit)})
  assert.equal(v.changeAudits.length,20)
  assert.deepEqual(v.currentDevice,desktop)
  assert.deepEqual(v.change.audit,{ref:audit.ref,state:audit.state,started:{...desktop,at:22}})
  assert.doesNotMatch(JSON.stringify(v),/private|0123456789abcdef/)
  assert.equal(projectRecovery({...raw,currentDevice:device,change,changeAudits:[audit]}).currentDevice,undefined)
})
