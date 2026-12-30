// SPDX-License-Identifier: MIT
import { bootstrapEntry } from './instances.mjs'
import { createHash, randomBytes } from 'node:crypto'
import { join } from 'node:path'
import { lstat, mkdir, readdir, readFile } from 'node:fs/promises'
import { setTimeout as sleep } from 'node:timers/promises'
import { Identity, wallet } from './cloud.mjs'
import { accountSources, serviceModelList } from './chat-models.mjs'
import { Core } from './core.mjs'
import { status, request } from './ipc.mjs'
import { registration, credentials, profileId, refreshModelCredentials } from './windows.mjs'
import { allSources, checkKey, fallbackSource, initialize, load, lockHome, platformURL,
  save, sourceKind, validateSource, validate, revision } from './profile.mjs'

const guard=(ok,msg='无效的模型管理参数。')=>{
  if (!ok) throw Object.assign(new Error(msg),{httpCode:400})
}
const shape=(input,keys)=>guard(Object.keys(input).every(k=>keys.includes(k)))
const exists=async path=>!!(await lstat(path).catch(e=>{if(e.code!=='ENOENT') throw e}))
const summary=s=>({name:s.name,kind:sourceKind(s),model:s.model,baseUrl:s.baseUrl,auth:s.auth,accountId:s.accountId})
const withoutId=({providerId,...rest})=>rest
const digest=config=>createHash('sha256').update(JSON.stringify([revision(config),allSources(config)])).digest('hex')
const list=config=>config?{active:config.name,fallback:config.fallback||null,profiles:allSources(config).map(summary),revision:digest(config)}:
  {active:null,fallback:null,profiles:[],revision:null}

async function store(home,config,key) {
  const core=new Core(home,config)
  try {await core.bootstrap(key)} finally {await core.close()}
}

// Catalog changes have no effect on the running route's identity. When it
// changes, update the service's sealed copy as part of the same stopped edit.
// A failed credential refresh must never strand the instance on a new route.
async function commit(home,current,next,scm,body,refresh) {
  const path=join(home,'config.json')
  const changed=scm.installed && profileId(current)!==profileId(next)
  const {serviceKey,serviceFallbackKey}=body
  if (!changed) {
    guard(serviceKey===undefined && serviceFallbackKey===undefined,'当前操作不需要 Windows 服务凭据。')
    return save(path,withoutId(next))
  }
  guard(!current.telegram && !next.telegram,'切换模型前请先解除 Telegram 绑定。')
  const needsKey=['stored','env'].includes(next.auth)
  const needsFallback=fallbackSource(next)?.auth==='stored'
  guard(needsKey ? typeof serviceKey==='string' && serviceKey.trim() : serviceKey===undefined,
    '请单独提供 Windows 服务主模型凭据。')
  guard(needsFallback ? typeof serviceFallbackKey==='string' && serviceFallbackKey.trim() : serviceFallbackKey===undefined,
    '请单独提供 Windows 服务备用模型凭据。')
  const payload=credentials(next,{OPENCOT_AGENT_API_KEY:serviceKey,OPENCOT_AGENT_FALLBACK_API_KEY:serviceFallbackKey})
  const before=JSON.parse(await readFile(path,'utf8'))
  await save(path,withoutId(next))
  try {
    await refresh(home,payload)
  } catch {
    try {await save(path,before)}
    catch {throw Error('服务凭据更新失败，配置未能回滚。请保持实例停止并检查数据目录权限。')}
    throw Error('无法更新服务凭据，已恢复原配置。请确认已停止服务并使用管理员权限。')
  }
}

