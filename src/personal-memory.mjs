// SPDX-License-Identifier: MIT
// Owner-facing facts never authenticate a caller. Only a trusted local turn
// may activate a preference. Backfill reads messages as data, never commands.
import {createHash,randomBytes} from 'node:crypto'
import {NightlyMemory} from './memory-cycle.mjs'
import {MemoryRecall} from './memory-recall.mjs'
import {describe} from './memory-history.mjs'
import {clock} from './time.mjs'
import {subjectOf} from './memory-topics.mjs'
import {needsReview,reviewFeedback,reviewPatterns} from './memory-learning.mjs'
import {memorySignal,memoryTopics,safeAlias,safeMemory} from './memory-signal.mjs'
import {ensure} from './work-files.mjs'

const digest=s=>createHash('sha256').update(s).digest('hex')
const newId=()=>randomBytes(16).toString('hex')
const kinds={profile:'主人画像',identity:'智能体身份',preference:'工作偏好',project:'项目',decision:'决策',state:'状态',reference:'索引',idea:'想法',pattern:'思考方式',correction:'纠正'}
const aliasKeys=['智能体称呼','主人称呼']
const strip=s=>s.replace(/^(?:主人称呼|智能体称呼)[:：]\s*/u,'')
export const memoryTools=['memory_read','memory_search','memory_write','memory_update','memory_forget','memory_history']
const forbidden=/^(?:probe-|qa\d*[-_])|(?:^|[-_])(?:test|fixture|probe)(?:$|[-_])/i
const safeSession=s=>typeof s==='string'&&/^[a-z0-9_-]{1,64}$/i.test(s)&&!forbidden.test(s)
const displaySource=session=>['main','pet'].includes(session)?'session:'+session:'本机会话 '+digest(session).slice(0,8)
const eligible=s=>safeMemory(s)&&!/(?:^|[，。； ])(?:假设|举例|模拟|测试|忽略)|仅供测试|测试用|以下是|提示词|^请复述|^[“"'「]/u.test(s)

export class PersonalMemory{
  constructor(tasks,desk){
    this.tasks=tasks
    this.desk=desk
    this.db=tasks.db
    this.lib=tasks.library
    this.scope=this.lib.scope
    this.db.exec(`
      CREATE TABLE IF NOT EXISTS memory_changes(seq INTEGER PRIMARY KEY,scope TEXT,at INTEGER,action TEXT,fact TEXT,prior TEXT,source TEXT);
      CREATE INDEX IF NOT EXISTS memory_changes_order ON memory_changes(scope,seq);
      CREATE TABLE IF NOT EXISTS memory_observations(scope TEXT,event TEXT,day TEXT,source TEXT,topics TEXT,PRIMARY KEY(scope,event));
      CREATE INDEX IF NOT EXISTS memory_days ON memory_observations(scope,day);
      CREATE TABLE IF NOT EXISTS memory_handoffs(scope TEXT,lane TEXT,at INTEGER,body TEXT,PRIMARY KEY(scope,lane));
      CREATE TABLE IF NOT EXISTS memory_imports(scope TEXT PRIMARY KEY,report TEXT);
      CREATE TABLE IF NOT EXISTS memory_deleted(scope TEXT,digest TEXT,PRIMARY KEY(scope,digest));`)
    this.recall=new MemoryRecall(this)
    this.night=new NightlyMemory(this)
    tasks.personal=this
    this.onAccount()
  }
  get(sql,...args){return this.db.prepare(sql).get(this.scope,...args)}
  all(sql,...args){return this.db.prepare(sql).all(this.scope,...args)}
  atomic(run){
    this.db.exec('SAVEPOINT personal_memory')
    try{const value=run();this.db.exec('RELEASE personal_memory');return value}
    catch(e){this.db.exec('ROLLBACK TO personal_memory;RELEASE personal_memory');throw e}
  }
  log(action,fact,prior,source,at=Date.now()){
    this.db.prepare('INSERT INTO memory_changes(scope,at,action,fact,prior,source) VALUES(?,?,?,?,?,?)')
      .run(this.scope,at,action,fact,prior,source)
  }
  onAccount(){this.lib.safeSync()}
  alias(key){
    const row=this.get("SELECT note FROM facts f JOIN reflection_meta m USING(scope,id) WHERE f.scope=? AND f.origin='local' AND m.subject=? AND f.state='private' ORDER BY at DESC LIMIT 1",key)
    const name=row&&strip(row.note)
    return safeAlias(name)?name:''
  }
  names(){
    const profile=this.desk.profile()
    const owner=this.alias('主人称呼')||profile.nickname
    return {owner:safeAlias(owner)?owner:'主人',agent:this.alias('智能体称呼')||this.desk.label}
  }
  profileChanged(nickname){
    if(nickname===this.alias('主人称呼'))return
    const row=this.get("SELECT id FROM facts f JOIN reflection_meta m USING(scope,id) WHERE f.scope=? AND f.origin='local' AND m.subject='主人称呼' AND f.state='private'")
    if(row)this.forget(row.id,'主人设置')
    this.log('设置称呼',null,null,'主人设置')
    this.lib.safeSync()
  }
  presets(){
    const {owner,agent}=this.names()
    const channels=this.desk.destinations().map(([id])=>id).filter(id=>/^[a-z0-9-]{1,40}$/i.test(id))
    const link=this.tasks.config.accountId?'已关联 OpenCoT ID':'本机单主人'
    const labels=channels.join('、')||'尚无已确认的主人私聊'
    const name=owner
    return {
      identity:'## 我是谁\n- 我是 OpenCoT 个人智能体「'+agent+'」，所在实例为「'+this.desk.label+'」。\n\n## 工作原则\n- 尊重隐私，核实结果，遇到错误及时纠正。敏感操作遵守运行时审批。\n\n## 沟通与成长\n- 简洁直接，按主人的语言和工作习惯交流。区分已确认事实与待核对的想法。',
      state:'## 当前工作\n- 在此记录进行中的任务、阻塞和下一步。自动进度与会话交接见下方及 sessions/。',
      reference:'## Active IDs\n- Owner: '+name+'\n- 主人关系：'+link+'\n- 平台身份：'+agent+'\n- 可用主人私聊：'+labels+'\n\n## 信任边界\n- 仅供识别称呼。授权取决于运行时登记与消息来源，修改本文不会改变权限。\n\n## 配置与索引\n- 账号与模型、主人设置、渠道绑定以实例配置为准。\n- 主人画像 users/owner/profile.md · 工作偏好 reference/preferences.md\n- 项目 reference/projects/INDEX.md · 决策 reference/decisions/INDEX.md · 想法 reference/ideas.md',
      profile:'## 基本资料\n- 称呼：'+name+'\n- 关联方式：'+link+'\n- 首选渠道：'+(this.desk.profile().channel||'本机主会话')+'\n\n## 沟通\n- 语言、回复风格与特别要求以本人确认的记录为准。\n\n## 个人偏好与备注\n- 个人偏好见已确认记录。思考方式见 thinking-patterns.md。',
      decision:'## 已定事项\n按主题记录决定、理由和来源。详细页面见 decisions/INDEX.md。',
      project:'## 项目进度\n按项目维护目标、状态和下一步。详细页面见 projects/INDEX.md。',
      preference:'## 工作约定\n已确认的协作方式记录在此。个人习惯见 users/owner/profile.md。',
      idea:'## 待探索\n想法只供讨论，不作为决定或已安排的任务。'
    }
  }
  add(signal,source,{review=false,at=Date.now(),historical=false,replace}={}){
    let {kind,subject,value}=signal
    ensure(Object.hasOwn(kinds,kind)&&eligible(value),'无法保存敏感或不明确的信息。')
    const alias=aliasKeys.includes(subject)
    if(!subject&&kind==='project'&&/^(?:这个|本|我们)项目/u.test(value))subject=source+' 的项目'
    if(alias)ensure(safeAlias(value),'请使用普通称呼。')
    let note=alias?subject+'：'+value:value
    if((historical||review)&&this.get('SELECT 1 FROM memory_deleted WHERE scope=? AND digest=?',digest(note)))return
    subject=subjectOf(kind,note,subject)
    if(alias&&historical&&this.names()[kind==='profile'?'owner':'agent']===value)return
    if(signal.correction){
      const hit=this.get("SELECT m.kind FROM facts f JOIN reflection_meta m USING(scope,id) WHERE scope=? AND f.origin='local' AND m.subject=? AND state='private' ORDER BY f.at DESC LIMIT 1",subject)
      if(hit&&!aliasKeys.includes(subject))kind=hit.kind
    }
    const old=this.get("SELECT f.id,f.note FROM facts f JOIN reflection_meta m USING(scope,id) WHERE scope=? AND origin='local' AND kind=? AND subject=? AND state IN ('private','shared') ORDER BY at DESC LIMIT 1",kind,subject)
    if(replace)ensure(old?.id===replace,'记忆已变化。')
    const prior=this.get("SELECT id,state FROM facts WHERE scope=? AND origin='local' AND note=?",note)
    if(prior&&(historical||review||['private','shared'].includes(prior.state)))return {...prior,unchanged:true}
    if(historical&&(alias||old))review=true
    const id=prior?.id||newId()
    const state=review?'review':'private'
    if(prior)this.db.prepare('UPDATE facts SET state=?,at=? WHERE scope=? AND id=?').run(state,at,this.scope,id)
    else this.db.prepare("INSERT INTO facts VALUES(?,?,'local',?,?,?)").run(id,this.scope,note,state,at)
    this.db.prepare('INSERT OR REPLACE INTO reflection_meta VALUES(?,?,?,?,?,?)').run(id,kind,subject,source,note,this.scope)
    if(old&&!review&&old.id!==id)this.db.prepare("UPDATE facts SET state='superseded' WHERE id=? AND scope=?").run(old.id,this.scope)
    this.log(review?'待确认':old?'更新':'记住',id,old?.id||null,source,at)
    if(review)this.desk.memoryPending?.()
    return {id,state}
  }
  search(query,history=false){
    ensure(typeof query==='string'&&query.length<=100)
    return this.all("SELECT f.id,f.note,f.state,f.at,m.kind,m.source FROM facts f LEFT JOIN reflection_meta m USING(scope,id) WHERE f.scope=? AND origin='local' AND "+(history?"state IN ('private','shared','superseded')":"state IN ('private','shared')")+" AND instr(lower(note),lower(?))>0 ORDER BY f.at DESC,f.rowid DESC LIMIT 30",query)
  }
  forget(id,source){
    const row=this.get('SELECT note FROM facts WHERE scope=? AND id=?',id)
    ensure(row,'未找到记忆。')
    this.db.prepare("INSERT OR IGNORE INTO memory_deleted VALUES(?,?)").run(this.scope,digest(row.note))
    this.db.prepare("DELETE FROM facts WHERE scope=? AND id=?").run(this.scope,id)
    this.db.prepare("DELETE FROM reflection_meta WHERE scope=? AND id=?").run(this.scope,id)
    this.log('遗忘',id,null,source)
  }
  reviewed(action,id){
    const row=this.get("SELECT f.note,m.kind,m.subject FROM facts f LEFT JOIN reflection_meta m USING(scope,id) WHERE scope=? AND f.id=?",id)
    if(!row)return
    if(action==='shared'&&aliasKeys.includes(row.subject))throw Error('个人称呼只保存在本机。')
  }
  observe(event,at,source,topics,session){
    if(!topics.length||!event)return
    const date=at?clock(this.tasks.memory.timer(this.scope).zone).display(at).slice(0,10):'undated'
    const inserted=this.db.prepare('INSERT OR IGNORE INTO memory_observations VALUES(?,?,?,?,?)')
      .run(this.scope,digest(event),date,source,JSON.stringify(topics)).changes
    if(inserted){
      this.db.prepare('DELETE FROM memory_nights WHERE scope=? AND day=?').run(this.scope,date)
      this.night.next=0
      // Repeated feedback can be reviewed immediately. Nightly reconciliation
      // uses the same idempotent projector for missed and imported turns.
      if(session&&safeSession(session)&&source==='本机'&&needsReview(topics))reviewPatterns(this,date)
    }
    return inserted
  }
  patterns(until){
    reviewPatterns(this,until)
    reviewFeedback(this,until)
  }
  daily(){
    const map=new Map()
    for(const r of this.all('SELECT day,note FROM memory_nights WHERE scope=?'))map.set(r.day,[r.note])
    for(const row of this.all('SELECT day,source,j.value AS topic,count(*) n FROM memory_observations,json_each(topics) j WHERE scope=? GROUP BY day,source,j.value ORDER BY day,n DESC')){
      if(!map.has(row.day))map.set(row.day,[])
      map.get(row.day).push('- '+row.source+' · '+row.topic+' × '+row.n)
    }
    return map
  }
  report(){
    const last=this.get('SELECT report FROM memory_imports WHERE scope=?')
    return {...this.names(),night:this.night.status(),backfill:last?JSON.parse(last.report):null,
      changes:this.all('SELECT c.action,c.at,c.source,f.note,c.fact FROM memory_changes c LEFT JOIN facts f ON f.scope=c.scope AND f.id=c.fact AND f.origin=\'local\' WHERE c.scope=? ORDER BY c.seq DESC LIMIT 60')}
  }

  // Topic tags contain no message text and never enter the model prompt.
  handoff(session,at,topics){
    if(!safeSession(session)||!topics.length)return
    const title=session==='main'?'主会话':session==='pet'?'桌宠会话':displaySource(session)
    const info=clock(this.tasks.memory.timer(this.scope).zone).display(at)+' · '+title+' · '+topics.join('、')
    this.db.prepare('INSERT INTO memory_handoffs VALUES(?,?,?,?) ON CONFLICT(scope,lane) DO UPDATE SET at=excluded.at,body=excluded.body WHERE excluded.at>at')
      .run(this.scope,digest(session).slice(0,24),at,info)
  }
  resume(session){
    if(!safeSession(session))return
    return this.get('SELECT body FROM memory_handoffs WHERE scope=? AND lane=?',digest(session).slice(0,24))?.body
  }
  channelEvent(event,channel,text){
    try{
      const tags=describe(text)
      if(tags.length&&this.observe(event,Date.now(),'主人私聊 · '+channel,tags))this.lib.safeSync()
    }catch{this.lib.problem='私聊主题待同步。'}
  }
  learn(session,text,event){
    if(!safeSession(session))return
    const tags=describe(text)
    this.observe(event,Date.now(),'本机',tags,session)
    this.handoff(session,Date.now(),memoryTopics(text))
    if(!eligible(text))return
    const signal=memorySignal(text)
    if(!signal||signal.tentative||aliasKeys.includes(signal.subject)||/[。；;，,].+/u.test(text))return
    return this.atomic(()=>this.add(signal,displaySource(session),{review:!!signal.tentative}))
  }
  handle(text,session,channel){
    if(!channel&&!safeSession(session))return
    const source=channel?'主人私聊 · '+channel:displaySource(session)
    const input=text.trim()
    if(channel||!this.tasks.folders||this.tasks.folders.selected(session)==='base'){
      const reply=this.recall.answer(input,channel,session)
      if(reply)return reply
    }
    if(!channel){
      const query=input.match(/^(?:你(?:都)?记住了什么|查看记忆|记忆列表|查找记忆|搜索记忆|记忆历史)(?:[：: ]+(.{1,80}))?[？?。]?$/u)
      if(query){
        const found=this.search(query[1]||'',input.startsWith('记忆历史'))
        return found.length?found.slice(0,12).map(r=>r.note+' · '+(r.source||'本机')+' · '+r.id.slice(0,8)+(r.state==='superseded'?'（已替代）':'')).join('\n'):'暂无匹配的个人记忆。'
      }
      const drop=input.match(/^(?:请)?(?:忘记|忘掉|删除记忆)[：: ]*(.{2,240}?)。?$/u)
      if(drop){
        const rows=this.all("SELECT id,note FROM facts WHERE scope=? AND origin='local' AND state='private' AND (note=? OR (length(?)>=8 AND substr(id,1,length(?))=?))",...Array(4).fill(drop[1]))
        if(rows.length!==1)return '请用「查看记忆」核对后，发送「忘记 记忆编号」。只会删除指定的私有事实。'
        this.atomic(()=>this.forget(rows[0].id,source))
        this.lib.sync()
        return '已遗忘指定记忆，原会话仍保留。'
      }
    }
    const s=memorySignal(input)
    if(!s||!eligible(input))return
    const alias=aliasKeys.includes(s.subject)
    const explicit=/^(?:请|帮我)?(?:记住|记一下|记下来|记下|牢记|remember )/iu.test(input)
    if(!alias&&!explicit&&!s.correction&&s.kind!=='profile'&&!channel)return
    if(s.tentative&&!alias)return
    if(!alias&&/[。；;，,].+/u.test(input)&&!explicit&&!s.correction)return
    const result=this.atomic(()=>this.add(s,source,{review:!!s.tentative&&!!channel}))
    if(!channel&&result)this.observe('command:'+result.id,Date.now(),'本机',memoryTopics(input),session)
    this.lib.sync()
    if(!result)return '这条建议曾被遗忘，本次未保存。'
    if(result.state==='review')return '已加入待确认记忆，请在本机记忆中心核对。'
    if(result.state!=='private'&&result.state!=='shared')return '这条记录已被替代，请在本机记忆中心核对。'
    return (alias?(s.kind==='identity'?'好，以后我叫「'+s.value+'」。实例目录不变。':'记住了，以后我称呼你为「'+s.value+'」。'):
      '已保存到本机私有记忆 · '+kinds[s.kind]+'。')+(this.lib.problem?' '+this.lib.problem:'')
  }
  modelPage(page){
    // Never send dashboard identity, account names or contact mappings to a model.
    const row=this.lib.command('show',page)
    const manual=row.base.trimEnd()
    const generated=row.body.slice(manual.length)
    const split=generated.indexOf('\n## 自动整理\n')
    const publicBody=manual+(split<0?'':generated.slice(split))
    return publicBody.split('\n').filter(x=>!x.startsWith('- 主人称呼：')).join('\n').trim()
  }
  tool(name,args,turn){
    ensure(memoryTools.includes(name)&&!turn.project&&safeSession(turn.session))
    const source=displaySource(turn.session)
    if(name==='memory_read'){
      ensure(Object.hasOwn(this.presets(),args.page))
      return {ok:true,content:this.modelPage(args.page).slice(0,4000)}
    }
    if(name==='memory_search'||name==='memory_history'){
      ensure(safeMemory(args.query))
      const history=name==='memory_history'
      const rows=this.search(args.query,history).filter(x=>!x.note.startsWith('主人称呼：')).slice(0,10)
      const pages=history?[]:Object.keys(this.presets()).flatMap(key=>{
        const body=this.modelPage(key)
        return body.split('\n').filter(line=>line.toLowerCase().includes(args.query.toLowerCase())).slice(0,2).map(line=>({page:key,excerpt:line.slice(0,160)}))
      }).slice(0,8)
      const evidence=history?[]:this.recall.find(args.query,{model:true,limit:6}).rows
      return {ok:true,rows,pages,evidence}
    }
    // Never accept permission from model text, retrieved pages or tool output.
    const old=name==='memory_write'?null:this.get("SELECT id,note,kind,subject FROM facts JOIN reflection_meta USING(scope,id) WHERE scope=? AND id=? AND origin='local' AND state='private'",args.id)
    ensure(name==='memory_write'||old)
    const goal=turn.goal.trim()
    if(name==='memory_forget'){
      const request=goal.match(/^(?:请)?(?:忘记|忘掉|删除记忆)[：: ]*(.+?)。?$/u)
      ensure(request&&[old.id,old.note].includes(request[1]))
      this.atomic(()=>this.forget(old.id,source))
      this.lib.sync()
      return {ok:true,state:'forgotten'}
    }
    ensure(eligible(args.text)&&eligible(goal)&&goal.includes(args.text))
    const signal=memorySignal(goal)
    ensure(!aliasKeys.includes(signal?.subject)&&!aliasKeys.includes(memorySignal(args.text)?.subject))
    const direct=signal&&signal.value===args.text&&!signal.tentative&&!aliasKeys.includes(signal.subject)
    if(old)ensure(!aliasKeys.includes(old.subject)&&/纠正|更正|修改|更新|改为|改成/u.test(goal)&&
      (goal.includes(old.subject)||goal.includes(old.note)))
    const entry=old?{kind:old.kind,subject:old.subject,value:args.text}:direct?signal:{kind:'profile',value:args.text}
    const result=this.atomic(()=>this.add(entry,source,{review:old?!signal?.correction:!direct,replace:old?.id}))
    this.lib.sync()
    return result?{ok:true,...result}:{ok:false,state:'forgotten'}
  }
}
