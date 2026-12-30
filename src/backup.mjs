// SPDX-License-Identifier: MIT
import { createHash, randomUUID } from 'node:crypto'
import { createReadStream } from 'node:fs'
import { copyFile, lstat, mkdir, readFile, readdir, realpath, rename, rm, unlink } from 'node:fs/promises'
import { isAbsolute, join, relative, resolve, sep } from 'node:path'
import { lockHome, save, validate, version } from './profile.mjs'

const databases = ['runtime.sqlite', 'memory.sqlite', 'tasks.sqlite', 'telegram.sqlite', 'chat-models.sqlite']
const files = ['config.json', ...databases]
// A trial runs offline with respect to local request intake. Keep channel
// cursors and the knowledge index in that transaction, never in a user-initiated
// time-travel restore. Device login, ACLs and phone enrollment stay in place.
const upgradeDatabases = [...databases, 'channels.sqlite', 'knowledge.sqlite']
const upgradeFiles = ['config.json', ...upgradeDatabases]
const trialScope = 'runtime-v2'
const liveFiles = scope => ['config.json', ...(scope === trialScope ? upgradeDatabases : databases)
  .flatMap(name => [name, name + '-wal', name + '-shm', name + '-journal'])]
const validId = /^\d{13}-[a-f0-9]{16}$/
const unique = () => Date.now() + '-' + randomUUID().replaceAll('-', '').slice(0, 16)
const json = async path => JSON.parse(await readFile(path, 'utf8'))
const stat = path => lstat(path).catch(e => { if (e.code !== 'ENOENT') throw e })
const profile = async home => {
  const path = await realpath(home)
  return createHash('sha256').update(process.platform === 'win32' ? path.toLowerCase() : path).digest('hex')
}

async function file(path) {
  const info = await stat(path)
  if (info && (!info.isFile() || info.nlink !== 1)) throw new Error('Refusing linked or non-regular backup data.')
  return info
}

async function folder(path, create = false) {
  if (create) await mkdir(path, { mode: 0o700 }).catch(e => { if (e.code !== 'EEXIST') throw e })
  if (!(await stat(path))?.isDirectory()) throw new Error('Expected a local, unlinked directory.')
  return path
}

async function digest(path) {
  const hash = createHash('sha256')
  for await (const chunk of createReadStream(path)) hash.update(chunk)
  return hash.digest('hex')
}

async function database(path, readOnly, fn) {
  const { DatabaseSync } = await import('node:sqlite')
  const db = new DatabaseSync(path, { readOnly })
  try {
    db.exec('PRAGMA trusted_schema=OFF; PRAGMA busy_timeout=2000')
    return await fn(db)
  } finally { db.close() }
}

function check(db) {
  const result = db.prepare('PRAGMA quick_check').all()
  if (result.length !== 1 || result[0].quick_check !== 'ok') throw new Error('Database integrity check failed.')
}

export async function verifyRuntimeDatabases(home) {
  for (const name of upgradeDatabases) {
    const path = join(home, name)
    if (!await file(path)) {
      if (['runtime.sqlite','memory.sqlite','tasks.sqlite','chat-models.sqlite','channels.sqlite'].includes(name))
        throw Error('Required runtime database is unavailable.')
      continue
    }
    await database(path, true, check)
  }
}

function directory(home, external) { return external ? resolve(external) : join(home, 'backups') }

async function metadata(root, id) {
  if (!validId.test(id)) throw new Error('Invalid backup ID.')
  const path = await folder(join(root, id))
  if (!await file(join(path, 'manifest.json'))) throw new Error('Missing backup manifest.')
  const m = await json(join(path, 'manifest.json'))
  const allowed = m.scope === trialScope && m.kind === 'upgrade' ? upgradeFiles : files
  if (m.format !== 1 || m.id !== id || m.product !== 'opencot-agent' ||
      (m.scope !== undefined && allowed !== upgradeFiles) ||
      !m.files?.['config.json'] || Object.keys(m.files).some(x => !allowed.includes(x)) ||
      (await readdir(path)).some(n => n !== 'manifest.json' && !Object.hasOwn(m.files, n))) {
    throw new Error('Invalid backup manifest.')
  }
  return m
}

export async function listBackups(home, external) {
  const root = directory(home, external)
  if (!await stat(root)) return []
  await folder(root)
  const items = []
  for (const id of (await readdir(root)).filter(x => validId.test(x)).sort().reverse()) {
    try {
      const { kind, created, version, files } = await metadata(root, id)
      items.push({ id, kind, created, version, bytes: Object.values(files).reduce((n, f) => n + f.size, 0) })
    } catch { items.push({ id, invalid: true }) }
  }
  return items
}