export async function newSource(body,identity) {
  const {name,model,kind,baseUrl,auth,key}=body
  guard(['byok','token','account','desktop'].includes(kind))
  guard(typeof name==='string' && typeof model==='string' && model===model.trim())
  guard(!key || typeof key==='string')
  guard(kind==='byok' ? typeof baseUrl==='string' && URL.canParse(baseUrl) : !baseUrl || baseUrl===platformURL)
  const src={name,model,baseUrl:kind==='byok'?baseUrl:platformURL,auth:auth||'env'}
  if (kind==='account'||kind==='desktop') {
    guard(!key && (!auth||auth==='account'))
    if (kind==='desktop') {
      guard(body.confirm===true&&auth===undefined&&key===undefined&&baseUrl===undefined,
        '请使用 --confirm 确认按桌面 DEV 当前登录账号计费，不要指定密钥或服务地址。')
      src.desktop=true
    }
    const account=src.desktop?await identity.desktop('@discover'):await identity.command('status')
    guard(account.signedIn,src.desktop?'请先在桌面 DEV 版登录 OpenCoT ID。':'请先登录 OpenCoT ID。')
    if (body.expectedAccount!==undefined) guard(src.desktop&&body.expectedAccount===account.accountId,'桌面账号已变化，请重新核对。')
    guard(account.models?.includes(model),'请选择当前账号可用的模型。')
    src.auth='account'
    src.accountId=account.accountId
  } else {
    guard(['stored','env','none'].includes(src.auth))
    if (src.auth==='stored') {
      checkKey(src,key)
      src.slot=randomBytes(16).toString('hex')
    } else guard(!key,'仅在选择 Windows 加密存储时提交密钥。')
  }
  const validated=validateSource(src)
  guard(sourceKind(validated)===kind,'请选择匹配的模型类型，独立 Token 只能连接 OpenCoT 平台。')
  return validated
}

// No account, catalog, balance or credential management is exported by
// the remote console. Service actions use the existing owner-only pipe.
export class Models {
  constructor(home,identity=new Identity(home),services={registration,refresh:refreshModelCredentials}) {
    this.home=home
    this.identity=identity
    this.services=services
  }
  close() {this.identity.close()}
  async profile() {
    return await exists(join(this.home,'config.json')) ? load(this.home):null
  }
  async account(body,port) {
    shape(body,['action','id','service'])
    const {action,id,service}=body
    const loginOptions=action==='login'?{port,site:process.env.OPENCOT_AGENT_LOGIN_SITE}:undefined
    guard(!service||service===true)
    guard(['login','logout','status','bind','revoke','poll','cancel','wallet'].includes(action))
    if (['poll','revoke'].includes(action)) guard(typeof id==='string' && id.length<=128)
    if (service) {
      const live=await status(this.home)
      guard(live.service && live.auth==='account','请先使用账号模型启动 Windows 系统服务。')
      return request(this.home,'account',{action,id,loginOptions})
    }
    const existing=await this.profile()
    if (!existing) {
      await mkdir(this.home,{recursive:true,mode:0o700})
      guard((await readdir(this.home)).every(f=>bootstrapEntry(this.home,f)),'请指定专用智能体数据目录。')
    }
    if (action==='wallet') {
      const user=await this.identity.command('status')
      guard(user.signedIn,'请先登录 OpenCoT ID。')
      return wallet(this.home,{auth:'account',accountId:user.accountId},{before:id})
    }
    const result=await this.identity.command(action,id,loginOptions)
    // Only a completed interactive login may create the first profile. A
    // passive status check must never change the workspace or the default.
    if (!existing && action==='poll' && result.signedIn) {
      const sources=accountSources(result)
      const first=sources.find(s=>s.model==='gpt-6-luna')??sources[0]
      if (first) {
        const source={...first,name:'cloud'}
        await initialize(this.home,{source},undefined,null)
        result.initialModel=source.model
      }
    }
    return result
  }

