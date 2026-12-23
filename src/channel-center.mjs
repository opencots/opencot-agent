// SPDX-License-Identifier: MIT
import {channelThread,directDispatch,historyText,manualReply,replyBody} from './channel-history.mjs'
import {channelEvents} from './channel-events.mjs'

const size=18
const ensure=(ok,message='渠道会话已变化，请刷新列表。')=>{if(!ok)throw Error(message)}
const address=`json_array(json_extract(payload,'$.conversationKind'),json_extract(payload,'$.conversationId'),
  coalesce(json_extract(payload,'$.topic'),''))`
const page=`SELECT seq,run,session,started,coalesce(received,started) at,state,body,dispatch,part,retries,attachment,
  CASE WHEN session IS NOT NULL THEN json_extract(payload,'$.text') END incoming
  FROM mail WHERE binding=? AND `+address+'=? AND seq<? ORDER BY seq DESC LIMIT ?'
const telegramPage=`SELECT c.seq,c.at,i.run,i.session,i.started,coalesce(i.state,o.state) state,o.body,
    json_extract(i.message,'$.text') incoming,p.dispatch,o.attempts retries,o.code IS NOT NULL approval
  FROM channel_order c
  LEFT JOIN inbox i ON c.side='in' AND i.id=c.ref AND i.binding=c.binding
  LEFT JOIN outbox o ON c.side='out' AND o.id=c.ref AND o.binding=c.binding
  LEFT JOIN pushes p ON p.id=-o.mid AND p.binding=c.binding
  WHERE c.binding=? AND c.seq<? ORDER BY c.seq DESC LIMIT ?`

function sources(host){
  const list=[]
  const telegram=host.telegram?.()
  if(telegram?.mailbox&&telegram.mailbox.binding.id===host.tasks.binding){
    list.push({id:'telegram',label:'Telegram',binding:host.tasks.binding,box:telegram.mailbox,
      state:telegram.snapshot().verified?'ready':'offline'})
  }
  for(const item of host.list()){
    if(item.kind!=='channel'||!item.installed)continue
    const binding=host.binding(item.id)
    if(binding)list.push({id:item.id,label:item.name,binding,state:item.state})
  }
  for(const row of host.db.prepare('SELECT id,binding,enabled FROM paired_adapters WHERE profile=?').all(host.tasks.profile)){
    const id='adapter-'+row.id
    const state=row.enabled?host.workers.get(id)?.state??'offline':'disabled'
    list.push({id,label:'适配器 · '+row.id,binding:row.binding,state})
  }
  return list
}
function threads(host){
  const scope=JSON.stringify([host.home,host.tasks.profile])
  const all=[],channels=[]
  for(const src of sources(host)){
    const {binding,box,label,state}=src
    const groups=box?box.all(`SELECT count(*) total,max(seq) last FROM channel_order WHERE binding=? HAVING count(*)>0`):
      host.db.prepare(`SELECT ${address} dest,count(*) total,max(seq) last FROM mail WHERE binding=? GROUP BY dest`).all(binding)
    channels.push({label,state,count:groups.length})
    for(const g of groups){
      const [kind,id,topic]=box?['dm',box.binding.ownerId,'']:JSON.parse(g.dest)
      const thread=channelThread(scope,src,kind,id,topic)
      const live=box||host.workers.get(src.id)?.binding?.id===binding&&!host.locks.has(src.id)
      const writable=state==='ready'&&!!live&&!!(box?
        box.get('SELECT 1 FROM inbox WHERE binding=? LIMIT 1'):
        host.db.prepare(`SELECT 1 FROM mail WHERE binding=? AND ${address}=? AND session IS NOT NULL LIMIT 1`).get(binding,g.dest))
      all.push({src,dest:g.dest,last:g.last,thread:{...thread,writable,total:g.total}})
    }
  }
  return {all,channels}
}
function entries(host,item,before,limit){
  const {src:{box,binding},dest}=item
  return box?box.all(telegramPage,before,limit):host.db.prepare(page).all(binding,dest,before,limit)
}
function display(row){
  const {seq,at,state,dispatch,events,part,retries,attachment}=row
  const approval=!!row.approval||dispatch?.startsWith('approval-')
  const author=manualReply(dispatch)?'owner':approval?'approval':dispatch?'notice':'agent'
  const incoming=row.incoming==null?null:historyText(row.incoming)
  const outgoing=row.body==null?null:historyText(row.body)
  return {seq,at,incoming,outgoing,author,state,part,retries,attachment:!!attachment,events}
}
function overview(host,{all,channels}){
  const threads=all.map(item=>{
    const row=display(entries(host,item,Number.MAX_SAFE_INTEGER,1)[0])
    const preview=(row.outgoing||row.incoming||'').replace(/\s+/g,' ').slice(0,96)
    return {...item.thread,preview,at:row.at,status:row.state,last:item.last}
  }).sort((a,b)=>(b.at||0)-(a.at||0)||b.last-a.last)
  return {threads,channels}
}

