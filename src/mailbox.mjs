import {ownerReply} from './owner-reply.mjs'
import { join } from 'node:path'

// Keep this DB separate from the kernel and the process lock. A binding nonce
// prevents a new owner (including a rebind of the same bot) inheriting mail.
export async function mailbox(home, binding) {
  const { DatabaseSync } = await import('node:sqlite')
  return new Mailbox(new DatabaseSync(join(home, 'telegram.sqlite')), binding)
}

export class Mailbox {
  constructor(db, binding) {
    this.db = db
    this.binding = binding
    db.exec(`
      PRAGMA journal_mode=WAL;
      PRAGMA synchronous=FULL;
      CREATE TABLE IF NOT EXISTS cursors(binding TEXT PRIMARY KEY, offset INTEGER, updated INTEGER);
      CREATE TABLE IF NOT EXISTS inbox(
        id INTEGER PRIMARY KEY, binding TEXT NOT NULL, mid INTEGER NOT NULL, update_id INTEGER NOT NULL,
        session TEXT NOT NULL, run TEXT NOT NULL, message TEXT NOT NULL, control INTEGER NOT NULL,
        state TEXT NOT NULL DEFAULT 'queued', started INTEGER, code TEXT, expires INTEGER,
        UNIQUE(binding,mid), UNIQUE(binding,update_id));
      CREATE INDEX IF NOT EXISTS inbox_work ON inbox(binding,control,state,id);
      CREATE TABLE IF NOT EXISTS outbox(
        id INTEGER PRIMARY KEY, binding TEXT NOT NULL, destination INTEGER NOT NULL, mid INTEGER NOT NULL,
        body TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'queued', attempts INTEGER NOT NULL DEFAULT 0,
        due INTEGER NOT NULL DEFAULT 0, receipt INTEGER, code TEXT, expires INTEGER);
      CREATE INDEX IF NOT EXISTS outbox_work ON outbox(binding,state,id);
      CREATE TABLE IF NOT EXISTS pushes(
        id INTEGER PRIMARY KEY, binding TEXT NOT NULL, dispatch TEXT NOT NULL, UNIQUE(binding,dispatch));
      CREATE INDEX IF NOT EXISTS outbox_origin ON outbox(binding,mid);
      CREATE TABLE IF NOT EXISTS channel_order(seq INTEGER PRIMARY KEY,binding TEXT,side TEXT,ref INTEGER,
        at INTEGER, UNIQUE(side,ref));
      CREATE INDEX IF NOT EXISTS channel_order_binding ON channel_order(binding,seq);
      CREATE TRIGGER IF NOT EXISTS channel_in AFTER INSERT ON inbox BEGIN
        INSERT INTO channel_order(binding,side,ref,at) VALUES(NEW.binding,'in',NEW.id,CAST(unixepoch('subsec')*1000 AS INTEGER));
      END;
      CREATE TRIGGER IF NOT EXISTS channel_out AFTER INSERT ON outbox BEGIN
        INSERT INTO channel_order(binding,side,ref,at) VALUES(NEW.binding,'out',NEW.id,CAST(unixepoch('subsec')*1000 AS INTEGER));
      END;
      -- Older mail has no common clock. Preserve the order of inbound turns,
      -- insert their replies after each turn and retain standalone pushes.
      INSERT OR IGNORE INTO channel_order(binding,side,ref,at)
        SELECT binding,side,ref,at FROM (
          SELECT binding,'in' side,id ref,started at,id turn FROM inbox
          UNION ALL
          SELECT o.binding,'out',o.id,NULL,coalesce(i.id,9223372036854775807) FROM outbox o
          LEFT JOIN inbox i ON i.binding=o.binding AND i.mid=o.mid
        ) WHERE NOT EXISTS(SELECT 1 FROM channel_order) ORDER BY turn,side,ref;
    `)
    // A crash between send and acknowledgment has an unknown outcome.
    this.run("UPDATE outbox SET state='uncertain' WHERE binding=? AND state='sending'")
    for (const row of this.all("SELECT * FROM inbox WHERE binding=? AND state='deciding'")) {
      this.finish(row, '审批处理时服务中断，请核对结果。不会自动重复批准。')
    }
  }

  run(sql, ...args) { return this.db.prepare(sql).run(this.binding.id, ...args) }
  get(sql, ...args) { return this.db.prepare(sql).get(this.binding.id, ...args) }
  all(sql, ...args) { return this.db.prepare(sql).all(this.binding.id, ...args) }
  close() { this.db.close() }

  transaction(fn) {
    this.db.exec('BEGIN IMMEDIATE')
    try { fn(); this.db.exec('COMMIT') }
    catch (e) { this.db.exec('ROLLBACK'); throw e }
  }

  offset() {
    return this.get('SELECT offset FROM cursors WHERE binding=? AND updated>?', Date.now() - 6 * 86400000)?.offset
  }

  receive(updateId, message, identity) {
    this.transaction(() => {
      if (identity?.authorized) {
        this.run(`INSERT INTO inbox(binding,mid,update_id,session,run,message,control)
          VALUES (?,?,?,?,?,?,?) ON CONFLICT DO NOTHING`, message.message_id, updateId, identity.sessionId,
          identity.runId, JSON.stringify(message), Number(!!ownerReply(message.text,message.quoted)||/^\/(?!(?:models?|project)\b)/i.test(message.text.trim())))
      }
      this.run('INSERT OR REPLACE INTO cursors(binding,offset,updated) VALUES(?,?,?)', updateId + 1, Date.now())
    })
  }

  next(control = false) {
    return this.get(`SELECT * FROM inbox WHERE binding=? AND control=? AND state IN
      ('queued','running','waiting') ORDER BY id LIMIT 1`, Number(control))
  }

