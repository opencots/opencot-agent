// SPDX-License-Identifier: MIT
// Match standalone user commands only. No model output, tool responses,
// scheduled prompts or recalled memories pass through this parser.
import { join } from 'node:path'
import { statSync } from 'node:fs'
import { allSources, sourceKind, fallbackSource, revision, platformURL, validateSource } from './profile.mjs'

const label=s=>s.name+' · '+s.model
const origin=s=>new URL(s.baseUrl).origin
const account=s=>s.auth==='account'
const compact=s=>s.toLowerCase().replace(/[\s_.-]/g,'')

function asksForModels(raw) {
  const q=raw.replace(/\s+/g,'').replace(/[。！？!?，,]+$/u,'')
    .replace(/^(?:(?:请问|请|麻烦|能不能|帮我|给我|我想知道|告诉我|能告诉我)[，,]*)+/u,'')
    .replace(/^(?:你|我们|我)?的?(?:目前|现在|当前)?(?:这个)?(?:账号|账户|平台|云端|这里|这边)?(?:里|下)?(?:都|还)?/u,'')
    .replace(/(?:呢|啊|呀|吗|吧|好吗|谢谢)$/u,'')
    .replace(/(?:GPT|大语言|大|语言|AI)模型/i,'模型')
    .replace(/(?:可以|能|可)(?:直接)?(?:使用|用|调用|选择|选|切换使用|切换到?)/gu,'可用')
    .replace(/(有|支持|可用)(?:哪几个|哪几种|多少个|几个|啥|什么)/u,'$1哪些')
  return /^(?:有|支持|可用)哪些(?:可用|支持|平台|云端|账户|其他|别的)?的?模型(?:可用)?$/u.test(q)
    || /^哪些(?:可用|其他)?的?模型(?:可用)?$/u.test(q)
    || /^(?:可用|支持)?的?模型(?:都)?有哪些$/u.test(q)
    || /^(?:列出|列一下|列举一下|看看|查看|显示|看一下|查一下|刷新|更新)(?:一下)?(?:你|账号|账户|平台|云端)?的?(?:所有|全部|当前|已配置|可用|支持)?的?模型(?:列表|清单)?$/u.test(q)
    || /^(?:所有|全部|已配置|可用)?的?模型(?:列表|清单)$/u.test(q)
}

export function parseModelCommand(input) {
  if (typeof input!=='string' || input.length>360) return
  const raw=input.trim()
  if (/[\r\n]/.test(raw)) return
  const text=raw.replace(/[。！？!?，,]+$/u,'').trim()
    .replace(/^(?:(?:请问|请|麻烦|能不能|可以|帮我|给我|帮忙|我要|我想|你|先|把)[，, ]*)+/u,'')
    .replace(/(?:吧|好吗|可以吗|谢谢)$/u,'').trim()
  if (/^\/models?$/i.test(text) || asksForModels(raw)) return {action:'list'}
  if (/^\/model current$|^(?:查看|查询)?(?:当前|现在|目前|正在)?(?:用的|使用的|用|使用)?(?:是什么|是哪个|哪个|什么)模型$|^(?:查看|查询)?(?:当前|现在|目前)(?:的)?模型(?:是哪个|是什么)?$/i.test(text)) return {action:'current'}
  const named=/^\/model use ([a-z0-9_-]{1,40})$/i.exec(text)
  if (named) return {action:'switch',target:named[1]}
  if (/^(?:确认切换(?:模型)?|\/model confirm)$/i.test(text)) return {action:'confirm'}
  if (/^(?:取消切换(?:模型)?|\/model cancel)$/i.test(text)) return {action:'cancel'}
  if (/^(?:恢复|回到|用回|切回|切换到|换回|使用)(?:默认|主)(?:模型)?$|^\/model (?:reset|auto)$/i.test(text)) return {action:'reset'}
  if (/^\/model next$|^(?:模型)?(?:切换|切|换)(?:到|成)?(?:个|一个|另一个|一下|下一个|别的|其他)?模型(?:一下)?$|^(?:切换到|换到|换成|切到)?下一个模型$/i.test(text)) return {action:'next'}
  const match=/^(?:\/model\s+|(?:当前|本次|这个)?(?:会话)?\s*的?(?:模型)?\s*(?:切换|切|换|改)(?:一下)?\s*(?:模型)?\s*(?:为|成|到|至|回|用)\s*|(?:切换模型|换模型|切换|换用|改用)\s*[:：]?\s*|(?:切|换)\s+)(.+)$/i.exec(text)
  if (!match) return
  const target=match[1].trim().replace(/\s*模型$/u,'').replace(/^[「“"](.+)[」”"]$/u,'$1').trim()
    .replace(/^gpt\s+(\d+(?:\.\d+)?)(?:\s+([a-z]+))?$/i,(_,version,variant)=>'gpt-'+version+(variant?'-'+variant:''))
  if (!target || /[\s，。！？,;；]/.test(target)) return
  if (/^(?:默认|主)$/.test(target)) return {action:'reset'}
  if (/^(?:下一个|另一个|一个|个|其他|别的)$/.test(target)) return {action:'next'}
  // Do not intercept ordinary sentences that merely start with “切换”.
  if (!/^[a-z0-9_.:/-]+$/i.test(target) && !/^\/model /i.test(text)) return
  return {action:'switch',target}
}

