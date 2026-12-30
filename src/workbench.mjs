// SPDX-License-Identifier: MIT
import {createHash,createHmac,randomUUID} from 'node:crypto'
import {basename} from 'node:path'
import {ProjectExperts} from './project-experts.mjs'
import {projectRecoveryControls} from './project-recovery-controls.mjs'
import {ProjectReferences} from './project-references.mjs'
import {ProjectBoard,externalWaiting} from './project-board.mjs'
import {contracts,negotiate} from './project-contracts.mjs'
import {expertInsights} from './expert-pages.mjs'
import {listGuestKnowledge} from './guest-knowledge.mjs'
import {manageAssistant} from './assistant.mjs'
import {checkSession,namedSessions} from './workspace.mjs'
import {SessionActions,sessionAction} from './session-actions.mjs'
import {WorkspaceOwnership,ownershipAction} from './workspace-ownership.mjs'
import {matchesResume} from './chat-recovery.mjs'
import {ownerAttention} from './owner-attention.mjs'
import {replyStore} from './workbench-reply.mjs'

const check=(ok,message='工作区或会话已变化，请重新连接。')=>{if(!ok)throw Error(message)}
const uuid=s=>typeof s==='string'&&/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i.test(s)
const reserved=name=>/^wb-[a-f0-9]{32}$/i.test(name)

