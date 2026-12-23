// SPDX-License-Identifier: MIT
import {randomUUID} from 'node:crypto'
import {guides,setupIntent} from './channel-setup.mjs'
import {digest,official} from './plugin-store.mjs'
import {Pairing} from './wechat.mjs'
import {checkSession} from './workspace.mjs'

const labels={available:'未安装',disabled:'未启用',ready:'进程就绪',offline:'离线',blocked:'绑定冲突',starting:'启动中'}
const ttl=10*60_000
const terminal=new Set(['done','cancelled','retry'])
const ensure=(ok,msg='操作已更新，请核对最新卡片。')=>{if(!ok)throw Error(msg)}
const version=(p)=>p.installed&&p.version.localeCompare(p.installed,'en',{numeric:true})>0
const commands={review:'确认并继续',refresh:'刷新二维码',pin:'提交验证码',fields:'确认保存并启用',confirm:'确认绑定并启用',retry:'重新检查',cancel:'取消',close:'收起'}
const secretFields=[{key:'pin',label:'微信显示的数字验证码',secret:true}]
const summary=p=>p.name+' · '+(p.installed?'v'+p.installed+' · ':'')+labels[p.state]+
  (p.kind==='channel'&&p.installed?(p.configured?' · 已配置':' · 待配置'):'')+(version(p)?' · 可升级到 v'+p.version:'')
const newer='当前会话的授权已失效。请检查后再继续。'