function matches(profiles,target) {
  const exact=profiles.find(s=>s.name===target)
  if (exact) return [exact]
  const name=target.toLowerCase()
  const found=profiles.filter(s=>s.name.toLowerCase()===name || s.model.toLowerCase()===name)
  if (found.length) return found
  if (name==='byok') return profiles.filter(s=>sourceKind(s)==='byok')
  const key=compact(name)
  if (!key) return []
  return profiles.filter(s=>{
    if (compact(s.model)===key) return true
    const gpt=/^gpt-([\d.]+)-([a-z]+)$/i.exec(s.model)
    return gpt && [gpt[2],'gpt'+gpt[2],'gpt'+compact(gpt[1]),compact(gpt[1])].includes(key)
  })
}

// Account routes use model IDs, never model-supplied URLs or credentials.
// Derive short names for the picker without consuming local profile slots.
export function accountSources(info,configured=[],desktop=false) {
  if (!info?.signedIn || !Array.isArray(info.models)) return []
  const names=new Set(configured.map(s=>s.name.toLowerCase()))
  const providers=new Set(configured.map(s=>s.providerId))
  const result=[]
  for (const model of new Set(info.models.slice(0,256))) {
    let source
    try {
      source=validateSource({name:'cloud',model,auth:'account',accountId:info.accountId,baseUrl:platformURL,...(desktop?{desktop:true}:{})})
    } catch { continue }
    if (providers.has(source.providerId)) continue
    const alias=/^gpt-[\d.]+-([a-z]+)$/i.exec(model)?.[1]
    const base=(alias||model).toLowerCase().replace(/[^a-z0-9_-]+/g,'-').slice(0,40)
    let name=base
    if (name==='off' || names.has(name)) {
      const suffix=source.providerId.slice(-10)
      name=base.slice(0,26)+'-'+suffix
      for(let i=1;names.has(name);i++) name=base.slice(0,25)+'-'+suffix+'-'+i
    }
    providers.add(source.providerId)
    names.add(name)
    result.push({...source,name})
  }
  return result
}

export async function openChatModels(home,config,service,identity) {
  const {DatabaseSync}=await import('node:sqlite')
  return new ChatModels(new DatabaseSync(join(home,'chat-models.sqlite')),config,service,identity)
}

// A stopped service cannot query its Windows identity. Keep only the list of
// model IDs last confirmed for the pinned provider. This never authorizes
// inference: refresh() still checks the live service identity and entitlement.
function serviceStamp(home) {
  if (!home) return
  const info=statSync(join(home,'runtime.agent-service.sqlite'),{throwIfNoEntry:false,bigint:true})
  if(info?.isFile())return [info.ino,info.mtimeNs,info.size].join('/')
}

export async function serviceModelList(home,config) {
  if (process.platform!=='win32'||!config) return
  if (config.desktop) return
  const candidates=account(config)?[config]:allSources(config).filter(s=>account(s)&&!s.desktop)
  if (!candidates.length) return
  let db
  try {
    const stamp=serviceStamp(home)
    const path=join(home,'chat-models.sqlite')
    if (!stamp||!statSync(path,{throwIfNoEntry:false})?.isFile()) return
    const {DatabaseSync}=await import('node:sqlite')
    db=new DatabaseSync(path,{readOnly:true})
    db.exec('PRAGMA trusted_schema=OFF')
    const row=db.prepare('SELECT provider, models FROM service_model_list WHERE stamp=?').get(stamp)
    const source=candidates.find(s=>s.providerId===row?.provider)
    if (!source) return
    const info={signedIn:true,accountId:source.accountId,models:JSON.parse(row.models)}
    return {...info,models:accountSources(info).map(s=>s.model)}
  } catch { /* Older runtimes did not keep this optional model list. */ }
  finally {db?.close()}
}