  // Split without separating UTF-16 surrogate pairs. Preserve a fixed reply
  // target and a durable receipt for each independently delivered part.
  enqueue(mid, text, approval = {}) {
    while (text) {
      let end = Math.min(text.length, 3900)
      if (end < text.length && /^[\uD800-\uDBFF]$/.test(text[end - 1])) end--
      this.run('INSERT INTO outbox(binding,destination,mid,body,code,expires) VALUES(?,?,?,?,?,?)',
        this.binding.ownerId, mid, text.slice(0, end), approval.code ?? null, approval.expires ?? null)
      text = text.slice(end)
    }
  }

  // Positive message IDs always name inbound Telegram messages. Negative
  // IDs are local references only and are never sent to the Bot API.
  push(binding, dispatch, text) {
    if (binding !== this.binding.id) throw new Error('Stale notification binding.')
    this.transaction(() => {
      const inserted = this.run('INSERT OR IGNORE INTO pushes(binding,dispatch) VALUES(?,?)', dispatch)
      if (inserted.changes) this.enqueue(-inserted.lastInsertRowid, text)
    })
  }

  receipt(dispatch){
    return this.get("SELECT o.receipt FROM pushes p JOIN outbox o ON o.binding=p.binding AND o.mid=-p.id WHERE p.binding=? AND p.dispatch=? AND o.state='sent'",dispatch)?.receipt
  }

  delivery(dispatch) {
    const states = this.all(`SELECT o.state FROM pushes p JOIN outbox o ON o.binding=p.binding AND o.mid=-p.id
      WHERE p.binding=? AND p.dispatch=?`, dispatch).map(row => row.state)
    return ['uncertain', 'failed', 'sending', 'queued', 'cancelled', 'sent'].find(state => states.includes(state))
  }

  finish(row, reply) {
    this.transaction(() => {
      if (!this.run("UPDATE inbox SET state='done',code=NULL WHERE binding=? AND id=? AND state!='done'", row.id).changes) return
      if (row.code) this.retire(row.code)
      this.enqueue(row.mid, reply)
    })
  }

  retire(code) {
    this.run("UPDATE outbox SET state='expired' WHERE binding=? AND code=? AND state IN ('queued','uncertain','failed')", code)
  }

  waitForApproval(row, approval, text) {
    if (row.code === approval.code) return
    this.transaction(() => {
      if (row.code) this.retire(row.code)
      this.db.prepare("UPDATE inbox SET state='waiting',code=?,expires=? WHERE binding=? AND id=?")
        .run(approval.code, approval.expires, this.binding.id, row.id)
      this.enqueue(row.mid, text, approval)
    })
  }

  take(pushPolicy) {
    this.run("UPDATE outbox SET state='expired' WHERE binding=? AND expires<=? AND state IN ('queued','uncertain','failed')", Date.now())
    // A delayed push must not block replies or approval requests. Check the
    // owner and quiet window again at actual send time, including retries.
    let row = this.get("SELECT * FROM outbox WHERE binding=? AND state='queued' AND mid>0 ORDER BY id LIMIT 1")
    if (!row || row.due > Date.now()) {
      row = undefined
      const pushes = this.all(`SELECT o.*,p.dispatch FROM outbox o JOIN pushes p
        ON p.binding=o.binding AND p.id=-o.mid WHERE o.binding=? AND o.state='queued'
        AND o.due<=? AND NOT EXISTS (SELECT 1 FROM outbox prev
          WHERE prev.binding=o.binding AND prev.mid=o.mid AND prev.id<o.id AND prev.state!='sent')
        ORDER BY o.id`, Date.now())
      for (const item of pushes) {
        const policy = pushPolicy?.(item.dispatch)
        if (policy === 'cancel') {
          this.run("UPDATE outbox SET state='cancelled' WHERE binding=? AND mid=? AND state='queued'", item.mid)
        } else if (policy !== 'hold') {
          row = item
          break
        }
      }
    }
    if (!row) return
    if (row.destination !== this.binding.ownerId) throw new Error('Wrong destination.')
    this.run("UPDATE outbox SET state='sending',attempts=attempts+1 WHERE binding=? AND id=?", row.id)
    return row
  }

  delivered(row, receipt) {
    this.db.prepare("UPDATE outbox SET state='sent',receipt=? WHERE binding=? AND id=?").run(receipt, this.binding.id, row.id)
  }

  failed(row, state, retryMs) {
    const delay = Math.max(retryMs || 0, Math.min(60000, 1000 * 2 ** Math.min(row.attempts, 6)))
    this.db.prepare('UPDATE outbox SET state=?,due=? WHERE binding=? AND id=?')
      .run(state, Date.now() + delay, this.binding.id, row.id)
  }

  retry(id) {
    if (!Number.isSafeInteger(id) || !this.run(`UPDATE outbox SET state='queued',due=0 WHERE binding=? AND id=?
      AND state IN ('failed','uncertain') AND (expires IS NULL OR expires>?)
      AND (code IS NULL OR EXISTS(SELECT 1 FROM inbox WHERE binding=outbox.binding AND code=outbox.code AND state='waiting'))`,
      id, Date.now()).changes) throw new Error('No retryable delivery with that ID.')
    return { state: 'queued', id }
  }

  stats() {
    return {
      incoming: this.get("SELECT count(*) n FROM inbox WHERE binding=? AND state!='done'").n,
      waiting: this.get("SELECT count(*) n FROM inbox WHERE binding=? AND state='waiting'").n,
      outgoing: this.get("SELECT count(*) n FROM outbox WHERE binding=? AND state IN ('queued','sending')").n,
      review: this.all("SELECT id,mid,state,attempts FROM outbox WHERE binding=? AND state IN ('failed','uncertain') ORDER BY id LIMIT 100"),
    }
  }
}
