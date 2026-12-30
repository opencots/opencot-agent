// SPDX-License-Identifier: MIT
// One owner, with individually revocable capabilities for the owner's devices.
// No key, session token, request body, URL or free-form error belongs in the audit log.
import { createHash, randomBytes, timingSafeEqual } from 'node:crypto'
import { join } from 'node:path'
import { lstatSync, mkdirSync, readdirSync } from 'node:fs'
import { DatabaseSync } from 'node:sqlite'
import { bootstrapEntry } from './instances.mjs'
import { load } from './profile.mjs'

const DAY = 86400000
const columns = 'id,name,role,created,expires,used,revoked'
const digest = secret => createHash('sha256').update(secret).digest()
const roles = ['viewer','operator','owner']
const allowed = {
  viewer: ['overview','logout'],
  operator: ['overview','logout','task.run','task.pause','task.resume'],
  owner: ['overview','logout','instance','policies','verify','memory','audit',
    'fleet.list','fleet.show','fleet.frame','fleet.attachment','fleet.decide','fleet.pause','fleet.cancel','fleet.group',
    'conversation.list','conversation.history','conversation.send','conversation.receipt','notes.list','notes.add',
    'power.start','power.stop','backup.enable','backup.disable','backup.create',
    'task.show','task.history',
    'task.run','task.pause','task.resume','task.add','task.edit','task.cancel'],
}
const operations = new Set([
  'agent-center.list','agent-center.detail','agent-center.console','agent-center.manager','agent-center.start','agent-center.stop',
  'update.enable','update.disable','update.check','update.policy','update.select',
  'update.online-enable','update.online-disable','update.local-apply','update.local-rollback',
  ...['list','add','create','remove','use','pick','accept','dismiss','manage','agent-create','agent-rename','agent-delete'].map(x=>'folders.'+x),
  ...['show','plan','create','approve','pause','resume','cancel','revise'].map(x=>'dispatch.flow-'+x),
  ...['list','show','enable','disable','test','adopt','rollback','forget','preview','start'].map(x=>'dispatch.tool-skill-'+x),
  'dispatch.project',...['list','scores','enable','disable','remove','review','run','evaluate','pause','route','switch','dialog','turn'].map(x=>'runtime.'+x),
  ...['health','review','install','start','stop','rollback','remove','demo'].map(x=>'plugin.external-client-'+x),
  'mcp.list','mcp.enable','mcp.disable','mcp.review','mcp.call','mcp.remove','plugin.external-queue','plugin.external-retry',
  'conversation.source','conversation.search','conversation.flags','conversation.progress','conversation.cancel','conversation.pulse','conversation.rename','conversation.seen',
  ...['learning','workflow','offer','ignoreFlow','trial','adoptTrial','routine','stopRoutine','feedback'].map(x=>'studio.'+x),
  ...['catalog','updates','batch-review','batch-apply','list','review','install','enable','disable','rollback','uninstall','run','send'].map(x=>'plugin.external-'+x),
  ...['list','show','result','post','share','cancel','revoke','retry','resume'].map(a=>'dispatch.'+a),
  ...['list','show','edit','history','version','rollback','logs','search','sync','policy','backfill','night','support-index','support-show','support-search'].map(a=>'library.'+a),
  ...['learn','save','history','enable','disable','import','export','rollback','run','retry','schedule','unschedule','grant','revoke','join','leave','write','models','material','result'].map(a=>'fleet.'+a),
  ...['list','windows','preview','start','resume','show','view','approve','accept','share','replan','stop','cancel','install','launch','virtual','launch-noca','remove','disconnect','open','focus','executor-enable','executor-disable','grant-phone','revoke-phone'].map(x=>'computer.'+x),
  ...['list','goal','tracks','follow','hold','unhold','end','diagnose','improve','compare','adopt','mute','inbox','attention','snooze','dismiss','approve','share','lesson','files','preview','submit','write','draft','models','enqueue','show','resume','cancel','save','run','team','reflect','auto','pause','install','enable','disable','rollback','remove'].map(x=>'studio.'+x),
  ...['status','approve','deny','forward','cancel','run','inbox','inspect','read','policy','defer','resume','dismiss'].map(x=>'work.'+x),
  ...['inbox','history','reply','setup-state','setup-act','pair','poll','bind','refresh','attachment','inject','search','list','install','update','configure','enable','disable','uninstall','probe','tool','rollback','queue','retry'].map(x=>'plugin.'+x),
  ...['list','private','shared','forget'].map(x=>'fact.'+x),
  ...['list','add','show','cancel','resume'].map(x=>'plan.'+x),
  ...['status','policy','compact','rotate'].map(x=>'thread.'+x),...allowed.owner, 'login','configure','devices','grant','revoke',
  'cloud.login','cloud.status','cloud.logout','cloud.poll','cloud.cancel','cloud.bind','cloud.revoke','cloud.wallet',
  'models.list','models.add','models.use','models.fallback','models.remove','models.discover','models.wallet',
  'publicremote.devices','publicremote.approve','publicremote.revoke','publicremote.reminders',
  'publicremote.project','publicremote.projects',
  'publicremote.enable','publicremote.disable','publicremote.prepare','publicremote.finish'])