export class ChatModels {
  #pending=new Map()
  #registered=new WeakMap()
  #refreshing
  #expires=0
  #stamp
  #allowed=new Set()
  #inputs={}
  #tokenInputs={}
  #tokenDeadline=0
  #tokenRequest
  async refreshInputs(core){
    await this.refresh()
    if(sourceKind(this.primary)!=='token'||!core?.balance||Date.now()<this.#tokenDeadline)return
    if(!this.#tokenRequest){
      this.#tokenRequest=core.balance().then(result=>{
        this.#tokenInputs=result?.inputs??{}
        this.#tokenDeadline=Date.now()+60000
      }).catch(()=>{
        this.#tokenInputs={}
        this.#tokenDeadline=Date.now()+10000
      }).finally(()=>{this.#tokenRequest=null})
    }
    await this.#tokenRequest
  }
  inputs(source){
    if(!source)return []
    if(sourceKind(source)==='byok')return ['text','image']
    const known=(account(source)?this.#inputs:this.#tokenInputs)[source.model]
    return Array.isArray(known)?known.filter(k=>['text','image','document','audio','video'].includes(k)):['text']
  }
  constructor(db,config,service,identity) {
    this.db=db
    this.identity=identity
    this.scope=revision(config)+(service?':service':':user')
    if (service&&config.desktop) throw Error('Windows 服务不能使用桌面 DEV 登录。')
    // A dormant desktop profile must never borrow the Agent login, even
    // when the two accounts happen to have the same ID and model name.
    this.configured=allSources(config).filter(s=>!account(s)||!!s.desktop===!!config.desktop)
    this.profiles=this.configured
    this.primary=this.profiles[0]
    this.service=service
    this.backup=fallbackSource(config)
    db.exec(`PRAGMA trusted_schema=OFF;
      CREATE TABLE IF NOT EXISTS chat_models(
        session TEXT PRIMARY KEY, scope TEXT NOT NULL, name TEXT NOT NULL, provider TEXT NOT NULL,
        delivery TEXT, receipt TEXT
      )`)
    if (service) db.exec('CREATE TABLE IF NOT EXISTS service_model_list(slot INTEGER PRIMARY KEY CHECK(slot=1),provider TEXT,stamp TEXT,models TEXT)')
  }
  close(){ this.db.close() }
  async refresh(force=false) {
    if (!this.identity || process.platform!=='win32' || (this.service&&!account(this.primary))) return
    if (this.#refreshing) {
      if (!force) return this.#refreshing
      // A status call started before the browser callback may still see the old session.
      await this.#refreshing
      if (this.#refreshing) return this.#refreshing
    }
    const file=this.identity.home && join(this.identity.home,this.service?'runtime.agent-service.sqlite':'runtime.agent-id.sqlite')
    let stamp=null
    if (file) {
      try { stamp=statSync(file,{throwIfNoEntry:false})?.mtimeMs }
      catch { stamp=undefined }
    }
    if (!force && this.#stamp===stamp && Date.now()<this.#expires) return
    this.#refreshing=(async()=>{
      let info,owner
      const desktop=this.primary.desktop
      try {
        if (desktop) {
          // Authorization for pairing and existing project sessions remains
          // with the Agent identity. The desktop account is only a payer.
          if (file&&stamp!==undefined) {
            try {owner=await this.identity.command('status')} catch {}
          } else owner={signedIn:false}
          info=await this.identity.desktop(this.primary.accountId)
          if (info?.signedIn&&info.accountId!==this.primary.accountId) info={signedIn:false}
        } else {
          info=file && stamp===undefined?{signedIn:false}:await this.identity.command('status')
          owner=info
        }
      } catch { info=null }
      this.problem=!info || (info.signedIn&&!Array.isArray(info.models))?'暂时无法获取账户模型列表。':
        !info.signedIn && this.configured.some(account)?desktop?'请在桌面 DEV 版登录原绑定账号。':'请重新登录 OpenCoT ID。':''
      const primary=account(this.primary)
      const matches=info?.signedIn&&(!primary||this.primary.accountId===info.accountId)
      if (this.service && primary) {
        try {
          const stamp=serviceStamp(this.identity.home)
          if (!matches || !stamp || !Array.isArray(info.models)) {
            this.db.exec('DELETE FROM service_model_list')
          } else {
            const ids=JSON.stringify(accountSources(info).map(s=>s.model))
            this.db.prepare(`INSERT INTO service_model_list VALUES(1,?,?,?)
              ON CONFLICT(slot) DO UPDATE SET provider=excluded.provider,stamp=excluded.stamp,models=excluded.models
              WHERE provider<>excluded.provider OR stamp<>excluded.stamp OR models<>excluded.models`)
              .run(this.primary.providerId,stamp,ids)
          }
        } catch { /* A cache failure must not prevent live conversation. */ }
      }
      const name=owner?.displayName
      this.ownerName=matches&&typeof name==='string'&&/^[^@<>\p{C}]{1,32}$/u.test(name)?name.trim():''
      this.loginNeeded=primary&&!!info&&!matches
      this.accountOffline=primary&&!info
      // A transient transport failure must not be interpreted as a logout.
      this.onAccount?.(owner ? owner.signedIn ? owner.accountId : null : undefined)
      this.#inputs=info?.inputs??{}
      const discovered=accountSources(info,this.configured,desktop)
      this.#allowed=new Set(discovered.map(s=>s.providerId))
      for (const s of this.configured) {
        if (account(s)&&info?.signedIn&&info.accountId===s.accountId&&Array.isArray(info.models)&&info.models.includes(s.model)) {
          this.#allowed.add(s.providerId)
        }
      }
      this.profiles=[...this.configured,...discovered]
      this.#stamp=stamp
      this.#expires=Date.now()+(this.problem?5000:desktop?30000:60000)
    })()
    try { await this.#refreshing } finally { this.#refreshing=undefined }
  }
  // Never try the primary environment key on an unrelated endpoint.
  supported(s) {
    if (account(s)) return !!s.desktop===!!this.primary.desktop&&this.#allowed.has(s.providerId) &&
      (!this.service || (account(this.primary)&&s.accountId===this.primary.accountId))
    if (s===this.primary) return true
    if (s.auth==='none') return true
    if (s.auth==='env') return false
    return !this.service || this.backup?.providerId===s.providerId
  }
  current(session) {
    const row=this.db.prepare('SELECT * FROM chat_models WHERE session=?').get(session)
    if (!row?.name) return {source:this.primary,custom:false,unavailable:!this.supported(this.primary)}
    const source=this.profiles.find(s=>s.name===row.name && s.providerId===row.provider)
      ?? this.profiles.find(s=>account(s)&&s.providerId===row.provider)
    if (row.scope!==this.scope || !source || !this.supported(source)) return {custom:true,unavailable:true}
    return {source,custom:true}
  }
  view(session) {
    const {source,custom,unavailable}=this.current(session)
    return {name:source?.name,model:source?.model,inputs:this.inputs(source),custom,unavailable:!!unavailable,primary:this.primary.model,
      problem:this.problem||undefined,choices:this.profiles.filter(s=>this.supported(s)).map(s=>({name:s.name,model:s.model,kind:sourceKind(s),inputs:this.inputs(s)}))}
  }
  // The desktop workbench may only switch within the same signed-in
  // account. Changes of payer or endpoint still require console confirmation.
  accountPicker(session) {
    const {source,custom,unavailable}=this.current(session)
    const active=source??this.primary
    if (!account(active)) return
    const choices=this.profiles.filter((s,i,all)=>account(s)&&s.accountId===active.accountId&&this.supported(s)
      &&all.findIndex(p=>p.providerId===s.providerId)===i)
      .map(s=>({id:s.providerId,model:s.model,primary:s===this.primary}))
    return {id:unavailable?'':active.providerId,custom,choices,desktop:!!active.desktop}
  }
  // Display metadata only. Do not export endpoint URLs, account IDs, keys or
  // the inactive provider catalog into a chat window.
  workbenchModel(session) {
    const {source,custom,unavailable}=this.current(session)
    return {model:source?.model,kind:source&&sourceKind(source),custom,unavailable:!!unavailable}
  }
  selectAccount(session,id) {
    const picker=this.accountPicker(session)
    const choice=picker?.choices.find(s=>s.id===id)
    const target=choice&&this.profiles.find(s=>s.providerId===choice.id)
    if (!target) throw Error('该账号模型已不可用，请刷新后重试。')
    this.#pending.delete(session)
    this.#saveSelection(session,target,choice.primary)
    return this.accountPicker(session)
  }
  #saveSelection(session,target,reset,delivery,reply) {
    this.db.prepare('INSERT OR REPLACE INTO chat_models(session,scope,name,provider,delivery,receipt) VALUES(?,?,?,?,?,?)')
      .run(session,this.scope,reset?'':target.name,reset?'':target.providerId,delivery??null,delivery?reply:null)
  }
  async prepare(core,source) {
    if (account(source)&&(source.desktop||this.primary.desktop)&&!this.supported(source)) throw Error('桌面 DEV 账号或模型已不可用。')
    if (source===this.primary) return core.config
    if (account(source)) return source
    if (this.service && source.auth==='stored') return {...source,auth:'env',providerId:source.providerId+'-svc'}
    let loaded=this.#registered.get(core)
    if (!loaded) this.#registered.set(core,loaded=new Map())
    if (!loaded.has(source.providerId)) {
      loaded.set(source.providerId,core.register(source).catch(e=>{loaded.delete(source.providerId);throw e}))
    }
    await loaded.get(source.providerId)
    return source
  }
  async route(core,session) {
    const row=this.db.prepare("SELECT provider FROM chat_models WHERE session=? AND name<>''").get(session)
    if (!row) return
    if (!this.configured.some(s=>!account(s)&&s.providerId===row.provider)) await this.refresh()
    const {source,custom,unavailable}=this.current(session)
    if (!custom) return
    if (unavailable) throw new Error('此会话的模型配置已变更。请重新指定模型，或发送“恢复默认模型”。')
    return this.prepare(core,source)
  }
  async handle(core,session,prompt,delivery) {
    const cmd=parseModelCommand(prompt)
    if (!cmd) {
      this.#pending.delete(session)
      return
    }
    if (delivery) {
      // If a crash occurs after saving the choice but before enqueuing the
      // Telegram receipt, a replay of "next" must not advance twice.
      const prior=this.db.prepare('SELECT receipt FROM chat_models WHERE session=? AND delivery=?').get(session,delivery)
      if (prior?.receipt) return prior.receipt
    }
    if (cmd.action!=='cancel') await this.refresh(true)
    const {source,custom,unavailable}=this.current(session)
    const choices=this.profiles.filter(s=>this.supported(s))
    const list=()=>[...choices.map(s=>label(s)+'（'+({account:'账户',desktop:'桌面 DEV 账号',token:'独立 Token',byok:'BYOK'})[sourceKind(s)]+'）'+(s===source?' ✓ 当前':'')),
      this.problem].filter(Boolean).join('\n')
    if (cmd.action==='list') return '当前会话可选模型（'+choices.length+' 个）\n'+list()+
      (choices.length?'\n说“切换到 '+(choices.find(s=>s!==source)??choices[0]).name+'”即可选择。':'')+
      (unavailable?'\n原模型当前不可用，请重新选择。':'')
    if (cmd.action==='current') return !unavailable?'当前会话使用 '+label(source)+(custom?'。':'（跟随主模型）。'):'原模型不可用，请发送“查看模型”。'
    const pending=this.#pending.get(session)
    this.#pending.delete(session)
    if (cmd.action==='cancel') return '未更改当前会话的模型。'
    let target,reset=cmd.action==='reset'
    if (cmd.action==='confirm') {
      if (!pending || pending.until<Date.now()) return '没有待确认的切换。请重新指定模型。'
      target=pending.source
      reset=pending.reset
    } else if (reset) target=this.primary
    else if (cmd.action==='next') {
      const index=choices.indexOf(source)
      const others=[...choices.slice(index+1),...choices.slice(0,Math.max(0,index))].filter(s=>s.providerId!==source?.providerId)
      target=others.find(s=>source && origin(s)===origin(source) && s.accountId===source.accountId) ?? others[0]
      if (!target) return '没有其他可直接使用的模型。'+(this.problem||'请在「账号与模型」中查看账号或添加配置。')
    } else {
      const eligible=matches(choices,cmd.target)
      const found=eligible.length?eligible:matches(this.profiles,cmd.target)
      if (found.length!==1) return (found.length?'匹配到多个配置，请指定配置名。':'没有匹配的模型。')+'\n'+list()
      target=found[0]
    }
    if (!this.supported(target)) return account(target)?'当前账号无法使用该模型。请检查账号和可用模型列表，本次未切换。':'当前身份无法直接使用该模型。请在本机配置专属密钥或检查服务身份。'
    if (!reset && target===source) return '当前会话已在使用 '+label(source)+'。'
    if (cmd.action!=='confirm' && (!source || origin(source)!==origin(target) || source.accountId!==target.accountId)) {
      this.#pending.set(session,{source:target,reset,until:Date.now()+120000})
      return '切到 '+label(target)+' 后，后续请求会将本会话历史、相关记忆及工具结果发送到 '+origin(target)+
        '。请在两分钟内回复“确认切换”，或回复“取消切换”。当前模型尚未改变。'
    }
    try {
      await this.prepare(core,target)
    } catch {return '模型凭据或服务暂不可用。当前会话未切换，请检查本机配置。'}
    const reply=(reset?'此会话已恢复跟随主模型 ':'此会话已切换到 ')+label(target)+'。从下一条消息生效。'
    this.#saveSelection(session,target,reset,delivery,reply)
    return reply
  }
}