// A new dispatch references a previously verified destination. No channel,
// user, chat, topic, code, receipt or encrypted route comes from the browser.
function reply(host,{src,dest,thread},options){
  const text=replyBody(options.text),dispatch=directDispatch(thread.key,options.requestId)
  const {box,binding,id}=src
  const prior=box?box.get(`SELECT o.body,o.state FROM pushes p JOIN outbox o ON o.mid=-p.id
    AND o.binding=p.binding WHERE p.binding=? AND p.dispatch=?`,dispatch):
    host.db.prepare(`SELECT body,state FROM mail WHERE binding=? AND dispatch=? AND ${address}=?`).get(binding,dispatch,dest)
  if(prior){
    ensure(prior.body===text,'同一请求不能更改正文。')
    return {duplicate:true,state:prior.state}
  }
  ensure(thread.writable,'当前渠道不可回复，请检查连接和绑定。')
  if(box){
    box.push(binding,dispatch,text)
    return {state:'queued'}
  }
  const target=host.db.prepare(`SELECT payload,route FROM mail WHERE binding=? AND ${address}=?
    AND session IS NOT NULL ORDER BY seq DESC LIMIT 1`).get(binding,dest)
  ensure(target)
  const route=host.vault.open(target.route,binding)
  delete route.resource
  delete route.quoted
  const run='notice-'+dispatch
  const payload={...JSON.parse(target.payload),messageId:run,text:'notice'}
  const row=host.db.prepare(`INSERT INTO mail(binding,dispatch,run,payload,route,state,body)
    VALUES(?,?,?,?,?,'reply',?)`).run(binding,dispatch,run,JSON.stringify(payload),host.vault.seal(route,binding),text)
  host.note(row.lastInsertRowid,id)
  return {state:'reply'}
}

export function channelCenter(host,action,id,options={}){
  const fields={inbox:[],history:['before','query'],reply:['text','requestId']}[action]
  ensure(Array.isArray(fields)&&options&&typeof options==='object'&&!Array.isArray(options)&&
    Object.keys(options).every(k=>fields.includes(k)),'无效的渠道参数。')
  const list=threads(host)
  if(action==='inbox')return overview(host,list)
  const item=list.all.find(x=>x.thread.key===id)
  ensure(item)
  if(action==='reply')return reply(host,item,options)
  let {before=Number.MAX_SAFE_INTEGER,query=''}=options
  ensure(Number.isSafeInteger(before)&&before>0&&typeof query==='string'&&query.length<=80)
  query=query.trim().toLowerCase()
  const rows=[]
  let more=false,bytes=0
  scan:for(;;){
    const batch=entries(host,item,before,size+1)
    for(const row of batch){
      before=row.seq
      if(query){
        const {incoming,outgoing}=display(row)
        if(![incoming,outgoing].some(s=>s?.toLowerCase().includes(query)))continue
      }
      bytes+=Buffer.byteLength(JSON.stringify([row.incoming,row.body]))
      if(rows.length>=size||bytes>4_000_000&&rows.length){more=true;break scan}
      rows.push(row)
    }
    if(batch.length<=size)break
  }
  const unavailable=channelEvents(host,rows,item.src.binding)
  return {thread:item.thread,before:more?rows.at(-1).seq:null,rows:rows.reverse().map(display),unavailable}
}
