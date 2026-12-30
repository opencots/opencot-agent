// SPDX-License-Identifier: MIT
import {existsSync,lstatSync,mkdirSync,readFileSync,readdirSync,realpathSync,writeFileSync} from 'node:fs'
import {basename,dirname,isAbsolute,join,parse,relative,resolve,sep} from 'node:path'
import {homedir,tmpdir} from 'node:os'
import {randomBytes,randomUUID} from 'node:crypto'
import {instanceRoot,workspaceBoundary,bootstrapEntry} from './instances.mjs'
import {folderIntent} from './folder-intent.mjs'
import {checkSession} from './workspace.mjs'
import {ensure,workspacePath,snapshot} from './work-files.mjs'

const same=(a,b)=>relative(a,b)===''
const inside=(a,b)=>{const d=relative(a,b);return d!=='..'&&!d.startsWith('..'+sep)&&!isAbsolute(d)}
const unavailable='该工作目录不可用或已被替换，请重新核对。'
const denied='请选择本机普通目录，请避开磁盘根目录、系统和实例数据、隐藏目录、链接与保留名称。'
const file=home=>join(home,'workspace-default.json')
function validate(home,input,create=false){
  ensure(typeof input==='string'&&input.length<=1024&&input===input.trim()&&isAbsolute(input)&&
    !/^[\\/]{2}|[\x00-\x1f\u202a-\u202e\u2066-\u2069]/.test(input),denied)
  if(process.platform==='win32')ensure(/^[a-z]:[\\/]/i.test(input),denied)
  ensure(!input.split(/[\\/]/).includes('..'),denied)
  const path=resolve(input),root=instanceRoot(home)
  ensure(!same(parse(path).root,path)&&!inside(path,root)&&!inside(path,homedir()),denied)
  const internal=inside(join(home,'workspace'),path)
  ensure(!inside(root,path)||internal,denied)
  workspaceBoundary(home,path)
  for(const dir of [process.env.SystemRoot,process.env.ProgramFiles,process.env['ProgramFiles(x86)'],process.env.ProgramData,process.env.APPDATA,process.env.LOCALAPPDATA]){
    if(dir&&inside(dir,path)&&!internal&&!(dir===process.env.LOCALAPPDATA&&inside(tmpdir(),path)))throw Error(denied)
  }
  const parts=(internal?relative(join(home,'workspace'),path):path.slice(parse(path).root.length)).split(sep)
  ensure(parts.every(v=>!/(^[. ]|[. ]$|[<>"|?*:~]|^(?:aux|prn|con|nul|com\d|lpt\d)(?:\.|$))/i.test(v)),denied)
  const existing=create?dirname(path):path
  ensure(same(realpathSync.native(existing),existing)&&lstatSync(existing).isDirectory(),denied)
  if(create){
    ensure(!existsSync(path),'目录已存在，请使用「添加已有目录」。')
    mkdirSync(path,{mode:0o700})
  }
  const final=realpathSync.native(path)
  ensure(same(path,final)&&lstatSync(final).isDirectory(),denied)
  return final
}
function identity(path){
  const s=lstatSync(path,{bigint:true})
  ensure(s.isDirectory()&&same(realpathSync.native(path),path),denied)
  return [s.dev,s.ino,s.birthtimeNs].join(':')
}

// A one-time installer preference. No placeholder model, credentials or new
// runtime are created. An upgrade cannot replace an initialized workspace.
export function chooseFirstFolder(home,path){
  const selected=validate(home,path)
  mkdirSync(home,{recursive:true,mode:0o700})
  ensure(same(realpathSync.native(home),home)&&readdirSync(home).every(f=>bootstrapEntry(home,f)),denied)
  writeFileSync(file(home),JSON.stringify({path:selected,identity:identity(selected)}),{flag:'wx',mode:0o600})
}
export function firstFolder(home){
  if(!existsSync(file(home)))return join(home,'workspace')
  const s=lstatSync(file(home))
  ensure(s.isFile()&&s.nlink===1&&s.size<8192,denied)
  const row=JSON.parse(readFileSync(file(home),'utf8'))
  const path=validate(home,row.path)
  ensure(identity(path)===row.identity,'安装时选定的目录已变化，请重新选择。')
  return path
}

export class Folders{
  constructor(home,tasks,blocked){
    this.home=home
    this.db=tasks.db
    this.base=tasks.config.workspace
    this.profile=tasks.profile
    this.blocked=blocked
    this.requests=new Map()
    this.db.exec(`CREATE TABLE IF NOT EXISTS workspace_folders(base TEXT,id TEXT PRIMARY KEY,path TEXT,fingerprint TEXT);
      CREATE TABLE IF NOT EXISTS workspace_paused_tools(session TEXT, tool TEXT, PRIMARY KEY(session,tool));
      CREATE TABLE IF NOT EXISTS workspace_session(base TEXT NOT NULL,profile TEXT NOT NULL,session TEXT NOT NULL,id TEXT NOT NULL,PRIMARY KEY(base,profile,session));
      CREATE TABLE IF NOT EXISTS workspace_selection(base TEXT PRIMARY KEY,id TEXT);`)
  }
  paused(session,tool){
    return !!this.db.prepare('SELECT 1 FROM workspace_paused_tools WHERE session=? AND tool=?').get(session,tool)
  }
  pause(session,tool,on){
    this.db.prepare(on?'INSERT OR IGNORE INTO workspace_paused_tools VALUES(?,?)':
      'DELETE FROM workspace_paused_tools WHERE session=? AND tool=?').run(session,tool)
  }
  roots(){
    return [{id:'base',path:this.base},...this.db.prepare('SELECT id,path,fingerprint FROM workspace_folders WHERE base=? ORDER BY rowid').all(this.base)]
  }
  bound(session){
    if(!session)return
    return this.db.prepare('SELECT id FROM workspace_session WHERE base=? AND profile=? AND session=?').get(this.base,this.profile,session)?.id
  }
  selected(session){
    return this.bound(session)??this.db.prepare('SELECT id FROM workspace_selection WHERE base=?').get(this.base)?.id??'base'
  }
  // Only the local chat handler may bind its own lane. A pinned base is
  // different from inheriting a later change to the instance default.
  bind(session,row){
    checkSession(session)
    if(!row){
      this.db.prepare('DELETE FROM workspace_session WHERE base=? AND profile=? AND session=?').run(this.base,this.profile,session)
      return
    }
    this.check(row)
    this.db.prepare('INSERT OR REPLACE INTO workspace_session VALUES(?,?,?,?)').run(this.base,this.profile,session,row.id)
  }
  // Attach display names without validating every filesystem path for
  // every conversation, or returning absolute paths to the inbox.
  decorate(sessions){
    const roots=new Map(this.roots().map(r=>[r.id,basename(r.path)]))
    const bindings=new Map(this.db.prepare('SELECT session,id FROM workspace_session WHERE base=? AND profile=?')
      .all(this.base,this.profile).map(r=>[r.session,r.id]))
    for(const item of sessions){
      const id=bindings.get(item.name)
      if(id)item.boundFolder=id==='base'?'基础目录':roots.get(id)||'目录不可用'
    }
  }
  view(session){
    const id=this.selected(session)
    if(id==='base')return {folder:'',folderBound:!!this.bound(session)}
    const row=this.roots().find(r=>r.id===id)
    return {folder:row?basename(row.path):'目录不可用',folderBound:!!this.bound(session)}
  }
  // A desktop session uses its existing workspace without adding a reusable
  // folder grant or opening the workspace in a second host-core instance.
  desktopRoot(input,project){
    try{
      const path=validate(this.home,input)
      const dir=join(path,'.opencot'),file=join(dir,'workspace.json')
      ensure(lstatSync(dir).isDirectory()&&same(realpathSync.native(dir),dir))
      const stat=lstatSync(file)
      ensure(stat.isFile()&&stat.nlink===1&&stat.size<=65536)
      const meta=JSON.parse(readFileSync(file,'utf8'))
      const root=meta.rootPath.replace(/^[\\/]{2}\?[\\/](?=[a-z]:[\\/])/i,'')
      ensure(meta.id===project&&isAbsolute(root)&&same(root,path)&&
        typeof meta.registrationId==='string'&&meta.registrationId.length>0)
      return {path,project,fingerprint:identity(path),registration:meta.registrationId}
    }catch{throw Error('项目目录不可用或工作区身份已变化，请在桌面重新核对项目。')}
  }
  checkDesktop(root){
    const found=this.desktopRoot(root.path,root.project)
    ensure(found.fingerprint===root.fingerprint&&found.registration===root.registration,unavailable)
    return found.path
  }
  check(row){
    ensure(row,'请重新选择工作目录。')
    if(row.id==='base')return this.base
    ensure(identity(validate(this.home,row.path))===row.fingerprint,'目录已被替换，请重新添加。')
    return row.path
  }
  current(session){
    const id=this.selected(session)
    return id==='base'?this.base:this.check(this.roots().find(r=>r.id===id))
  }
  list(){
    const current=this.selected()
    const count=new Map(this.db.prepare('SELECT id,count(*) AS n FROM workspace_session WHERE base=? GROUP BY id').all(this.base).map(r=>[r.id,r.n]))
    const folders=this.roots().map(row=>{
      let available=true
      try{this.check(row)}catch{available=false}
      return {id:row.id,path:row.path,name:basename(row.path),active:row.id===current,available,bindings:count.get(row.id)||0}
    })
    const requests=[]
    for(const [key,r] of this.requests){
      if(r.expires<=Date.now())this.requests.delete(key)
      else requests.push({key,source:r.source,path:r.path,action:r.action,use:r.use,session:r.use?r.session:undefined})
    }
    return {folders,requests}
  }
  // A folder is permission to work in a directory. Registering it as an
  // agent workspace is a separate, explicit local-owner action.
  async manage(core,action,o={}){
    const catalog=['manage','agent-create','agent-rename','agent-delete'].includes(action)
    const result=catalog?null:this.command(action,o)
    const clean=path=>process.platform==='win32'?path.replace(/^\\\\\?\\/,''):path
    let known
    try{
      known=(await core.call('workspace.list')).workspaces
    }catch(error){
      if(!catalog)return result // older kernel: keep ordinary folder commands available
      throw Error('当前内核不支持工作区管理，请升级后再试。')
    }
    const find=path=>known.find(w=>same(clean(w.rootPath),path))
    if(!catalog){
      for(const row of result.folders)row.workspaceId=find(row.path)?.id
      return result
    }
    const row=this.roots().find(r=>r.id===o.id)
    const path=this.check(row)
    let workspaceId=find(path)?.id
    if(!workspaceId){
      ensure(action==='manage'&&o.confirm===true,'请先确认将此目录登记为工作区。')
      const opened=await core.call('workspace.open',{rootPath:path})
      workspaceId=opened.workspace.id
    }
    ensure(typeof workspaceId==='string'&&workspaceId,'工作区登记异常。')
    if(action!=='manage'){
      ensure(o.confirm===true&&o.workspaceId===workspaceId,'工作区已变化，请重新打开。')
      ensure(!this.blocked(),'请等待本机任务结束后再修改智能体。')
      this.check(this.roots().find(r=>r.id===o.id))
      const name=typeof o.name==='string'?o.name.trim():''
      if(action!=='agent-delete')ensure(name&&name.length<=80&&!/\p{C}/u.test(name),'名称需为 1 到 80 个可见字符。')
      if(action==='agent-create'){
        ensure(typeof o.requestId==='string'&&/^[a-f0-9-]{36}$/i.test(o.requestId),'缺少创建请求编号。')
        await core.call('agent.create',{workspaceId,requestId:o.requestId,name,modelId:core.config.model||'',
          permissionLevel:'ask',skillMode:'auto'})
      }else{
        ensure(typeof o.agentUid==='string'&&o.agentUid,'缺少智能体编号。')
        const target={workspaceId,agentUid:o.agentUid}
        if(core.assistant?.agentUid===target.agentUid){
          ensure(action!=='agent-delete','实例的个人助手不能删除。')
          ensure(!core.editingAssistant,'正在保存个人助手，请稍后再试。')
        }
        if(action==='agent-rename')await core.call('agent.update',{...target,name})
        else await core.call('agent.delete',target)
      }
    }
    const {agents}=await core.call('agent.list',{workspaceId})
    return {workspaceId,agents:agents.map(({agentUid,name,modelId})=>({agentUid,name,modelId,
      ...(agentUid===core.assistant?.agentUid?{personal:true}:{})}))}
  }
  command(action,o={},originSession){
    if(action==='list')return this.list()
    ensure(o.confirm===true,'请先确认工作目录操作。')
    if(action==='accept'||action==='dismiss'){
      const item=this.requests.get(o.key)
      ensure(item&&item.expires>Date.now(),'请求已失效。')
      if(action==='accept'){
        if(item.use&&originSession!==item.session)ensure(!this.blocked(item.session),'该会话正在运行，请稍后确认。')
        this.register(item.action,item.path,item.use?item.session:null)
      }
      this.requests.delete(o.key)
      return this.list()
    }
    const roots=this.roots()
    if(action==='create'||action==='add'){
      this.register(action,o.path)
    }else{
      ensure(!this.blocked(),'当前有本机任务或审批进行中，请稍后切换。')
      const row=roots.find(r=>r.id===o.id)
      ensure(row,'工作目录已变化，请刷新。')
      if(action==='use'){
        this.check(row)
        this.db.prepare('INSERT OR REPLACE INTO workspace_selection VALUES(?,?)').run(this.base,row.id)
      }else{
        ensure(action==='remove'&&row.id!=='base'&&row.id!==this.selected(),'请先切换到其他目录。')
        ensure(!this.db.prepare('SELECT 1 FROM workspace_session WHERE base=? AND id=?').get(this.base,row.id),'仍有会话绑定此目录，请先在对应会话解除绑定。')
        this.db.prepare('DELETE FROM workspace_folders WHERE base=? AND id=?').run(this.base,row.id)
      }
    }
    return this.list()
  }
  async registerWorkspace(core,input){
    const path=validate(this.home,input)
    const existing=this.roots().find(row=>same(row.path,path))
    if(existing)return existing
    ensure(this.roots().length<65,'最多添加 64 个工作目录。')
    const before=identity(path)
    // Check ownership before granting the folder to any other local tools.
    await core.call('workspace.open',{rootPath:path})
    ensure(identity(path)===before,unavailable)
    return this.register('add',path)
  }
  register(action,input,session){
    const roots=this.roots()
    ensure(roots.length<65,'最多添加 64 个工作目录。')
    if(session)checkSession(session)
    const path=validate(this.home,input,action==='create')
    ensure(!roots.some(r=>same(r.path,path)),'目录已在列表中。')
    const row={id:randomUUID(),path,fingerprint:identity(path)}
    this.db.exec('SAVEPOINT register_workspace')
    try{
      this.db.prepare('INSERT INTO workspace_folders VALUES(?,?,?,?)').run(this.base,row.id,path,row.fingerprint)
      if(session)this.bind(session,row)
      this.db.exec('RELEASE register_workspace')
      return row
    }catch(error){
      this.db.exec('ROLLBACK TO register_workspace; RELEASE register_workspace')
      throw error
    }
  }
  prompt(source,session,prompt,execute=false){
    const local=source==='local'
    const intent=folderIntent(prompt)
    if(!intent)return
    const {action,key}=intent
    // A bound channel can request registration. Only local owner chat
    // chooses a working directory or learns registry contents.
    if(action==='add'||action==='create'){
      const {path}=intent
      if(!isAbsolute(path)||path.length>1024||/[\p{C}]/u.test(path)||/^[\\/]{2}/.test(path)||
        path.split(/[\\/]/).includes('..')||(process.platform==='win32'&&!/^[a-z]:[\\/]/i.test(path)))
        return '请提供本机完整路径，例如「把 D:\\Projects\\Demo 加入工作目录并使用」。'
      const use=local&&intent.use
      if(local&&action==='add'){
        const existing=this.roots().find(r=>same(r.path,path))
        if(existing)return use?this.switchTo(session,existing):'此目录已在列表中。可说「切换到 '+existing.path+'」。'
      }
      this.list()
      if(this.requests.size>=20)return '有多个待确认目录，请先在实例配置中处理。'
      const code=randomBytes(6).toString('hex')
      this.requests.set(code,{path,source,session,action,use,expires:Date.now()+600000})
      return (action==='add'?'准备添加已有目录':'准备新建并添加目录')+'「'+path+'」'+(use?'，并仅在当前会话使用':'')+'。尚未授权。请在 10 分钟内'+
        (local?'回复「确认工作目录 '+code+'」，或回复「取消工作目录 '+code+'」。':'到本机 Web 控制台「实例配置 → 工作目录」核对并确认。')
    }
    if(!local)return
    if(action==='accept'||action==='dismiss'){
      const item=this.requests.get(key)
      if(!item||item.source!==source||item.session!==session)return '请在原会话确认，或到实例配置重新添加。'
      try{
        this.command(action,{key,confirm:true},session)
        if(action==='dismiss')return '已取消，未更改工作目录。'
        return item.use?'已添加工作目录，当前会话已切换到「'+item.path+'」。':'已添加工作目录。可说「切换到 '+item.path+'」。'
      }catch{return '未能添加，请在实例配置核对路径或重新发起。'}
    }
    if(action==='list'){
      const current=this.selected(session)
      return (this.bound(session)?'当前会话已独立绑定':'当前会话跟随实例默认目录')+'\n'+
        this.list().folders.map(f=>(f.id===current?'当前 · ':'')+f.path+(f.active?'（实例默认）':'')+(f.available?'':'（不可用）')).join('\n')
    }
    if(action==='reset'){
      this.bind(session,null)
      const row=this.roots().find(r=>r.id===this.selected())
      return '已解除当前会话绑定，跟随实例默认目录「'+(row?.path||'不可用')+'」。'
    }
    if(action==='base')return this.switchTo(session,this.roots()[0])
    const {name}=intent
    const path=isAbsolute(name)
    if(path&&(/^[\\/]{2}/.test(name)||name.split(/[\\/]/).includes('..')||
      process.platform==='win32'&&!/^[a-z]:[\\/]/i.test(name)))return '请使用已登记的完整本机路径。'
    const roots=this.roots()
    const matches=roots.filter(r=>path?same(r.path,name):basename(r.path).toLowerCase()===name.toLowerCase())
    if(!matches.length){
      if(!intent.explicit&&!path)return
      return '未找到已登记的项目「'+name+'」。可说「查看工作目录」或「把 完整路径 加入工作目录并使用」。'
    }
    if(matches.length!==1)return '有多个同名项目，请用「切换到 完整路径」指定其中一个。\n'+matches.map(r=>r.path).join('\n')
    const row=matches[0]
    if(action==='switch')return this.switchTo(session,row)
    if(execute&&row.id!==this.selected(session))return '执行任务前，请先在本会话说「切换到 '+row.path+'」，核对路径后再执行。'
    // The original question continues through normal model chat, with
    // work_text scoped to the exact project, never a synthesized answer.
    try{this.bind(session,row)}catch{return unavailable}
  }
  switchTo(session,row){
    try{this.bind(session,row)}catch{return unavailable}
    return '当前会话已切换到「'+row.path+'」。其他会话不变。可说「解除工作目录绑定」恢复跟随实例默认目录。'
  }
}

export function folderRead(root,input){
  const match=/^(list|read)(?: (.+))?$/.exec(input)
  ensure(match,'仅支持 list 和 read。')
  const [,op,path='']=match
  if(op==='read'){
    const file=snapshot(root,path,false)
    return {ok:true,text:file.text.slice(0,18000),truncated:file.text.length>18000}
  }
  const items=readdirSync(workspacePath(root,path,true),{withFileTypes:true}).filter(e=>{
    if(!e.isDirectory()&&!e.isFile())return false
    try{workspacePath(root,join(path,e.name),e.isDirectory());return true}catch{return false}
  })
  return {ok:true,items:items.slice(0,160).map(e=>e.name+(e.isDirectory()?'/':'')),truncated:items.length>160}
}

// Windows UI is only opened on an explicit, authenticated local click.
// The script is constant. User input and paths never enter its source.
export async function pickFolder(){
  ensure(process.platform==='win32','请直接填写本机完整路径。')
  const {execFile}=await import('node:child_process')
  const {promisify}=await import('node:util')
  const script=`Add-Type -AssemblyName System.Windows.Forms
    [Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
    $d=New-Object Windows.Forms.FolderBrowserDialog
    $d.ShowNewFolderButton=$true
    if($d.ShowDialog() -eq 'OK'){[Console]::Write($d.SelectedPath)}
    $d.Dispose()`
  const exe=join(process.env.SystemRoot,'System32','WindowsPowerShell','v1.0','powershell.exe')
  const {stdout}=await promisify(execFile)(exe,['-NoProfile','-STA','-NonInteractive','-Command',script],{windowsHide:true,timeout:55000})
  return {path:stdout}
}