export const permitted = (role, op) => roles.includes(role) && allowed[role].includes(op)

export function operation(route, body) {
  if(route==='agent-center'){
    const op=typeof body?.action==='string'&&'agent-center.'+body.action
    return operations.has(op)?op:'unknown'
  }
  const key = ['folders','runtime','mcp','dispatch','library','fleet','computer','studio','work','plugin','fact','plan','thread','power','backup','task','update','conversation','notes','cloud','models','publicremote'].includes(route) ?
    route + '.' + (typeof body.action === 'string' ? body.action : '') : route
  return operations.has(key) ? key : 'unknown'
}

function validate(ok, message) {
  if (!ok) throw Object.assign(new Error(message), { httpCode: 400 })
}

function safeFile(path) {
  let info
  try { info = lstatSync(path) } catch (e) { if (e.code !== 'ENOENT') throw e }
  if (info && (!info.isFile() || info.nlink !== 1)) throw new Error('Invalid web access database file.')
}

// Separate from application snapshots: restoring an old backup must never
// restore access credentials, remove revocations or roll back the audit log.
export function activeDeviceCount(home){
  const path=join(home,'web-access.sqlite')
  for(const suffix of ['','-journal','-wal','-shm'])safeFile(path+suffix)
  if(!lstatSync(path,{throwIfNoEntry:false}))return 0
  const db=new DatabaseSync(path,{readOnly:true})
  try{
    db.exec('PRAGMA trusted_schema=OFF')
    return db.prepare('SELECT count(*) n FROM devices WHERE revoked IS NULL AND expires>?').get(Date.now()).n
  }finally{db.close()}
}

export class AccessStore {
  constructor(home, initialized = true) {
    if (!initialized) {
      mkdirSync(home, { recursive:true, mode:0o700 })
      if (readdirSync(home).some(name => !bootstrapEntry(home,name))) throw new Error('Use a dedicated --home directory.')
    }
    this.path = join(home, 'web-access.sqlite')
    this.use(db => db.exec(`
      CREATE TABLE IF NOT EXISTS devices(
        id TEXT PRIMARY KEY, name TEXT NOT NULL, role TEXT NOT NULL,
        fingerprint BLOB NOT NULL, created INTEGER NOT NULL, expires INTEGER NOT NULL,
        used INTEGER, revoked INTEGER);
      CREATE TABLE IF NOT EXISTS audit(
        seq INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL, source TEXT NOT NULL,
        peer TEXT, actor TEXT, role TEXT, operation TEXT NOT NULL, target TEXT,
        outcome TEXT NOT NULL, status INTEGER);
      CREATE TRIGGER IF NOT EXISTS cap_audit AFTER INSERT ON audit BEGIN
        DELETE FROM audit WHERE seq <= NEW.seq - 10000;
      END;`), true)
  }

  use(fn, create = false) {
    for (const suffix of ['', '-journal','-wal','-shm']) safeFile(this.path + suffix)
    if (!create && !lstatSync(this.path).isFile()) throw new Error('Missing web access database.')
    const db = new DatabaseSync(this.path)
    try {
      db.exec('PRAGMA trusted_schema=OFF; PRAGMA busy_timeout=1500; PRAGMA synchronous=FULL')
      return fn(db)
    } finally { db.close() }
  }

  record(context, op, target, status = null) {
    const {source,peer,actor,role} = context
    // Targets are internal task, backup or device identifiers. Never store arbitrary input.
    const id = typeof target === 'string' && /^([a-f0-9]{12}|[a-f0-9]{16}|\d{13}-[0-9a-f]{16})$/.test(target) ? target : null
    return this.use(db => db.prepare(`INSERT INTO audit(at,source,peer,actor,role,operation,target,outcome,status)
      VALUES(?,?,?,?,?,?,?,?,?)`).run(Date.now(), source, peer ?? null, actor ?? null, role ?? null,
        operations.has(op) ? op : 'unknown', id, outcome(status), status).lastInsertRowid)
  }

  finish(seq, status, target) {
    const id = typeof target === 'string' && /^(?:[a-f0-9]{12,16}|\d{13}-[0-9a-f]{16})$/.test(target) ? target : null
    this.use(db => db.prepare('UPDATE audit SET status=?,outcome=?,target=coalesce(?,target) WHERE seq=?')
      .run(status, outcome(status), id, seq))
  }

