// SPDX-License-Identifier: MIT
// Match standalone user commands only. No model output, tool responses,
// scheduled prompts or recalled memories pass through this parser.
import { join } from 'node:path'
import { allSources, sourceKind, fallbackSource, revision } from './profile.mjs'

const label=s=>s.name+' · '+s.model
const origin=s=>new URL(s.baseUrl).origin
const account=s=>s.auth==='account'
const compact=s=>s.toLowerCase().replace(/[\s_.-]/g,'')

export function parseModelCommand(input) {
  if (typeof input!=='string' || input.length>360) return
  const raw=input.trim()
  if (/[\r\n]/.test(raw)) return
  const text=raw.replace(/[。！？!?，,]+$/u,'').trim()
    .replace(/^(?:(?:请|麻烦|能不能|可以|帮我|给我|帮忙|我要|我想|你|先|把)[，, ]*)+/u,'')
    .replace(/(?:吧|好吗|可以吗|谢谢)$/u,'').trim()
  if (/^(?:我|我现在|现在|当前)?(?:有|可以用|能用|支持)(?:哪些|什么)(?:可用的?|平台|其他)?模型(?:可以用|可用)?$/u.test(text)) return {action:'list'}
  if (/^\/models?$|^(?:列出|列一下|显示|查看|看看|看一下)?(?:所有|全部|当前|已配置的?|可用的?)?模型(?:列表|清单)$|^(?:有|列出|显示|查看|看看|看一下|都有哪些|有哪些|还有哪些|支持哪些|可以用哪些)(?:哪些|什么|所有|全部|当前|可用的?|已配置的?)?模型(?:可以用|可用)?$|^模型有哪些$/i.test(text)) return {action:'list'}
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
    .replace(/^gpt\s+(\d+(?:\.\d+)?)(?:\s+(luna|sol|astra))?$/i,(_,version,variant)=>'gpt-'+version+(variant?'-'+variant:''))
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

export async function openChatModels(home,config,service,identity) {
  const {DatabaseSync}=await import('node:sqlite')
  return new ChatModels(new DatabaseSync(join(home,'chat-models.sqlite')),config,service,identity)
}

export class ChatModels {
  #pending=new Map()
  #registered=new WeakMap()
  constructor(db,config,service,identity) {
    this.db=db
    this.identity=identity
    this.scope=revision(config)+(service?':service':':user')
    this.profiles=allSources(config)
    this.primary=this.profiles[0]
    this.service=service
    this.backup=fallbackSource(config)
    db.exec(`PRAGMA trusted_schema=OFF;
      CREATE TABLE IF NOT EXISTS chat_models(
        session TEXT PRIMARY KEY, scope TEXT NOT NULL, name TEXT NOT NULL, provider TEXT NOT NULL,
        delivery TEXT, receipt TEXT
      )`)
  }
  close(){ this.db.close() }
  // Never try the primary environment key on an unrelated endpoint.
  supported(s) {
    if (s===this.primary) return true
    if (account(s)) return !this.service || (account(this.primary)&&s.accountId===this.primary.accountId)
    if (s.auth==='none') return true
    if (s.auth==='env') return false
    return !this.service || this.backup?.providerId===s.providerId
  }
  current(session) {
    const row=this.db.prepare('SELECT * FROM chat_models WHERE session=?').get(session)
    if (!row?.name) return {source:this.primary,custom:false}
    const source=this.profiles.find(s=>s.name===row.name && s.providerId===row.provider)
    if (row.scope!==this.scope || !source || !this.supported(source)) return {custom:true,unavailable:true}
    return {source,custom:true}
  }
  view(session) {
    const {source,custom,unavailable}=this.current(session)
    return {name:source?.name,model:source?.model,custom,unavailable:!!unavailable,
      choices:this.profiles.filter(s=>this.supported(s)).map(s=>({name:s.name,model:s.model,kind:sourceKind(s)}))}
  }
  async prepare(core,source) {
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
    const {source,custom,unavailable}=this.current(session)
    if (unavailable) throw new Error('此会话的模型配置已变更。请重新指定模型，或发送“恢复默认模型”。')
    return custom?this.prepare(core,source):undefined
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
    const {source,custom}=this.current(session)
    const choices=this.profiles.filter(s=>this.supported(s))
    const list=()=>choices.map(s=>label(s)+(sourceKind(s)==='byok'?'（BYOK）':'')+(s===source?' ✓':'')).join('\n')
    if (cmd.action==='list') return '当前会话可选模型\n'+list()+'\n说“切换到 配置名”即可切换。'+
      (choices.length<this.profiles.length?' 其他配置需要专属密钥或另一个系统身份。':'')
    if (cmd.action==='current') return source?'当前会话使用 '+label(source)+(custom?'。':'（跟随主模型）。'):'原配置已变化，请重新选择模型。'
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
      if (!target) return '没有其他可直接使用的模型。请先到本机「账号与模型」添加配置。'
    } else {
      const found=matches(this.profiles,cmd.target)
      if (found.length!==1) return (found.length?'匹配到多个配置，请指定配置名。':'没有匹配的模型。')+'\n'+list()
      target=found[0]
    }
    if (!this.supported(target)) return '当前身份无法直接使用该模型。请在本机配置专属密钥或检查服务身份。'
    if (!reset && target===source) return '当前会话已在使用 '+label(source)+'。'
    if (cmd.action!=='confirm' && (!source || origin(source)!==origin(target) || source.accountId!==target.accountId)) {
      this.#pending.set(session,{source:target,reset,until:Date.now()+120000})
      return '切到 '+label(target)+' 后，后续请求会将本会话历史、相关记忆及工具结果发送到 '+origin(target)+
        '。请在两分钟内回复“确认切换”，或回复“取消切换”。当前模型尚未改变。'
    }
    try {
      if (account(target)) {
        const info=await this.identity.command('status')
        if (!info.signedIn || info.accountId!==target.accountId || !info.models?.includes(target.model))
          return '当前账号无法使用该模型。请检查账号和可用模型列表，本次未切换。'
      }
      await this.prepare(core,target)
    } catch {return '模型凭据或服务暂不可用。当前会话未切换，请检查本机配置。'}
    const reply=(reset?'此会话已恢复跟随主模型 ':'此会话已切换到 ')+label(target)+'。从下一条消息生效。'
    this.db.prepare('INSERT OR REPLACE INTO chat_models(session,scope,name,provider,delivery,receipt) VALUES(?,?,?,?,?,?)')
      .run(session,this.scope,reset?'':target.name,reset?'':target.providerId,delivery??null,delivery?reply:null)
    return reply
  }
}