export async function verifyBackup(home, id, external) {
  const root = await folder(directory(home, external))
  const m = await metadata(root, id)
  if (m.profile !== await profile(home)) throw new Error('Backup belongs to another profile path.')
  const path = join(root, id)
  for (const [name, expected] of Object.entries(m.files)) {
    const source = join(path, name)
    const info = await file(source)
    if (!info || info.size !== expected.size || await digest(source) !== expected.sha256) {
      throw new Error('Backup checksum mismatch for ' + name)
    }
    if (name === 'config.json') validate(await json(source))
    else {
      for (const suffix of ['-wal', '-shm', '-journal']) {
        if (await stat(source + suffix)) throw new Error('Unexpected journal in backup.')
      }
      await database(source, true, check)
    }
  }
  return m
}

// A restored snapshot is historical, even for a runtime rollback. Its
// in-flight inverses can never authorize modifying the live worktree.
function retireChangeJournals(db){
  const exists=name=>db.prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?").get(name)
  if(exists('project_changes')){
    const fields=new Set(db.prepare('PRAGMA table_info(project_changes)').all().map(c=>c.name))
    const wipe=['original','file','root_key'].filter(f=>fields.has(f)).map(f=>','+f+'=NULL').join('')
    db.exec("UPDATE project_changes SET state='unknown'"+wipe+" WHERE state IN ('applying','verifying','rolling-back')")
  }
  if(exists('project_change_single'))db.exec('DELETE FROM project_change_single')
  if(exists('change_points'))db.exec("DELETE FROM change_points WHERE kind='undoing'")
}