// Only the local owner publishes a root. A paired device can follow an opaque
// new-chat entry for that exact root. It cannot supply paths or agent IDs.
export class Workbench {
  constructor(tasks,inbox,models){
    this.inbox=inbox
    this.models=models
    this.experts=new ProjectExperts(tasks,models)
    this.tasks=tasks
    this.revision=randomUUID()
    this.db=tasks.db
    this.replies=replyStore(this.db)
    this.profile=tasks.profile
    this.db.exec('CREATE TABLE IF NOT EXISTS workbench_instances(profile TEXT PRIMARY KEY,id TEXT NOT NULL UNIQUE);'+
      'CREATE TABLE IF NOT EXISTS workbench_threads(name TEXT PRIMARY KEY,profile TEXT NOT NULL,folder TEXT NOT NULL,workspace TEXT NOT NULL,uid TEXT,title TEXT NOT NULL,changed INTEGER NOT NULL);'+
      'CREATE INDEX IF NOT EXISTS workbench_by_profile ON workbench_threads(profile,changed DESC);'+
      'CREATE TABLE IF NOT EXISTS workbench_thread_projects(thread TEXT PRIMARY KEY,project TEXT NOT NULL,label TEXT NOT NULL);'+
      // Keep directory authority separate from old, label-only project rows.
      'CREATE TABLE IF NOT EXISTS workbench_thread_roots(thread TEXT PRIMARY KEY,path TEXT NOT NULL,fingerprint TEXT NOT NULL,registration TEXT NOT NULL)')
    this.db.prepare('INSERT OR IGNORE INTO workbench_instances VALUES(?,?)').run(this.profile,randomUUID())
    this.instance=this.db.prepare('SELECT id FROM workbench_instances WHERE profile=?').get(this.profile).id
    this.device=this.instance.replaceAll('-','').slice(-16)
    this.db.exec('CREATE TABLE IF NOT EXISTS workbench_mobile_cursor(slot TEXT PRIMARY KEY,previous TEXT NOT NULL)')
    this.creating=new Map()
    this.ownership=new WorkspaceOwnership(tasks)
    this.experts.ownership=this.ownership
    this.actions=new SessionActions(this)
    this.board=new ProjectBoard(this)
    this.references=new ProjectReferences(this)
    tasks.externalWaiting=core=>externalWaiting(tasks,core)
  }
  scope(name){
    if(!reserved(name))return
    const row=this.db.prepare('SELECT * FROM workbench_threads WHERE name=? AND profile=?').get(name,this.profile)
    check(row)
    const folders=this.tasks.folders
    const path=folders.check(folders.roots().find(f=>f.id===row.folder))
    const directory=this.db.prepare('SELECT p.project,d.path,d.fingerprint,d.registration FROM workbench_thread_roots d '+
      'JOIN workbench_thread_projects p ON p.thread=d.thread WHERE d.thread=?').get(name)
    const historyOnly=this.ownership.historyOnly(name)
    if(directory){
      check(row.workspace==='agent'&&row.folder==='base'&&uuid(row.uid))
      const working=this.ownership.working(name)
      if(working)directory.working=working
      if(historyOnly)directory.historyOnly=true
    }
    const app=this.experts.cot.find(name)
    if(app){
      check(directory&&app.owner===row.uid&&app.project===directory.project&&
        app.registration===directory.registration&&app.fingerprint===directory.fingerprint)
      directory.cotSession=name
    }
    // Reading history and receipts remains possible when a disk is offline.
    return {...row,path,folderName:basename(directory?.working?.path??directory?.path??path),directory,...(historyOnly?{historyOnly:true}:{})}
  }
  saveDirectory(name,directory){
    this.ownership.validateTurn(directory)
    this.db.prepare('INSERT INTO workbench_thread_roots(thread,path,fingerprint,registration) VALUES(?,?,?,?)')
      .run(name,directory.path,directory.fingerprint,directory.registration)
    const work=directory.working
    if(work)this.db.prepare('INSERT INTO workbench_thread_access VALUES(?,?,?,?,?,?)')
      .run(name,work.project,work.path,work.registration,work.fingerprint,work.access)
  }
  touch(name){
    this.db.prepare('UPDATE workbench_threads SET changed=? WHERE name=? AND profile=?').run(Date.now(),name,this.profile)
  }
  // Separate authentication scope from the changing model and transcript
  // revisions. A rename or a service restart must not orphan an accepted turn.
  draftScope(core,device,name){
    const thread=name&&this.scope(name)
    return createHash('sha256').update(JSON.stringify([this.instance,core.assistant?.agentUid,
      this.getOwnerAccount?.(),device,this.ownership.current(),name,thread?.folder,thread?.workspace,
      thread?.uid,thread?.directory])).digest('hex')
  }
  published(core,pairedDevice){
    const shortcuts=pairedDevice?this.shortcuts(core,pairedDevice):[]
    // Match the same registered directory as the paired new-chat shortcut.
    // The group key survives the first send and never authorizes a request.
    const directoryKey=r=>JSON.stringify([r.project,r.registration,r.fingerprint,r.path,r.working?.project])
    const groups=new Map()
    const published=shortcuts.map(({name,title,slot,directory})=>{
      const projectGroup={key:slot.slice(0,32),label:directory.label}
      groups.set(directoryKey(directory),projectGroup)
      return {name,title,shortcut:true,projectGroup}
    })
    const rows=this.db.prepare('SELECT t.name,t.title,t.workspace,t.uid,t.folder,t.changed,p.project,d.registration,d.fingerprint,d.path '+
      'FROM workbench_threads t LEFT JOIN workbench_thread_projects p ON p.thread=t.name '+
      'LEFT JOIN workbench_thread_roots d ON d.thread=t.name WHERE t.profile=? ORDER BY t.changed DESC').all(this.profile)
    const roots=new Set(this.tasks.folders.roots().map(f=>f.id))
    for(const r of rows){
      if(!roots.has(r.folder)||!this.inbox.visible(r.name))continue
      const entry={name:r.name,title:r.title,updated:new Date(r.changed).toISOString()}
      if(groups.size&&r.workspace==='agent'&&r.folder==='base'&&r.uid===core.assistant?.agentUid&&r.path){
        const group=!this.ownership.historyOnly(r.name)&&groups.get(directoryKey({...r,working:this.ownership.working(r.name)}))
        if(group)entry.projectGroup=group
      }
      published.push(entry)
    }
    return published
  }
  manage(session,action,options,busy){
    this.inbox.checkVisible(session)
    const thread=this.scope(session)
    // A deferred owner approval can still be pending after the turn finishes.
    const running=busy.has(session)||this.tasks.ownerWork?.live.has(session)||
      (options?.archived===true&&this.tasks.ownerWork&&this.db.prepare(
        "SELECT 1 FROM owner_review WHERE scope=? AND session=? AND state IN ('pending','deferred') AND expires>? LIMIT 1")
        .get(this.profile,session,Date.now()))
    const result=this.inbox.update(session,action,options,thread?.title,!!running)
    this.revision=randomUUID()
    return result
  }
  // Existing Web clients already understand named sessions. Reading the list
  // or previewing a shortcut creates no chat. Only the first send binds it.
  shortcuts(core,device){
    const uid=core.assistant?.agentUid
    if(!uid||!/^[a-f0-9]{16}$/.test(device))return []
    const owner=this.ownership.current()
    let rows
    if(owner){
      if(uid!==owner.agentUid)return []
      const home={project:owner.projectId,path:owner.path,registration:owner.registration,fingerprint:owner.fingerprint,label:basename(owner.path)}
      rows=[home,...this.ownership.grants().map(working=>({...home,working,label:basename(working.path)}))]
    }else rows=this.db.prepare("SELECT p.project,p.label,d.path,d.registration,d.fingerprint,MAX(t.changed) AS changed "+
      "FROM workbench_threads t JOIN workbench_thread_projects p ON p.thread=t.name JOIN workbench_thread_roots d ON d.thread=t.name "+
      "WHERE t.profile=? AND t.uid=? AND t.workspace='agent' AND t.folder='base' GROUP BY p.project,d.registration,d.fingerprint,d.path ORDER BY changed DESC").all(this.profile,uid)
    return rows.filter(directory=>this.ownership.matches(directory)).map(directory=>{
      const key=[device,uid,directory.project,directory.registration,directory.fingerprint]
      const work=directory.working
      if(work)key.push(work.project,work.registration,work.fingerprint,work.access)
      const slot=createHmac('sha256',this.instance).update(JSON.stringify(key)).digest('hex')
      const cursor=this.db.prepare('SELECT previous FROM workbench_mobile_cursor WHERE slot=?').get(slot)
      const name='wb-'+createHmac('sha256',slot).update(cursor?.previous||'new').digest('hex').slice(0,32)
      const suffix=rows.some(d=>d!==directory&&d.label===directory.label)?' · '+slot.slice(0,6):''
      return {slot,name,directory,title:'＋ '+directory.label+suffix+' · 新会话（接续项目）'}
    })
  }
  draft(core,device,name){
    if(!reserved(name)||!this.inbox.visible(name)||this.db.prepare('SELECT 1 FROM workbench_threads WHERE name=?').get(name))return
    return this.shortcuts(core,device).find(row=>row.name===name)
  }
  async materialize(core,device,name){
    const draft=this.draft(core,device,name)
    if(!draft)return
    if(this.creating.has(name))return this.creating.get(name)
    const create=async()=>{
      const {directory,slot}=draft
      const projectRoot=this.tasks.folders.checkDesktop(directory)
      const requestId=name.slice(3).replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/,'$1-$2-$3-$4-$5')
      await this.command(core,null,'create-project',{instance:this.instance,folder:'base',workspaceId:'agent',
        projectId:directory.project,projectRoot,directoryId:directory.working?.project,agentUid:core.assistant.agentUid,requestId,title:'手机会话 '+name.slice(-6)},null,slot)
    }
    this.creating.set(name,create())
    try{await this.creating.get(name)}finally{this.creating.delete(name)}
  }
  async command(core,handle,action,o={},busy,mobileSlot){
    const folders=this.tasks.folders
    const instance=this.instance
    if(action==='catalog'){
      const {folders:rows}=await folders.manage(core,'list')
      check(rows.some(r=>r.id==='base'&&r.workspaceId==='agent'),'请先更新并启动本机 Agent。')
      return {instance,contracts,assistantUid:core.assistant?.agentUid,workspaceOwnership:true,attentionVersion:1,...this.tasks.support?.environment()&&{visitorInbox:true,visitorEvents:true,visitorApplications:true},
        folders:rows.map(({id,path,name,workspaceId,available})=>({id,path,name,workspaceId,available}))}
    }
    check(o.instance===instance,'连接的 Agent 实例已更换，请重新选择工作区。')
    if(action==='attention'){
      await this.models.refresh()
      return ownerAttention(this,core)
    }
    if(ownershipAction(action)){
      const previous=this.ownership.version
      const result=this.ownership.command(core,action,o,busy,this.creating)
      if(previous!==this.ownership.version)this.revision=randomUUID()
      return result
    }
    if(action==='register')check(!this.ownership.current(),'请从归属工作区授权工作目录。')
    const row=action==='register'?await folders.registerWorkspace(core,o.path):folders.roots().find(r=>r.id===o.folder)
    const path=folders.check(row)
    if(action==='open'||action==='register'){
      const {workspaceId,agents}=await folders.manage(core,'manage',{id:row.id,confirm:action==='register'||o.confirm===true})
      check(!o.workspaceId||o.workspaceId===workspaceId)
      this.db.prepare('UPDATE workbench_threads SET folder=? WHERE profile=? AND workspace=? AND folder<>?')
        .run(row.id,this.profile,workspaceId,row.id)
      const owner=this.ownership.current()
      return {instance,folder:row.id,workspaceId,rootPath:path,name:basename(path),
        agents:agents.filter(a=>this.ownership.allowsThread(owner,row.id,workspaceId,a.agentUid)),supportsProjectDirectory:true}
    }
    const workspaceId=o.workspaceId
    check(typeof workspaceId==='string'&&workspaceId)
    if(sessionAction(action))return this.actions.act(core,action,o,busy)
    if(o.session&&action!=='history'&&action!=='list')this.inbox.checkVisible(o.session)
    if(action==='cot-install'||action==='cot-preview'){
      check(row.id==='base'&&workspaceId==='agent'&&uuid(o.projectId)&&(action==='cot-preview'||o.confirm===true)&&
        core.assistant?.agentUid&&o.agentUid===core.assistant.agentUid&&reserved(o.session))
      const origin=this.scope(o.session)
      check(origin.uid===o.agentUid&&origin.directory?.project===o.projectId)
      const d=origin.directory
      this.ownership.validateTurn(d)
      check(!d.working,'请在归属工作区安装应用。')
      if(action==='cot-preview'){
        return this.experts.cot.preview(d,o.agentUid,o.bundle,o.cotProtocol===2)
      }
      const result=await this.experts.cot.install(d,o.agentUid,o.bundle,(requestId,title)=>
        this.command(core,handle,'create-project',{instance,folder:'base',workspaceId,agentUid:o.agentUid,
          projectId:d.project,projectRoot:d.path,requestId,title},busy),o)
      this.revision=randomUUID()
      return result
    }
    if(action==='sync-project-experts'){
      check(row.id==='base'&&workspaceId==='agent'&&uuid(o.projectId)&&
        core.assistant?.agentUid&&o.agentUid===core.assistant.agentUid)
      const directory=folders.desktopRoot(o.projectRoot,o.projectId)
      const synced=this.experts.sync(directory,o.experts,core.assistant.agentUid)
      if(synced.changed)this.revision=randomUUID()
      return synced
    }
    if(action==='expert-memory'){
      check(row.id==='base'&&workspaceId==='agent'&&uuid(o.projectId)&&uuid(o.expertUid))
      return this.experts.desktopMemory(core,folders.desktopRoot(o.projectRoot,o.projectId),o)
    }
    // Management does not create a chat or transfer ownership. Only the
    // authenticated local workbench can supply an open desktop project.
    if(action==='project-expert'){
      check(row.id==='base'&&workspaceId==='agent'&&uuid(o.projectId)&&uuid(o.expertUid)&&
        ['inspect','save','forget','memory-status'].includes(o.operation)&&core.assistant?.agentUid)
      const status=o.operation==='memory-status',app=this.tasks.support,env=app?.environment?.()
      const owner=core.assistant.agentUid
      if(!status)await this.experts.runtime.models.refresh()
      // The local control pipe may read private project journals. Visibility
      // into the supervised service additionally requires its current owner.
      const account=env?await app.remote.identity.command('status').catch(()=>null):null
      const authorized=!env||!!(account?.signedIn&&account.accountId===env.config.owner&&env.agentUid===owner)
      check(this.tasks.support===app&&app?.environment?.()?.scope===env?.scope&&core.assistant?.agentUid===owner)
      const directory=folders.desktopRoot(o.projectRoot,o.projectId)
      if(!status){
        const synced=this.experts.sync(directory,o.experts,owner)
        if(synced.changed)this.revision=randomUUID()
      }
      const lookup=()=>this.experts.list(directory).find(e=>e.agentUid===o.expertUid)
      const entry=lookup()
      check(entry,'当前项目中找不到该专家。')
      if(status)check(this.experts.document(directory,entry).revision===entry.revision)
      else if(o.operation!=='inspect'){
        check(o.revision===entry.revision,'专家已变化，请刷新后重试。')
        if(o.operation==='save')this.experts.policy(directory,o)
        else{
          check(entry.runtime.memory&&typeof o.noteId==='string'&&/^[0-9a-f]{8}$/.test(o.noteId))
          this.experts.runtime.control(directory,entry,'忘记 '+o.noteId)
        }
        this.revision=randomUUID()
      }
      const expert=lookup()
      const {agentUid,id,name,revision,auto,specialty,runtime}=expert
      const runs=this.db.prepare('SELECT e.task,e.session,e.state,w.started,t.title FROM expert_delegations e '+
        'JOIN workbench_threads t ON t.profile=e.profile AND t.name=e.session '+
        'JOIN workbench_thread_roots r ON r.thread=e.session LEFT JOIN work_log w ON w.profile=e.profile AND w.id=e.run '+
        'WHERE e.profile=? AND e.uid=? AND e.project=? AND r.registration=? AND r.fingerprint=? ORDER BY e.rowid DESC LIMIT 20')
        .all(this.profile,agentUid,directory.project,directory.registration,directory.fingerprint)
      // Display the published scope only. Never put guest identities, messages or
      // document content in the workspace's shared expert catalog.
      const support=listGuestKnowledge(this.tasks)
        .filter(b=>b.expertUid===agentUid&&(b.expertWorkspaceId??b.workspaceId)===directory.project)
        .map(b=>({directory:b.workspaceName,libraries:b.sourceNames}))
      const notes=this.experts.runtime.notes(directory,expert),journal=this.experts.journal(directory,expert)
      const insights=expertInsights(this.tasks,directory,expert,journal,notes,{authorized})
      return {expert:{agentUid,id,name,revision,auto,specialty,runtime,choices:this.experts.runtime.options(expert)},support,
        notes,journal,runs,insights}
    }
    if(action==='personal'||action==='personal-update'){
      check(row.id==='base'&&workspaceId==='agent')
      return manageAssistant(core,action==='personal-update'?o:null,folders.blocked)
    }
    if(action==='create'||action==='create-project'||action==='bind-project'){
      const project=action!=='create'
      let directory
      if(project){
        check(row.id==='base'&&workspaceId==='agent'&&uuid(o.projectId)&&typeof o.projectRoot==='string',
          '请从已打开的桌面项目新建会话。')
        check(uuid(o.agentUid)&&o.agentUid===core.assistant?.agentUid,'个人助手已变化，请刷新后重试。')
        directory=this.ownership.attach(folders.desktopRoot(o.projectRoot,o.projectId),o.directoryId)
      }
      // Upgrade a specific pre-directory thread only on the local owner pipe.
      // A renamed, different or already-bound project cannot be repointed.
      if(action==='bind-project'){
        check(reserved(o.session)&&!busy.has(o.session))
        const thread=this.scope(o.session)
        const link=this.db.prepare('SELECT project FROM workbench_thread_projects WHERE thread=?').get(o.session)
        check(thread.workspace===workspaceId&&thread.folder===row.id&&thread.uid===o.agentUid&&link?.project===o.projectId)
        check(!this.ownership.historyOnly(o.session))
        if(thread.directory)check(this.ownership.validateTurn(thread.directory)===(directory.working??directory).path)
        else{
          this.saveDirectory(o.session,directory)
          await this.tasks.conversationMemory?.backfill(core,o.session)
        }
        return {name:o.session}
      }
      check(uuid(o.requestId)&&(!o.agentUid||uuid(o.agentUid)))
      const {workspaceId:actual,agents}=await folders.manage(core,'manage',{id:row.id})
      if(directory)this.ownership.validateTurn(directory)
      check(actual===workspaceId)
      const agent=o.agentUid?agents.find(a=>a.agentUid===o.agentUid):
        row.id==='base'?agents.find(a=>a.personal):undefined
      if(project)check(agent?.personal,'项目会话需要本机个人助手。')
      const uid=agent?.agentUid??null
      check(!o.agentUid||agent,'该智能体已失效，请重新选择。')
      check(this.ownership.allowsThread(this.ownership.current(),row.id,workspaceId,uid),'请在归属工作区新建会话。')
      const name='wb-'+o.requestId.replaceAll('-','').toLowerCase()
      this.inbox.checkVisible(name)
      const title=typeof o.title==='string'?o.title.replace(/[\p{C}\s]+/gu,' ').trim().slice(0,60):''
      // Preserve the old default title shape, even after an assistant rename.
      const role=agent&&!agent.personal?agent.name+' ('+agent.agentUid.slice(0,8)+') · ':''
      const label=basename(directory?.working?.path??directory?.path??path)+' · '+role+(title||'新会话 '+name.slice(-6))
      const previous=this.db.prepare('SELECT t.*,p.project FROM workbench_threads t LEFT JOIN workbench_thread_projects p ON p.thread=t.name WHERE t.name=?').get(name)
      if(previous){
        check(previous.project===(project?o.projectId:null)&&previous.profile===this.profile&&
          previous.folder===row.id&&previous.workspace===workspaceId&&
          previous.title===label&&(previous.uid===uid||(!o.agentUid&&!previous.uid&&agent?.personal)))
        if(project){
          const current=this.scope(name).directory
          check(current&&this.ownership.validateTurn(current)===(directory.working??directory).path)
        }
        return {name}
      }
      const sessionId='agent-'+name
      const {session}=await core.call('session.create',{workspaceId,sessionId,runtime:'opencot',title:label,
        ...(agent?{agentUid:agent.agentUid}:{})})
      check(session.id===sessionId&&session.workspaceId===workspaceId&&(session.agentUid||null)===uid)
      this.db.exec('SAVEPOINT publish_thread')
      try{
        this.db.prepare('INSERT INTO workbench_threads VALUES(?,?,?,?,?,?,?)')
          .run(name,this.profile,row.id,workspaceId,uid,label,Date.now())
        if(project){
          this.db.prepare('INSERT INTO workbench_thread_projects(thread,project,label) VALUES(?,?,?)')
            .run(name,o.projectId,basename(directory.path))
          this.saveDirectory(name,directory)
          if(mobileSlot)this.db.prepare('INSERT OR REPLACE INTO workbench_mobile_cursor VALUES(?,?)').run(mobileSlot,name)
        }
        this.db.exec('RELEASE publish_thread')
      }catch(error){
        this.db.exec('ROLLBACK TO publish_thread; RELEASE publish_thread')
        throw error
      }
      return {name}
    }
    if(action==='list'){
      const rows=this.db.prepare('SELECT t.name,t.title,t.uid AS agentUid,t.changed AS updated,p.project AS projectId,p.label AS projectName,'+
        " (SELECT json_extract(c.snapshot,'$.lead.name') FROM cot_bindings_v1 c WHERE (c.session=t.name OR c.scope=(SELECT scope FROM cot_sessions WHERE profile=t.profile AND session=t.name AND digest=c.digest)) AND c.profile=t.profile AND c.project=p.project AND c.owner=t.uid) AS cotLabel "+
        'FROM workbench_threads t LEFT JOIN workbench_thread_projects p ON p.thread=t.name '+
        'WHERE t.profile=? AND t.workspace=? AND t.folder=? ORDER BY t.changed DESC').all(this.profile,workspaceId,row.id)
      const owner=this.ownership.current()
      for(const item of rows){
        if(!this.ownership.allowsThread(owner,row.id,workspaceId,item.agentUid))item.historyOnly=true
        if(!item.cotLabel)delete item.cotLabel
        if(!item.projectId){delete item.projectId;delete item.projectName}
        else this.ownership.describe(item.name,item,owner)
      }
      if(row.id==='base'&&workspaceId==='agent'){
        const personal=(await namedSessions(core)).filter(s=>!reserved(s.id.slice(6)))
        if(!personal.some(s=>s.id==='agent-main'))personal.unshift({id:'agent-main'})
        // A historical pin without a resolvable UID belongs to its original
        // agent. Never label it as the assistant on the basis of a name.
        for(const s of personal){
          const name=s.id.slice(6)
          rows.push({name,updated:s.updatedAt,title:this.inbox.view(name).title,
            agentUid:s.agentUid??(s.agentId?undefined:core.assistant?.agentUid)})
        }
      }
      const visible=rows.filter(item=>this.inbox.visible(item.name))
      // A Crew discussion spans boards. Resolve ownership from the current
      // registered directory, never from the thread title or an old roster.
      if(row.id==='base'&&workspaceId==='agent'&&uuid(o.crewIndex)){
        const boards=new Map()
        for(const item of visible){
          if(item.projectId!==o.crewIndex||item.historyOnly||item.cotLabel||item.agentUid!==core.assistant?.agentUid)continue
          try{
            const {scope,directory}=this.board.context(core,item.name)
            if(directory.project!==o.crewIndex)continue
            if(!boards.has(scope)){
              const record=this.board.row(scope)
              const crew=record&&JSON.parse(record.body).team?.crew
              boards.set(scope,{key:scope,...(crew?.source==='desktop'?{crewId:crew.id}:{}),
                ...(directory.working?{directoryId:directory.working.project}:{})})
            }
            item.crewBoard=boards.get(scope)
          }catch{ /* Stale or unregistered threads remain accessible as history only. */ }
        }
      }
      return {sessions:visible.map(item=>({...item,...this.inbox.metadata(item.name,item.title),running:busy.has(item.name)})),
        ...(core.sessionActions?{sessionActions:true,deletedSessions:this.actions.deleted(row.id,workspaceId)}:{})}
    }
    const {session,requestId}=o
    checkSession(session)
    if(action==='history'&&!this.inbox.visible(session)){
      const state=this.inbox.lifecycle.get(this.profile,session)
      check(state?.deleted_at)
      return {deleted:true,deletedAt:state.deleted_at,purged:!!state.purged,archived:true,
        metadataRev:this.inbox.metadata(session).metadataRev,messages:[],busy:false,truncated:false}
    }
    const thread=this.scope(session)
    check(thread?thread.workspace===workspaceId&&thread.folder===row.id:workspaceId==='agent'&&row.id==='base')
    const verifyDraft=()=>{
      if(o.draftScope!==undefined)check(o.draftScope===this.draftScope(core,this.device,session),
        '会话的授权已变化，请刷新后重试。')
    }
    if(action==='control')check(typeof o.draftScope==='string')
    if(o.draftScope!==undefined&&['send','receipt','expert-review','control'].includes(action)){
      await this.models.refresh()
      this.inbox.checkVisible(session)
      verifyDraft()
    }
    if(action==='manage-session'){
      // Check the current authority for *this* thread, including old personal
      // conversations that may have no UID. A title is never an identifier.
      const {sessions}=await this.command(core,handle,'list',o,busy)
      const target=sessions.find(item=>item.name===session)
      check(target&&target.projectId===o.projectId&&(target.agentUid??undefined)===(o.agentUid??undefined),
        '会话归属已变化，请刷新后重新选择。')
      return this.manage(session,action,o,busy)
    }
    if(action==='select-model'){
      const key='agent-'+session
      check(!busy.has(session),'该会话正在回复，请稍后切换模型。')
      await this.models.refresh(true)
      verifyDraft()
      this.inbox.checkVisible(session)
      check(!busy.has(session),'该会话正在回复，请稍后切换模型。')
      check(o.previous===this.models.accountPicker(key)?.id&&typeof o.previous==='string',
        '会话模型已变化，请刷新后重试。')
      const accountModel=this.models.selectAccount(key,o.model)
      this.revision=randomUUID()
      return {accountModel}
    }
    if(action==='project-proof'){
      await this.models.refresh()
      return projectRecoveryControls(this,core,handle,o)
    }
    if(action==='references'){
      await this.models.refresh()
      return this.references.command(core,o)
    }
    if(action==='board'){
      const schema=negotiate(o,contracts,true)
      await this.models.refresh()
      verifyDraft()
      const result=await this.board.command(core,o,busy)
      return schema.contractVersion?{...result,...schema}:result
    }
    if(action==='sync-experts'){
      check(thread?.directory&&thread.uid===core.assistant?.agentUid&&o.projectId===thread.directory.project)
      const result=this.experts.sync(thread.directory,o.experts,thread.uid)
      if(result.changed)this.revision=randomUUID()
      return result
    }
    if(action==='expert-policy'){
      check(thread?.directory&&thread.uid===core.assistant?.agentUid&&o.projectId===thread.directory.project)
      if(o.runtime)await this.experts.runtime.models.refresh()
      const result=this.experts.policy(thread.directory,o)
      this.revision=randomUUID()
      return result
    }
    if(action==='expert-review'){
      check(thread?.directory&&thread.uid===core.assistant?.agentUid&&o.projectId===thread.directory.project)
      const work=this.tasks.ownerWork,t=work.live.get(session)
      check(t?.expert&&t.pending?.view.id===o.approvalId&&uuid(o.approvalId)&&typeof o.approve==='boolean')
      t.pending.terminals.verify(o)
      if(o.approve)t.verifyExpert()
      return work.command(o.approve?'approve':'deny',session,o.approvalId,undefined,'local')
    }
    // Use the same durable, device-scoped submission and replay path as
    // remote Web. Disconnecting Electron never cancels a submitted run.
    const origin={session,remote:true,device:this.device,channel:'desktop'}
    if(action==='history'){
      // The revision is per worker and invalidated after each turn. Check
      // authorization first, including on conditional reads and restarts.
      await this.models.refresh()
      this.inbox.checkVisible(session)
      const accountModel=this.models.accountPicker('agent-'+session)
      const draftScope=this.draftScope(core,this.device,session)
      if(o.transcriptVersion===1&&o.before!==undefined){
        check(o.draftScope===draftScope&&typeof o.before==='string'&&/^[a-f0-9]{32}$/.test(o.before))
        const page=await handle({...origin,method:'conversation',action,options:{transcriptVersion:1,before:o.before}})
        this.inbox.checkVisible(session)
        verifyDraft()
        return {transcriptVersion:1,draftScope,before:o.before,messages:page.messages,truncated:page.truncated}
      }
      if(o.transcriptVersion===1&&o.stream!==undefined){
        check(o.draftScope===draftScope&&o.stream&&typeof o.stream==='object'&&!Array.isArray(o.stream))
        const {epoch,seq,offset}=o.stream
        check(epoch===undefined&&seq===undefined&&offset===undefined||
          uuid(epoch)&&Number.isSafeInteger(seq)&&seq>=0&&Number.isSafeInteger(offset)&&offset>=0&&offset<=120000)
        const frame=await handle({...origin,method:'conversation',action:'desktop-stream',
          options:{cursor:epoch?{epoch,seq,offset}:undefined}})
        this.inbox.checkVisible(session)
        verifyDraft()
        return {transcriptVersion:1,draftScope,frame}
      }
      if(o.projectAccessOnly===true){
        verifyDraft()
        const context=this.board.context(core,session)
        check(context.directory.project===o.projectId&&(!o.agentUid||o.agentUid===thread.uid))
        return {draftScope,boardKey:context.scope,projectTools:1}
      }
      const sessionModel=accountModel?undefined:this.models.workbenchModel('agent-'+session)
      const workerRevision=this.revision
      const revision=workerRevision+':'+createHash('sha256').update(JSON.stringify([accountModel,sessionModel,draftScope])).digest('hex')
      const unchanged=()=>this.revision===workerRevision&&o.since===revision&&!busy.has(session)&&!this.tasks.ownerWork?.live.get(session)?.pending&&
        (o.draftScope===undefined||o.draftScope===draftScope)
      if(unchanged()&&!o.resume)return {unchanged:true,draftScope}
      const data=await handle({...origin,method:'conversation',action,
        ...(o.transcriptVersion===1?{options:{transcriptVersion:1}}:{})})
      check(draftScope===this.draftScope(core,this.device,session),'会话的授权已变化，请刷新后重试。')
      if(unchanged()&&!data.busy&&matchesResume(o.resume,data.recovery))return {unchanged:true,draftScope,recovery:data.recovery}
      const t=this.tasks.ownerWork?.live.get(session)
      const approval=t?.expert&&t.pending&&(
        uuid(o.terminalId)?t.pending.terminals.heartbeat(o.terminalId):t.pending.view)
      const experts=this.experts.list(thread?.directory).map(e=>{
        const {id,name,agentUid,revision,auto,specialty,runtime}=e
        return {id,name,agentUid,revision,auto,specialty,runtime,choices:this.experts.runtime.options(e)}
      })
      return {...data,experts,approval,accountModel,sessionModel,draftScope,
        ...(o.transcriptVersion===1?{transcriptVersion:1}:{}),
        ...(thread?.directory&&!thread.directory.cotSession&&!thread.historyOnly&&thread.uid===core.assistant?.agentUid?{projectTools:1}:{}),revision:data.busy?undefined:revision}
    }
    check(uuid(requestId),'提交编号无效。')
    if(action==='control'){
      const binding=this.scope(session)
      const project=binding&&this.db.prepare('SELECT project FROM workbench_thread_projects WHERE thread=?').get(session)
      check((o.projectId??undefined)===project?.project)
      if(binding)check((o.agentUid??null)===binding.uid)
      else if(o.agentUid!=null)check(o.agentUid===core.assistant?.agentUid)
      const {mode,runToken,prompt,changeRevision}=o
      return handle({...origin,method:'conversation',action,options:{requestId,mode,runToken,prompt,changeRevision}})
    }
    if(action==='receipt'){
      const receipt=await handle({...origin,method:'conversation',action,options:{requestId}})
      verifyDraft()
      return receipt
    }
    if(action==='send'&&o.revisionOf!==undefined)
      check(o.draftScope&&typeof o.revisionOf==='string'&&/^[a-f0-9]{32}$/.test(o.revisionOf))
    if(action==='send')return handle({...origin,method:'chat',requestId,prompt:o.prompt,
      ...(o.revisionOf?{options:{revisionOf:o.revisionOf}}:{}),
      ...(o.material!==undefined?{material:o.material,materialScope:o.draftScope}:{})})
    throw Error('不支持此工作台操作。')
  }
}
