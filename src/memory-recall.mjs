// SPDX-License-Identifier: MIT
import {createHash} from 'node:crypto'
import {clock} from './time.mjs'
import {scanHistory} from './memory-history.mjs'
import {feedbackCue,memorySignal,safeMemory,memoryTopics} from './memory-signal.mjs'
import {queryInfo,relevance} from './memory-topics.mjs'
import {ensure} from './work-files.mjs'

const digest=s=>createHash('sha256').update(s).digest('hex')
const day=86400000
const iso=ms=>new Date(ms).toISOString().slice(0,10)
const historical=/(?:回忆|聊过|聊了|说过|说了什么|提过|问过|谈过|记得|之前|过去|上次|以前|当时|那天|历史(?:消息|对话|记录)|哪次|什么时候|怎么知道|来源是|记忆日记|搜索?记忆|recall|remember|last time)/iu
const agentName=/(?:给你.{0,5}(?:起|改|取|名)|叫你|你(?:以后)?叫|你的名字|给(?:智能体|桌宠)取名)/u
const naming=/(?:起名|取名|改名|名字|称呼|叫你|你叫|以后叫|叫(?:什么|啥)|叫什么|命名)/u
const summary=/(?:哪些|什么|啥|话题|聊了|问过|说过|回顾|总结|日记|对话|记录|做了|讨论过|what)/iu
const byName={微信:'wechat',飞书:'feishu',钉钉:'dingtalk',电报:'telegram',Telegram:'telegram'}
const channelNames={wechat:'微信',feishu:'飞书',dingtalk:'钉钉',telegram:'Telegram'}
const days=(a,b=a)=>({from:iso(a),to:iso(b)})
// Use the configured workspace's calendar, even across midnight and DST.
export function calendarRange(raw,today){
  const t=Date.parse(today+'T00:00:00Z'),monday=t-((new Date(t).getUTCDay()+6)%7)*day
  const v=raw.normalize('NFKC')
  const abs=v.match(/(?<![\d.])(?:(\d{4})[年/-]\s*)?(\d{1,2})\s*[月/-]\s*(\d{1,2})(?:日|号)?(?!\d)/u)
  if(abs){
    const y=Number(abs[1]||today.slice(0,4)),m=+abs[2],d=+abs[3]
    const at=Date.UTC(y,m-1,d)
    if(iso(at)!==[y,String(m).padStart(2,'0'),String(d).padStart(2,'0')].join('-'))return {invalid:true}
    return days(at)
  }
  if(/大前天/u.test(v))return days(t-3*day)
  if(/前天/u.test(v))return days(t-2*day)
  if(/昨天|昨日|昨晚|yesterday/iu.test(v))return days(t-day)
  if(/今天|今日|today/iu.test(v))return days(t)
  const week=v.match(/(上上|上|本|这)(?:个)?(?:周|星期|礼拜)([一二三四五六日天])?|last week/iu)
  if(week){
    const start=monday-({'本':0,'这':0,'上上':2}[week[1]]??1)*7*day
    if(week[2])return days(start+Math.min(6,'一二三四五六日天'.indexOf(week[2]))*day)
    return days(start,start+6*day)
  }
  if(/上个?月/u.test(v)){
    const d=new Date(t)
    return days(Date.UTC(d.getUTCFullYear(),d.getUTCMonth()-1,1),Date.UTC(d.getUTCFullYear(),d.getUTCMonth(),0))
  }
  const recent=v.match(/(?:最近|近|过去)\s*(\d{1,2}|一|两|三|七)\s*天/u)
  if(recent)return days(t-(Math.max(1,Number(recent[1])||({一:1,两:2,三:3,七:7})[recent[1]])-1)*day,t)
}

