// SPDX-License-Identifier: MIT
// The registry is local to a data root. It never supplies a path or a command.
// The default profile remains in place. Named homes are single directory names.
import {randomUUID} from 'node:crypto'
import {lstatSync,readFileSync,readdirSync,realpathSync} from 'node:fs'
import {mkdir} from 'node:fs/promises'
import {basename,dirname,join,parse,relative,isAbsolute,resolve,sep} from 'node:path'
import {setTimeout as delay} from 'node:timers/promises'

const primary='默认'
const marker='instance.json'
const listFile='instances.json'
const branch='instances'
const registryLock='instances.lock.sqlite'
const header={product:'opencot-agent',version:1}
const broken='实例目录或清单已发生变化，请核对原目录。不会自动覆盖。'
const invalid='名称需为 1 至 32 位中英文、数字、下划线、短横线或内部空格，不能使用系统保留名称或以短横线开头。'
const archived='实例已归档，请先恢复。'
const check=(ok,msg=broken)=>{if(!ok)throw Error(msg)}
const same=(a,b)=>relative(a,b)===''
const inside=(a,b)=>{
  const path=relative(a,b)
  return !isAbsolute(path)&&path!=='..'&&!path.startsWith('..'+sep)
}
const key=s=>s.normalize('NFKC').toUpperCase()
function validateName(s){
  check(typeof s==='string'&&s===s.trim()&&s===s.normalize('NFC')&&s.length<=32&&
    /^[\u3400-\u4dbf\u4e00-\u9fffA-Za-z0-9_][\u3400-\u4dbf\u4e00-\u9fffA-Za-z0-9_ -]*$/u.test(s)&&
    !/^(?:AUX|CON|PRN|NUL|COM[0-9]|LPT[0-9])$/.test(key(s)),invalid)
  return s
}
function info(path){
  return lstatSync(path,{throwIfNoEntry:false})
}
function directory(path){
  check(info(path)?.isDirectory())
}
function regular(path,optional=false){
  const st=info(path)
  if(!st&&optional)return false
  check(st?.isFile()&&st.nlink===1)
  return st
}
function json(path,limit=131072){
  const st=regular(path)
  check(st.size<=limit)
  try{return JSON.parse(readFileSync(path,'utf8'))}catch{throw Error(broken)}
}
function record(home){
  const r=json(join(home,marker),4096)
  check(r?.product===header.product&&r.version===1&&typeof r.archived==='boolean'&&
    typeof r.id==='string'&&/^[a-f0-9-]{36}$/.test(r.id)&&same(join(dirname(home),validateName(r.name)),home))
  return r
}
function registry(root){
  const path=join(root,listFile)
  if(!info(path))return []
  const data=json(path)
  check(data?.product===header.product&&data.version===1&&Array.isArray(data.instances)&&data.instances.length<=128)
  const names=new Set([key(primary)]),ids=new Set()
  for(const item of data.instances){
    const name=key(validateName(item?.name))
    check(!names.has(name)&&typeof item.id==='string'&&/^[a-f0-9-]{36}$/.test(item.id)&&!ids.has(item.id))
    names.add(name)
    ids.add(item.id)
  }
  return data.instances.map(({id,name})=>({id,name}))
}
function member(root,r){
  const parent=join(root,branch),home=join(parent,r.name)
  directory(parent)
  directory(home)
  check(same(realpathSync.native(home),join(realpathSync.native(root),branch,r.name)))
  const entry=record(home)
  check(entry.id===r.id)
  return {home,primary:false,name:r.name,archived:entry.archived,id:r.id}
}
const legacy=root=>({home:root,name:primary,primary:true,archived:false})

// Read the validated registry without executing service discovery per row.
export function localInstances(root){
  requireRoot(root)
  return [legacy(root),...registry(root).map(r=>member(root,r))]
    .filter(item=>!item.archived)
    .map(item=>({...item,configured:!!regular(join(item.home,'config.json'),true)}))
}

export function instanceRoot(home){
  const dir=resolve(home)
  return basename(dirname(dir)).toLowerCase()===branch?dirname(dirname(dir)):dir
}

