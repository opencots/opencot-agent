// SPDX-License-Identifier: MIT
import {randomUUID} from 'node:crypto'
import {boardEventId,decisionKinds,markDelivery,trackDecision} from './board-notices.mjs'

// A private hint does not publish a board. Only an opaque per-item identity
// reaches the local delivery ledger. Phone roster fields stay unchanged.
const day=86400000
const ready=new WeakSet()
function ledger(phones){
  const db=phones.store
  if(!ready.has(db)){
    db.exec(`CREATE TABLE IF NOT EXISTS phone_team_notices(
      scope TEXT NOT NULL,route TEXT NOT NULL,item TEXT NOT NULL,dispatch TEXT NOT NULL,
      at INTEGER NOT NULL,queued INTEGER NOT NULL,PRIMARY KEY(scope,route,item));
      CREATE INDEX IF NOT EXISTS phone_team_dispatch ON phone_team_notices(scope,route,dispatch);
      CREATE TABLE IF NOT EXISTS phone_team_retry(scope TEXT,route TEXT,dispatch TEXT,attempts INTEGER,next INTEGER,
        PRIMARY KEY(scope,route,dispatch));`)
    ready.add(db)
  }
  return db
}
function identities({wb,core,sessions}){
  const live=new Set()
  const visible=new Set(sessions.filter(s=>!s.shortcut&&!s.archived&&!s.historyOnly).map(s=>s.name))
  // ProjectBoard.attention rechecks ownership and directory registration.
  // Terminal watches, other external sessions and tool approvals are separate.
  for(const item of wb.board?.attention?.(core)??[]){
    const {session,token,state,revision}=item
    if(!decisionKinds.has(state)||!visible.has(session)||!token||!revision||
       !wb.inbox.visible(session)||wb.inbox.metadata(session).archived)continue
    if(trackDecision(wb,item)?.closed)continue
    live.add(boardEventId(wb,item))
  }
  return live
}
export function forgetTeamNotices(phones,scope){
  ledger(phones).prepare('DELETE FROM phone_team_notices WHERE scope=?').run(scope)
  phones.store.prepare('DELETE FROM phone_team_retry WHERE scope=?').run(scope)
}
export function latestTeamNotice(phones,row){
  return ledger(phones).prepare(`SELECT dispatch,at FROM phone_team_notices WHERE scope=? AND route=?
    AND queued=1 ORDER BY at DESC,rowid DESC LIMIT 1`).get(row.scope,row.route)
}
export function currentTeamNotice(phones,row,dispatch,now,context){
  if(!context)return false
  const rows=ledger(phones).prepare(`SELECT item FROM phone_team_notices WHERE scope=? AND route=?
    AND dispatch=? AND at>?`).all(row.scope,row.route,dispatch,now-day)
  if(!rows.length)return false
  const active=identities(context)
  return rows.some(r=>active.has(r.item))
}
function response(reminders,dispatch){
  const route=reminders.target()
  const state=route&&reminders.desk.delivery?.({channel:route.channel,dispatch})
  return ['sent','failed','cancelled','uncertain','sending'].includes(state)?state:'queued'
}
export function tickTeamNotices(reminders,row,now,context){
  if(!context.wb.board?.attention)return
  const db=ledger(reminders.phones)
  const active=identities(context)
  const seen=db.prepare(`SELECT item,dispatch,at,queued,attempts,next FROM phone_team_notices
    LEFT JOIN phone_team_retry USING(scope,route,dispatch) WHERE scope=? AND route=?`)
    .all(row.scope,row.route)
  const pending=new Set()
  const cancelled=new Map()
  // Clearing one card must not trigger another alert for its siblings.
  // Keep prior identities through transient outages. Trim inactive history.
  for(const r of seen){
    if(active.delete(r.item)){
      if(r.queued){
        const status=response(reminders,r.dispatch)
        // A transport may report successful transmission without any device
        // acknowledgement. Never retry an ambiguous or successful dispatch.
        const retry=status==='cancelled'&&r.attempts<5&&r.next
        markDelivery(context.wb,r.item,status,now,r.attempts??1,retry||null)
        // The transport can cancel an unsent envelope during disconnection.
        // Re-authorize only the still-current items on reconnect. Its old
        // dispatch is a terminal tombstone, so issue a new transport ID.
        if(retry&&now>=retry){
          const dispatch=cancelled.get(r.dispatch)??'phone-team-'+randomUUID()
          cancelled.set(r.dispatch,dispatch)
          db.exec('BEGIN IMMEDIATE')
          try{
            db.prepare('INSERT OR IGNORE INTO phone_team_retry VALUES(?,?,?,?,?)')
              .run(row.scope,row.route,dispatch,r.attempts,now)
            db.prepare('UPDATE phone_team_notices SET queued=0,at=?,dispatch=? WHERE scope=? AND route=? AND item=? AND dispatch=?')
              .run(now,dispatch,row.scope,row.route,r.item,r.dispatch)
            db.exec('COMMIT')
          }catch(e){db.exec('ROLLBACK');throw e}
          pending.add(dispatch)
        }
      }else if(!r.next||now>=r.next){
        // A transport can be offline longer than an intent's delivery TTL.
        // Retry its original ID only while still active and authorised, so a
        // crash between enqueue and acknowledgement remains deduplicable.
        if(now-r.at>=day)db.prepare('UPDATE phone_team_notices SET at=? WHERE scope=? AND route=? AND item=? AND queued=0')
          .run(now,row.scope,row.route,r.item)
        pending.add(r.dispatch)
      }
    }else if(now-r.at>30*day){
      db.prepare('DELETE FROM phone_team_notices WHERE scope=? AND route=? AND item=?').run(row.scope,row.route,r.item)
    }
  }
  db.prepare(`DELETE FROM phone_team_retry WHERE scope=? AND route=? AND dispatch NOT IN
    (SELECT dispatch FROM phone_team_notices WHERE scope=? AND route=?)`).run(row.scope,row.route,row.scope,row.route)
  if(active.size){
    const dispatch='phone-team-'+randomUUID()
    const insert=db.prepare('INSERT INTO phone_team_notices VALUES(?,?,?,?,?,0)')
    db.exec('BEGIN IMMEDIATE')
    try{
      for(const key of active)insert.run(row.scope,row.route,key,dispatch,now)
      db.exec('COMMIT')
    }catch(e){db.exec('ROLLBACK');throw e}
    pending.add(dispatch)
  }
  for(const dispatch of pending){
    const route=reminders.target()
    if(route?.key!==row.route||reminders.policy(dispatch,now)!=='send')continue
    const args=[row.scope,row.route,dispatch]
    const attempts=(db.prepare('SELECT attempts FROM phone_team_retry WHERE scope=? AND route=? AND dispatch=?').get(...args)?.attempts??0)+1
    const next=now+Math.min(1800000,10000*2**Math.min(8,attempts-1))
    db.prepare('INSERT OR REPLACE INTO phone_team_retry VALUES(?,?,?,?,?)').run(...args,attempts,next)
    let queued=false
    try{queued=route.dest.push(dispatch,'OpenCoT 有团队待办，请回到电脑的「等我处理」核对。')!==false}
    catch{/* Only retry the same transport ID. No exception body is public. */}
    if(queued)
      db.prepare('UPDATE phone_team_notices SET queued=1 WHERE scope=? AND route=? AND dispatch=?')
        .run(...args)
    const state=queued?response(reminders,dispatch):'retry'
    const items=db.prepare('SELECT item FROM phone_team_notices WHERE scope=? AND route=? AND dispatch=?').all(...args)
    for(const {item} of items)markDelivery(context.wb,item,state,now,attempts,queued?null:next)
  }
}
