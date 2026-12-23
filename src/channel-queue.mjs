// SPDX-License-Identifier: MIT
// Conversation identity always comes from channel.inspect. A worker can serve
// multiple conversations, but never gets to nominate a priority or a lane.
export function upgradeMail(db){
  const cols=new Set(db.prepare('PRAGMA table_info(mail)').all().map(c=>c.name))
  for(const column of ['urgent','retries','nextRetry']){
    if(!cols.has(column))db.exec('ALTER TABLE mail ADD COLUMN '+column+' INTEGER NOT NULL DEFAULT 0')
  }
  if(!cols.has('received'))db.exec('ALTER TABLE mail ADD COLUMN received INTEGER')
  db.exec(`CREATE TRIGGER IF NOT EXISTS mail_received AFTER INSERT ON mail WHEN NEW.received IS NULL
    BEGIN UPDATE mail SET received=CAST(unixepoch('subsec')*1000 AS INTEGER) WHERE seq=NEW.seq; END`)
  if(cols.has('payload'))db.exec(`CREATE INDEX IF NOT EXISTS mail_thread ON mail(binding,
    json_array(json_extract(payload,'$.conversationKind'),json_extract(payload,'$.conversationId'),
    coalesce(json_extract(payload,'$.topic'),'')),seq)`)
  if(!cols.has('tracker'))db.exec('ALTER TABLE mail ADD COLUMN tracker TEXT')
  db.exec('CREATE UNIQUE INDEX IF NOT EXISTS mail_tracker ON mail(tracker) WHERE tracker IS NOT NULL')
  db.exec("CREATE INDEX IF NOT EXISTS mail_lanes ON mail(binding,urgent,session,seq) WHERE dispatch IS NULL AND state IN ('queued','running','reply','sending')")
}

export function control(message){
  return Number(message.conversationKind==='dm'&&
    /^(?:\/(?:approve|deny) [0-9a-f-]{36}|电脑(?:批准|停止|暂停)\s+\S+(?:\s+\S+)?)$/u.test(message.text.trim()))
}

function priority(row){
  if(row.urgent||row.dispatch?.startsWith('approval-'))return 0
  if(row.dispatch?.startsWith('fleet-'))return 1
  return !row.dispatch||row.dispatch.startsWith('owner-')?2:3
}
export function descriptor(row,channel){
  return {source:'plugin',key:row.run,lane:row.session||'plugin-'+row.binding,channel,state:row.state,
    priority:priority(row),cancellable:!row.dispatch}
}

// Only one head per topic is eligible, including while a part is being sent
// or waiting for a safe retry. Urgent local commands have a separate slot.
// Bound simultaneous model calls as well as outstanding IPC requests.
export function heads(db,binding,now){
  return db.prepare(`WITH heads AS (
    SELECT min(seq) AS seq FROM mail WHERE binding=? AND dispatch IS NULL
      AND state IN ('queued','running','reply','sending') GROUP BY urgent,session
  ), ranked AS (
    SELECT seq,row_number() OVER (PARTITION BY urgent,state IN ('reply','sending')
      ORDER BY state='running' DESC,seq) AS pos,urgent,state
    FROM mail JOIN heads USING(seq) WHERE nextRetry<=? OR state='running'
  ) SELECT mail.* FROM ranked JOIN mail USING(seq)
    WHERE ranked.pos<=CASE WHEN ranked.urgent THEN 1 WHEN ranked.state IN ('reply','sending') THEN 2 ELSE 4 END
    AND ranked.state!='sending' AND nextRetry<=? ORDER BY ranked.urgent DESC,ranked.seq`).all(binding,now,now)
}

export function notices(db,binding,tasks,now){
  const selected=[]
  const occupied=new Set()
  for(const row of db.prepare(`SELECT * FROM mail WHERE binding=? AND state IN ('reply','sending')
      AND dispatch IS NOT NULL ORDER BY seq`).iterate(binding)){
    if(row.nextRetry>now)continue
    const slot=Math.min(priority(row),2)
    if(occupied.has(slot))continue
    if(slot===2&&!row.dispatch.startsWith('owner-')&&tasks.pushPolicy(row.dispatch)==='hold')continue
    occupied.add(slot)
    if(row.state==='reply')selected.push(row)
    if(occupied.size===3)break
  }
  return selected.sort((a,b)=>priority(a)-priority(b))
}

// Only throw this *before* writing to the plugin IPC pipe. Lost replies are
// uncertain even if the plugin has disconnected by the time they are handled.
export class NotSubmitted extends Error {}
export function sendFailed(db,row,safe,now=Date.now()){
  const delay=safe&&[2000,8000,30000][row.retries]
  if(delay)db.prepare("UPDATE mail SET state='reply',retries=retries+1,nextRetry=? WHERE seq=? AND state='sending'").run(now+delay,row.seq)
  else db.prepare("UPDATE mail SET state='uncertain',nextRetry=0 WHERE seq=? AND state='sending'").run(row.seq)
}
