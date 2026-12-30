// SPDX-License-Identifier: MIT
import {createHash,randomUUID} from 'node:crypto'
import {localZone,quietAt,quietHours} from './time.mjs'
import {ownerAttention} from './owner-attention.mjs'
import {currentTeamNotice,forgetTeamNotices,latestTeamNotice,tickTeamNotices} from './team-reminders.mjs'

const hash=value=>createHash('sha256').update(JSON.stringify(value)).digest('hex')

// A notification is a hint, never a decision or a delegation of access.
// Match the owner's currently bound private route again at actual delivery.
export class PhoneReminders{
  constructor(phones,desk,current,attention=ownerAttention){
    Object.assign(this,{phones,desk,current,attention})
  }
  target(){
    const p=this.desk.profile()
    if(!['notice','files'].includes(p.mode)||!this.desk.matches(p))return
    return {channel:p.channel,key:hash([this.desk.scope,p.channel,p.binding,p.dm]),dest:this.desk.dest(p.channel)}
  }
  row(){
    const scope=this.phones.scope()
    if(scope)return this.phones.store.prepare('SELECT * FROM phone_notices WHERE scope=?').get(scope)
  }
  view(){
    const row=this.row(),target=this.target()
    const linked=!!target&&(!row||row.route===target.key)
    const status=dispatch=>{
      const state=this.desk.delivery?.({channel:target.channel,dispatch})
      return ['sent','uncertain','failed','cancelled','sending'].includes(state)?state:'queued'
    }
    const delivery=row?.queued&&linked?status(row.dispatch):undefined
    const team=row&&linked&&latestTeamNotice(this.phones,row)
    return {enabled:!!row,quiet:row?.quiet??'22:00-08:00',zone:row?.zone??localZone(),
      ...(team?{teamLast:team.at,teamDelivery:status(team.dispatch)}:{}),
      channel:target?.channel,linked,delivery,last:row?.queued?row.at:undefined}
  }
  configure({enabled,quiet=''}={}){
    const scope=this.phones.scope()
    if(!scope||typeof enabled!=='boolean'||typeof quiet!=='string'||quiet.length>11)
      throw Error('请核对手机提醒选项。')
    if(!enabled){
      this.phones.store.prepare('DELETE FROM phone_notices WHERE scope=?').run(scope)
      forgetTeamNotices(this.phones,scope)
      return {ok:true}
    }
    const route=this.target()
    if(!route||!this.phones.remote.config.enabled||!this.phones.view().some(p=>p.state==='approved'))
      throw Error('请先授权至少一台公网手机，并在主人设置中绑定可信私聊。')
    try{quietHours(quiet)}catch{throw Error('静默时段应为 HH:mm-HH:mm，起止时间不能相同。')}
    if(this.row()?.route===route.key){
      this.phones.store.prepare('UPDATE phone_notices SET quiet=?,zone=? WHERE scope=?').run(quiet,localZone(),scope)
    }else{
      forgetTeamNotices(this.phones,scope)
      this.phones.store.prepare('INSERT OR REPLACE INTO phone_notices(scope,route,quiet,zone,queued) VALUES(?,?,?,?,0)')
        .run(scope,route.key,quiet,localZone())
    }
    return {ok:true}
  }
  context(row){
    const cfg=this.phones.remote.config
    const wb=this.desk.tasks.workbench,core=this.current()
    if(!row||!cfg?.enabled||!this.phones.remote.peer||!core?.sessionRecovery||wb?.getOwnerAccount?.()!==cfg.owner||
       this.target()?.key!==row.route||!this.phones.view().some(p=>p.state==='approved'))return
    const sessions=[{name:'main'},...wb.published(core)]
    return {wb,core,sessions}
  }
  pending(row,context=this.context(row)){
    if(!context)return
    const {wb,core,sessions}=context
    let revision
    const {items}=this.attention(wb,core,sessions,key=>{revision=key})
    return items.length?(revision??hash(items.map(row=>JSON.stringify(row)).sort())):null
  }
  policy(dispatch,now=Date.now()){
    try{
      const row=this.row()
      if(!row||typeof dispatch!=='string')return 'cancel'
      if(dispatch.startsWith('phone-team-')){
        if(!currentTeamNotice(this.phones,row,dispatch,now,this.context(row)))return 'cancel'
      }else if(row.dispatch!==dispatch||row.at+86400000<=now||this.pending(row)!==row.revision)return 'cancel'
      return quietAt(quietHours(row.quiet),now,row.zone)?'hold':'send'
    }catch{return 'cancel'}
  }
  tick(now=Date.now()){
    if(this.next>now)return
    this.next=now+10000
    const row=this.row()
    if(!row)return
    const context=this.context(row)
    if(!context)return
    const quiet=quietAt(quietHours(row.quiet),now,row.zone)
    try{this.tickPhone(row,now,context,quiet)}
    finally{if(!quiet)tickTeamNotices(this,row,now,context)}
  }
  tickPhone(row,now,context,quiet){
    const revision=this.pending(row,context)
    if(!revision){
      if(revision===null&&row.dispatch)this.phones.store.prepare('UPDATE phone_notices SET revision=NULL,dispatch=NULL,queued=0 WHERE scope=?').run(row.scope)
      return
    }
    if((row.revision===revision&&row.queued)||quiet)return
    const dispatch=revision===row.revision?row.dispatch:'phone-'+randomUUID()
    if(dispatch!==row.dispatch)this.phones.store.prepare('UPDATE phone_notices SET revision=?,dispatch=?,queued=0,at=? WHERE scope=?')
      .run(revision,dispatch,now,row.scope)
    const route=this.target()
    if(route?.key!==row.route||this.policy(dispatch,now)!=='send')return
    // Intent precedes enqueue. Each existing transport deduplicates by dispatch.
    const message='OpenCoT 有待处理事项，请打开手机入口重新核对。\n'+this.phones.remote.view().url
    if(route.dest.push(dispatch,message)!==false)
      this.phones.store.prepare('UPDATE phone_notices SET queued=1 WHERE dispatch=?').run(dispatch)
  }
}