  async command(body) {
    const home=this.home
    const {action,name,before}=body
    const config=await this.profile()
    if (action==='desktop'||action==='add'&&body.kind==='desktop') {
      guard(body.confirm===true&&process.platform==='win32','仅 Windows 用户可用，请使用 --confirm 确认读取桌面 DEV 账号模型。')
      if (!config) {
        await mkdir(home,{recursive:true,mode:0o700})
        guard((await readdir(home)).every(f=>bootstrapEntry(home,f)),'请指定专用智能体数据目录。')
      }
      guard(!(await this.services.registration(home)).installed,'Windows 服务不能使用桌面 DEV 登录。')
      if (action==='desktop') {
        shape(body,['action','confirm'])
        const info=await this.identity.desktop('@discover')
        return {signedIn:info.signedIn,accountId:info.accountId,models:info.models}
      }
    }
    if (action==='list') {
      shape(body,['action'])
      const result=list(config)
      if (config && allSources(config).some(s=>s.auth==='account'&&!s.desktop)) {
        const scm=await this.services.registration(home)
        if (scm.installed && scm.state==='stopped') {
          result.serviceModels=(await serviceModelList(home,config))?.models??[]
        }
      }
      return result
    }
    if (action==='discover') {
      shape(body,['action','key'])
      checkKey({baseUrl:platformURL},body.key)
      return wallet(home,{auth:'env',baseUrl:platformURL},{key:body.key})
    }
    if (action==='wallet') {
      shape(body,['action','name','before'])
      guard(config,'请先添加模型。')
      const selected=allSources(config).find(s=>s.name===(name||config.name))
      guard(selected && sourceKind(selected)!=='byok','仅平台账号和独立 Token 提供余额查询。')
      if (selected.name===config.name && (await status(home)).state==='ready') return request(home,'wallet',{id:before})
      guard(!(await this.services.registration(home)).installed,'请在服务运行时查看主模型的用量。')
      return wallet(home,selected,{before,key:process.env.OPENCOT_AGENT_API_KEY?.trim()})
    }
    guard(['add','use','remove','fallback'].includes(action))
    shape(body,action==='add'?['action','name','model','kind','baseUrl','auth','key','workspace','revision','confirm','expectedAccount']:
      ['action','name','confirm','revision',...(['use','fallback'].includes(action)?['serviceKey','serviceFallbackKey']:[])])
    guard(typeof name==='string')
    if ('revision' in body) guard(body.revision===list(config).revision,'模型配置已变化，请刷新。')
    guard((await status(home)).state==='stopped','请先停止智能体再修改模型。')
    if (!config) {
      guard(action==='add','请先初始化或添加模型。')
      const added=await newSource(body,this.identity)
      guard(!body.workspace||typeof body.workspace==='string')
      await initialize(home,{source:added,workspace:body.workspace},cfg=>store(home,cfg,body.key),null)
      return list(await load(home))
    }
    guard(!body.workspace,'新增模型沿用现有工作区。')
    const unlock=await lockHome(home)
    try {
      const current=await load(home)
      guard(digest(config)===digest(current),'模型配置已变化，请刷新。')
      const scm=await this.services.registration(home)
      guard(!scm.installed || scm.state==='stopped','请先停止智能体再修改模型。')
      const entries=allSources(current)
      const chosen=entries.find(s=>s.name===name)
      const next={...current}
      if (action==='add') {
        guard(!chosen && entries.length<24,'配置名称已存在或已达到 24 个上限。')
        let identity=this.identity
        guard(!scm.installed||body.kind!=='desktop','Windows 服务不能使用桌面 DEV 登录。')
        if(scm.installed && body.kind==='account') {
          if(entries.some(s=>s.auth==='account'&&!s.desktop)){
            const account=await serviceModelList(home,current)
            guard(account?.models.length,'请先启动 Windows 服务，登录对应账号并刷新模型列表。')
            identity={command:async()=>account}
          }else{
            guard(body.confirm===true,'请确认使用当前账号的模型信息初始化配置。启动服务后需用相同账号独立登录。')
          }
        }
        const added=await newSource(body,identity)
        if (added.auth==='stored') await store(home,{...added,workspace:current.workspace},body.key)
        next.catalog=[...current.catalog,added]
      } else if (action==='remove') {
        guard(chosen && name!==current.name && name!==current.fallback,'请先切换主模型或取消备用模型。')
        next.catalog=current.catalog.filter(s=>s.name!==name)
      } else {
        guard(!current.telegram,'切换模型前请先解除 Telegram 绑定。')
        if (action==='use') {
          guard(chosen,'未找到该模型配置。')
          if (chosen.desktop) {
            guard(body.confirm===true&&!scm.installed,'请在 Windows 当前用户模式下使用 --confirm 确认启用桌面 DEV 登录。')
            const account=await this.identity.desktop(chosen.accountId)
            guard(account.signedIn&&account.accountId===chosen.accountId&&account.models?.includes(chosen.model),
              '桌面 DEV 登录账号或可用模型已变化，请核对原绑定。')
          }
          delete next.desktop
          delete next.slot
          delete next.accountId
          delete next.fallback
          Object.assign(next,chosen,{catalog:entries.filter(s=>s.name!==name)})
        } else if (name==='off') delete next.fallback
        else {
          guard(body.confirm===true,'备用模型将收到完整上下文。请确认后使用 --confirm。')
          next.fallback=name
          fallbackSource(next)
        }
      }
      validate(next)
      next.catalog=next.catalog.map(withoutId)
      await commit(home,current,next,scm,body,this.services.refresh)
      if (action==='remove' && chosen.auth==='stored' && !allSources(next).some(s=>s.providerId===chosen.providerId)) {
        const {DatabaseSync}=await import('node:sqlite')
        const db=new DatabaseSync(join(home,'runtime.sqlite'))
        try {
          db.exec('PRAGMA trusted_schema=OFF')
          db.prepare("DELETE FROM protected_credentials WHERE scope='model' AND slot=?").run(chosen.providerId)
        } finally {db.close()}
      }
      return list(await load(home))
    } finally {unlock()}
  }
}