  audit(limit = 60, before = Number.MAX_SAFE_INTEGER) {
    validate(Number.isSafeInteger(limit) && limit >= 1 && limit <= 200 &&
      Number.isSafeInteger(before) && before > 0, 'Use --limit 1 to 200 and a positive --before sequence number.')
    return this.use(db => ({ events:db.prepare('SELECT * FROM audit WHERE seq<? ORDER BY seq DESC LIMIT ?').all(before,limit) }))
  }

  grant(name, role = 'viewer', days = 30) {
    validate(typeof name === 'string' && name.trim() && name.length<=48 && !/[\x00-\x1f\x7f]/.test(name),
      'Provide a short device name with --name.')
    validate(roles.includes(role), 'Use --role viewer, operator or owner.')
    validate(Number.isInteger(days) && days>=1 && days<=90, 'Use --days 1 to 90.')
    const id = randomBytes(8).toString('hex')
    const secret = randomBytes(32).toString('hex')
    const created = Date.now(), expires = created + days * DAY
    this.use(db => {
      db.exec('BEGIN IMMEDIATE')
      db.prepare('DELETE FROM devices WHERE expires<? OR revoked<?').run(created-90*DAY,created-90*DAY)
      validate(db.prepare('SELECT count(*) n FROM devices WHERE revoked IS NULL AND expires>?').get(created).n<64,
        'Revoke an existing device first (64 active devices maximum).')
      db.prepare('INSERT INTO devices(id,name,role,fingerprint,created,expires) VALUES(?,?,?,?,?,?)')
        .run(id,name.trim(),role,digest(secret),created,expires)
      db.exec('COMMIT')
    })
    return { id, name:name.trim(), role, expires, credential: 'oca_'+id+'.'+secret }
  }

  devices() {
    return this.use(db => ({ devices: db.prepare('SELECT '+columns+' FROM devices ORDER BY created DESC').all() }))
  }

  revoke(id) {
    validate(typeof id === 'string' && /^[a-f0-9]{16}$/.test(id), 'Invalid device ID.')
    const changed = this.use(db => db.prepare('UPDATE devices SET revoked=?,fingerprint=zeroblob(32) WHERE id=? AND revoked IS NULL')
      .run(Date.now(),id).changes)
    validate(changed, 'Unknown or already revoked device.')
    return { id, revoked:true }
  }

  authenticate(credential) {
    if (typeof credential !== 'string') return null
    const parts = /^oca_([a-f0-9]{16})\.([a-f0-9]{64})$/.exec(credential)
    if (!parts) return null
    return this.use(db => {
      const row = db.prepare('SELECT id,role,expires,fingerprint FROM devices WHERE id=? AND revoked IS NULL AND expires>?')
        .get(parts[1],Date.now())
      if (!timingSafeEqual(digest(parts[2]),row?.fingerprint ?? Buffer.alloc(32)) || !row || !roles.includes(row.role)) return null
      const changed = db.prepare('UPDATE devices SET used=? WHERE id=? AND revoked IS NULL AND expires>?')
        .run(Date.now(),row.id,Date.now()).changes
      return changed ? { actor:row.id, role:row.role, expires:row.expires } : null
    })
  }

  active(identity) {
    return this.use(db => !!db.prepare('SELECT 1 FROM devices WHERE id=? AND role=? AND revoked IS NULL AND expires>?')
      .get(identity.actor,identity.role,Date.now()))
  }
}

function outcome(status) {
  return status == null ? 'started' : status < 400 ? 'success' : [401,403,429].includes(status) ? 'denied' : 'failed'
}

export async function accessCommand(home, args, flags) {
  const [op,id] = args
  const fields = { grant:['name','role','days'], devices:[], revoke:[], audit:['limit','before'] }
  validate(Object.hasOwn(fields,op) && args.length === (op==='revoke'?2:1) &&
    Object.keys(flags).every(k=>['home','json',...fields[op]].includes(k)), 'Invalid web subcommand or arguments. See --help.')
  await load(home)
  const store = new AccessStore(home)
  const seq = store.record({source:'cli',actor:'local',role:'owner'},op,id)
  try {
    const result = op==='grant' ? store.grant(flags.name,flags.role,Number(flags.days ?? 30))
      : op==='revoke' ? store.revoke(id) : op==='devices' ? store.devices()
      : store.audit(Number(flags.limit ?? 60),Number(flags.before ?? seq))
    store.finish(seq,200,result.id)
    return result
  } catch(e) {
    store.finish(seq,e.httpCode ?? 500)
    throw e
  }
}