// The caller holds the profile lock. The SQLite backup API includes committed
// WAL frames without copying volatile shared-memory or journal files.
export async function createBackup(home, kind = 'manual', external, runtime = version) {
  const root = await folder(directory(home, external), true)
  const config = validate(await json(join(home, 'config.json')))
  const workspace = await realpath(config.workspace).catch(() => config.workspace)
  const rel = relative(workspace, await realpath(root))
  if (!isAbsolute(rel) && rel !== '..' && !rel.startsWith('..' + sep)) {
    throw new Error('Keep backups outside the model workspace.')
  }
  const id = unique()
  const draft = join(root, '.tmp-' + id)
  await mkdir(draft, { mode: 0o700 })
  const m = { id, format: 1, product: 'opencot-agent', version: runtime, kind,
    ...(kind === 'upgrade' && { scope: trialScope }),
    profile: await profile(home), created: new Date().toISOString(), files: {} }
  try {
    const { backup } = await import('node:sqlite')
    for (const name of kind === 'upgrade' ? upgradeFiles : files) {
      const source = join(home, name), dest = join(draft, name)
      if (!await file(source)) {
        if (name === 'config.json') throw new Error('Initialize the profile first.')
        continue
      }
      if (name === 'config.json') {
        await copyFile(source, dest)
        validate(await json(dest))
      } else {
        await database(source, true, db => backup(db, dest))
        await database(dest, false, db => {
          db.exec('PRAGMA journal_mode=DELETE')
          // Short-lived local inverses should not travel with user backups.
          // An upgrade snapshot is used only to roll back the runtime trial.
          if(name==='tasks.sqlite'){
            db.exec('PRAGMA secure_delete=ON')
            retireChangeJournals(db)
            if(kind!=='upgrade'&&db.prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='change_points'").get())
              db.exec('DELETE FROM change_points')
          }
          check(db)
        })
      }
      m.files[name] = { size: (await file(dest)).size, sha256: await digest(dest) }
    }
    await save(join(draft, 'manifest.json'), m)
    await rename(draft, join(root, id))
    return { id, kind, created: m.created, path: join(root, id), files: Object.keys(m.files) }
  } catch (e) {
    await rm(draft, { recursive: true, force: true }).catch(() => {})
    throw e
  }
}

export async function dailyBackup(home, runtime) {
  const item = await createBackup(home, 'daily', undefined, runtime)
  const items = (await listBackups(home)).filter(x => x.kind === 'daily')
  for (const old of items.slice(7)) {
    const m = await verifyBackup(home, old.id)
    if (m.kind !== 'daily') continue
    const path = join(home, 'backups', old.id)
    const names = [...Object.keys(m.files), 'manifest.json']
    if ((await readdir(path)).every(n => names.includes(n))) await rm(path, { recursive: true })
  }
  return item
}

// Never replay queued external actions or re-authorize a revoked owner when
// rolling a profile back in time. An upgrade trial is restored before intake.
async function quarantine(home, draft, m) {
  const old = await json(join(draft, 'config.json'))
  const current = await json(join(home, 'config.json')).catch(() => null)
  if (old.telegram && (!current?.telegram || ['id', 'ownerId', 'botId'].some(k => old.telegram[k] !== current.telegram[k]))) {
    throw new Error('The backup contains a different Telegram binding. Restore cannot reinstate a revoked owner.')
  }
  if (m.files['tasks.sqlite']) await database(join(draft, 'tasks.sqlite'), false, db => {
    db.exec("UPDATE tasks SET state='paused' WHERE state='active';" +
      "UPDATE occurrences SET notice='cancelled' WHERE notice='pending';" +
      "UPDATE occurrences SET state='interrupted',finished=unixepoch()*1000 WHERE state IN ('running','queued','cancelling')")
  })
  if (m.files['tasks.sqlite']) await database(join(draft,'tasks.sqlite'),false,db=>{
    const exists=name=>db.prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?").get(name)
    // Revoke all outstanding workflow capabilities on restore, even when the
    // restored snapshot predates a real external effect.
    if(exists('owner_profile'))db.exec("UPDATE owner_profile SET mode='local',channel='',binding='',dm=''")
    if(exists('owner_notice'))db.exec('DELETE FROM owner_notice')
    if(exists('owner_review')){
      db.exec("UPDATE work_log SET state='uncertain' WHERE id IN (SELECT run FROM owner_review WHERE state IN ('approved','pending','deferred'));"+
        "INSERT INTO owner_events(scope,id,at,kind,via) SELECT scope,id,unixepoch()*1000,'uncertain','restore' FROM owner_review WHERE state IN ('approved','pending','deferred');"+
        "UPDATE owner_review SET state='uncertain',updated=unixepoch()*1000,via='restore',route=NULL,dispatch=NULL WHERE state IN ('approved','pending','deferred')")
    }
    if(exists('workflows'))db.exec("UPDATE workflows SET state='cancelled' WHERE state NOT IN ('completed','cancelled')")
    if(exists('plans')) db.exec("UPDATE plans SET state='interrupted' WHERE state IN ('running','queued','cancelling')")
    if(exists('facts')) db.exec("UPDATE facts SET state='review' WHERE state='shared'")
    if(exists('reflection_policy')) db.exec("UPDATE reflection_policy SET active=0")
    if(exists('review_settings')) db.exec("UPDATE review_settings SET enabled=0")
    db.exec("CREATE TABLE IF NOT EXISTS review_restore_pause(paused INTEGER)")
    if(exists('studio_runs')) db.exec("UPDATE studio_runs SET state='interrupted',reason='已从备份恢复，请核对后继续。' WHERE state IN ('running','queued');"+
      "UPDATE studio_runs SET state='cancelled',reason='已从备份恢复，旧的工具确认已作废。' WHERE state IN ('approval','receipt');"+
      "UPDATE studio_runs SET state='uncertain',reason='备份时工具正在运行，请检查实际结果。' WHERE state='tool_running';"+
      "UPDATE studio_runs SET state='cancelled' WHERE state='cancelling'")
    if(exists('goal_follow')) db.exec("UPDATE goal_follow SET state='paused',revision=revision+1 WHERE state='active'")
    if(exists('dispatch_log'))db.exec("UPDATE dispatch_log SET state='interrupted',reason='来自备份，请手动核对。' WHERE state IN ('running','queued','reply','waiting','sending','cancelling');DELETE FROM dispatch_shares")
    if(exists('library_meta'))db.exec("UPDATE library_meta SET body=json_remove(body,'$.tree');UPDATE library_docs SET disk=NULL")
    if(exists('fleet_records'))db.exec(
      "DELETE FROM fleet_records WHERE kind='node' OR (kind='config' AND id='link');"+
      "UPDATE fleet_records SET body=json_remove(json_set(body,'$.enabled',json('false')),'$.grant','$.revision') WHERE kind IN ('skill','schedule');"+
      "UPDATE fleet_records SET body=json_set(body,'$.state','uncertain','$.reason','已从备份恢复，请人工核对。') "+
      "WHERE kind='job' AND json_extract(body,'$.state') NOT IN ('completed','failed','cancelled','paused','uncertain')")
    if(exists('goal_routes')) db.exec("UPDATE goal_routes SET enabled=0")
    if(exists('project_grants'))db.exec("DELETE FROM project_grants;DELETE FROM project_claims;UPDATE owner_projects SET session=NULL,wake=NULL,phase='sleep' WHERE phase!='archived'")
    // Terminal identity and live observations cannot be transported by a backup.
    if(exists('board_links'))db.exec('DELETE FROM board_links')
    if(exists('board_terminals'))db.exec('DELETE FROM board_terminals')
    if(exists('project_boards'))db.exec("UPDATE project_boards SET body=json_set(body,'$.external',json('[]')),revision=lower(hex(randomblob(16)))")
    if(exists('project_sources'))db.exec("DELETE FROM project_sources;DELETE FROM project_audience;DELETE FROM project_context;DELETE FROM project_decisions WHERE state IN ('pending','conflict')")
    if(exists('tool_learning'))db.exec("DELETE FROM tool_learning;DELETE FROM tool_skills WHERE json_extract(body,'$.active')=0;"+
      "UPDATE tool_skills SET body=json_remove(body,'$.trial')")
    if(exists('skill_processes'))db.exec('DELETE FROM skill_processes')
    if(exists('execution_engines'))db.exec('DELETE FROM execution_engines')
    if(exists('change_checks'))db.exec('DELETE FROM change_checks')
    if(exists('change_points'))db.exec('DELETE FROM change_points')
    if(exists('change_proofs'))db.exec('DELETE FROM change_proofs')
    if(exists('local_mcp'))db.exec('DELETE FROM local_mcp')
    if(exists('external_packages'))db.exec("UPDATE external_packages SET enabled=0,generation=lower(hex(randomblob(16)))")
    if(exists('skill_routines'))db.exec("UPDATE skill_routines SET state='paused' WHERE state='active'")
    if(exists('skill_trials'))db.exec('DELETE FROM skill_trials')
    if(exists('skill_learning'))db.exec('UPDATE skill_learning SET enabled=0')
    if(exists('skills')) db.exec("UPDATE skills SET enabled=0")
  })
  if (m.files['telegram.sqlite']) await database(join(draft, 'telegram.sqlite'), false, db => {
    db.exec("UPDATE inbox SET state='done',code=NULL,expires=NULL WHERE state!='done';" +
      "UPDATE outbox SET state='cancelled' WHERE state!='sent'")
  })
  if (old.telegram) {
    old.telegram.since = Math.max(current.telegram.since, Math.floor(Date.now() / 1000) + 1)
    await save(join(draft, 'config.json'), old)
  }
}

async function undo(home, journal) {
  const managed = liveFiles(journal.scope)
  if (!validId.test(journal.id) || !Array.isArray(journal.originals) ||
      (journal.scope !== undefined && journal.scope !== trialScope) ||
      !journal.originals.every(n => managed.includes(n))) throw new Error('Invalid recovery record.')
  const saved = await folder(join(home, 'before-' + journal.id))
  for (const name of managed) {
    const old = join(saved, name), current = join(home, name)
    if (await file(old)) {
      if (await file(current)) await unlink(current)
      await rename(old, current)
    } else if (!journal.originals.includes(name) && await file(current)) await unlink(current)
  }
  await unlink(join(home, 'restore.pending'))
}

export async function recover(home) {
  const path = join(home, 'restore.pending')
  if (!await file(path)) return { recovered: false }
  await undo(home, await json(path))
  return { recovered: true }
}

export async function restoreBackup(home, id, { external, trial = false } = {}) {
  const m = await verifyBackup(home, id, external)
  if (trial && m.kind !== 'upgrade') throw new Error('Expected an upgrade snapshot.')
  const scope = trial ? m.scope : undefined
  const managed = liveFiles(scope)
  const names = Object.keys(m.files).filter(name => managed.includes(name))
  const tx = unique(), saved = join(home, 'before-' + tx), draft = join(home, '.restore-' + tx)
  const pending = join(home, 'restore.pending')
  if (await stat(pending)) throw new Error('Run backup recover first.')
  await mkdir(draft, { mode: 0o700 })
  try {
    for (const name of names) {
      const meta = m.files[name]
      const dest = join(draft, name)
      await copyFile(join(directory(home, external), id, name), dest)
      if (await digest(dest) !== meta.sha256) throw new Error('Backup changed during restore.')
    }
    if(m.files['tasks.sqlite'])await database(join(draft,'tasks.sqlite'),false,retireChangeJournals)
    if (!trial) await quarantine(home, draft, m)
    const originals = []
    for (const name of managed) if (await file(join(home, name))) originals.push(name)
    await mkdir(saved, { mode: 0o700 })
    const journal = { id: tx, originals, scope }
    await save(pending, journal)
    try {
      for (const name of originals) await rename(join(home, name), join(saved, name))
      for (const name of names) await rename(join(draft, name), join(home, name))
      await unlink(pending)
    } catch (e) { await undo(home, journal); throw e }
    return { restored: id, previous: saved, tasksPaused: !trial }
  } finally { await rm(draft, { recursive: true, force: true }).catch(() => {}) }
}

export async function offlineBackup(home, action, id, external) {
  if (action === 'restore') await mkdir(home, { recursive: true, mode: 0o700 })
  const unlock = await lockHome(home, action === 'recover')
  try {
    if (action === 'recover') return await recover(home)
    if (action === 'restore') return await restoreBackup(home, id, { external })
    return await createBackup(home, 'manual', external)
  } finally { unlock() }
}
