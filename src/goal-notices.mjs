// SPDX-License-Identifier: MIT
import {randomUUID} from 'node:crypto'
import {localZone,quietAt,quietHours} from './time.mjs'
import {ensure} from './work-files.mjs'

const labels={approval:'等待工具审批',receipt:'等待核对工具回执',completed:'已完成复核',needs_review:'需人工复核',
  interrupted:'执行中断',uncertain:'工具结果待确认'}
const changed='主人私聊已变化或不可用，请重新核对通知渠道。'
const day=86400000

// One current dispatch per goal and destination. No goal text, parameters,
// tickets or response content belongs in an outbound status message.
export class GoalNotices{
  constructor(studio){
    const {db,profile}=studio
    this.studio=studio
    this.db=db
    this.profile=profile
    db.exec('CREATE TABLE IF NOT EXISTS goal_routes(profile TEXT,run TEXT,channel TEXT,name TEXT,binding TEXT,session TEXT,'+
      'quiet TEXT,zone TEXT,enabled INTEGER,revision TEXT,dispatch TEXT UNIQUE,queued INTEGER,PRIMARY KEY(profile,run,channel));'+
      'CREATE INDEX IF NOT EXISTS goal_delivery ON goal_routes(profile,enabled)')
    this.join="SELECT r.*,g.state,g.updated,g.state||'-'||g.updated AS currentRevision,m.id AS marked,m.until "+
      "FROM goal_routes r JOIN studio_runs g ON g.profile=r.profile AND g.id=r.run "+
      "LEFT JOIN studio_reminders m ON m.profile=r.profile AND m.source='run' AND m.id=g.id AND m.revision=g.state||'-'||g.updated "+
      "WHERE r.profile=? AND r.enabled=1 "
  }
  choices(){
    const {tasks,plugins}=this.studio
    const choices=[]
    if(tasks.binding&&tasks.channel?.())choices.push({channel:'telegram',name:'Telegram'})
    const ready=new Set(plugins.list().filter(p=>p.state==='ready').map(p=>p.id))
    for(const [channel,name] of plugins.destinations?.()||[]){
      if(ready.has(channel)&&plugins.destination(channel)?.session)choices.push({channel,name})
    }
    return choices
  }
  target(channel){
    const {tasks,plugins}=this.studio
    if(channel==='telegram')return {binding:tasks.binding,session:null,transport:tasks.channel?.()}
    const dest=plugins.destination(channel)
    return {binding:plugins.binding(channel),session:dest?.session,transport:plugins}
  }
  preview(channels,quiet=''){
    ensure(Array.isArray(channels)&&channels.length>=1&&channels.length<=6&&new Set(channels).size===channels.length,'请选择 1 至 6 个不同的主人私聊。')
    ensure(typeof quiet==='string'&&quiet.length<=11,'静默时段格式为 HH:mm-HH:mm。')
    quietHours(quiet)
    const choices=this.choices()
    const zone=localZone()
    return channels.map(channel=>{
      const selected=choices.find(row=>row.channel===channel)
      ensure(selected,changed)
      const {binding,session}=this.target(channel)
      ensure(binding&&(channel==='telegram'||session),changed)
      return {...selected,binding,session,quiet,zone}
    })
  }
  attach(id,routes){
    const current=this.preview(routes.map(r=>r.channel),routes[0].quiet)
    ensure(JSON.stringify(current)===JSON.stringify(routes),changed)
    for(const r of routes)this.db.prepare('INSERT INTO goal_routes VALUES(?,?,?,?,?,?,?,?,1,NULL,NULL,0)')
      .run(this.profile,id,r.channel,r.name,r.binding,r.session,r.quiet,r.zone)
  }
  mute(id){
    ensure(this.db.prepare('UPDATE goal_routes SET enabled=0 WHERE profile=? AND run=? AND enabled=1').run(this.profile,id).changes,'该目标没有启用的提醒。')
    return {ok:true}
  }
  matches(row,target){
    return !!row.binding&&target.binding===row.binding&&target.session===row.session
  }
  status(id){
    return this.db.prepare('SELECT * FROM goal_routes WHERE profile=? AND run=?').all(this.profile,id).map(row=>{
      const {channel,name,quiet,zone,enabled}=row
      const target=this.target(channel)
      const state=!enabled?'muted':!this.matches(row,target)?'revoked':!row.dispatch?'watching':
        target.transport?.delivery(row.dispatch)||'pending'
      return {channel,name,quiet,zone,state,enabled:!!enabled,event:row.revision?.split('-')[0]}
    })
  }
  allowed(row,now){
    if(!row||!Object.hasOwn(labels,row.state)||now-row.updated>day||
      (row.marked&&row.until==null)||!this.matches(row,this.target(row.channel)))return 'cancel'
    return row.until>now||quietAt(quietHours(row.quiet),now,row.zone)?'hold':'send'
  }
  policy(dispatch,now){
    const row=this.db.prepare(this.join+'AND r.dispatch=?').get(this.profile,dispatch)
    if(!row||row.currentRevision!==row.revision)return 'cancel'
    return this.allowed(row,now)
  }
  tick(now=Date.now()){
    if(this.next>now)return
    this.next=now+1500
    const rows=this.db.prepare(this.join+"AND g.state IN ('approval','receipt','interrupted','uncertain','needs_review','completed') "+
      "AND g.updated>=? AND (r.queued=0 OR r.revision!=g.state||'-'||g.updated) ORDER BY g.updated").all(this.profile,now-day)
    for(const row of rows){
      try{
        if(this.allowed(row,now)!=='send')continue
        const {transport}=this.target(row.channel)
        if(!transport)continue
        // Allocate the key before the second database's idempotent enqueue.
        const dispatch=row.revision===row.currentRevision?row.dispatch:'goal-'+randomUUID()
        if(dispatch!==row.dispatch)this.db.prepare('UPDATE goal_routes SET revision=?,dispatch=?,queued=0 WHERE profile=? AND run=? AND channel=?')
          .run(row.currentRevision,dispatch,this.profile,row.run,row.channel)
        const body='OpenCoT · 目标 '+row.run.slice(0,8)+' · '+labels[row.state]+'\n请在本机控制台的「技能与协作」查看。'
        if(transport.push(row.binding,dispatch,body)===false)continue
        this.db.prepare('UPDATE goal_routes SET queued=1 WHERE dispatch=?').run(dispatch)
      }catch{
        // An offline adapter must not stop other routes or the scheduler.
        this.next=now+10000
      }
    }
  }
}