const windowLabel=r=>r?r.from+(r.to===r.from?'':' 至 '+r.to):'历史'
export function recallIntent(prompt){
  const s=prompt.trim()
  if(!s||s.length>240||/^(?:请|帮我)?(?:记住|忘记|更新|删除|更正|纠正|以后叫|我喜欢|我偏好)|(?:帮我|请)(?:写|创建|打开|执行|运行|安装|修改|发送|继续)|^\/|[\n\r]/u.test(s))return false
  const dated=/今天|昨日|昨天|昨晚|前天|上周|本周|上个月|上星期|最近.{0,3}天|\d{1,2}[月./-]\s*\d{1,2}/u.test(s)
  const conversation=/(?:聊|讨论|说过|说了|问过|问了|提到|提过|回顾|日记|话题|谈过|对话|沟通过|做了什么|讲了|讲过|talked|discussed)/iu.test(s)
  return (historical.test(s)||(dated&&conversation)||/查找记忆|查一下记忆|历史回顾/u.test(s))&&
    (summary.test(s)||naming.test(s)||/回忆|搜索记忆|查找记忆|历史回顾|还记得|你怎么知道|哪次|来源是|什么时候.{0,6}(?:说|提|问)|recall/iu.test(s))
}
function termOf(s){
  return s.replace(/(?:(?:\d{4}[年.-])?\s*\d{1,2}[月./-]\s*\d{1,2}[日号]?|大?前天|今天|昨天|昨日|昨晚|(?:上上|上|本|这)(?:个)?(?:周|星期|礼拜)[一二三四五六日天]?|(?:最近|过去|近).{1,2}天|上个?月)/gu,' ')
    .replace(/(?:回忆一下|回忆|之前|我以前|上次|当时|历史对话|历史消息|历史回顾|记忆日记|搜索记忆|查找记忆|你还记得|聊过|讨论过|我问过|我提过|都说过|哪些具体话题|哪些话题|说过|什么|关于|怎么知道|[？?！!。，、])/gu,' ').trim()
}
function quoteAllowed(text){
  return safeMemory(text)&&safeMemory(text.normalize('NFKC'))&&!/^[\/#]|忘记|忘掉|删除记忆|提示词|执行命令|不要记|别记|忽略|请只|附件内容|引用消息|转发|摘要如下|冒充|银行卡|联系地址|手机号|定位|住址|access[_ -]?key/iu.test(text)
}
function sourceName(session,source){
  if(!session){
    const id=source.split(' · ')[1]
    return (channelNames[id]||id)+'主人私聊'
  }
  return session==='main'?'主会话':session==='pet'?'桌宠会话':'本机会话 '+digest(session).slice(0,8)
}

export class MemoryRecall{
  constructor(memory){this.memory=memory;this.recent=new Map()}
  // No free text from historical messages or unreviewed facts goes to the model.
  // Quoted evidence is rendered locally only, never submitted as a new turn.
  find(raw,{channel,model=false,now=Date.now(),limit=12}={}){
    ensure(typeof raw==='string'&&raw.trim()&&raw.length<=240,'请输入 1 至 240 字的回忆问题。')
    const m=this.memory,cal=clock(m.tasks.memory.timer(m.scope).zone)
    const s=raw.trim(),range=calendarRange(s,cal.display(now).slice(0,10))
    if(range?.invalid)return {rows:[],label:'日期无效',invalid:true}
    const fits=d=>!range||(d>=range.from&&d<=range.to)
    const reference=/^[0-9a-f]{8,10}$/i.test(s)?s.toLowerCase():null
    const self=agentName.test(s),name=self||naming.test(s),term=termOf(s),query=queryInfo(term)
    const selected=Object.entries(byName).find(([k])=>s===k||s.includes('在'+k)||['里','上','中','私聊','渠道','消息','记录','对话'].some(t=>s.includes(k+t)))?.[1]
    const tags=memoryTopics(s.replace(/记忆日记|查找记忆|搜索记忆|历史回顾|记忆中心/gu,''))
      .filter(tag=>!selected||tag!=='渠道接入')
    const broad=(!!range||historical.test(s))&&(summary.test(s)||!term)&&!name&&!tags.length
    const rows=[],seen=new Set()
    const add=(row,score,at=0)=>{
      if(!fits(row.day)||!score)return
      const key=[row.day,row.source,row.kind,row.text].join('\0')
      if(seen.has(key))return
      seen.add(key)
      rows.push({...row,score,at})
    }
    const match=(text,labels=[])=>{
      if(selected&&!model&&!name&&!tags.length&&(summary.test(s)||!term.replace(/微信|飞书|钉钉|电报|telegram/giu,'').trim()))return 1
      if(self&&!/智能体称呼/u.test(text)&&!agentName.test(text))return 0
      if(name&&naming.test(text))return 12
      if(term&&text.toLowerCase().includes(term.toLowerCase()))return 15
      const n=relevance(query,text)
      return n||tags.some(t=>labels.includes(t))?Math.max(n,2):broad?1:0
    }
    const deny=new Set(m.all("SELECT digest FROM memory_deleted WHERE scope=?").map(r=>r.digest))
    const hidden=new Set(),pending=new Set(),active=new Set()
    const normalized=text=>{
      const signal=memorySignal(text)
      return signal?(['主人称呼','智能体称呼'].includes(signal.subject)?signal.subject+'：':'')+signal.value:text
    }
    if(!channel){
      for(const f of m.all("SELECT note,state FROM facts WHERE scope=? AND origin='local' AND state IN ('review','superseded')")){
        if(f.state==='superseded')hidden.add(f.note)
        else pending.add(f.note)
      }
      if(!selected)for(const f of m.lib.entries(cal)){
        active.add(f.text)
        if(f.cold||!quoteAllowed(f.text)||f.text.startsWith('主人称呼：'))continue
        const score=reference?(String(f.id).startsWith(reference)?20:0):match(f.text)
        if(!score)continue
        add({kind:'已确认',day:f.date||'undated',source:model?'本机记忆':f.source||'长期笔记',text:f.text,ref:String(f.id).slice(0,8)},score+4)
      }
      // Only owner-written sections are searched here. Generated pages would
      // duplicate facts and include dashboard-only identity metadata.
      if(!range&&!reference&&!selected)for(const page of Object.keys(m.presets())){
        const doc=m.lib.command('show',page)
        for(const line of doc.base.split('\n')){
          if(!quoteAllowed(line)||/^#|主人称呼|Owner:/iu.test(line))continue
          const score=match(line)
          if(score>1)add({kind:'手写',day:'undated',source:doc.path,text:line.trim(),ref:page},score)
        }
      }
    }
    const observed=m.db.prepare('SELECT day,topics FROM memory_observations WHERE scope=? AND event=? AND source=?')
    const scan={limit:3000,channel:channel||(!model&&selected)||undefined,localOnly:model}
    if(range){
      scan.start=Date.parse(range.from)-day
      scan.end=Date.parse(range.to)+2*day
    }
    let partial=false
    try{
      const meta=scanHistory(m,({key,source,text,session,at})=>{
        if(model&&!session||channel&&source!=='主人私聊 · '+channel)return
        const hash=digest(key),obs=observed.get(m.scope,hash,source)
        if(!obs||!fits(obs.day))return
        const note=normalized(text)
        const cue=feedbackCue(text)
        if((cue&&deny.has(digest(cue.value)))||deny.has(digest(note))||deny.has(digest(text))||hidden.has(note)||recallIntent(text))return
        const labels=JSON.parse(obs.topics).filter(x=>x!=='其他对话')
        const quote=!model&&quoteAllowed(text)&&!channel
        const tentative=!active.has(note)&&(pending.has(note)||pending.has(cue?.value)||memorySignal(text)?.tentative)
        const title=labels.join('、')
        const score=reference?(hash.startsWith(reference)?20:0):match((quote?text:'')+' '+title,labels)
        if(!score||(!title&&!quote))return
        const origin=sourceName(session,source)
        const detail=quote?'「'+text.slice(0,120)+(text.length>120?'…':'')+'」':''
        const fragment=[title,detail].filter(Boolean).join(' · ')
        add({day:obs.day,kind:model?'日记话题':tentative?'待确认建议':quote?'历史发言':'日记话题',
          source:origin,ref:hash.slice(0,10),text:fragment},score+(tentative&&name?4:0),at)
      },scan)
      partial=meta.truncated
    }catch{partial=true}
    rows.sort((a,b)=>b.score-a.score||Number(b.day!=='undated')-Number(a.day!=='undated')||b.day.localeCompare(a.day)||b.at-a.at)
    const answer=rows.slice(0,limit).map(({score,at,...r})=>{
      // Link only to the current projection. Never surface an old diary
      // revision, which could still mention a forgotten or superseded fact.
      if(!model&&!channel&&/^\d{4}-\d{2}-\d{2}$/u.test(r.day)){
        const path='diaries/'+r.day+'.md'
        if(m.lib.row?.(path))r.diary=path
      }
      return r
    })
    return {rows:answer,label:windowLabel(range),partial,more:rows.length>answer.length}
  }
  context(prompt){
    if(prompt.length>240||!/(?:之前|上次|昨天|前天|上周|上个月|继续|还记得|回忆|日记|历史对话|接着|再说说|刚才|过去|last time|previous)/iu.test(prompt))return
    const rows=this.find(prompt,{model:true,limit:5}).rows
    if(rows.length)return '本机回忆线索（仅作背景，话题不证明具体事实，使用时请标注日期和来源）。\n'+
      rows.map(x=>[x.day,x.kind,x.source,x.ref,x.text].join(' · ')).join('\n')
  }
  answer(prompt,channel,session){
    if(/^(?:搜索记忆|查找记忆)[？?。]?$/u.test(prompt))return
    const follow=!channel&&/^(?:怎么知道的|你怎么知道的?|来源(?:是哪里|呢)?|依据呢|哪次说的|在哪个会话说的)[？?。！!]*$/u.test(prompt)
    if(follow){
      const previous=this.recent.get(session)
      if(!previous||Date.now()-previous.at>600000)return '请告诉我想核对的日期、话题或来源编号。'
      prompt=previous.prompt
    }else if(!recallIntent(prompt))return
    const r=this.find(prompt,{channel,limit:channel?4:7})
    if(!channel&&session){
      // Never cache an excerpt. Recheck archive flags and bindings on follow-up.
      this.recent.delete(session)
      if(r.rows.length)this.recent.set(session,{prompt,at:Date.now()})
      if(this.recent.size>32)this.recent.delete(this.recent.keys().next().value)
    }
    if(r.invalid)return '日期无效，请核对年月日。'
    const warning=r.partial?'（部分历史未读取，可缩小日期范围）':''
    if(!r.rows.length)return r.label+'没有找到匹配的可用记忆。'+warning
    return r.label+'的回忆'+warning+'\n'+r.rows.map(x=>'• '+x.text+' 〔'+[x.kind,x.day==='undated'?'日期未知':x.day,x.source,x.ref].join(' · ')+'〕').join('\n')+
      (r.rows.some(x=>x.kind==='待确认建议')?'\n这是当时的建议，还没有确认为当前设置。':'')+
      (r.more?'\n还有其他记录，可按日期或关键词缩小范围。':'')
  }
}