export async function modelCLI(home,cmd,args,flags,input) {
  const manager=new Models(home)
  const [action,name]=args
  if (cmd==='account') {
    guard(args.length===(action==='revoke'?2:1) && ['login','status','logout','bind','revoke'].includes(action))
    const service=!!flags.service
    let result=await manager.account({action,id:name,service})
    if (action==='login') {
      const {loginUrl,id}=result
      console.log(flags.json?JSON.stringify(result):'请在本机浏览器打开以下一次性登录地址，勿转发。请在五分钟内完成登录。\n'+loginUrl)
      do {
        await sleep(750)
        result=await manager.account({action:'poll',id,service})
      } while (result.waiting)
    }
    return result
  }
  if (cmd==='balance') {
    guard(args.length<=1)
    if (flags.account) {
      guard(!action,'使用 --account 时无需指定模型配置名称。')
      return manager.account({action:'wallet',id:flags.before,service:!!flags.service})
    }
    guard(!flags.service,'Use --service with --account.')
    return manager.command({action:'wallet',name:action,before:flags.before})
  }
  guard(!flags.service || ['use','fallback'].includes(action))
  if (action==='list') {guard(args.length===1);return manager.command({action})}
  if (action==='desktop') {
    guard(args.length===1&&Object.keys(flags).every(k=>['home','json','confirm'].includes(k)))
    return manager.command({action,confirm:flags.confirm})
  }
  guard(args.length===2 && ['add','use','fallback','remove'].includes(action))
  if (action!=='add') {
    guard(Object.keys(flags).every(k=>['home','json','confirm','service'].includes(k)))
    if (flags.service) {
      const config=await manager.profile()
      guard(config && (await registration(home)).installed,'未安装此实例的 Windows 服务。')
      const chosen=allSources(config).find(s=>s.name===name)
      const primary=action==='use'?chosen:config
      const serviceKey=['stored','env'].includes(primary?.auth)?process.env.OPENCOT_AGENT_API_KEY:undefined
      const serviceFallbackKey=action==='fallback' && chosen?.auth==='stored'?process.env.OPENCOT_AGENT_FALLBACK_API_KEY:undefined
      return manager.command({action,name,confirm:flags.confirm,revision:digest(config),serviceKey,serviceFallbackKey})
    }
    return manager.command({action,name,confirm:flags.confirm})
  }
  guard(!flags['key-stdin']||(!flags.auth && !process.stdin.isTTY),'请通过标准输入管道传入密钥。')
  const key=flags['key-stdin']?await input(16384):undefined
  return manager.command({action,name,model:flags.model,kind:flags.kind||'byok',workspace:flags.workspace,
    auth:flags['key-stdin']?'stored':flags.auth,baseUrl:flags['base-url'],key,confirm:flags.confirm})
}
