// SPDX-License-Identifier: MIT
// Delivery is evidence about a version of a decision, never authority to act.
// Keep only opaque identifiers and enumerated states, never the title, team,
// channel, project files, account, question, answer or approval payload.
import {createHash} from 'node:crypto'
const initialized=new WeakSet()
export const decisionKinds=new Set(['review','clarification','write','confirmation','budget','failed','interrupted','stalled'])
export function boardEventId(wb,{session,originSession,token,state,revision}){
  if(!token||!revision)return
  // ProjectBoard's revision already binds the project, round and action.
  // Keeping this key also deduplicates versions from the previous service.
  return createHash('sha256').update(JSON.stringify([wb.instance,wb.profile,'board',originSession??session,token,state,revision])).digest('hex')
}
function ledger(db){
  if(!initialized.has(db)){
    db.exec(`CREATE TABLE IF NOT EXISTS board_decisions(
      event TEXT PRIMARY KEY,scope TEXT,round TEXT,target TEXT,action TEXT,created INTEGER,
      queued INTEGER,responded INTEGER,channel TEXT,attempts INTEGER DEFAULT 0,next INTEGER,closed INTEGER,outcome TEXT);
      CREATE INDEX IF NOT EXISTS board_decision_round ON board_decisions(scope,round,created);
      CREATE TABLE IF NOT EXISTS board_delivery_fault(event TEXT PRIMARY KEY,reason TEXT,at INTEGER)`)
    initialized.add(db)
  }
  return db
}
const columns=`event AS eventId,action,created,queued,responded,channel,attempts,next,closed,outcome,'unknown' AS device,
  (SELECT reason FROM board_delivery_fault f WHERE f.event=board_decisions.event) AS fault,
  (SELECT at FROM board_delivery_fault f WHERE f.event=board_decisions.event) AS faultAt`
export function trackDecision(wb,item,now=Date.now()){
  const {scope,round,token,state,updated}=item
  if(!wb.db||!scope||!round||!decisionKinds.has(state))return
  const id=boardEventId(wb,item)
  if(!id)return
  const db=ledger(wb.db)
  const read=db.prepare('SELECT '+columns+' FROM board_decisions WHERE event=?')
  const prior=read.get(id)
  if(prior)return prior
  db.prepare("UPDATE board_decisions SET outcome='expired',closed=?,next=NULL WHERE scope=? AND round=? AND target=? AND closed IS NULL")
    .run(now,scope,round,token)
  db.prepare('INSERT OR IGNORE INTO board_decisions(event,scope,round,target,action,created) VALUES(?,?,?,?,?,?)')
    .run(id,scope,round,token,state,Number.isSafeInteger(updated)?updated:now)
  return read.get(id)
}
export function decisionLog(db,scope,round){
  if(!round)return []
  return ledger(db).prepare('SELECT '+columns+' FROM board_decisions WHERE scope=? AND round=? ORDER BY created DESC,rowid DESC LIMIT 100')
    .all(scope,round)
}
export function markDelivery(wb,id,state,now,attempts,next=null){
  if(!wb.db)return
  const queued=state==='retry'?null:now
  const response=['sent','failed','cancelled','uncertain'].includes(state)?now:null
  const {changes}=ledger(wb.db).prepare(`UPDATE board_decisions SET queued=coalesce(queued,?),responded=?,
    channel=?,attempts=?,next=? WHERE event=? AND closed IS NULL AND channel IS NOT 'sent'
    AND (channel IS NOT ? OR attempts<>? OR next IS NOT ?)`)
    .run(queued,response,state,attempts,next,id,state,attempts,next)
  if(changes&&['failed','cancelled','uncertain','retry'].includes(state))
    wb.db.prepare('INSERT OR REPLACE INTO board_delivery_fault VALUES(?,?,?)').run(id,state,now)
}
// A temporary loss of access is not a resolution. Only actual changes to
// the persisted board retire records. No poll is required after acceptance.
export function retireDecisions(b,scope,board){
  const {db}=b,{lead,round}=board
  const open=ledger(db).prepare('SELECT event,round,target,action,created FROM board_decisions WHERE scope=? AND closed IS NULL').all(scope)
  for(const r of open){
    let outcome
    if(r.round!==String(round))outcome='expired'
    else if(lead&&(r.target===lead.id||r.target===lead.reportCard)){
      const action=lead.state==='approval'?'review':lead.budgetPause&&lead.state==='interrupted'?'budget':lead.state
      if(action!==r.action||lead.ack||lead.updated!==r.created)
        outcome=lead.state==='cancelled'||action===r.action?'expired':'handled'
    }else{
      const card=board.cards?.find(c=>c.id===r.target)
      const job=board.attempts?.find(j=>j.id==='expert-'+r.target)
      const tree=board.worktrees?.find(t=>t.card===r.target&&t.id===card?.worktreeId)
      const source=job??tree??card
      const state=source?.state
      if(!source||state==='cancelled'||state==='expired')outcome='expired'
      else if(job?.ack||state==='accepted'||r.action==='stalled'&&state!=='running'||
        r.action==='clarification'&&state!=='waiting'||r.action==='review'&&!['review','ready'].includes(state)||
        ['failed','interrupted'].includes(r.action)&&!['failed','interrupted','conflict'].includes(state))outcome='handled'
    }
    if(outcome)db.prepare('UPDATE board_decisions SET outcome=?,closed=?,next=NULL WHERE event=? AND closed IS NULL')
      .run(outcome,Date.now(),r.event)
  }
}
