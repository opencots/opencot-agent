// SPDX-License-Identifier: MIT
import {basename} from 'node:path'

const uuid=s=>typeof s==='string'&&/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i.test(s)
const check=(value,message='工作区归属已变化，请刷新后重新操作。')=>{if(!value)throw Error(message)}
const same=(a,b)=>a&&b&&a.project===b.project&&a.registration===b.registration&&a.fingerprint===b.fingerprint&&a.path===b.path
const asDirectory=owner=>({project:owner.projectId,path:owner.path,registration:owner.registration,fingerprint:owner.fingerprint,access:'write'})
const retired='此会话仅可查看历史记录。请在当前归属工作区新建会话。'
export const ownershipAction=action=>['ownership','bind-owner','move-owner','grant-directory','revoke-directory','retire-legacy-project'].includes(action)

// The instance has one home, while each additional directory is a revocable
// file capability. Only the local owner pipe can change either. The home is
// never inferred from a session, a display name or the last directory used.
export class WorkspaceOwnership {
  constructor(tasks){
    this.tasks=tasks
    this.db=tasks.db
    this.profile=tasks.profile
    this.version=0
    this.db.exec(`
      CREATE TABLE IF NOT EXISTS workbench_ownership(
        profile TEXT PRIMARY KEY,agentUid TEXT NOT NULL,projectId TEXT NOT NULL,
        path TEXT NOT NULL,registration TEXT NOT NULL,fingerprint TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS workbench_directories(
        profile TEXT NOT NULL,project TEXT NOT NULL,path TEXT NOT NULL,
        registration TEXT NOT NULL,fingerprint TEXT NOT NULL,access TEXT NOT NULL CHECK(access IN ('read','write')),
        PRIMARY KEY(profile,project));
      CREATE TABLE IF NOT EXISTS workbench_thread_access(
        thread TEXT PRIMARY KEY,project TEXT NOT NULL,path TEXT NOT NULL,
        registration TEXT NOT NULL,fingerprint TEXT NOT NULL,access TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS workbench_retired_threads(thread TEXT PRIMARY KEY);
      CREATE TABLE IF NOT EXISTS workbench_retired_projects(
        profile TEXT NOT NULL,project TEXT NOT NULL,PRIMARY KEY(profile,project))`)
  }
  current(){
    return this.db.prepare('SELECT agentUid,projectId,path,registration,fingerprint FROM workbench_ownership WHERE profile=?').get(this.profile)
  }
  home(){
    const owner=this.current()
    if(!owner)return
    const root=asDirectory(owner)
    this.tasks.folders.checkDesktop(root)
    return root
  }
  grants(){
    return this.db.prepare('SELECT project,path,registration,fingerprint,access FROM workbench_directories WHERE profile=? ORDER BY rowid').all(this.profile)
  }
  directory(projectId){
    const owner=this.current()
    if(!owner)return
    if(owner.projectId===projectId)return this.home()
    const row=this.db.prepare('SELECT project,path,registration,fingerprint,access FROM workbench_directories WHERE profile=? AND project=?').get(this.profile,projectId)
    if(row)this.tasks.folders.checkDesktop(row)
    return row
  }
  view(){
    const owner=this.current()
    return {projectId:owner?.projectId,directories:this.grants().map(({project,path,access})=>({projectId:project,label:basename(path),path,access}))}
  }
  matches(d){
    if(!d||d.historyOnly)return false
    const owner=this.current()
    // Older standalone clients retain their independent roots. A project
    // explicitly retired during migration cannot be restored by an old sync.
    if(!owner)return !this.db.prepare('SELECT 1 FROM workbench_retired_projects WHERE profile=? AND project=?').get(this.profile,d.project)
    return same(asDirectory(owner),{...d,path:d.path??owner.path})
  }
  validateTurn(d){
    check(this.matches(d),retired)
    this.tasks.folders.checkDesktop(d)
    if(!d.working)return d.path
    const grant=this.directory(d.working.project)
    check(same(grant,d.working)&&grant.access===d.working.access,retired)
    return grant.path
  }
  allowsThread(owner,folder,workspace,agentUid){
    return !owner||(folder==='base'&&workspace==='agent'&&(!agentUid||agentUid===owner.agentUid))
  }
  validateThread(binding){
    check(this.allowsThread(this.current(),binding.folder,binding.workspace,binding.uid)&&!binding.historyOnly,retired)
    if(binding.directory)this.validateTurn(binding.directory)
  }
  attach(d,directoryId){
    if(directoryId!==undefined){
      check(uuid(directoryId)&&directoryId!==d.project)
      d.working=this.directory(directoryId)
      check(d.working,'该工作目录尚未授权。')
    }
    this.validateTurn(d)
    return d
  }
  working(name){
    return this.db.prepare('SELECT project,path,registration,fingerprint,access FROM workbench_thread_access WHERE thread=?').get(name)
  }
  historyOnly(name){
    return !!this.db.prepare('SELECT 1 FROM workbench_retired_threads WHERE thread=?').get(name)
  }
  describe(name,item,owner=this.current()){
    if(!item.projectId)return item
    if(!owner){
      if(this.historyOnly(name))item.historyOnly=true
      return item
    }
    const working=this.working(name)
    if(working)item.directoryId=working.project
    if(item.projectId!==owner.projectId||this.historyOnly(name)){
      item.historyOnly=true
      item.priorProjectId??=item.projectId
      item.projectId=owner.projectId
      item.projectName=basename(owner.path)
    }
    return item
  }
  command(core,action,o,busy,creating){
    const previous=this.current()
    check(uuid(o.agentUid)&&o.agentUid===core.assistant?.agentUid&&(!previous||previous.agentUid===o.agentUid))
    if(action==='ownership')return this.view()
    check(uuid(o.projectId))
    const ownerChange=action==='move-owner'||action==='bind-owner'
    let root,grant
    const retire=action==='retire-legacy-project'
    if(retire){
      // A one-time local cleanup for pre-ownership catalogs. This must never
      // be usable to detach an owned Agent without choosing a new home.
      check(!previous&&o.confirm===true)
      root=this.tasks.folders.desktopRoot(o.projectRoot,o.projectId)
      check(this.db.prepare('SELECT 1 FROM project_experts WHERE profile=? AND project=? AND registration=? AND fingerprint=?')
        .get(this.profile,root.project,root.registration,root.fingerprint))
    }else if(ownerChange){
      if(action==='move-owner')check(previous&&previous.projectId===o.fromProjectId&&previous.projectId!==o.projectId&&o.confirm===true,
        '迁移必须指定当前归属、不同的目标工作区并确认。')
      else check(!previous||previous.projectId===o.projectId,'此 Agent 已有归属工作区，请使用迁移。')
      root=this.tasks.folders.desktopRoot(o.projectRoot,o.projectId)
      if(previous&&action==='bind-owner'){
        check(same(asDirectory(previous),root))
        return this.view()
      }
    }else{
      check(previous&&previous.projectId===o.projectId&&uuid(o.directoryId)&&o.directoryId!==o.projectId)
      grant=this.grants().find(r=>r.project===o.directoryId)
      if(action==='grant-directory'){
        this.home()
        root=this.tasks.folders.desktopRoot(o.directoryRoot,o.directoryId)
        check(root.path!==previous.path&&(!grant||same(grant,root)),'工作目录身份已变化，请先撤销旧授权。')
        const access=o.access??grant?.access??'read'
        check(access==='read'||access==='write')
        if(grant?.access===access)return this.view()
        root.access=access
      }else if(!grant)return this.view()
    }
    check(!busy?.size&&!creating?.size&&!this.tasks.ownerWork?.live?.size,'Agent 正忙，请在当前任务结束后再操作。')
    this.db.exec('SAVEPOINT workspace_ownership')
    try{
      if(retire){
        this.db.prepare('INSERT OR IGNORE INTO workbench_retired_projects VALUES(?,?)').run(this.profile,root.project)
        this.db.prepare(`INSERT OR IGNORE INTO workbench_retired_threads
          SELECT t.name FROM workbench_threads t JOIN workbench_thread_projects p ON p.thread=t.name
          WHERE t.profile=? AND p.project=?`).run(this.profile,root.project)
      }else if(ownerChange){
        this.db.prepare('INSERT OR REPLACE INTO workbench_ownership VALUES(?,?,?,?,?,?)')
          .run(this.profile,o.agentUid,root.project,root.path,root.registration,root.fingerprint)
        // Retire the authority, never the conversation. Returning to an old
        // workspace does not silently reactivate its threads or package pins.
        this.db.prepare(`INSERT OR IGNORE INTO workbench_retired_threads
          SELECT t.name FROM workbench_threads t JOIN workbench_thread_projects p ON t.name=p.thread
          LEFT JOIN workbench_thread_roots r ON r.thread=t.name
          WHERE t.profile=? AND (p.project<>? OR (r.thread IS NOT NULL AND (r.registration<>? OR r.fingerprint<>? OR r.path<>?)))`)
          .run(this.profile,root.project,root.registration,root.fingerprint,root.path)
        this.db.prepare('DELETE FROM workbench_directories WHERE profile=?').run(this.profile)
        if(previous)this.tasks.support?.ownershipChanged?.(previous,this.current())
      }else{
        if(grant){
          this.db.prepare(`INSERT OR IGNORE INTO workbench_retired_threads
            SELECT a.thread FROM workbench_thread_access a JOIN workbench_threads t ON t.name=a.thread WHERE t.profile=? AND a.project=?`)
            .run(this.profile,o.directoryId)
          this.db.prepare('DELETE FROM workbench_directories WHERE profile=? AND project=?').run(this.profile,o.directoryId)
          this.tasks.support?.directoryRevoked?.(o.directoryId)
        }
        if(root)this.db.prepare('INSERT INTO workbench_directories VALUES(?,?,?,?,?,?)')
          .run(this.profile,root.project,root.path,root.registration,root.fingerprint,root.access)
      }
      const result=this.view()
      this.db.exec('RELEASE workspace_ownership')
      this.version++
      return result
    }catch(error){
      this.db.exec('ROLLBACK TO workspace_ownership; RELEASE workspace_ownership')
      throw error
    }
  }
}