export function resolveInstance(root,name){
  validateName(name)
  requireRoot(root)
  if(name===primary)return legacy(root)
  directory(root)
  const item=registry(root).find(r=>key(r.name)===key(name))
  check(item,'找不到该实例。')
  const current=member(root,item)
  check(!current.archived,archived)
  return current
}

// A protected service account can read its own marker without traversing
// the user-only registry. Check after obtaining the profile lock as well,
// so a queued launcher cannot race a successful archive.
export function instanceLabel(home){
  if(instanceRoot(home)!==resolve(home)&&info(join(home,marker)))return record(home).name
  return primary
}

export function availableHome(home){
  if(instanceRoot(home)===resolve(home)||!info(join(home,marker)))return
  directory(home)
  check(!record(home).archived,archived)
}

export function workspaceBoundary(home,path){
  const root=instanceRoot(home)
  if(same(root,home)){
    if(info(join(root,listFile)))check(!inside(join(root,branch),path),'工作区不能使用实例目录。')
  }else if(info(join(home,marker))){
    check(!inside(root,path)||inside(home,path),'工作区不能进入其它实例的数据目录。')
  }
}

// Shared by the CLI, web console and sign-in bootstrap. Merely creating the
// named profiles or choosing a pet must not block first-time setup.
export function bootstrapEntry(home,file){
  if(['workspace','instance.lock.sqlite','instance.lock.sqlite-journal','.initializing.json',
    'web-access.sqlite','web-access.sqlite-journal','runtime.agent-id.sqlite','runtime.agent-id.sqlite-journal'].includes(file))return true
  const path=join(home,file)
  if(file===branch){
    directory(path)
    return !!info(join(home,listFile))||readdirSync(path).length===0
  }
  if(file===listFile){registry(home);return true}
  if(file===marker){record(home);return true}
  if([registryLock,registryLock+'-journal','pet.json','workspace-default.json'].includes(file)){
    regular(path,true)
    return true
  }
  return false
}

function requireRoot(root){
  check(root!==parse(root).root&&!/^[\\/]{2}/.test(root),'请使用本地专用数据目录。')
  check(!info(join(root,marker)),'请指定实例根目录，不能在命名实例内再建实例。')
  if(info(root))directory(root)
}

async function exclusive(root,fn){
  const {DatabaseSync}=await import('node:sqlite')
  const path=join(root,registryLock)
  for(const suffix of ['','-journal','-wal','-shm'])regular(path+suffix,true)
  const db=new DatabaseSync(path)
  try{
    const deadline=Date.now()+8000
    for(;;){
      try{db.exec('BEGIN EXCLUSIVE');break}
      catch(e){
        if(e.errcode!==5||Date.now()>=deadline)throw Error('正在管理其他实例，请稍后重试。')
        await delay(40)
      }
    }
    return await fn()
  }finally{db.close()}
}

async function create(root,name){
  check(name!==primary,'默认实例已保留。')
  await mkdir(root,{recursive:true,mode:0o700})
  directory(root)
  const validateRoot=()=>{
    if(!regular(join(root,'config.json'),true)){
      check(readdirSync(root).every(f=>bootstrapEntry(root,f)),'请选择专用的智能体数据目录。')
    }else check(json(join(root,'config.json')).product===header.product)
  }
  // The lock holder might be publishing the first registry entry. Inspect
  // the final root only while holding the same lock, not mid-publication.
  if(!info(join(root,registryLock)))validateRoot()
  return exclusive(root,async()=>{
    validateRoot()
    const {save}=await import('./profile.mjs')
    const members=registry(root)
    check(members.length<128,'此根目录已达到实例总数上限。')
    check(!members.some(x=>key(x.name)===key(name)),'该名称已使用或已归档。请从列表打开或恢复。')
    const parent=join(root,branch),home=join(parent,name)
    if(info(parent))directory(parent)
    if(process.platform==='win32'){
      const {protectInstances}=await import('./windows.mjs')
      await protectInstances(root)
    }else await mkdir(parent,{recursive:true,mode:0o700})
    directory(parent)
    check(!readdirSync(parent).some(f=>key(f)===key(name)),'已有同名目录或文件，请检查后重试。')
    check(process.platform==='win32'?home.length<=180:Buffer.byteLength(join(home,'agent.sock'))<=100,
      '实例路径过长，请缩短名称或数据根路径。')
    const cfg=join(root,'config.json')
    if(regular(cfg,true)){
      const path=json(cfg).workspace
      check(typeof path==='string'&&isAbsolute(path))
      const actual=realpathSync.native(path)
      check(!inside(join(realpathSync.native(root),branch),actual),'默认实例工作区占用了命名实例目录。')
    }
    // Never adopt an existing folder, even if it appears empty.
    await mkdir(home,{mode:0o700})
    const row={name,id:randomUUID()}
    await save(join(home,marker),{...header,...row,archived:false})
    const created=member(root,row)
    await save(join(root,listFile),{...header,instances:[...members,row]})
    return created
  })
}