// The model can suggest plain follow-up questions. Only local, authenticated
// owner surfaces may create a plan or exercise its single-use challenge.
export class Setup {
  constructor(plugins,makePair=()=>new Pairing()){
    this.plugins=plugins
    this.makePair=makePair
    this.cards=new Map()
    this.scope=plugins.tasks.profile
    this.db=plugins.db
    this.db.exec('CREATE TABLE IF NOT EXISTS setup_cards(scope TEXT,session TEXT,id TEXT,action TEXT,state TEXT,updated INTEGER,PRIMARY KEY(scope,session));'+
      'CREATE TABLE IF NOT EXISTS setup_events(scope TEXT,session TEXT,id TEXT,state TEXT,at INTEGER)')
    // Do not persist tickets, QR images, owner identifiers, PINs or form values.
    // Interrupted operations always require a fresh review against live state.
    for(const r of this.db.prepare("SELECT * FROM setup_cards WHERE scope=? AND updated>? AND state NOT IN ('done','cancelled')").all(this.scope,Date.now()-86400000)){
      if(!official.has(r.id))continue
      const c={id:r.id,session:r.session,action:r.action}
      this.cards.set(r.session,c)
      this.step(c,'retry','上次配置未完成。请核对当前状态后重新开始，旧授权已失效。')
    }
  }
  get busy(){return [...this.cards.values()].some(c=>c.state==='working')}
  close(){this.closed=true;for(const c of this.cards.values())this.clear(c);this.cards.clear()}
  clear(c){
    clearTimeout(c.poll)
    clearTimeout(c.timer)
    if(c.pair)c.pair.session=null
    delete c.matrix
    delete c.pair
    delete c.ticket
    delete c.owner
  }
  snapshot(id){
    const r=this.plugins.row(id)
    return digest(JSON.stringify([this.plugins.catalog.get(id),r?.meta,r?.enabled,r?.binding,r?.profile,!!r?.config]))
  }
  current(c){return !this.closed&&this.cards.get(c.session)===c}
  step(c,state,text,ms=ttl){
    if(!this.current(c))return
    const stop=terminal.has(state)
    if(stop)this.clear(c)
    clearTimeout(c.timer)
    Object.assign(c,{state,text,proof:randomUUID(),expires:Date.now()+ms})
    this.db.prepare('INSERT OR REPLACE INTO setup_cards VALUES(?,?,?,?,?,?)').run(this.scope,c.session,c.id,c.action,state,Date.now())
    this.db.prepare('INSERT INTO setup_events VALUES(?,?,?,?,?)').run(this.scope,c.session,c.id,state,Date.now())
    if(state!=='working')c.timer=setTimeout(()=>{
      if(!this.current(c))return
      if(stop)this.remove(c)
      else this.step(c,'retry',c.pair?'二维码已过期。请重新申请。':'授权已过期。请重新核对。')
    },ms).unref()
  }
  remove(c){
    this.clear(c)
    this.cards.delete(c.session)
    this.db.prepare('DELETE FROM setup_cards WHERE scope=? AND session=?').run(this.scope,c.session)
  }
  item(id){return this.plugins.list().find(p=>p.id===id)}
  status(id){
    const p=this.item(id)
    if(!p)return '请核对当前插件目录。'
    const dm=p.kind==='channel'&&p.state==='ready'&&this.plugins.destination(id)
    return summary(p)+(p.state==='ready'&&p.kind==='channel'?(dm?'。已收到主人私聊。':'。尚未收到主人私聊，请从该平台发一条消息验证收发。'):
      p.state==='blocked'?'。请检查其他实例是否占用账号，或原有绑定是否仍然有效。':
      p.state==='offline'?'。请检查网络和平台授权，可发“重新连接'+p.name+'”尝试恢复，或发“重新绑定'+p.name+'”更换配置。':
      p.state==='available'?'。发“连接'+p.name+'”开始安装。':'')
  }
  hint(){
    const items=this.plugins.list().filter(p=>Object.hasOwn(guides,p.id))
    return 'This host offers local owner setup via chat. Available plugins with actual state: '+items.map(summary).join(', ')+
      '. For setup requests suggest a short reply choice “连接<name>” or “检查<name>” using the exact name. The host opens a separate review card after the owner sends it. Never ask for credentials or PINs in chat. Never claim installation, connection or approval based on text.'
  }
  plan(session,prompt){
    const intent=setupIntent(prompt)
    if(!intent)return
    checkSession(session)
    const {id,action}=intent
    if(action==='inventory')return this.plugins.list().map(summary).join('\n')+'\n可说“连接微信”“更新飞书插件”或“检查钉钉”。'
    if(id==='adapter-telegram'&&this.plugins.telegram()&&!this.item(id).installed)return '本实例已经绑定内置 Telegram 机器人，现有账号和审批设置保持不变。请在控制台检查队列。'
    if(action==='check')return this.status(id)
    const existing=this.cards.get(session)
    if(existing)this.view(session)
    if(existing&&!terminal.has(existing.state))return existing.id===id?'已在当前会话创建配置卡片，请继续核对。':'请先完成或取消当前会话里的配置。'
    if(existing)this.remove(existing)
    return this.begin(session,id,action)
  }
  begin(session,id,action){
    ensure(official.has(id)&&Object.hasOwn(guides,id))
    for(const other of this.cards.values())if(other.id===id&&!terminal.has(other.state))
      return '该插件正在另一个会话中配置，请在原会话继续。'
    const p=this.item(id),g=guides[id],row=this.plugins.row(id)
    const update=action==='update',replace=action==='rebind'&&p.kind==='channel'
    if(update&&!version(p))return this.status(id)+(p.installed?'。本机目录中没有更高版本。':'')
    if(!update&&!replace&&p.state==='ready')return this.status(id)
    if(!update&&!replace&&p.state==='blocked')return this.status(id)
    const install=!p.installed,bind=p.kind==='channel'&&(replace||!p.configured||row?.profile!==this.scope)
    const title=update?'更新至 v'+p.version:
      (install?'安装并':'')+(bind?(g.mode==='qr'?'申请微信二维码':g.mode==='form'?'填写渠道配置':'配置回环并启用'):row?.enabled?'检查并恢复连接':'启用')
    const warning=bind&&p.configured?' 换绑时将隔离旧队列并撤销旧渠道授权。':''
    const c={session,id,action,install,bind,update,stamp:this.snapshot(id),warning,title,v:update||install?p.version:p.installed}
    this.cards.set(session,c)
    this.step(c,'review',title+'。'+g.help+warning+(p.permissions.length?'\n权限 · '+p.permissions.join('、'):''))
    return '已准备好'+p.name+'的配置卡片。请核对后确认。'
  }
  view(session){
    checkSession(session)
    const c=this.cards.get(session)
    if(!c)return {card:null}
    if(c.state!=='working'&&!terminal.has(c.state)&&(Date.now()>=c.expires||this.snapshot(c.id)!==c.stamp))
      this.step(c,'retry',newer)
    const {id,state,text,proof,expires}=c
    const ops=state==='working'?[]:state==='retry'?['retry','close']:terminal.has(state)?['close']:
      state==='qr'?['refresh','cancel']:[state,'cancel']
    const fields=state==='fields'?guides[id].fields:state==='pin'?secretFields:[]
    const qr=state==='qr'?c.matrix:undefined
    return {card:{id,state,text,proof,expires,fields,qr,title:official.get(id).name+(c.v?' · v'+c.v:''),
      buttons:ops.map(op=>({op,label:op==='review'?'确认'+c.title:commands[op]}))}}
  }
  async command(session,options){
    checkSession(session)
    const card=this.view(session).card
    const {op,proof,values={}}=options||{}
    ensure(card&&card.proof===proof&&card.buttons.some(b=>b.op===op))
    const c=this.cards.get(session)
    if(op==='close'){this.remove(c);return {card:null}}
    if(op==='cancel'){
      this.step(c,'cancelled','已取消。已安装的插件保留，未提交的绑定已作废。')
      return this.view(session)
    }
    if(op==='retry'){
      this.remove(c)
      const reply=this.begin(session,c.id,c.action)
      if(!this.cards.has(session)){
        this.cards.set(session,c)
        this.step(c,'done',reply)
      }
      return this.view(session)
    }
    ensure(values&&typeof values==='object'&&!Array.isArray(values)&&Object.keys(values).length===card.fields.length&&
      card.fields.every(({key})=>Object.hasOwn(values,key)&&typeof values[key]==='string'&&values[key].trim()&&values[key].length<=512&&!/[\p{C}]/u.test(values[key])),
      '请在专用表单中填写全部字段。')
    if(op==='pin')ensure(/^\d{1,12}$/.test(values.pin),'请填写微信显示的数字。')
    if(op==='pin'){
      this.step(c,'qr','正在核对验证码…',Math.max(1,c.deadline-Date.now()))
      this.poll(c,values.pin)
      return this.view(session)
    }
    const p=this.plugins
    const run=(verb,data)=>p.command(verb,c.id,data)
    this.step(c,'working','正在处理，请稍候…')
    try{
      if(c.update){
        await run('update')
        this.step(c,'done','更新完成。'+this.status(c.id))
        return this.view(session)
      }
      if(op==='review'&&c.install){
        await run('install')
        ensure(p.row(c.id)?.meta)
        c.stamp=this.snapshot(c.id)
      }
      if(c.bind&&(op==='review'||op==='refresh')){
        if(guides[c.id].mode==='qr'){
          this.clear(c)
          const pair=c.pair=this.makePair()
          const {ticket,matrix}=await pair.command(p,'pair',{})
          ensure(this.current(c)&&c.stamp===this.snapshot(c.id))
          c.ticket=ticket
          c.matrix=matrix.map(row=>row.map(v=>v?'1':'0').join(''))
          c.deadline=pair.session.expires
          this.step(c,'qr','请用本人微信扫码并在手机上确认。',Math.max(1,c.deadline-Date.now()))
          this.poll(c)
          return this.view(session)
        }
        if(guides[c.id].mode==='form'){
          this.step(c,'fields',guides[c.id].help+c.warning+' 密钥仅交给本机渠道服务。')
          return this.view(session)
        }
        await run('configure',{owner:'demo-user'})
      }
      if(op==='fields')await run('configure',Object.fromEntries(card.fields.map(({key})=>[key,values[key].trim()])))
      if(op==='confirm')await c.pair.command(p,'bind',{ticket:c.ticket,owner:c.owner})
      if(!p.row(c.id).enabled)await run('enable')
      else if(!p.workers.has(c.id))p.launch(c.id)
      const check=await run('probe')
      ensure(check.connected)
      this.step(c,'done',this.status(c.id))
    }catch{
      const it=this.item(c.id)
      if(it?.configured&&c.action==='rebind'&&c.stamp!==this.snapshot(c.id))c.action='connect'
      const issue=p.conflicts.has(c.id)?'该账号可能正由另一个实例使用。':it?.configured?'请检查网络与平台配置。需要修改时请发“重新绑定'+it.name+'”。':'请检查网络或重新填写配置。'
      this.step(c,'retry','未能完成操作。'+(it?summary(it)+'。':'')+issue)
    }
    return this.view(session)
  }
  async poll(c,pin){
    const proof=c.proof
    const valid=()=>this.current(c)&&proof===c.proof
    try{
      const result=await c.pair.command(this.plugins,'poll',{ticket:c.ticket,pin})
      if(!valid())return
      const left=c.deadline-Date.now()
      if(left<=0||c.stamp!==this.snapshot(c.id)||result.status==='expired')return this.step(c,'retry',newer)
      if(result.status==='confirmed'){
        ensure(typeof result.owner==='string'&&result.owner.length<=512&&!/[\p{C}]/u.test(result.owner))
        c.owner=result.owner
        delete c.matrix
        return this.step(c,'confirm','请核对微信 ID\n'+c.owner+'\n确认后将其绑定为本实例的主人私聊并启用。'+c.warning,left)
      }
      if(result.status==='pin')return this.step(c,'pin','请在下方输入微信显示的数字验证码，切勿发到聊天中。',left)
      if(result.scanned)c.text='已扫码，请在手机上确认。'
      c.failures=0
    }catch{
      if(!valid())return
      c.failures=(c.failures||0)+1
      if(pin||c.failures>=3)return this.step(c,'retry','无法确认扫码状态，请重新申请二维码。')
    }
    if(valid())c.poll=setTimeout(()=>this.poll(c),c.failures?2500:1250).unref()
  }
}
