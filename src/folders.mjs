// SPDX-License-Identifier: MIT
import {existsSync,lstatSync,mkdirSync,readFileSync,readdirSync,realpathSync,writeFileSync} from 'node:fs'
import {basename,dirname,isAbsolute,join,parse,relative,resolve,sep} from 'node:path'
import {homedir,tmpdir} from 'node:os'
import {randomBytes,randomUUID} from 'node:crypto'
import {instanceRoot,workspaceBoundary,bootstrapEntry} from './instances.mjs'
import {ensure,workspacePath,snapshot} from './work-files.mjs'

const same=(a,b)=>relative(a,b)===''
const inside=(a,b)=>{const d=relative(a,b);return d!=='..'&&!d.startsWith('..'+sep)&&!isAbsolute(d)}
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
    this.blocked=blocked
    this.requests=new Map()
    this.db.exec(`CREATE TABLE IF NOT EXISTS workspace_folders(base TEXT,id TEXT PRIMARY KEY,path TEXT,fingerprint TEXT);
      CREATE TABLE IF NOT EXISTS workspace_paused_tools(session TEXT, tool TEXT, PRIMARY KEY(session,tool));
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
  selected(){return this.db.prepare('SELECT id FROM workspace_selection WHERE base=?').get(this.base)?.id||'base'}
  check(row){
    ensure(row,'请重新选择工作目录。')
    if(row.id==='base')return this.base
    ensure(identity(validate(this.home,row.path))===row.fingerprint,'目录已被替换，请重新添加。')
    return row.path
  }
  current(){
    const id=this.selected()
    return id==='base'?this.base:this.check(this.roots().find(r=>r.id===id))
  }
  list(){
    const current=this.selected()
    const folders=this.roots().map(row=>{
      let available=true
      try{this.check(row)}catch{available=false}
      return {id:row.id,path:row.path,name:basename(row.path),active:row.id===current,available}
    })
    const requests=[]
    for(const [key,r] of this.requests){
      if(r.expires<=Date.now())this.requests.delete(key)
      else requests.push({key,source:r.source,path:r.path,action:r.action})
    }
    return {folders,requests}
  }
  command(action,o={}){
    if(action==='list')return this.list()
    ensure(o.confirm===true,'请先确认工作目录操作。')
    if(action==='accept'||action==='dismiss'){
      const item=this.requests.get(o.key)
      ensure(item&&item.expires>Date.now(),'请求已失效。')
      if(action==='accept')this.command(item.action,{confirm:true,path:item.path})
      this.requests.delete(o.key)
      return this.list()
    }
    const roots=this.roots()
    if(action==='create'||action==='add'){
      ensure(roots.length<65,'最多添加 64 个工作目录。')
      const path=validate(this.home,o.path,action==='create')
      ensure(!roots.some(r=>same(r.path,path)),'目录已在列表中。')
      this.db.prepare('INSERT INTO workspace_folders VALUES(?,?,?,?)').run(this.base,randomUUID(),path,identity(path))
    }else{
      ensure(!this.blocked(),'当前有本机任务或审批进行中，请稍后切换。')
      const row=roots.find(r=>r.id===o.id)
      ensure(row,'工作目录已变化，请刷新。')
      if(action==='use'){
        this.check(row)
        this.db.prepare('INSERT OR REPLACE INTO workspace_selection VALUES(?,?)').run(this.base,row.id)
      }else{
        ensure(action==='remove'&&row.id!=='base'&&row.id!==this.selected(),'请先切换到其他目录。')
        this.db.prepare('DELETE FROM workspace_folders WHERE base=? AND id=?').run(this.base,row.id)
      }
    }
    return this.list()
  }
  prompt(source,session,prompt){
    const text=prompt.trim().replace(/[。！]$/,'')
    const local=source==='local'
    if(local&&/^(?:列出|查看|显示|我的)?(?:工作目录|工作区目录)(?:列表|有哪些)?[？?]?$/.test(text))
      return this.list().folders.map(f=>(f.active?'当前 · ':'')+f.path+(f.available?'':'（不可用）')).join('\n')
    const decision=/^(确认|取消)工作目录 ([a-f0-9]{12})$/.exec(text)
    if(local&&decision){
      const item=this.requests.get(decision[2])
      if(!item||item.source!==source||item.session!==session)return '请在原会话确认，或到实例配置重新添加。'
      try{
        this.command(decision[1]==='确认'?'accept':'dismiss',{key:decision[2],confirm:true})
        return decision[1]==='确认'?'已添加工作目录。请在实例配置的工作目录列表点击「使用」。':'已取消，未更改工作目录。'
      }catch{return '未能添加，请在实例配置核对路径或重新发起。'}
    }
    const add=/^(?:请|帮我|请帮我)?(?:把|将)\s*(.+?)\s*(?:加入|添加|设为)(?:到|为)?(?:你的|我的)?(?:工作区目录|工作目录|工作区)$/.exec(text)
    const cmd=/^(?:请|帮我|请帮我)?(新建|创建|添加)(?:工作区目录|工作目录|工作区)\s*[:：]?\s*(.+)$/.exec(text)
    if(!cmd&&!add)return
    const path=(add?.[1]||cmd[2]).trim().replace(/^["“‘'`]|["”’'`]$/g,'')
    if(!isAbsolute(path)||path.length>1024||/[\p{C}]/u.test(path)||/^[\\/]{2}/.test(path))return '请提供本机完整路径，例如「添加工作目录 D:\\Projects\\Demo」。'
    const action=add||cmd[1]==='添加'?'add':'create'
    this.list()
    if(this.requests.size>=20)return '有多个待确认目录，请先在实例配置中处理。'
    const key=randomBytes(6).toString('hex')
    this.requests.set(key,{path,source,session,action,expires:Date.now()+600000})
    return (action==='add'?'准备添加已有目录':'准备新建并添加目录')+'「'+path+'」。尚未授权。请在 10 分钟内'+
      (local?'回复「确认工作目录 '+key+'」，或回复「取消工作目录 '+key+'」。':'到本机 Web 控制台「实例配置 → 工作目录」核对并确认。')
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