async function describe(item){
  const {home}=item
  const {registration}=await import('./windows.mjs')
  const {status}=await import('./ipc.mjs')
  const configured=!!regular(join(home,'config.json'),true)
  regular(join(home,'control.json'),true)
  const [service,current]=await Promise.all([registration(home),status(home)])
  check(typeof current.home==='string'&&same(home,current.home),'本地连接不属于此实例。')
  return {...item,configured,state:current.state,service:!!service.installed,version:current.version}
}

async function archive(root,name,value){
  check(name!==primary,'默认实例保留在原数据目录，无法归档。')
  return exclusive(root,async()=>{
    const row=registry(root).find(r=>key(r.name)===key(name))
    check(row,'找不到该实例。')
    const item=member(root,row)
    for(const suffix of ['','-journal','-wal','-shm'])regular(join(item.home,'instance.lock.sqlite'+suffix),true)
    check(item.archived!==value,value?'实例已归档。':'实例未归档。')
    const {lockHome,save}=await import('./profile.mjs')
    const unlock=await lockHome(item.home,false,true)
    try{
      const current=await describe(item)
      check(!current.service&&current.state==='stopped','请先停止实例并移除该实例的 Windows 服务。')
      const markerPath=join(item.home,marker)
      await save(markerPath,{...header,...row,archived:value})
      return {...current,archived:value}
    }finally{unlock()}
  })
}

// Include archived bindings. Restoring an archived profile must not create
// a second long poller for the same bot.
export async function claimBot(home,bot,apply){
  const root=info(join(home,marker))?instanceRoot(home):home
  return exclusive(root,async()=>{
    const others=[root,...registry(root).map(x=>member(root,x).home)]
    for(const other of others){
      if(same(home,other))continue
      const path=join(other,'config.json')
      if(regular(path,true))check(json(path).telegram?.botId!==bot,'同一 Telegram 机器人已绑定其它实例，请先解绑。')
    }
    return apply()
  })
}

export async function instanceCommand(root,args,confirm){
  const [action='list',name,...tail]=args
  const read=['list','resolve'].includes(action)
  check(['list','resolve','create','archive','restore','start','stop'].includes(action)&&tail.length===0&&
    !!confirm!==read&&(action==='list'?name===undefined:name!==undefined),'请核对实例名称和 --confirm 确认选项。')
  requireRoot(root)
  if(action==='list'){
    const items=[legacy(root),...registry(root).map(r=>member(root,r))]
    const instances=[]
    for(let i=0;i<items.length;i+=4)instances.push(...await Promise.all(items.slice(i,i+4).map(describe)))
    return {instances}
  }
  validateName(name)
  if(action==='create')return describe(await create(root,name))
  if(action==='archive'||action==='restore'){
    check(info(join(root,listFile)),'找不到该实例。')
    return archive(root,name,action==='archive')
  }
  const item=resolveInstance(root,name)
  const current=await describe(item)
  if(action==='resolve')return current
  const {manage}=await import('./windows.mjs')
  const {start,stopAndWait}=await import('./service.mjs')
  if(current.service)await manage(item.home,action)
  else if(action==='start'){
    check(current.configured,'请先在控制台配置模型。')
    await start(item.home)
  }else if(current.state!=='stopped'){
    await stopAndWait(item.home)
  }
  return describe(item)
}
