// SPDX-License-Identifier: MIT
import {remoteChat} from './remote-chat.js'

const el=id=>document.getElementById(id)
const mode=el('mode'),auth=el('auth'),chat=el('chat'),input=el('prompt'),history=el('history')
const select=el('sessions')
const zh=/^zh(?:-|$)/i.test(navigator.language)
const t=(cn,en)=>zh?cn:en
document.documentElement.lang=zh?'zh-CN':'en'
if(!zh){
  mode.textContent='Connecting'
  auth.querySelector('p').textContent='Sign in with your OpenCoT ID to continue.'
  el('login').textContent='Sign in with OpenCoT ID'
  el('retry').textContent='Reconnect'
  for(const item of document.querySelectorAll('[data-en]'))item.textContent=item.dataset.en
  input.setAttribute('aria-label','Message')
  el('name').placeholder='Generated automatically'
  el('search').placeholder='Search chats'
  el('search').setAttribute('aria-label','Search chats')
}
el('name').title=t('使用字母、数字、下划线或连字符，最多 64 个字符。','Use up to 64 letters, digits, underscores or hyphens.')
const mainTitle=t('主会话','Main chat')
const defaultLimit=input.maxLength
const welcomeTitle=el('welcome-title').textContent,welcomeText=el('welcome-text').textContent
const earlier=el('earlier'),earlierText=earlier.textContent
let guest=false,before,loadingBefore=false
const titleOf=row=>{
  const title=row.title?.trim()
  if(row.name==='main'&&(!title||title==='主会话'))return mainTitle
  if(row.name==='pet'&&(!title||title==='桌宠会话'))return t('桌宠会话','Pet chat')
  // Only localize default labels. User-entered project and chat names
  // remain in their original language and are never written back on load.
  if(!zh&&title){
    if(row.shortcut||/^＋ .* · 新会话（接续项目）$/u.test(title))
      return title.replace(/ · 新会话（接续项目）$/u,' · New project chat')
    if(/^wb-[a-f0-9]{32}$/i.test(row.name)&&title.endsWith(row.name.slice(-6))){
      return title.replace(/ · 手机会话 ([a-f0-9]{6})$/u,' · Mobile chat $1')
        .replace(/ · 新会话 ([a-f0-9]{6})$/u,' · New chat $1')
    }
    if(title==='新会话'&&/^(pet|chat)-[a-f0-9]{32}$/i.test(row.name))return 'New chat'
  }
  if(!title&&/^chat-[a-f0-9]{32}$/i.test(row.name))return t('新会话','New chat')
  return title||row.name
}
function node(tag,text='',className=''){
  const item=document.createElement(tag)
  item.textContent=text
  item.className=className
  return item
}
function button(label,action,className=''){
  const item=node('button',label,className)
  item.type='button'
  item.onclick=action
  return item
}
const tools=button('…',manage,'icon-btn')
tools.id='session-tools'
tools.title=t('管理会话','Manage chat')
tools.setAttribute('aria-label',tools.title)
tools.setAttribute('aria-haspopup','dialog')
el('quick-new').after(tools)
const dialog=node('dialog')
dialog.id='session-menu'
dialog.setAttribute('aria-labelledby','session-heading')
dialog.onclose=()=>{
  if(!dialog.open&&dialog.querySelector('.audit-list,.audit-link,.project-list')){
    dialog.replaceChildren()
    menuCheck=undefined
  }
}
document.body.append(dialog)
const source=button('',()=>openSession(roster.get(session)?.branchOf),'subtle')
source.id='session-source'
source.hidden=true
el('feed').before(source)
const attention=button('',showAttention)
attention.id='owner-attention'
attention.setAttribute('aria-haspopup','dialog')
attention.hidden=true
source.before(attention)
let needs=[],checkedAt
const progressButton=button('',showProjects)
progressButton.id='project-progress'
progressButton.setAttribute('aria-haspopup','dialog')
progressButton.hidden=true
source.before(progressButton)
let progressItems=[]
const progressCompatibility=document.createElement('p')
progressCompatibility.setAttribute('role','status')
progressCompatibility.hidden=true
progressButton.before(progressCompatibility)
const notice=document.createElement('p')
notice.id='session-notice'
notice.setAttribute('role','status')
notice.hidden=true
el('feed').before(notice)
const drafts=new Map()
// A control receipt never becomes a new send. This map can follow a queued
// request and the old turn independently, including after a page reload.
const commands=new Map(),commandNotes=new Map()
const validRequest=value=>typeof value==='string'&&/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i.test(value)
const controlsFor=name=>[...commands.values()].filter(item=>item.session===name)
let roster=new Map(),verified=false
const portal='https://dev.opencot.ai'
const agent=/^\/([a-z2-7]{25}[aeimquy4])\/?$/.exec(location.pathname)?.[1]
if(!agent)throw Error(t('无效的 Agent 地址','Invalid agent address'))
const base='/remote/client/'+agent
const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms))
const id=()=>Array.from(crypto.getRandomValues(new Uint8Array(16)),byte=>byte.toString(16).padStart(2,'0')).join('')
const directOpenTimeout=5000,relayOpenTimeout=8000
const storageKey='opencot-browser-device:'+agent
const phoneStorage='opencot-phone-v1:'+agent
// The bridge admits one connection per browser device. A random tab
// marker prevents two pages from continuously evicting one another. It
// has no authority and contains no draft, device secret or account ID.
const activeTab='opencot-active-tab:'+agent,tab=id()
const ownsTab=()=>localStorage.getItem(activeTab)===tab
function pauseTab(){
  signInNeeded=true
  resetTransport()
  clearPrincipal(false)
  const title=t('会话已在另一标签页打开','Chat is open in another tab')
  auth.querySelector('h2').textContent=title
  auth.querySelector('p').textContent=t('点重新连接可切换回来。未完成的消息会按原回执核对。','Reconnect to switch back. Pending messages keep their original receipts.')
  el('login').hidden=true
  auth.hidden=false
  status(title)
}
let retiredKey
function phoneKey(){
  let key=localStorage.getItem(phoneStorage)
  if(!/^[a-f0-9]{64}$/.test(key||'')){
    key=id()+id()
    localStorage.setItem(phoneStorage,key)
  }
  return key
}
let browserDevice=localStorage.getItem(storageKey)
if(!/^[a-f0-9]{32}$/.test(browserDevice||'')){browserDevice=id();localStorage.setItem(storageKey,browserDevice)}
let session='main',device,link,connecting,timer,signInNeeded=false,fetching=false,historyRead=0
const turns=remoteChat(rpc,sessionStorage,()=>!!link?.paired)
let generation=0,probing=false,measurements
function measureStart(){
  measurements={start:performance.now()}
  for(const key of ['list','receipt'])performance.clearMeasures('opencot.resume.'+key)
}
function measureOnce(key){
  if(!measurements||measurements[key])return
  measurements[key]=true
  try{performance.measure('opencot.resume.'+key,{start:measurements.start})}catch{/* optional performance entries */}
}
let principal,draftKey,recovery
const deviceScope=()=>agent+(guest?':guest:':':')+device
const scopeKey=()=>'remote-scope-v1:'+deviceScope()
const validScope=value=>typeof value==='string'&&/^[a-f0-9]{64}$/.test(value)
const validChat=value=>typeof value==='string'&&/^(?!probe-)[a-zA-Z0-9_-]{1,64}$/.test(value)
// sessionStorage lasts through refreshes and transport changes, but is local
// to the tab. Only a verified roster can reopen an owner's scoped drafts.
function rememberDraft(){
  if(!device)return
  if(input.value)drafts.set(session,input.value)
  else drafts.delete(session)
  if(!draftKey)return
  // Persist identifiers and unsent text only. Run tokens belong to a fresh
  // verified owner snapshot and are never restored from storage.
  const receipts=[...commands.values()].map(({session,requestId,mode,prompt})=>({session,requestId,mode,prompt}))
  try{sessionStorage.setItem(draftKey,JSON.stringify({session,drafts:[...drafts],receipts}))}
  catch{/* Keep the unsent text in the tab if browser storage is full. */}
}
function bindDrafts(scope){
  principal=scope
  const key=deviceScope()+(scope?':'+scope:'')
  const pending=turns.load(key)
  session=guest?'main':pending||'main'
  if(!guest&&!scope)return
  draftKey='remote-drafts-v1:'+key
  try{
    if(scope)sessionStorage.setItem(scopeKey(),'1')
    const saved=JSON.parse(sessionStorage.getItem(draftKey))
    if(!guest&&!pending&&validChat(saved?.session))session=saved.session
    if(!guest&&scope&&Array.isArray(saved?.receipts))for(const item of saved.receipts){
      if(!validChat(item?.session)||!validRequest(item.requestId)||!['stop','queue','stop-send','drop'].includes(item.mode))continue
      const {session,requestId,mode,prompt}=item
      if(prompt!==undefined&&(typeof prompt!=='string'||prompt.length>defaultLimit))continue
      commands.set(requestId,{session,requestId,mode,prompt,stage:'checking'})
    }
    if(Array.isArray(saved?.drafts))for(const [name,value] of saved.drafts){
      if(validChat(name)&&(!guest||name==='main')&&typeof value==='string'&&turns.get(name)?.prompt!==value.trim())drafts.set(name,value)
    }
  }catch{/* A broken draft is never permission to send. */}
  input.value=drafts.get(session)||''
}
el('login').href=portal+'/login'

// Only the paired peer knows its instance name. Keep it through transient
// outages, but never carry a name across authorization or cache it by user.
function showInstance(value){
  const fallback='Agent · '+agent.slice(-6)
  const valid=typeof value==='string'&&value.trim()&&value.length<=32&&!/\p{C}/u.test(value)
  const name=value===null?'OpenCoT Agent':!valid?fallback:
    value==='默认'?t('默认实例','Default instance'):value.trim()
  if(el('agent-name').textContent===name)return
  for(const id of ['agent-name','compact-agent','support-name']){
    el(id).textContent=name
    el(id).title=name+' · …'+agent.slice(-6)
  }
  document.title=name+' · '+(guest?t('在线客服','Customer support'):t('远程会话','Remote chat'))
  input.placeholder=t('发消息给 '+name+'…','Message '+name+'…')
}
showInstance(null)

function status(label,path=''){
  if(mode.textContent!==label)mode.textContent=label
  mode.dataset.path=path
}

async function json(url,{method='GET',token,body,credentials='same-origin'}={}){
  const response=await fetch(url,{method,credentials,cache:'no-store',signal:AbortSignal.timeout(14000),headers:{
    ...(body?{'Content-Type':'application/json'}:{}),...(token?{Authorization:'Bearer '+token}:{})
  },body:body?JSON.stringify(body):undefined})
  if(!response.ok)throw Object.assign(Error(t('连接被拒绝','Connection denied')),{status:response.status,auth:url.endsWith('/auth')})
  return response.status===204?null:response.json()
}

function gather(pc){
  if(pc.iceGatheringState==='complete')return Promise.resolve()
  return new Promise(resolve=>{
    function done(){pc.removeEventListener('icegatheringstatechange',progress);clearTimeout(timer);resolve()}
    function progress(){if(pc.iceGatheringState==='complete')done()}
    const timer=setTimeout(done,8000)
    pc.addEventListener('icegatheringstatechange',progress)
  })
}

class PeerUnavailable extends Error {}

class Channel {
  constructor(pc){
    this.pc=pc
    this.dc=pc.createDataChannel('opencot')
    this.pending=new Map()
    this.dc.addEventListener('message',e=>this.read(e.data))
    this.dc.addEventListener('close',()=>this.close())
  }
  async open(timeout){
    if(this.dc.readyState==='open')return
    await new Promise((resolve,reject)=>{
      const end=()=>{
        clearTimeout(timer)
        this.dc.removeEventListener('open',ready)
        this.dc.removeEventListener('close',fail)
        this.pc.removeEventListener('connectionstatechange',progress)
        this.pc.removeEventListener('iceconnectionstatechange',progress)
      }
      const ready=()=>{end();resolve()}
      const fail=()=>{end();reject(new PeerUnavailable(t('WebRTC 通道未建立','Failed to open WebRTC channel')))}
      const progress=()=>{
        if(['closing','closed'].includes(this.dc.readyState)||this.pc.connectionState==='failed'||this.pc.iceConnectionState==='failed')fail()
      }
      const timer=setTimeout(fail,timeout)
      this.dc.addEventListener('open',ready,{once:true})
      this.dc.addEventListener('close',fail,{once:true})
      this.pc.addEventListener('connectionstatechange',progress)
      this.pc.addEventListener('iceconnectionstatechange',progress)
      progress()
    })
  }
  read(raw){
    if(typeof raw!=='string'||raw.length>20000)return
    let packet
    try{packet=JSON.parse(raw)}catch{return}
    const pending=this.pending.get(packet.id)
    if(!pending)return
    try{
      const bytes=Uint8Array.from(atob(packet.chunk),character=>character.charCodeAt(0))
      pending.size+=bytes.length
      if(pending.size>3*1024*1024)throw Error(t('返回内容过大','Response too large'))
      pending.parts.push(bytes)
      if(!packet.last){pending.progress();return}
      const decoder=new TextDecoder()
      const body=JSON.parse(pending.parts.map(part=>decoder.decode(part,{stream:true})).join('')+decoder.decode())
      if(packet.status>=400)throw Object.assign(Error(body.error),{status:packet.status,phone:body.phone===true})
      pending.finish(null,body)
    }catch(error){pending.finish(error)}
  }
  call(body){
    if(this.dc.readyState!=='open')return Promise.reject(Error(t('连接已断开','Disconnected')))
    const requestId=id()
    return new Promise((resolve,reject)=>{
      const finish=(error,value)=>{
        clearTimeout(timer)
        this.pending.delete(requestId)
        if(error)reject(error)
        else resolve(value)
      }
      let timer
      const deadline=Date.now()+120000
      const progress=()=>{
        clearTimeout(timer)
        timer=setTimeout(()=>finish(Error(t('连接超时','Connection timed out'))),Math.min(16000,deadline-Date.now()))
      }
      progress()
      this.pending.set(requestId,{finish,progress,parts:[],size:0})
      try{this.dc.send(JSON.stringify({id:requestId,body}))}catch(error){finish(error)}
    })
  }
  cancelPending(){
    for(const item of this.pending.values())item.finish(Error(t('连接已断开','Disconnected')))
  }
  close(){
    if(this.closed)return
    this.closed=true
    this.pc.close()
    this.cancelPending()
    if(link===this){
      generation++
      connecting=null
      probing=false
      if(this.paired)chat.hidden=true
      link=null
      verified=false
      progressItems=[]
      if(turns.get(session))turns.get(session).recovery=undefined
      historyRead++
      schedule()
      controls()
    }
  }
}

async function selectedPath(pc){
  const stats=await pc.getStats()
  const rows=Array.from(stats.values())
  const transport=rows.find(row=>row.type==='transport'&&row.selectedCandidatePairId)
  const pair=(transport&&stats.get(transport.selectedCandidatePairId))||rows.find(row=>row.type==='candidate-pair'&&row.nominated&&row.state==='succeeded')
  const local=pair&&stats.get(pair.localCandidateId),remote=pair&&stats.get(pair.remoteCandidateId)
  if(local?.candidateType==='relay'||remote?.candidateType==='relay')return 'relay'
  if(local?.candidateType&&remote?.candidateType)return 'direct'
  return ''
}

async function negotiate(relayOnly,epoch){
  const check=()=>{if(generation!==epoch)throw Error('Connection replaced')}
  const access=await json(portal+base+'/auth',{method:'POST',body:{device:browserDevice,relayOnly},credentials:'include'})
  check()
  if(typeof access.device!=='string'||!access.device)throw Error('Missing device')
  const support=access.guest===true
  // Remove any previous account before waiting for the new peer's SDP.
  if(device&&(device!==access.device||guest!==support))clearPrincipal()
  const pc=new RTCPeerConnection({iceServers:access.ice,iceTransportPolicy:relayOnly?'relay':'all'})
  const channel=new Channel(pc)
  try{
    await pc.setLocalDescription(await pc.createOffer())
    await gather(pc)
    check()
    const {id:exchange}=await json(base+'/offer',{method:'POST',token:access.token,body:{sdp:pc.localDescription.sdp,relayOnly}})
    const deadline=Date.now()+19000
    let answer
    while(!answer&&Date.now()<deadline){
      check()
      answer=await json(base+'/answer/'+exchange,{token:access.token})
      if(!answer)await wait(350)
    }
    if(!answer)throw Error(t('Agent 没有响应连接请求','The agent did not respond'))
    await pc.setRemoteDescription({type:'answer',sdp:answer.sdp})
    await channel.open(relayOnly?relayOpenTimeout:directOpenTimeout)
    check()
    if(!support&&access.phoneVersion===1){
      const key=phoneKey()
      const check=await channel.call({action:'pair',key})
      if(generation!==epoch)throw Error('Connection replaced')
      if(check.state!=='approved'){
        if(check.state==='revoked')retiredKey=key
        throw Object.assign(Error('Phone authorization required'),{registration:check})
      }
      if(key!==localStorage.getItem(phoneStorage))throw Error('Phone changed')
      channel.paired=true
    }
    channel.pathReport={exchange,token:access.token}
    return {channel,device:access.device,guest:support}
  }catch(error){channel.close();throw error}
}

function schedule(delay=1000){
  clearTimeout(timer)
  if(!signInNeeded){
    status(t('连接中断，正在恢复','Disconnected · Reconnecting'))
    timer=setTimeout(()=>void connect(),delay)
  }
}

function clearPrincipal(forget=true){
  historyRead++
  chat.hidden=true
  verified=following=canManage=false
  needs=[]
  progressItems=[]
  checkedAt=undefined
  if(dialog.open)dialog.close()
  dialog.replaceChildren()
  menuCheck=lastReply=undefined
  newChat.close()
  el('new').reset()
  el('projects').replaceChildren()
  for(const collection of [drafts,commands,commandNotes,folded,searchFolded,roster,recent,unavailable])collection.clear()
  search.value=input.value=version=railKey=''
  select.replaceChildren()
  threadList.replaceChildren()
  history.replaceChildren()
  el('partial').textContent=el('active-name').textContent=source.textContent=''
  latest.hidden=earlier.hidden=true
  before=device=undefined
  loadingBefore=false
  session='main'
  turns.reset(forget)
  if(forget&&draftKey)try{sessionStorage.removeItem(draftKey)}catch{/* storage unavailable */}
  draftKey=principal=recovery=undefined
  guest=false
  paint()
  showInstance(null)
  layout()
  controls()
}

function requireAccess(reason,registration){
  signInNeeded=true
  clearTimeout(timer)
  link?.close()
  // A temporary sign-in expiry still allows the same account to resume its
  // own pending request. A denied or changed grant must never replay it.
  clearPrincipal(reason!=='login')
  const login=reason==='login',waiting=reason==='waiting'
  const heading=login?t('登录后继续','Sign in to continue'):waiting?
    t('等待授权','Awaiting access'):t('访问已结束','Access ended')
  auth.querySelector('h2').textContent=heading
  auth.querySelector('p').textContent=login?t('请使用你的 OpenCoT ID 登录，再点击重新连接。','Sign in with your OpenCoT ID, then reconnect.'):
    waiting?t('当前账号尚未获准访问。请等待授权后重新连接。','This account does not have access yet. Reconnect once access is granted.'):
      t('当前账号已无法继续这段对话。获得授权后可重新连接。','This account can no longer access the chat. Reconnect after access is restored.')
  el('login').hidden=!login
  if(registration?.state==='pending'&&/^[A-F0-9]{8}$/.test(registration.code))
    auth.querySelector('p').textContent=t('登记码 '+registration.code+'。请在 10 分钟内到本机控制台「访问与审计 → 公网远程会话」核对登记码并授权，再点重新连接。',
      'Pairing code '+registration.code+'. Approve this code in the local Access & Audit panel within 10 minutes, then reconnect.')
  else if(registration?.state==='revoked')
    auth.querySelector('p').textContent=t('这台设备的权限已撤销。点击重新连接可申请新的登记码。','Access was revoked. Reconnect to request a new pairing code.')
  else if(registration?.state==='full')
    auth.querySelector('p').textContent=t('登记请求已满，请在本机控制台核对后再试。','Too many requests. Check the local console and try again.')
  auth.hidden=false
  status(heading)
}

async function connect(){
  if(link||connecting||signInNeeded||!navigator.onLine)return
  if(!ownsTab())return pauseTab()
  const epoch=++generation
  measureStart()
  const attempt=(async()=>{
    status(t('正在尝试直连','Trying a direct connection'))
    let joined
    try{joined=await negotiate(false,epoch)}catch(error){
      if(generation!==epoch||!(error instanceof PeerUnavailable)||!navigator.onLine)throw error
      status(t('正在连接 TURN 中继','Connecting via TURN'))
      joined=await negotiate(true,epoch)
    }
    if(epoch!==generation||joined.channel.closed){joined.channel.close();return}
    signInNeeded=false
    auth.hidden=true
    link=joined.channel
    verified=false
    lastCheck=Date.now()
    let list
    if(device!==joined.device||guest!==joined.guest){
      if(device!==undefined)clearPrincipal()
      guest=joined.guest
      showInstance()
      device=joined.device
      // Never load an owner's queued prompt into support, even on the same device.
      let scoped=false
      try{scoped=!guest&&!!sessionStorage.getItem(scopeKey())}catch{/* legacy connection */}
      if(scoped){
        try{list=await rpc('conversation',{action:'list'})}
        catch(error){
          if(epoch!==generation)return
          joined.channel.close()
          clearPrincipal(false)
          throw error
        }
        if(link!==joined.channel)return
      }
      bindDrafts(validScope(list?.draftScope)?list.draftScope:undefined)
      paint(turns.get(session))
    }
    selectSession(session)
    controls()
    chat.hidden=false
    layout()
    resizeChat()
    const channel=link
    channel.pc.addEventListener('connectionstatechange',()=>{
      const state=channel.pc.connectionState
      if(state==='failed'||state==='closed')channel.close()
      if(state==='disconnected')setTimeout(()=>{if(channel.pc.connectionState==='disconnected')channel.close()},1000)
    })
    setTimeout(()=>channel.close(),8*60*1000)
    void displayPath()
    await load(null,list).catch(()=>{})
    void refresh()
  })()
  connecting=attempt
  try{await attempt}catch(error){
    if(epoch!==generation)return
    if(error.registration)requireAccess(error.registration.state==='revoked'?'ended':'waiting',error.registration)
    else if(error.auth&&error.status===401)requireAccess('login')
    else if(error.status===403)requireAccess('waiting')
    else schedule(2500)
  }finally{if(connecting===attempt)connecting=null;controls()}
}

async function displayPath(){
  const current=link
  if(!current)return
  const path=await selectedPath(current.pc).catch(()=> '')
  if(link!==current)return
  status(path==='relay'?t('TURN 中继','TURN relay'):path==='direct'?t('已直连','Direct'):t('已连接，正在识别线路','Connected · Checking route'),path)
  if(path)void reportPath(current.pathReport,path)
}

async function reportPath(report,path){
  if(!report||report.done||report.pending)return
  report.path??=path
  report.pending=true
  try{
    await json(base+'/path/'+report.exchange,{method:'POST',token:report.token,body:{path:report.path}})
    report.done=true
  }catch(error){
    if(error.status===403||error.status===404)report.done=true
  }finally{report.pending=false}
}

function rpc(path,body){
  if(path!=='conversation'||!link)return Promise.reject(Error(t('连接已断开','Disconnected')))
  if(!ownsTab())return Promise.reject(Error('Tab replaced'))
  if(guest&&body.action!=='list'&&(!['history','send','receipt'].includes(body.action)||body.session!=='main'))
    return Promise.reject(Error('Unavailable'))
  // A pending receipt can be read on a new connection before its roster
  // arrives. Don't replay an unaccepted submission into a closed session.
  if(body.action==='send'||body.action==='control'){
    if(mutating||!verified||body.session!==session)return Promise.reject(Error(t('正在核对会话','Verifying chat')))
    if(readOnly())return Promise.reject(Object.assign(Error(t('会话只读','Read-only chat')),{status:409}))
  }
  const channel=link,epoch=generation
  return channel.call(body).then(value=>{
    if(epoch!==generation||channel!==link)throw Error('Connection replaced')
    if(body.action==='receipt'&&value?.state)measureOnce('receipt')
    return value
  }).catch(error=>{
    if(epoch!==generation||channel!==link)throw Error('Connection replaced')
    if(link===channel&&guest&&error.status===403)requireAccess('ended')
    else if(link===channel&&!guest&&error.status===403&&(channel.paired||error.phone))requireAccess('ended')
    throw error
  })
}

let following=false,watching=false,version='',lastCheck=0
// The paired agent grants this feature explicitly. A successful chat or a
// locally cached menu must never stand in for a fresh capability check.
let canManage=false,recent=new Map(),lastReply,mutating=false,menuCheck
const unavailable=new Set()
const protectedName=name=>name==='main'||name==='pet'
const removed=()=>recent.has(session)||unavailable.has(session)
function readOnly(){
  return removed()||roster.get(session)?.archived||(/^wb-[a-f0-9]{32}$/i.test(session)&&!roster.has(session))
}
function pending(name){
  return !!(turns.get(name)||roster.get(name)?.busy||name===session&&following||controlsFor(name).length)
}
function controls(){
  drawAttention()
  const blocked=!link||!verified||readOnly()||pending(session)||mutating
  const takeover=renderTakeover()
  input.disabled=!!blocked&&!takeover
  earlier.disabled=!verified||!link||loadingBefore
  el('send').hidden=removed()
  const auditOnly=!canManage&&!!auditView()
  tools.hidden=chat.hidden||(!canManage&&!auditOnly)
  const label=auditOnly?auditLabel:t('管理会话','Manage chat')
  if(tools.title!==label){
    tools.title=label
    tools.setAttribute('aria-label',label)
  }
  tools.disabled=!link||!verified||mutating
  const parent=roster.get(session)?.branchOf
  source.hidden=!parent||!canManage
  if(!source.hidden){
    const row=roster.get(parent)
    source.disabled=!link||!verified||!row||mutating
    const label=row?t('源会话 · ','Branched from · ')+titleOf(row):t('源会话不可用','Original chat unavailable')
    if(source.textContent!==label)source.textContent=label
  }
  for(const btn of history.querySelectorAll('.branch')){
    btn.hidden=!canManage
    btn.disabled=blocked
  }
  const reason=recent.has(session)?t('已移到最近删除。点「…」可恢复会话。','Moved to Recently deleted. Use “…” to restore this chat.'):
    unavailable.has(session)?t('这条会话已不可用，请选择其他会话。','Chat no longer available. Choose another chat.'):
    roster.get(session)?.archived?t('已归档 · 仅可查看。在电脑上恢复后可继续聊天。','Archived · Read only. Unarchive on your computer to continue.'):
    roster.size&&readOnly()?t('原会话暂不可用，请检查电脑上的项目关联。','Chat unavailable. Check the project link on your computer.'):
    !verified&&!chat.hidden?t('正在恢复会话…','Recovering chat…'):''
  if(notice.textContent!==reason)notice.textContent=reason
  notice.hidden=!reason
  const empty=history.childElementCount===0&&el('progress').hidden
  welcome.hidden=!empty||!verified||readOnly()||pending(session)||!changePanel.hidden
  sizePrompt()
  drawThreads()
  if(dialog.open)menuCheck?.()
}

function sheet(label,render){
  const heading=node('h2',label)
  heading.id='session-heading'
  const close=button('×',()=>dialog.close(),'subtle close')
  close.setAttribute('aria-label',t('关闭','Close'))
  dialog.oncancel=e=>{if(mutating)e.preventDefault()}
  const header=node('div','','sheet-head')
  header.append(heading,close)
  dialog.replaceChildren(header)
  menuCheck=undefined
  render()
  if(!dialog.open)dialog.showModal()
  else close.focus()
  dialog.scrollTop=0
  menuCheck?.()
}
function manage(){
  if(mutating)return
  if(!canManage)return showAudit()
  const gone=recent.get(session)
  const row=roster.get(session)
  const scratch=row?.shortcut||row?.title?.startsWith('＋ ')&&row.title.endsWith(' · 新会话（接续项目）')
  sheet(tools.title,()=>{
    const reply=lastReply
    const branch=button(t('从最后一条回复创建分支','Branch from last reply'),()=>confirmAction('branch',row,reply),'action')
    const trash=button(t('移到最近删除','Move to Recently deleted'),()=>confirmAction('trash',row),'action danger')
    const restore=button(t('恢复会话','Restore chat'),()=>confirmAction('restore',gone),'action')
    const deleted=button('',showDeleted,'action')
    const audit=button('',showAudit,'action audit-link')
    const hint=node('p')
    if(row&&!scratch)dialog.append(node('strong',titleOf(row)),branch,hint)
    if(gone)dialog.append(node('strong',titleOf(gone)),restore)
    dialog.append(audit)
    if(row&&!scratch)dialog.append(trash)
    dialog.append(deleted)
    menuCheck=()=>{
      const fresh=link&&verified&&canManage
      const current=roster.get(session)
      const stale=!fresh||!current||row?.metadataRev!==current.metadataRev||row?.name!==session
      const view=fresh&&auditView()
      audit.hidden=!view
      const here=view?.currentDevice
      const caption=deviceCode(here)?deviceName(here,here):''
      if(audit.dataset.device!==caption){
        audit.dataset.device=caption
        audit.replaceChildren(icon('code'),node('span',auditLabel))
        if(caption)audit.append(node('small',caption))
      }
      deleted.disabled=!fresh
      deleted.textContent=t('最近删除','Recently deleted')+' ('+recent.size+')'
      restore.disabled=!fresh||!gone||gone.metadataRev!==recent.get(session)?.metadataRev
      trash.disabled=stale||protectedName(session)||pending(session)
      branch.disabled=stale||readOnly()||!reply||reply.branchId!==lastReply?.branchId||pending(session)
      hint.textContent=stale||reply?.branchId!==lastReply?.branchId?t('会话已变更或连接中断，请重新打开菜单。','Chat changed or disconnected. Reopen this menu.'):
        pending(session)?t('请等待当前任务完成。','Wait for this turn to finish.'):
        readOnly()?t('请先在电脑上取消归档。','Unarchive this chat on your computer first.'):
        !reply?t('没有可复制的完整回复。','No complete reply to branch from.'):
        protectedName(session)?t('系统保留会话不能删除。','This built-in chat cannot be deleted.'):''
      hint.hidden=!hint.textContent
    }
  })
}
function showDeleted(){
  sheet(t('最近删除','Recently deleted'),()=>{
    const list=node('div','','deleted-list')
    dialog.append(list)
    let version
    menuCheck=()=>{
      const rows=[...recent.values()].sort((a,b)=>b.deletedAt-a.deletedAt)
      const disabled=!canManage||!link||!verified
      const next=JSON.stringify([disabled,rows.map(row=>[row.name,row.metadataRev,row.purgeBlocked])])
      if(version===next)return
      version=next
      list.replaceChildren(...rows.map(row=>{
        const item=node('div','','deleted-item')
        const restore=button(t('恢复','Restore'),()=>confirmAction('restore',row))
        const purge=button(t('永久删除','Delete permanently'),()=>confirmAction('purge',row),'subtle danger')
        restore.disabled=purge.disabled=disabled||protectedName(row.name)
        item.append(node('strong',titleOf(row)))
        if(row.deletedAt)item.append(node('p',new Date(row.deletedAt).toLocaleString(navigator.language)))
        if(row.purgeBlocked==='rotated'){
          purge.disabled=true
          item.append(node('p',t('已轮换的会话可恢复，暂不支持永久删除。','Sessions with rotated history can be restored but cannot be deleted permanently.')))
        }
        item.append(restore,purge)
        return item
      }))
      if(!rows.length)list.append(node('p',t('暂无已删除的会话。','No deleted chats.')))
    }
  })
}
function confirmAction(action,row,reply){
  if(!row||mutating)return
  const messages={
    branch:[t('创建分支','Create branch'),t('复制到这条回复为止的历史。之后两条会话各自保存，不会重复执行原任务。',
      'Copy the chat through this reply. The two chats continue separately. Previous tasks will not run again.')],
    trash:[t('移到最近删除','Move to Recently deleted'),t('这条会话将在手机和电脑上同时移除，之后可从「最近删除」恢复。其他分支、记忆和项目文件不受影响。',
      'Remove this chat from your phone and computer. You can restore it from Recently deleted. Other branches, memories and project files are unaffected.')],
    restore:[t('恢复会话','Restore chat'),t('在手机和电脑上恢复这条会话及原始记录。','Restore this chat and its original history on your phone and computer.')],
    purge:[t('永久删除','Delete permanently'),t('从手机和电脑上永久删除这条会话，无法撤销。其他分支、长期记忆、项目文件、备份和必要的审计记录会保留。',
      'Permanently delete this chat on your phone and computer. This cannot be undone. Other branches, long-term memories, project files, backups and required audit records are kept.')]
  }
  const {name,metadataRev}=row
  const [label,description]=messages[action]
  const danger=action==='trash'||action==='purge'
  const current=()=>{
    const target=(action==='purge'||action==='restore'?recent:roster).get(name)
    return canManage&&link&&verified&&!pending(name)&&Number.isSafeInteger(metadataRev)&&
      target?.metadataRev===metadataRev&&(action!=='branch'||(!target.archived&&session===name&&reply?.branchId))
  }
  sheet(label,()=>{
    const close=dialog.querySelector('.close')
    const submit=button(label,commit,danger?'destructive':'')
    const cancel=button(t('取消','Cancel'),()=>dialog.close(),'subtle')
    const footer=node('div','','sheet-buttons')
    const reason=node('p','','reason')
    reason.setAttribute('role','status')
    const title=node('input')
    dialog.append(node('strong',titleOf(row)),node('p',description))
    if(action==='branch'){
      const field=node('label',t('分支名称','Branch name'))
      title.maxLength=48
      title.value=Array.from(t('分支 · ','Branch · ')+titleOf(row)).slice(0,45).join('')
      title.oninput=()=>menuCheck?.()
      field.append(title)
      dialog.append(node('blockquote',reply.text.slice(0,260)),field)
    }
    footer.append(cancel,submit)
    dialog.append(reason,footer)
    let failure=''
    menuCheck=()=>{
      submit.disabled=mutating||!current()||action==='branch'&&!title.value.trim()
      reason.textContent=mutating?t('正在同步…','Syncing…'):failure||(!current()?
        t('会话已变更、正在运行或连接中断。请核对后重试。','This chat changed, is busy, or disconnected. Check the chat before retrying.'):'')
      reason.hidden=!reason.textContent
    }
    async function commit(){
      if(submit.disabled||mutating||!current())return
      const body={action,session:name,metadataRev}
      if(action==='branch')Object.assign(body,{messageId:reply.branchId,title:title.value.trim()})
      if(action==='purge')body.confirm=true
      const scope=deviceScope()+':'+(principal||'')
      // Keep the same id across a lost acknowledgement and an explicit retry.
      // Never submit an operation just because the transport reconnected.
      const key='opencot-chat-edit:'+agent+':'+scope
      const fingerprint=JSON.stringify(body)
      let requestId=crypto.randomUUID()
      try{
        const saved=JSON.parse(sessionStorage.getItem(key))
        if(saved?.fingerprint===fingerprint)requestId=saved.requestId
        sessionStorage.setItem(key,JSON.stringify({requestId,fingerprint}))
      }catch{/* Private browsing may disallow storage. */}
      mutating=true
      close.disabled=title.disabled=cancel.disabled=true
      controls()
      try{
        const result=await rpc('conversation',{...body,requestId})
        if(scope!==deviceScope()+':'+(principal||''))return
        if(!result?.name||action!=='branch'&&result.name!==name)throw Error('Unexpected response')
        try{sessionStorage.removeItem(key)}catch{/* storage unavailable */}
        dialog.close()
        if(action==='purge'){
          drafts.delete(name)
          if(session===name)input.value=''
        }
        openSession(action==='branch'||action==='restore'?result.name:session)
      }catch{
        if(scope!==deviceScope()+':'+(principal||''))return
        failure=t('未能确认结果。请先查看同步后的列表，必要时再重试。','Could not confirm the change. Check the synced list before retrying.')
        lastCheck=0
        void watch()
      }finally{
        mutating=false
        close.disabled=title.disabled=cancel.disabled=false
        controls()
      }
    }
  })
}

function paint(turn){
  const progress=el('progress')
  const stick=atEnd()||!welcome.hidden
  progress.hidden=!turn
  const pendingMessage=el('pending-message')
  pendingMessage.hidden=!turn?.prompt
  pendingMessage.textContent=turn?.prompt||''
  if(!turn)return
  progress.removeAttribute('data-finished')
  welcome.hidden=true
  const phase=turn.status==='done'?'done':(!guest&&turn.recovery?.phase)||turn.status
  el('state').textContent=turn.disconnected?t('等待恢复连接','Waiting to reconnect'):
    ({queued:turn.accepted?t('已送达','Delivered'):t('正在核对提交','Checking delivery'),
      recovering:t('正在恢复会话','Recovering chat'),approval:t('等待审批','Awaiting approval'),
      expert:t('专家处理中','Expert working'),tool:t('正在执行工具','Running a tool'),
      cancelling:t('正在停止','Stopping'),running:t('正在处理','Working'),
      streaming:t('正在生成','Responding'),done:t('正在读取完整回复','Loading response')})[phase]||t('正在处理','Working')
  const partial=turn.progress?.text||''
  if(el('partial').textContent!==partial)el('partial').textContent=partial
  if(stick)jump()
}

// Restore a real selected option before revealing the chat, even when the
// network has not yet returned the roster or an older receipt has no title.
function selectSession(name){
  select.value=name
  if(select.value!==name){
    const title=turns.get(name)?.title||titleOf({name})
    select.add(new Option(title,name,false,true))
  }
}

function readAttention(value){
  needs=[]
  checkedAt=undefined
  if(guest||value?.version!==1||!Number.isSafeInteger(value.checkedAt)||!Array.isArray(value.items))return
  checkedAt=value.checkedAt
  for(const entry of value.items){
    if(!validChat(entry?.session)||!roster.has(entry.session)||roster.get(entry.session).shortcut)continue
    const {kind,state,expiresAt,revision}=entry
    if(kind==='change'){
      if(state==='outbound'||state==='pending'){
        if(!validScope(revision)||!Number.isSafeInteger(expiresAt)||expiresAt<=checkedAt)continue
      }else if(!['failed','conflict','unknown','rollback-conflict'].includes(state))continue
    }else if(kind!=='review'||!['failed','unknown'].includes(state))continue
    needs.push({session:entry.session,kind,state,expiresAt,revision})
  }
}
const attentionTitle=t('等我处理','Needs you')
const localTime=stamp=>new Date(stamp).toLocaleTimeString(zh?'zh-CN':'en-US',{hour:'2-digit',minute:'2-digit'})
function drawAttention(){
  progressButton.hidden=guest||chat.hidden||!verified||!link?.paired||!progressItems.length
  progressCompatibility.hidden=guest||chat.hidden||!verified||!link?.paired||!progressCompatibility.textContent
  progressButton.disabled=mutating
  const progressText=progressButton.hidden?'':t('项目进度','Project status')+' · '+progressItems.length+'  ›'
  if(progressButton.textContent!==progressText)progressButton.textContent=progressText
  attention.hidden=guest||chat.hidden||!needs.length
  attention.disabled=!link||!verified||mutating
  const text=attention.hidden?'':attentionTitle+' · '+needs.length+
    (link?'  ›':t(' · 离线，上次更新 ',' · Offline, last checked ')+localTime(checkedAt))
  if(attention.textContent!==text)attention.textContent=text
}
const countLabels={queued:t('待开始','Queued'),running:t('执行中','Running'),review:t('待验收','Review'),
  accepted:t('已验收','Accepted'),cancelled:t('已取消','Cancelled'),failed:t('失败','Failed'),
  interrupted:t('已中断','Interrupted'),blocked:t('等待依赖','Blocked'),other:t('其他','Other')}
const projectLabels={check:t('需核对','Check'),review:t('待验收','Review'),running:t('进行中','In progress'),
  closed:t('任务已结束','Tasks closed'),pending:t('待处理','Pending')}
function readProjects(value){
  progressItems=[]
  progressCompatibility.textContent=link?.paired&&!guest&&value!=null&&(value.version!==1||!Array.isArray(value.items))?
    t('客户端与服务版本不兼容，请更新后重试。历史记录仍可查看。','Update the client or service to view project progress. History is still available.'):''
  if(!link?.paired||guest||value?.version!==1||!Array.isArray(value.items))return
  for(const row of value.items.slice(0,32)){
    const session=roster.get(row?.session)
    if(!session||session.archived||session.shortcut||typeof row.reference!=='string'||
        !/^[a-f0-9]{32}$/.test(row.reference)||!Object.hasOwn(projectLabels,row.state)||
        !Number.isSafeInteger(row.updated)||row.updated<0)continue
    const counts=Object.keys(countLabels).map(k=>row.counts?.[k])
    if([...counts,row.conflicts,row.pending].some(n=>!Number.isSafeInteger(n)||n<0))continue
    const summary=Object.entries(countLabels).filter(([k])=>row.counts[k]).map(([k,v])=>v+' '+row.counts[k])
    if(row.conflicts)summary.push(t('候选冲突或过期 ','Conflicts or expired ')+row.conflicts)
    if(row.pending)summary.push(t('候选待审 ','Candidates ')+row.pending)
    progressItems.push({name:titleOf(session),state:projectLabels[row.state],summary:summary.join(' · '),
      time:new Date(row.updated).toLocaleString(zh?'zh-CN':'en-US'),reference:row.reference.slice(0,8)})
  }
}
function showProjects(){
  if(progressButton.hidden||progressButton.disabled)return
  const channel=link,scope=principal
  sheet(t('项目进度 · 只读','Project status · Read only'),()=>{
    const list=node('div','','project-list')
    dialog.append(list)
    let version
    menuCheck=()=>{
      if(progressButton.hidden||mutating||link!==channel||scope!==principal){dialog.close();return}
      const next=JSON.stringify(progressItems)
      if(version===next)return
      version=next
      list.replaceChildren()
      for(const item of progressItems){
        const section=node('section','')
        section.append(node('bdi',item.name),node('strong',item.state),node('div',item.summary),
          node('small',t('更新于 ','Updated ')+item.time+' · #'+item.reference))
        list.append(section)
      }
    }
  })
}
function showAttention(){
  if(guest||attention.hidden||attention.disabled)return
  const channel=link,scope=principal
  sheet(attentionTitle,()=>{
    const list=node('div','','attention-list')
    dialog.append(list)
    let version
    menuCheck=()=>{
      if(guest||!channel||link!==channel||scope!==principal||!verified||mutating){dialog.close();return}
      const next=JSON.stringify(needs.map(item=>[item,titleOf(roster.get(item.session))]))
      if(next===version)return
      version=next
      list.replaceChildren()
      if(!needs.length)list.append(node('p',t('已全部处理。','All caught up.')))
      for(const item of needs){
        const {kind,state,session:name,expiresAt}=item
        const label=kind==='review'?t('核对审查结果','Check review outcome'):
          state==='outbound'?t('确认发送给 Codex','Review request to Codex'):
          state==='pending'?t('确认写入差异','Review changes'):
          state==='rollback-conflict'?t('核对回滚冲突','Check rollback conflict'):t('核对修改结果','Check change outcome')
        const row=button('',()=>{
          if(!dialog.open||link!==channel||!verified||guest||scope!==principal||!list.contains(row))return
          dialog.close()
          openSession(name,item)
        },'action')
        row.append(node('strong',label),node('bdi',titleOf(roster.get(name))))
        if(expiresAt)row.append(node('small',t('有效至 ','Expires ')+localTime(expiresAt)))
        list.append(row)
      }
    }
  })
}

function showList(list,name){
  if((list.guest===true)!==guest||(guest&&(list.sessions?.length!==1||list.sessions[0]?.name!=='main'))){
    requireAccess('ended')
    throw Error('Unexpected conversation scope')
  }
  if(!guest&&principal!==undefined&&principal!==list.draftScope){
    requireAccess('ended')
    throw Error('The owner or workspace has changed')
  }
  measureOnce('list')
  if(!guest&&principal===undefined&&validScope(list.draftScope)){
    // A newly upgraded peer can start binding future drafts immediately.
    // Leave legacy receipts under the original key until reconciled.
    if(!(turns.hasPending?.()??turns.get(name))){
      const current=session
      bindDrafts(list.draftScope)
      session=current
      input.value=drafts.get(session)||''
    }
  }
  showInstance(list.instanceName)
  canManage=!guest&&list.sessionActions===true
  if(guest){
    readAttention()
    readProjects()
    const {busy,updated}=list.sessions[0]
    roster=new Map([['main',{name:'main',busy,updated}]])
    controls()
    return [updated,!!busy].join(':')
  }
  const nextRoster=new Map(list.sessions.map(item=>[item.name,item]))
  const nextDeleted=new Map((list.deletedSessions||[]).map(item=>[item.name,item]))
  // A desktop removal must not silently turn an existing chat into a new
  // conversation with the same ID, even if we missed the trash step offline.
  for(const previous of [roster,recent]){
    for(const key of previous.keys()){
      if(!protectedName(key)&&!nextRoster.has(key)&&!nextDeleted.has(key))unavailable.add(key)
    }
  }
  roster=nextRoster
  recent=nextDeleted
  readAttention(list.attention)
  readProjects(list.projectProgress)
  for(const key of roster.keys())unavailable.delete(key)
  // Retire receipts for all removed chats, including an inactive tab's
  // selection. A future restore must not auto-submit an old pending draft.
  for(const key of [...recent.keys(),...unavailable]){
    for(const item of controlsFor(key))commands.delete(item.requestId)
    commandNotes.delete(key)
    const turn=turns.get(key)
    if(!turn)continue
    if(!turn.accepted&&recent.has(key)){
      if(name===key&&!input.value)input.value=turn.prompt
      else if(name!==key&&!drafts.has(key))drafts.set(key,turn.prompt)
    }
    turns.remove(key,turn)
  }
  if(removed()){
    recovery=undefined
    history.replaceChildren()
    lastReply=undefined
    following=false
    paint()
  }
  // A new personal chat has no server row until its first message.
  // Keep it reachable while its unsent draft lives in this tab.
  const localDrafts=[...drafts.keys()].filter(key=>!recent.has(key)&&!unavailable.has(key))
  const names=[...new Set(['main',...roster.keys(),name,...localDrafts])]
  const previous=select.value===name?select.selectedOptions[0]?.text:undefined
  const pinned=[t('置顶','Pinned'),[]],regular=[t('会话','Chats'),[]],archived=[t('已归档 · 只读','Archived · Read only'),[]]
  // The shortcut's session ID rotates on first send. Only group by the
  // device-scoped project key, never a shared prefix or the shortcut ID.
  const projects=new Map()
  for(const row of roster.values()){
    const group=row.projectGroup
    if(!row.shortcut||!/^wb-[a-f0-9]{32}$/i.test(row.name)||!validGroup(group))continue
    projects.set(group.key,[group.label,[],group.key])
  }
  const counts=new Map()
  for(const [label] of projects.values())counts.set(label,(counts.get(label)||0)+1)
  for(const group of projects.values())if(counts.get(group[0])>1)group[0]+=' · '+group[2].slice(0,6)
  for(const key of names){
    const row=roster.get(key)
    const title=row?titleOf(row):recent.has(key)?t('会话已删除','Deleted chat'):unavailable.has(key)?
      t('会话不可用','Chat unavailable'):(key===name&&previous)||titleOf({name:key})
    const project=validGroup(row?.projectGroup)&&projects.get(row.projectGroup.key)
    const group=project||(row?.archived?archived:key==='main'||row?.pinned?pinned:regular)
    group[1].push([key,title])
  }
  const groups=[pinned,...projects.values(),regular,archived]
  // Leave the native picker alone during polling unless the labels, ids
  // or groups changed. The selected id survives every reorder and rename.
  const visible=groups.filter(([,items])=>items.length)
  if(select.children.length!==visible.length||visible.some(([label,items,project],i)=>{
    const group=select.children[i]
    return group.tagName!=='OPTGROUP'||group.dataset.project!==project||group.label!==label||group.children.length!==items.length||
      items.some(([key,text],j)=>group.children[j].value!==key||group.children[j].text!==text)
  }))select.replaceChildren(...visible.map(([label,items,project])=>{
    const group=document.createElement('optgroup')
    group.label=label
    if(project)group.dataset.project=project
    group.append(...items.map(([key,text])=>new Option(text,key,false,key===name)))
    return group
  }))
  select.value=name
  controls()
  const row=roster.get(name)
  return [row?.updated,row?.metadataRev,!!row?.busy,!!row?.archived,removed(),canManage,
    JSON.stringify(needs.filter(item=>item.session===name))].join(':')
}

let reading
async function load(completed,observed){
  const name=session,seq=++historyRead,channel=link
  const current=()=>name===session&&seq===historyRead&&link===channel
  // A pending receipt owns progress and the final history, never the selector.
  const list=observed||await rpc('conversation',{action:'list'})
  if(!current())return false
  const next=showList(list,name)
  if(removed()){
    version=next
    verified=true
    controls()
    return false
  }
  const resume=!guest&&!completed&&list.recoveryVersion===1&&recovery?.version===1?
    {epoch:recovery.epoch,cursor:recovery.cursor,revision:recovery.revision}:undefined
  const read=reading={seq,version:next}
  let result
  try{
    result=!completed&&turns.get(name)?null:await rpc('conversation',{action:'history',session:name,
      ...(completed?{requestId:completed.requestId}:resume?{resume}:{})})
  }finally{if(reading===read)reading=undefined}
  if(!current()||removed())return false
  if(read.stale){lastCheck=0;version='';return false}
  // The transcript can arrive after a simultaneous archive or restore.
  // Reconcile only metadata, never treat a history read as a roster grant.
  const row=roster.get(name)
  if(row&&Number.isSafeInteger(result?.metadataRev)&&result.metadataRev>(row.metadataRev??-1)){
    const {title,pinned,archived,metadataRev}=result
    Object.assign(row,{title,pinned,archived,metadataRev})
    showList(list,name)
  }
  if(!completed&&turns.get(name)){
    verified=true
    controls()
    return false
  }
  if(result?.unchanged?(!resume||result.recovery?.epoch!==resume.epoch||
      result.recovery.cursor!==resume.cursor||result.recovery.revision!==resume.revision):!Array.isArray(result?.messages)){
    recovery=undefined
    verified=false
    controls()
    throw Error('Invalid chat snapshot')
  }
  verified=true
  recovery=!guest&&result.recovery?.version===1?result.recovery:undefined
  version=completed?'':next
  following=!!result.busy||!!(recovery&&recovery.phase!=='idle')
  if(row)row.busy=following
  controls()
  if(!completed)paint(following?{status:result.progress?.status||'running',progress:result.progress,recovery}:undefined)
  if(result.unchanged)return true
  const scroll=feed.scrollTop,follow=!observed||atEnd()||!welcome.hidden
  lastReply=undefined
  history.replaceChildren(...result.messages.map(message=>displayMessage(message,row)))
  pageCursor(result)
  controls()
  if(follow)jump()
  else feed.scrollTop=scroll
  return true
}

function pageCursor(result){
  before=guest?result.before:undefined
  earlier.hidden=!before
  earlier.textContent=earlierText
}
earlier.onclick=async()=>{
  if(!guest||!before||!link||loadingBefore||!verified)return
  const cursor=before,channel=link
  loadingBefore=earlier.disabled=true
  earlier.textContent=t('加载中…','Loading…')
  try{
    const result=await rpc('conversation',{action:'history',session:'main',before:cursor})
    if(link!==channel||before!==cursor)return
    const position=feed.scrollTop,height=feed.scrollHeight
    history.prepend(...result.messages.map(message=>displayMessage(message)))
    pageCursor(result)
    feed.scrollTop=position+feed.scrollHeight-height
  }catch{
    if(link===channel&&before===cursor)earlier.textContent=t('加载失败，点击重试','Could not load. Retry')
  }finally{
    loadingBefore=false
    earlier.disabled=!link||!verified
  }
}

// Observe a turn sent by another device. The check never submits a message.
async function watch(){
  const name=session,seq=historyRead,channel=link
  if(!link||probing||watching||Date.now()-lastCheck<(following||needs.length?1000:4500))return
  watching=true
  lastCheck=Date.now()
  try{
    const list=await rpc('conversation',{action:'list'})
    if(name!==session||seq!==historyRead||channel!==link)return
    const next=showList(list,name)
    // A 2 MiB history can span many poll intervals. Keep the lightweight
    // roster live without starting a second copy of that transfer.
    if(reading?.seq===seq){
      if(next!==reading.version||removed())reading.stale=true
      return
    }
    // If the initial roster failed, finish verification even for a pending
    // submission. Otherwise a verified-missing receipt could never retry.
    if(!verified||(!turns.get(name)&&(next!==version||following||controlsFor(name).length)))await load(null,list)
  }catch{/* The next read reconnects to the same session. */}
  finally{watching=false}
}

async function refresh(){
  const name=session,current=turns.get(name),epoch=generation
  if(!link||probing||!current||fetching||removed())return
  // A slow roster must not starve receipt-only recovery. Only an untried,
  // pre-upgrade draft could still trigger a first write on a missing receipt.
  if(!verified&&!current.attempted&&!current.accepted)return
  fetching=true
  try{
    const turn=await turns.refresh(name)
    if(epoch!==generation||name!==session||!turn||turns.get(name)!==turn)return
    paint(turn)
    if(turn.stopped){
      turns.remove(name,turn)
      paint()
      recovery=undefined
      following=true
      version=''
      lastCheck=0
      await load()
    }else if(turn.status==='done'){
      if(await load(turn)){turns.remove(name,turn);paint()}
    }else if(turn.status==='failed'||turn.status==='unknown'){
      turns.remove(name,turn)
      // A service restart can invalidate both receipts. Keep the newer
      // follow-up draft instead of replacing it with the first prompt.
      if(!input.value&&!controlsFor(name).some(item=>item.prompt))input.value=turn.prompt
      rememberDraft()
      el('state').textContent=turn.status==='failed'?t('发送未完成，草稿已保留。','Not sent. Your draft was kept.'):t('提交结果未知，草稿已保留。请先核对会话再发送。','Delivery uncertain. Your draft was kept. Check the chat before sending again.')
      el('progress').setAttribute('data-finished','')
      el('pending-message').hidden=true
      el('partial').textContent=''
    }
  }catch{/* The receipt stays available for the next connection. */}
  finally{fetching=false;controls()}
}

function openSession(name,intent){
  if(guest)return
  if(typeof name!=='string'||!/^(?!probe-)[a-zA-Z0-9_-]{1,64}$/.test(name))return
  closeDrawer()
  search.value=''
  folded.delete(roster.get(name)?.projectGroup?.key)
  searchFolded.clear()
  rememberDraft()
  session=name
  if(turns.get(name))turns.get(name).recovery=undefined
  recovery=undefined
  lastReply=undefined
  input.value=drafts.get(name)||''
  rememberDraft()
  verified=false
  lastCheck=Date.now()
  selectSession(name)
  version=''
  following=false
  history.replaceChildren()
  latest.hidden=true
  paint(turns.get(name))
  controls()
  const channel=link,scope=principal
  void load().then(loaded=>{
    if(!intent||!loaded||link!==channel||principal!==scope||session!==name||!verified||guest||dialog.open)return
    if(intent.kind==='change'&&intent.revision){
      // A list is only a navigation hint. Open an intact preview exclusively
      // from the fresh history and never submit anything from the list.
      const item=currentChange()
      if(changeView?.ready&&item?.revision===intent.revision&&item.state===intent.state)openChange(changeView)
      else if(item?.revision!==intent.revision){
        commandNotes.set(name,t('这项请求已变化，请查看最新会话。','The request changed. Check the latest chat.'))
        controls()
      }
    }
  }).catch(()=>{})
  void refresh()
}

el('retry').onclick=()=>{
  localStorage.setItem(activeTab,tab)
  if(retiredKey&&retiredKey===localStorage.getItem(phoneStorage))localStorage.removeItem(phoneStorage)
  retiredKey=undefined
  signInNeeded=false
  void connect()
}
window.addEventListener('storage',event=>{
  if(event.key===activeTab&&!ownsTab()){pauseTab();return}
  if(link?.paired&&(!event.key||event.key===phoneStorage||event.key===storageKey))requireAccess('ended')
})
select.onchange=e=>openSession(e.target.value)
// The native picker remains the source of truth for the title, the rail
// and the narrow-screen drawer, including the interval before the first list.
const rail=el('rail'),toggle=el('toggle'),scrim=document.querySelector('.scrim')
const narrow=matchMedia('(max-width:760px)'),surface=document.querySelector('.surface')
const feed=el('feed'),welcome=el('welcome'),latest=el('latest')
const newChat=el('new-chat'),search=el('search'),threadList=el('threads')
let sidebarCollapsed=false,railKey=''
function label(target,text){
  target.setAttribute('aria-label',text)
  target.title=text
}
function icon(name){
  const svg=document.createElementNS('http://www.w3.org/2000/svg','svg')
  const use=document.createElementNS(svg.namespaceURI,'use')
  svg.setAttribute('class','icon '+name)
  svg.setAttribute('aria-hidden','true')
  use.setAttribute('href','#'+name)
  svg.append(use)
  return svg
}
const logo=()=>rail.querySelector('.logo').cloneNode(true)
label(rail,t('会话列表','Chat list'))
label(el('dismiss'),t('关闭侧栏','Close sidebar'))
label(el('quick-new'),t('新建会话','New chat'))
label(el('choose-new'),t('按名称或项目打开','Open by ID or project'))
label(el('cancel-new'),t('关闭','Close'))
label(latest,t('回到最新消息','Jump to latest'))
label(el('submit'),t('发送','Send'))
label(select,t('切换会话','Switch chat'))
el('progress').prepend(logo())
el('support-heading').prepend(logo())

// Owner progress is deliberately a vocabulary of safe actions. Do not render
// arbitrary provider strings, arguments, file paths, or private memory here.
const stepNames=new Map([
  ['read',t('读取文件','Read files')],['write',t('写入文件','Write files')],
  ['search',t('搜索','Search')],['execute',t('执行命令','Run command')],
  ['test',t('验证','Verify')],['review',t('复核','Review')],
  ['expert',t('专家协作','Consult expert')],['knowledge',t('知识库检索','Search knowledge base')],
  ['report',t('交付结果','Deliver results')],['deploy',t('发布','Deploy')],
  ['tool',t('工具调用','Tool call')],['task',t('待办事项','Task')]
])
const waitingNames=new Map([
  ['approval',t('等待审批','Awaiting approval')],['owner',t('等待你确认','Waiting for you')],
  ['expert',t('等待专家回复','Waiting for expert')],['tool',t('等待工具结果','Waiting for tool')],
  ['external',t('等待外部结果','Waiting for external result')]
])
const workPanel=node('details')
workPanel.id='work-summary'
workPanel.hidden=true
el('progress').before(workPanel)
const budgetPanel=node('details')
budgetPanel.id='budget-summary'
budgetPanel.hidden=true
workPanel.before(budgetPanel)
const reviewPanel=node('div')
reviewPanel.id='project-review'
reviewPanel.hidden=true
budgetPanel.before(reviewPanel)
const reviewLabel=node('span')
reviewLabel.setAttribute('role','status')
const reviewButton=button('',actReview,'')
reviewPanel.append(reviewLabel,reviewButton)
let reviewPending,reviewFailed
function renderReview(){
  const item=verified&&ownerView()?.review
  const state=item?.state
  const text=new Map([
    ['accepted',t('等待 Codex','Waiting for Codex')],
    ['external',t('Codex 正在检查文件','Codex is checking the file')],
    ['verifying',t('工作区专家正在复核','Workspace expert is verifying')],
    ['publishing',t('正在发回本会话','Returning result to chat')],
    ['stopping',t('正在停止','Stopping')],
    ['done',t('复核结果已发回本会话','Verified result delivered to this chat')],
    ['aborted',t('审查已停止','Review stopped')],
    ['failed',t('审查未完成，请核对执行器和授权','Review failed. Check the engine and access.')],
    ['unknown',t('结果待核实，请先检查会话。未自动重试。','Outcome unknown. Check this chat before retrying.')]
  ]).get(state)
  reviewPanel.hidden=!text||!validRequest(item.token)||item.acknowledged===true
  if(reviewPanel.hidden)return
  const stop=['accepted','external','verifying'].includes(state)
  const failed=reviewFailed===item.token+state
  reviewLabel.textContent=t('只读审查 · ','Read-only review · ')+text+
    (failed?t('。请刷新核对操作结果。',' · Refresh to check the action.'):'')
  reviewButton.hidden=['publishing','stopping'].includes(state)
  reviewButton.disabled=!link||mutating||!!reviewPending
  reviewButton.textContent=stop?t('停止审查','Stop review'):state==='done'?t('确认收到','Acknowledge'):t('知道了','Dismiss')
  reviewButton.dataset.token=item.token
  reviewButton.dataset.mode=stop?'stop-review':'ack-review'
}
async function actReview(){
  const item=ownerView()?.review
  const {token,mode}=reviewButton.dataset
  if(!verified||reviewPending||!item||item.token!==token||reviewPanel.hidden||reviewButton.hidden)return
  const name=session,channel=link
  reviewPending=token
  reviewFailed=undefined
  renderReview()
  try{
    const r=await rpc('conversation',{action:'control',mode,session:name,runToken:token,requestId:crypto.randomUUID()})
    if(!['accepted','done'].includes(r?.state))throw Error('Unconfirmed')
  }catch{reviewFailed=token+item.state}
  finally{
    reviewPending=undefined
    if(session===name&&link===channel){
      // A read started before the decision cannot restore its old badge.
      historyRead++
      version=''
      lastCheck=0
      await watch()
    }
    renderReview()
  }
}
// No chat draft or replay queue owns a file approval. A decision belongs to the
// exact proposal that was opened on this connection and in this conversation.
const changeStates=new Map([
  ['outbound',t('请确认发送给 Codex 的需求与源码','Review the request and source before sending to Codex.')],
  ['accepted',t('已受理，等待 Codex','Waiting for Codex')],
  ['external',t('Codex 正在生成差异，尚未写入','Codex is preparing a diff. Nothing written yet.')],
  ['pending',t('待你确认，尚未写入','Awaiting approval. Nothing written yet.')],
  ['applying',t('正在写入已确认的修改','Applying the approved change')],
  ['verifying',t('已写入，工作区专家正在验收','Applied. Workspace expert is reviewing.')],
  ['rolling-back',t('正在恢复原文件','Restoring the original file')],
  ['done',t('专家验收通过，修改已保留','Review passed. Changes kept.')],
  ['rejected',t('已拒绝，未写入','Rejected. No changes applied.')],
  ['aborted',t('已停止，未写入','Stopped. No changes applied.')],
  ['expired',t('确认已过期，未写入','Approval expired. No changes applied.')],
  ['failed',t('修改未完成，请核对会话','Change failed. Check this chat.')],
  ['conflict',t('原文件或授权已变化，请重新预览','File or access changed. Request a new diff.')],
  ['rolled-back',t('已回滚，原文件已恢复','Rolled back. Original content restored.')],
  ['rollback-conflict',t('回滚存在冲突，请在电脑上核对文件','Rollback conflict. Check the files on your computer.')],
  ['unknown',t('结果待核实，请先在电脑上检查文件','Outcome unknown. Check the file on your computer.')]
])
const changePanel=node('section')
changePanel.id='project-change'
changePanel.hidden=true
reviewPanel.before(changePanel)
// Display only the short codes issued for this owner snapshot. They identify
// browser storage or a local client, not hardware or a trusted approval flag.
const auditLabel=t('操作来源','Device activity')
const auditId=value=>typeof value==='string'&&/^[a-f0-9]{12}$/.test(value)
const deviceCode=stamp=>typeof stamp?.code==='string'&&/^[A-F0-9]{8}$/.test(stamp.code)&&
  ['desktop','paired','local'].includes(stamp.channel)?stamp.code:''
const validAudit=row=>auditId(row?.ref)&&changeStates.has(row.state)
function auditView(){
  if(!link||!verified||turns.get(session)?.disconnected)return
  const view=ownerView()
  if(deviceCode(view?.currentDevice)||validAudit(view?.change?.audit)||
    (Array.isArray(view?.changeAudits)&&view.changeAudits.length))return view
}
function deviceName(stamp,current){
  const code=deviceCode(stamp)
  if(!code)return t('未记录','Not recorded')
  const same=code===deviceCode(current)&&stamp.channel===current.channel
  const kind=stamp.channel==='paired'?(same?t('当前网页','This browser'):t('网页','Web')):
    stamp.channel==='desktop'?t('桌面端','Desktop'):t('本机','Local')
  return kind+' '+code
}
function auditEvents(row){
  const entries=[[t('任务发起','Requested'),row.started]]
  if(row.sent)entries.push([t('发给 Codex','Sent to Codex'),row.sent])
  if(row.choice==='approve-change')entries.push([t('确认写入','Approved'),row.decision])
  if(row.choice==='reject-change')entries.push([t('拒绝','Rejected'),row.decision])
  return entries
}
function auditRecord(row,current){
  const block=node('section','','audit-record')
  const label=node('div','','audit-ref')
  label.append(node('span',t('任务 ','Task ')+row.ref))
  if(auditId(row.revision))label.append(node('span',t('版本 ','Revision ')+row.revision))
  block.append(label)
  for(const [event,stamp] of auditEvents(row)){
    const line=node('div','','audit-event')
    line.append(node('span',event),node('strong',deviceName(stamp,current)))
    if(Number.isSafeInteger(stamp?.at)&&stamp.at>0&&stamp.at<=8640000000000000){
      const date=new Date(stamp.at)
      const time=node('time',date.toLocaleString(zh?'zh-CN':'en',{hour12:false}))
      time.dateTime=date.toISOString()
      line.append(time)
    }
    block.append(line)
  }
  return block
}
function showAudit(){
  if(!auditView()||mutating)return
  const name=session
  sheet(auditLabel,()=>{
    const list=node('div','','audit-list')
    dialog.append(list)
    let version
    menuCheck=()=>{
      const view=auditView()
      if(!view||name!==session){
        list.replaceChildren()
        dialog.close()
        return
      }
      const current=view.currentDevice
      const rows=Array.isArray(view.changeAudits)?view.changeAudits.slice(0,20).filter(validAudit):[]
      const active=view.change?.audit
      if(validAudit(active)&&!rows.some(x=>x.ref===active.ref)&&rows.length<20)rows.unshift(active)
      const next=JSON.stringify([current,rows])
      if(version===next)return
      version=next
      list.replaceChildren()
      if(deviceCode(current))list.append(node('strong',deviceName(current,current),'audit-device'))
      list.append(node('p',t('本会话最近 20 次代码修改。网页编号对应浏览器，清除站点数据后会变更。',
        'Last 20 code changes in this chat. Clearing site data changes the browser code.')))
      if(!rows.length)list.append(node('p',t('暂无代码修改记录。','No code changes yet.')))
      for(const row of rows){
        const record=auditRecord(row,current)
        record.prepend(node('strong',changeStates.get(row.state),'audit-state'))
        list.append(record)
      }
    }
  })
}
let changeView
function clearChange(){
  if(!changeView)return
  clearTimeout(changeView.timer)
  changeView.dialog?.close()
  changeView.dialog?.remove()
  changePanel.replaceChildren()
  changePanel.hidden=true
  changeView=undefined
}
function currentChange(){
  if(!link||!verified||mutating||turns.get(session)?.disconnected)return
  const item=ownerView()?.change
  if(!item||item.acknowledged||!validRequest(item.token)||!changeStates.has(item.state))return
  return item
}
function sameChange(view,item){
  return !!view&&!!item&&view.channel===link&&view.name===session&&view.principal===principal&&
    JSON.stringify(view.evidence)===JSON.stringify(ownerView()?.changeEvidence)&&
    ['token','state','revision','diff','instruction','file','expiresAt','expert'].every(key=>view.item[key]===item[key])&&
    JSON.stringify(view.item.audit)===JSON.stringify(item.audit)&&
    (view.item.files===item.files||JSON.stringify(view.item.files)===JSON.stringify(item.files))
}
// A partial preview must never expose an Apply button. Check the old and
// new line counts for each unified hunk, including insertion-only edits.
function completeDiff(diff){
  if(typeof diff!=='string'||!diff.startsWith('--- '))return false
  const lines=diff.split('\n')
  if(!lines[1]?.startsWith('+++ ')||!lines[2]?.startsWith('@@ '))return false
  if(lines.at(-1)==='')lines.pop()
  let before=0,after=0,edited=false
  for(let i=2;i<lines.length;i++){
    const line=lines[i]
    if(line.startsWith('@@ ')){
      const hunk=/^@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@/.exec(line)
      if(!hunk||before||after)return false
      before=Number(hunk[1]??1)
      after=Number(hunk[2]??1)
    }else if(line==='\\ No newline at end of file')continue
    else if(line.startsWith(' ')){before--;after--}
    else if(line.startsWith('+')){edited=true;after--}
    else if(line.startsWith('-')){edited=true;before--}
    else return false
  }
  return edited&&before===0&&after===0
}
function validPaths(files){
  return files.length>0&&files.length<=6&&files.every(s=>typeof s==='string'&&s.trim()&&s.length<=240&&
    !/[`:\x00-\x1f]/u.test(s)&&s.split(/[\\/]/).every(part=>part&&part!=='.'&&part!=='..'))&&
    new Set(files.map(s=>s.replaceAll('\\','/').toLowerCase())).size===files.length
}
function canReview(item){
  if(!validScope(item.revision))return false
  const live=Number.isSafeInteger(item.expiresAt)&&Date.now()<item.expiresAt
  // A legacy single-file change has no separate source-sharing decision.
  if(item.files===undefined)return item.state==='pending'&&typeof item.file==='string'&&!!item.file&&
    completeDiff(item.diff)&&(item.expiresAt===undefined||live)
  if(!live||item.file!==undefined||item.diff!==undefined||!Array.isArray(item.files)||
     !validPaths(item.files.map(f=>f?.file))||typeof item.instruction!=='string'||!item.instruction.trim()||
     typeof item.expert!=='string'||!item.expert.trim())return false
  const encoder=new TextEncoder()
  let total=0
  for(const part of item.files){
    if(!validScope(part.sha256)||!Number.isSafeInteger(part.bytes)||part.bytes<=0)return false
    total+=part.bytes
    if(total>32768)return false
    if(item.state==='outbound'){
      if(part.diff!==undefined||typeof part.source!=='string'||encoder.encode(part.source).length!==part.bytes)return false
    }else if(item.state!=='pending'||!completeDiff(part.diff))return false
  }
  return true
}
function verificationSummary(e){
  const words={
    'not-run':t('未运行','Not run'),passed:t('通过','Passed'),failed:t('失败','Failed'),
    fixed:t('已修复','Fixed'),regression:t('新增失败','Regression'),
    'baseline-failed':t('原版与候选均失败','Both failed'),accepted:t('通过','Accepted'),rejected:t('拒绝','Rejected'),
    'not-written':t('未写入','Not written'),written:t('已写入','Written'),'rolled-back':t('已恢复','Restored'),
    conflict:t('请核对文件','Check files'),unconfigured:t('未登记','No test configured'),
    unavailable:t('隔离环境不可用','Sandbox unavailable'),malformed:t('测试回执无效','Invalid test result')
  }
  const labels=[t('JS 语法','JS syntax')+' · '+words[e.syntax],t('项目测试','Project tests')+' · '+words[e.tests]+
    (words[e.reason]?' ('+words[e.reason]+')':''),t('专家验收','Review')+' · '+words[e.review],t('文件','Files')+' · '+words[e.write]]
  if(e.blocked)labels.push(t('必选检查未通过，不能写入','Required checks prevent applying'))
  if(e.restoreUntil)labels.push(t('本机可撤销至 ','Local undo until ')+new Date(e.restoreUntil).toLocaleString())
  return labels.join(' / ')
}
function renderChange(){
  const item=currentChange()
  if(!item){clearChange();return}
  const {state,file,expiresAt}=item
  const outbound=state==='outbound',pending=outbound||state==='pending',ready=pending&&canReview(item)
  if(sameChange(changeView,item)&&changeView.ready===ready)return
  clearChange()
  const view=changeView={name:session,channel:link,principal,item,ready,evidence:ownerView()?.changeEvidence}
  const info=node('div')
  info.setAttribute('role','status')
  const title=node('strong',t('代码修改','Code change'))
  title.prepend(icon('code'))
  if(ready&&item.files){
    const n=item.files.length
    title.append(node('small',t(n+' 个文件',n+(n===1?' file':' files'))))
  }
  const message=node('span',changeStates.get(state))
  if(pending&&!ready)message.textContent=expiresAt<=Date.now()?
    t('确认已过期，请重新请求修改','Approval expired. Request a new change.'):
    outbound?t('发送内容不完整，请重新连接','Incomplete request. Reconnect to review.'):
    t('差异不完整，请重新连接','Incomplete diff. Reconnect to review.')
  info.append(title,message)
  if(view.evidence)info.append(node('span',verificationSummary(view.evidence)))
  if(file)info.append(node('bdi',file))
  if(validAudit(item.audit)){
    const details=node('details','','change-audit')
    const current=ownerView()?.currentDevice
    const [event,stamp]=auditEvents(item.audit).at(item.audit.choice?-1:0)
    details.append(node('summary',event+' · '+deviceName(stamp,current)),auditRecord(item.audit,current))
    info.append(details)
  }
  view.message=message
  changePanel.hidden=false
  changePanel.dataset.state=state
  changePanel.append(info)
  if(ready){
    const open=button(outbound?t('查看发送内容','Review request'):t('查看差异',item.files?'Review diff':'View diff'),()=>openChange(view))
    open.setAttribute('aria-haspopup','dialog')
    changePanel.append(open)
    if(expiresAt)view.timer=setTimeout(renderChange,Math.min(2147483647,Math.max(1,expiresAt-Date.now()+1)))
  }else if(state==='accepted'||state==='external'){
    changePanel.append(button(t('停止修改','Stop change'),()=>actChange(view,'stop-change'),'subtle'))
  }else if(!pending&&!['applying','verifying','rolling-back'].includes(state)){
    changePanel.append(button(state==='done'?t('确认收到','Acknowledge'):t('知道了','Dismiss'),()=>actChange(view,'ack-change'),'subtle'))
  }
}
function changeFile(part,outbound){
  const block=node('section')
  const summary=node('header','','change-file')
  const path=node('bdi',part.file)
  path.dir='ltr'
  summary.append(icon('code'),path)
  const diff=node('pre')
  diff.dir='ltr'
  diff.tabIndex=0
  diff.setAttribute('aria-label',(outbound?t('文件原文','Source file'):t('完整文件差异','Full file diff'))+' · '+part.file)
  if(outbound){
    summary.append(node('small',part.bytes+' B'))
    diff.className='change-source'
    diff.textContent=part.source
  }else{
    let added=0,removed=0,hunk=false
    for(const line of part.diff.split('\n')){
      if(line.startsWith('@@ '))hunk=true
      const kind=line.startsWith('@@ ')?'hunk':!hunk?'header':line.startsWith('+')?'add':line.startsWith('-')?'remove':''
      if(kind==='add')added++
      if(kind==='remove')removed++
      diff.append(node('span',line,kind))
    }
    summary.append(node('span','+'+added,'add'),node('span','−'+removed,'remove'))
  }
  block.append(summary,diff)
  return block
}
function openChange(view){
  const {item}=view
  if(view!==changeView||view.busy||!sameChange(view,currentChange())||!canReview(item))return
  const outbound=item.state==='outbound'
  const files=item.files||[item]
  const sheet=view.dialog=node('dialog')
  sheet.id='change-sheet'
  sheet.setAttribute('aria-labelledby','change-title')
  const head=node('div','','sheet-head')
  const title=node('h2',outbound?t('检查发送内容','Review request'):t('查看差异','Review changes'))
  title.id='change-title'
  const close=button('×',()=>sheet.close(),'subtle close')
  close.setAttribute('aria-label',t('关闭','Close'))
  head.append(title,close)
  const body=node('div','','change-body')
  const n=files.length
  const scope=t(n+' 个文件',n+(n===1?' file':' files'))
  if(item.files){
    const info=node('div','','change-scope')
    info.append(node('strong',scope),node('span',t('验收专家 · ','Reviewer · ')+item.expert))
    body.append(info)
  }
  if(validAudit(item.audit)){
    const current=ownerView()?.currentDevice
    const record=auditRecord(item.audit,current)
    if(deviceCode(current))record.append(node('strong',deviceName(current,current),'audit-device'))
    body.append(record)
  }
  body.append(node('p',outbound?t(
    'Codex 将收到以下需求和文件原文，可能消耗模型额度。请检查敏感信息。生成差异后，仍需你确认才能写入。',
    'Codex will receive this request and the full source below. Check for sensitive information. Model charges may apply. Writing changes requires separate approval.'
  ):t(
    '确认后将写入全部变更并交给专家验收。验收失败将自动回滚整批修改。若文件又有改动，将保留外部编辑并提示核对。',
    'Apply all changes for expert review. A failed review rolls back the entire batch. Later edits are preserved and flagged for you to check.'
  )))
  if(item.instruction)body.append(node('p',item.instruction,'change-task'))
  if(view.evidence)body.append(node('p',verificationSummary(view.evidence)))
  const sections=files.map(part=>changeFile(part,outbound))
  if(n>1){
    const jump=node('select')
    jump.setAttribute('aria-label',t('跳转到文件','Jump to file'))
    jump.add(new Option(t('跳转到文件…','Jump to file…'),''))
    files.forEach(({file},i)=>jump.add(new Option((i+1)+' · '+file,String(i))))
    jump.onchange=()=>{
      const target=jump.value&&sections[Number(jump.value)]
      if(target){
        target.scrollIntoView({block:'start'})
        target.querySelector('pre').focus({preventScroll:true})
      }
      jump.value=''
    }
    body.append(jump)
  }
  body.append(...sections)
  const buttons=node('div','','sheet-buttons')
  const approve=button(outbound?t('发送给 Codex','Send to Codex'):t('确认写入并验收','Apply and verify'),
    ()=>actChange(view,outbound?'send-change':'approve-change'))
  approve.disabled=!outbound&&view.evidence?.blocked===true
  buttons.append(button(t(item.files?'拒绝':'拒绝修改','Reject'),()=>actChange(view,'reject-change'),'subtle'),approve)
  sheet.append(head,body,buttons)
  sheet.onclose=()=>{
    sheet.remove()
    if(view.dialog===sheet)view.dialog=undefined
  }
  document.body.append(sheet)
  sheet.showModal()
}
async function actChange(view,mode){
  if(view!==changeView||view.busy||!sameChange(view,currentChange()))return
  const {name,channel,item}=view
  if(mode==='approve-change'&&view.evidence?.blocked)return
  const decision=mode==='approve-change'||mode==='send-change'||mode==='reject-change'
  if(mode==='send-change'&&item.state!=='outbound'||mode==='approve-change'&&item.state!=='pending')return
  if(decision&&(!view.dialog?.open||!canReview(item))){renderChange();return}
  view.busy=true
  view.dialog?.close()
  changePanel.querySelector('button').disabled=true
  view.message.textContent=t('正在确认操作…','Confirming…')
  try{
    const result=await rpc('conversation',{action:'control',session:name,requestId:crypto.randomUUID(),
      mode,runToken:item.token,...(decision?{changeRevision:item.revision}:{})})
    if(!['accepted','done'].includes(result?.state))throw Error('Unconfirmed')
    if(view===changeView)view.message.textContent=t('已提交，等待同步','Submitted. Waiting for sync.')
  }catch{
    if(view===changeView)view.message.textContent=t('未收到确认，请刷新核对结果。','No confirmation. Refresh to check.')
  }finally{
    // An uncertain outcome is reconciled by reading history, never by
    // reissuing the command or treating a decision as a new prompt.
    if(session===name&&link===channel){
      historyRead++
      version=''
      lastCheck=0
      await watch()
    }
  }
}
let budgetKey
function renderBudget(view){
  const b=view?.budget,c=view?.compaction
  const key=b||c?JSON.stringify([session,b,c]):undefined
  if(key===budgetKey)return
  budgetKey=key
  budgetPanel.replaceChildren()
  budgetPanel.hidden=!key
  if(!key){
    budgetPanel.open=false
    return
  }
  const n=value=>value.toLocaleString('en-US')
  const pct=value=>Number(value.toFixed(1))+'%'
  const input=b?.actualInput??b?.estimatedInput
  const summary=node('summary')
  summary.append(t('上下文','Context'),node('small',input==null?'':
    t('上次输入 ','Last input ')+(b.actualInput==null?'≈':'')+n(input)+' tokens'),icon('down'))
  budgetPanel.append(summary)
  function row(label,text){
    const item=node('div','','work-line')
    item.append(node('span',label),node('span',text))
    budgetPanel.append(item)
  }
  if(b){
    const status=b.mode==='on'?t('已应用','Applied'):b.policy==='observe'?t('仅观察','Observe only'):
      b.calibrationStatus==='warming'?t('积累样本中','Collecting samples'):
      b.calibrationStatus==='unstable'?t('样本波动较大','Unstable samples'):
      b.calibrationStatus==='no_gain'?t('校准未改善估算','No improvement'):
      b.calibrationStatus==='unavailable'?t('校准不可用','Unavailable'):t('使用基础估算','Baseline estimate')
    const samples=b.samples!=null?' · '+t('有效样本 ','Valid samples ')+n(b.samples)+
      (b.minSamples&&b.samples<b.minSamples?' / '+n(b.minSamples):''):''
    row(t('校准','Calibration'),status+samples+(b.sampleAccepted===false?t(' · 此次未计入',' · Sample excluded'):''))
    if(b.p95Error!=null&&b.calibratedP95Error!=null)row(t('P95 误差','P95 error'),
      t('基础 ','Baseline ')+pct(100*b.p95Error)+t(' · 校准 ',' · Calibrated ')+pct(100*b.calibratedP95Error))
    if(b.estimatedInput!=null)row(t('预计输入','Estimate'),n(b.estimatedInput))
    if(b.actualInput!=null)row(t('实际输入','Actual'),n(b.actualInput)+(b.cacheRead?t(' · 其中缓存读取 ',' · Of which cached ')+n(b.cacheRead):''))
    if(b.limit)row(t('上下文上限','Limit'),n(b.limit)+(b.outputReserve!=null?t(' · 预留输出 ',' · Output reserve ')+n(b.outputReserve):''))
  }
  if(c){
    const labels=new Map([
      ['saved',t('已压缩','Compacted')],['no_gain',t('没有收益，保留原文','No gain, original retained')],
      ['insufficient',t('上下文较短','Short context')],['incomplete',t('等待完整轮次','Waiting for a complete turn')],
      ['deferred',t('已推迟','Deferred')],['failed',t('未完成','Incomplete')],['oversized',t('摘要过长','Summary too large')]
    ])
    if(labels.has(c.status))row(t('最近压缩','Last fold'),labels.get(c.status)+
      (c.tokensBefore!=null&&c.tokensAfter!=null?t(' · 估算 ',' · Estimated ')+n(c.tokensBefore)+' → '+n(c.tokensAfter)+' tokens':'')+
      (c.status==='saved'&&c.savedTokens?t(' · 释放约 ',' · Freed ≈')+n(c.savedTokens)+(c.savedPercent!=null?' (−'+pct(c.savedPercent)+')':''):''))
  }
}
let workKey
function renderWork(view){
  const work=view?.work
  if(!work&&workPanel.hidden)return
  const summary=node('summary')
  const lines=[]
  function line(key,text,kind){
    if(!text)return
    const row=node('div','','work-line '+kind)
    row.append(node('span',key),node('span',text))
    lines.push(row)
  }
  for(const [kind,label] of [['completed',t('已执行','Executed')],['blocked',t('受阻','Blocked')],
    ['pending',t('待处理','Pending')],['unverified',t('待核实','Unverified')]]){
    const counts=new Map()
    if(Array.isArray(work?.[kind]))for(const step of work[kind].slice(0,56)){
      if(stepNames.has(step))counts.set(step,(counts.get(step)||0)+1)
    }
    line(label,[...counts].map(([step,n])=>stepNames.get(step)+(n>1?' × '+n:'')).join(t('、',', ')),kind)
  }
  const waiting=waitingNames.get(work?.waitingFor)
  line(t('当前','Status'),waiting,'waiting')
  line(t('下一步','Next'),stepNames.get(work?.next),'next')
  if(!lines.length){
    workPanel.hidden=true
    workPanel.replaceChildren()
    workKey=undefined
    return
  }
  const active=view.phase!=='idle'
  const title=active?t('任务进度','Task progress'):t('上轮记录','Previous activity')
  const status=active?waiting:
    work.status==='cancelled'?t('已停止','Stopped'):
    work.status==='interrupted'?t('已中断','Interrupted'):
    work.status==='failed'?t('未完成','Incomplete'):null
  summary.append(icon('plan'),title,node('small',status||''),icon('down'))
  const key=JSON.stringify([session,summary.textContent,...lines.map(row=>row.textContent)])
  if(key===workKey)return
  workKey=key
  if(workPanel.hidden||workPanel.dataset.active!==String(active))workPanel.open=active
  workPanel.dataset.active=String(active)
  workPanel.hidden=false
  workPanel.replaceChildren(summary,...lines)
}

// A queue command and its predecessor have independent receipts. While a
// receipt is unresolved, a reconnect only reads it, never reissues the action.
const takeover=node('div')
takeover.id='takeover'
const controlNote=node('div')
controlNote.id='control-note'
controlNote.setAttribute('role','status')
const controlText=node('span')
const dismissNote=button('×',()=>{commandNotes.delete(session);controls()},'icon-btn')
label(dismissNote,t('关闭提示','Dismiss'))
controlNote.append(controlText,dismissNote)
el('send').before(controlNote)
const stopButton=button(t('停止','Stop'),()=>startControl('stop'),'stop')
const dropButton=button(t('撤回排队','Withdraw'),()=>startControl('drop'),'subtle')
const replaceButton=button(t('停止后发送','Stop & send'),()=>startControl('stop-send'),'subtle')
const queueButton=button(t('排队发送','Queue'),()=>startControl('queue'))
stopButton.id='stop-turn'
dropButton.id='drop-queued'
replaceButton.id='stop-send'
queueButton.id='queue-send'
takeover.append(stopButton,dropButton,replaceButton,queueButton)
el('send').append(takeover)
function ownerView(){
  if(guest||!principal||readOnly()||chat.hidden)return
  const turn=turns.get(session)
  return turn?turn.recovery:recovery
}
function commandState(){
  const view=ownerView(),ctrl=view?.control
  const items=controlsFor(session)
  const checking=items.some(item=>item.stage==='checking')
  const stopping=ctrl?.stopping===true||items.some(item=>item.mode==='stop'||
    (item.mode==='stop-send'&&item.stage==='queued'&&item.previous===ctrl?.runToken))
  const queued=ctrl?.queued===true||items.some(item=>item.stage==='queued')
  const locked=checking||!link||!verified||mutating||turns.get(session)?.disconnected
  const canStop=!locked&&!stopping&&validRequest(ctrl?.runToken)
  const canQueue=canStop&&!queued&&!items.some(item=>item.previous===ctrl.runToken)
  const canDrop=!locked&&ctrl?.queued===true&&validRequest(ctrl.queueToken)
  return {checking,queued,stopping,canStop,canQueue,canDrop,ctrl}
}
function renderTakeover(){
  renderChange()
  renderReview()
  renderWork(ownerView())
  renderBudget(verified?ownerView():undefined)
  const {checking,queued,stopping,canStop,canQueue,canDrop}=commandState()
  takeover.hidden=!canStop&&!canDrop
  stopButton.hidden=!canStop
  replaceButton.hidden=queueButton.hidden=!canQueue
  dropButton.hidden=!canDrop
  el('send').classList.toggle('with-controls',!takeover.hidden)
  el('send').querySelector('.send-actions').hidden=!takeover.hidden
  const note=commandNotes.get(session)
  const activity=checking?t('正在核对操作回执…','Checking action receipt…'):
    stopping&&queued?t('已排队，等待当前任务停止。','Queued. Waiting for the current task to stop.'):
    stopping?t('正在等待停止确认…','Waiting for stop confirmation…'):
    queued?t('一条消息已排队，当前任务结束后发送。','One message queued for after this task.'):''
  controlNote.hidden=guest||!principal||readOnly()||chat.hidden||!(note||activity)
  controlText.textContent=controlNote.hidden?'':note||activity
  dismissNote.hidden=!note
  const hint=document.querySelector('.dock .hint')
  hint.textContent=canQueue?t('Enter 排队 · Shift + Enter 换行','Enter to queue · Shift + Enter for a new line'):
    t('Enter 发送 · Shift + Enter 换行','Enter to send · Shift + Enter for a new line')
  return canQueue
}
function startControl(mode){
  const {canStop,canQueue,canDrop,ctrl}=commandState()
  const message=mode==='queue'||mode==='stop-send'
  if(message?(!canQueue||!input.value.trim()||input.value.length>input.maxLength):mode==='stop'?!canStop:!canDrop)return
  const item={session,mode,requestId:crypto.randomUUID(),stage:'checking',previous:ctrl.runToken}
  if(message)item.prompt=input.value.trim()
  commands.set(item.requestId,item)
  commandNotes.delete(session)
  rememberDraft()
  controls()
  void checkControl(item,mode==='drop'?ctrl.queueToken:ctrl.runToken)
}
async function checkControl(item,runToken){
  if(item.busy||!link||!verified||guest||!principal||item.session!==session||readOnly())return
  const {mode,requestId,prompt}=item
  const channel=link,epoch=generation
  const current=()=>epoch===generation&&commands.get(requestId)===item&&item.session===session&&link===channel
  item.busy=true
  try{
    let receipt
    try{
      receipt=await rpc('conversation',{session,requestId,...(runToken?
        {action:'control',mode,runToken,...(prompt?{prompt}:{})}:{action:'receipt'})})
    }catch(error){
      if(!current())return
      // The first write might have reached the Agent. Get a fresh grant
      // and ask for the original receipt on the replacement channel.
      if(error.status===429)return
      if(![400,409].includes(error.status)){channel.close();return}
      receipt={state:runToken?'rejected':'unknown'}
    }
    if(!current())return
    const {state,stopped}=receipt
    const accepted=state==='accepted'||state==='done'
    const firstAck=item.stage==='checking'
    if(accepted&&prompt&&input.value.trim()===prompt&&firstAck)input.value=''
    if(state==='accepted'){
      item.stage=receipt.queued?'queued':'following'
    }else{
      commands.delete(requestId)
      if(!accepted&&!stopped){
        if(prompt&&!input.value)input.value=prompt
        const uncertain=state!=='failed'&&state!=='rejected'
        commandNotes.set(session,uncertain?
          t('操作结果未知。请先核对会话，避免重复提交。','Outcome unknown. Check the chat before retrying.'):
          t('操作未完成，请核对当前任务。','Action could not be completed. Check the current task.'))
      }else if(mode==='stop')commandNotes.set(session,t('本轮已停止。','Turn stopped.'))
      else if(mode==='drop')commandNotes.set(session,t('已撤回排队消息。','Queued message withdrawn.'))
    }
    // A receipt from this tab cannot authorize another command against an
    // older snapshot. Refresh the run and queue tokens from the live peer.
    if(runToken||state!=='accepted'){
      recovery=undefined
      const turn=turns.get(session)
      if(turn)turn.recovery=undefined
      following=true
      version=''
      lastCheck=0
    }
    if(firstAck||state!=='accepted')rememberDraft()
    controls()
  }finally{item.busy=false}
}
function pollControls(){
  if(!guest&&principal&&verified&&link)for(const item of controlsFor(session))void checkControl(item)
}

function setRail(open){
  rail.hidden=guest||chat.hidden||!open
  scrim.hidden=rail.hidden||!narrow.matches
  surface.inert=!scrim.hidden
  toggle.setAttribute('aria-expanded',String(!rail.hidden))
  label(toggle,rail.hidden?t('打开侧栏','Open sidebar'):t('收起侧栏','Collapse sidebar'))
  if(!scrim.hidden)el('dismiss').focus()
}
function closeDrawer(){
  if(narrow.matches&&!rail.hidden){
    setRail(false)
    toggle.focus({preventScroll:true})
  }
}
function layout(){
  const hidden=chat.hidden
  toggle.hidden=select.parentNode.hidden=el('quick-new').hidden=hidden||guest
  document.querySelector('.bar .brand').hidden=!hidden
  el('support-heading').hidden=el('support-note').hidden=hidden||!guest
  chat.classList.toggle('support',guest)
  input.maxLength=guest?4000:defaultLimit
  el('templates').hidden=el('suggestions').hidden=guest
  el('welcome-title').textContent=guest?t('有什么可以帮你？','How can I help?'):welcomeTitle
  el('welcome-text').textContent=guest?t('告诉我你遇到的问题，在手机和电脑上都能接着聊。','Describe your issue and continue here on any of your devices.'):welcomeText
  setRail(!narrow.matches&&!sidebarCollapsed)
}
toggle.onclick=()=>{
  if(!narrow.matches)sidebarCollapsed=!rail.hidden
  setRail(rail.hidden)
}
scrim.onclick=el('dismiss').onclick=closeDrawer
narrow.addEventListener('change',layout)
document.addEventListener('keydown',e=>{
  if(dialog.open||newChat.open||chat.hidden)return
  if(e.key==='Escape')closeDrawer()
})
const folded=new Set(),searchFolded=new Set()
function validGroup(group){
  return typeof group?.key==='string'&&/^[a-f0-9]{32}$/.test(group.key)&&
    typeof group.label==='string'&&!!group.label.trim()
}
function chatItem(entry,project=false){
  const {name,text,busy,shortcut,archived,pinned}=entry
  const item=button('',()=>openSession(name),'thread'+(busy?' busy':''))
  item.title=text
  item.setAttribute('aria-current',String(name===select.value))
  const prefix=project?roster.get(name).projectGroup.label+' · ':''
  const caption=prefix&&text.startsWith(prefix)&&text.length>prefix.length?text.slice(prefix.length):text
  item.append(icon(archived?'archive':shortcut?'folder':pinned&&project?'pin':'bubble'),node('span',caption))
  if(drafts.has(name)&&!roster.has(name))item.append(node('small',t('草稿','Draft')))
  return item
}
function projectTree(key,heading,entries,query){
  const shortcut=entries.find(e=>e.shortcut)
  const all=entries.filter(e=>!e.shortcut)
  const matched=heading.toLowerCase().includes(query)
  const children=matched?all:all.filter(e=>e.text.toLowerCase().includes(query))
  if(!matched&&!children.length)return
  const tree=node('section','','project-tree')
  const head=node('div','','project-line')
  const collapsed=query?searchFolded:folded
  const list=node('ul','','project-chats')
  list.id='chats-'+key
  const disclosure=button('',()=>{
    if(collapsed.has(key))collapsed.delete(key)
    else collapsed.add(key)
    sync()
  },'project-toggle')
  disclosure.title=heading
  disclosure.setAttribute('aria-controls',list.id)
  disclosure.append(icon('down'),icon('folder'),icon('folder-open'),node('span',heading),node('small',String(children.length)))
  head.append(disclosure)
  if(shortcut&&!shortcut.archived){
    const create=button('',()=>openSession(shortcut.name),'project-add')
    label(create,t('在「'+heading+'」中新建会话','New chat in '+heading))
    create.append(icon('plus'))
    if(shortcut.name===select.value)create.setAttribute('aria-current','true')
    head.append(create)
  }
  list.setAttribute('aria-label',heading)
  for(const child of children){
    const li=node('li')
    li.append(chatItem(child,true))
    list.append(li)
  }
  if(!children.length)list.append(node('li',t('暂无会话','No chats yet'),'empty-group'))
  function sync(){
    list.hidden=collapsed.has(key)
    disclosure.setAttribute('aria-expanded',String(!list.hidden))
    head.classList.toggle('contains-current',list.hidden&&children.some(e=>e.name===select.value))
  }
  sync()
  tree.append(head,list)
  return tree
}
function drawThreads(){
  if(guest)return
  const title=select.selectedOptions[0]?.text||mainTitle
  if(el('active-name').textContent!==title)el('active-name').textContent=title
  select.title=title
  const query=search.value.trim().toLowerCase()
  const groups=[...select.querySelectorAll('optgroup')].map(group=>[group.label,group.dataset.project,
    [...group.children].map(option=>{
      const row=roster.get(option.value)
      return {name:option.value,text:option.text,shortcut:!!row?.shortcut,archived:!!row?.archived,
        pinned:!!row?.pinned,busy:!!row?.busy||!!turns.get(option.value)}
    })])
  const key=JSON.stringify([groups,select.value,query])
  if(key===railKey)return
  railKey=key
  const nodes=[]
  let hasProjects=false
  for(const [heading,project,items] of groups){
    if(project){
      const section=projectTree(project,heading,items,query)
      if(!section)continue
      if(!hasProjects)nodes.push(node('h2',t('项目','Projects')))
      hasProjects=true
      nodes.push(section)
      continue
    }
    const visible=items.filter(e=>e.text.toLowerCase().includes(query))
    if(!visible.length)continue
    nodes.push(node('h2',heading),...visible.map(e=>chatItem(e)))
  }
  if(!nodes.length&&query)nodes.push(node('h2',t('未找到会话','No chats found')))
  threadList.replaceChildren(...nodes)
}
search.oninput=()=>{searchFolded.clear();drawThreads()}
function newPersonal(name){
  if(!name)name='chat-'+id()
  newChat.close()
  openSession(name)
}
function options(){
  closeDrawer()
  el('new').reset()
  const projects=el('projects')
  projects.replaceChildren()
  for(const row of roster.values()){
    if(!row.shortcut||row.archived)continue
    const entry=button(titleOf(row),()=>{
      if(!roster.get(row.name)?.shortcut)return
      newChat.close()
      openSession(row.name)
    },'action')
    projects.append(entry)
  }
  newChat.showModal()
}
el('create').onclick=()=>newPersonal()
el('choose-new').onclick=options
el('quick-new').onclick=options
el('cancel-new').onclick=()=>newChat.close()
el('new').onsubmit=e=>{e.preventDefault();newPersonal(el('name').value.trim())}

const starters=[
  ['lamp',t('梳理思路','Brainstorm'),t('帮我梳理一下这个想法，列出关键问题和可行的方向。\n','Help me think through this idea, its key questions and possible directions.\n')],
  ['plan',t('制定计划','Plan a task'),t('帮我把下面的目标拆成可执行的步骤，标明优先级。\n','Break this goal into practical steps and prioritize them.\n')],
  ['code',t('检查代码','Review code'),t('帮我检查下面的代码，指出潜在问题并给出修改建议。\n','Review this code for potential issues and suggest fixes.\n')]
]
function insertPrompt(text){
  if(input.disabled)return
  if(dialog.open)dialog.close()
  const start=input.selectionStart
  if(input.value.length+text.length>input.maxLength)return
  input.setRangeText(text,start,start,'end')
  rememberDraft()
  sizePrompt()
  input.focus()
}
for(const [image,title,text] of starters){
  const suggest=button(title,()=>insertPrompt(text))
  suggest.prepend(icon(image))
  el('suggestions').append(suggest)
}
// The shortcut only edits the local draft. The ordinary send path records the
// owner's request, then the service issues distinct sharing and write approvals.
const codexDraft=button('Codex',prepareChange)
codexDraft.id='codex-draft'
codexDraft.prepend(icon('code'))
codexDraft.title=t('请 Codex 修改项目文件','Ask Codex to edit project files')
codexDraft.setAttribute('aria-haspopup','dialog')
codexDraft.hidden=true
el('templates').after(codexDraft)
function projectChat(){
  const row=roster.get(session)
  return !guest&&principal&&link&&verified&&!chat.hidden&&!readOnly()&&!mutating&&
    !pending(session)&&validGroup(row?.projectGroup)&&row.projectGroup.key
}
function prepareChange(){
  const project=projectChat()
  if(!project)return
  const draft=input.value,name=session,channel=link,actor=principal
  sheet(codexDraft.title,()=>{
    const help=node('p',t(
      '每行填写一个项目相对路径，最多 6 个已有文件，合计不超过 32 KiB。发送对话后，你可以先核对提供给 Codex 的源码，再确认写入差异。',
      'Enter one project-relative path per line. Choose up to 6 existing files totaling 32 KiB. After sending the chat, review what goes to Codex, then approve any edits separately.'
    ))
    const label=node('label',t('项目文件','Project files'))
    const paths=node('textarea')
    paths.id='codex-files'
    paths.rows=3
    paths.autocapitalize='off'
    paths.autocomplete='off'
    paths.spellcheck=false
    paths.placeholder='src/total.js\ntest/total.test.js'
    label.htmlFor=paths.id
    const error=node('p','','reason')
    error.setAttribute('role','status')
    const buttons=node('div','','sheet-buttons')
    const submit=button(t('填入对话','Insert into chat'),()=>{
      const text=build()
      if(!text)return
      dialog.close()
      input.value=text
      input.oninput()
      input.focus()
      const end=text.length
      input.setSelectionRange(draft?end:end-placeholder.length,end)
    })
    const placeholder=t('请填写修改要求','describe the changes')
    const build=()=>{
      if(projectChat()!==project||name!==session||link!==channel||actor!==principal||input.value!==draft){
        dialog.close()
        dialog.replaceChildren()
        menuCheck=undefined
        return
      }
      const files=paths.value.split('\n').map(s=>s.trim()).filter(Boolean)
      const pathsOk=!files.length||validPaths(files)
      const text=t('让 Codex 修改 ','Ask Codex to modify ')+files.map(path=>'`'+path+'`').join(t(' 和 ',' and '))+
        t('：',': ')+(draft||placeholder)
      error.textContent=!pathsOk?t('请检查文件数量、重复路径和相对路径格式。','Check the file count and use distinct relative paths.'):
        text.length>input.maxLength?t('草稿过长，请先缩短修改要求。','Shorten your request before inserting these paths.'):''
      error.hidden=!error.textContent
      submit.disabled=!files.length||!!error.textContent
      if(!submit.disabled)return text
    }
    buttons.append(submit)
    dialog.append(help,label,paths,error,buttons)
    paths.oninput=menuCheck=build
  })
  el('codex-files')?.focus()
}
el('templates').onclick=()=>sheet(t('快捷提示','Prompts'),()=>{
  for(const [image,title,text] of starters){
    const item=button(text.trim(),()=>insertPrompt(text),'action')
    item.prepend(icon(image))
    item.disabled=input.value.length+text.length>input.maxLength
    dialog.append(item)
  }
})
function sizePrompt(){
  input.style.height='auto'
  input.style.height=input.scrollHeight+'px'
  const over=input.value.length>input.maxLength
  el('length').textContent=over?t('消息过长，请拆分发送。','Message too long. Split it into parts.'):
    input.value.length>(guest?3500:10000)?input.value.length+' / '+input.maxLength:''
  el('submit').disabled=input.disabled||!input.value.trim()||over
  queueButton.disabled=replaceButton.disabled=el('submit').disabled
  el('templates').disabled=input.disabled
  codexDraft.hidden=!projectChat()
  for(const btn of el('suggestions').children)btn.disabled=input.disabled
}
input.oninput=()=>{rememberDraft();sizePrompt()}
input.onpaste=event=>{
  const text=event.clipboardData?.getData('text/plain')
  if(!text||input.disabled||input.value.length+text.length-(input.selectionEnd-input.selectionStart)<=input.maxLength)return
  // Native maxlength silently drops the suffix of oversized pasted messages.
  event.preventDefault()
  input.setRangeText(text,input.selectionStart,input.selectionEnd,'end')
  input.oninput()
}
input.onkeydown=e=>{
  if(e.key!=='Enter'||e.isComposing||e.keyCode===229||e.shiftKey||e.repeat)return
  if(matchMedia('(pointer:coarse)').matches&&!e.metaKey&&!e.ctrlKey)return
  e.preventDefault()
  if(!el('submit').disabled)el('send').requestSubmit()
}
const atEnd=()=>feed.scrollHeight-feed.scrollTop-feed.clientHeight<90
function jump(){
  feed.scrollTop=feed.scrollHeight
  latest.hidden=true
}
latest.onclick=jump
feed.onscroll=()=>{latest.hidden=atEnd()||!welcome.hidden}
const viewport=window.visualViewport
function resizeChat(){
  const pinned=atEnd()
  if(viewport&&viewport.scale===1){
    const client=document.querySelector('.client')
    client.style.height=viewport.height+'px'
    client.style.transform='translateY('+viewport.offsetTop+'px)'
  }
  sizePrompt()
  if(pinned)jump()
}
viewport?.addEventListener('resize',resizeChat)
viewport?.addEventListener('scroll',resizeChat)
window.addEventListener('resize',resizeChat)

// Keep every untrusted string a text node, including language names and cells.
function inlineReply(part,value){
  let pos=0
  for(const match of value.matchAll(/`([^`]+)`|\*\*([^*]+)\*\*/g)){
    part.append(value.slice(pos,match.index),match[1]?node('code',match[1]):node('strong',match[2]))
    pos=match.index+match[0].length
  }
  part.append(value.slice(pos))
}
function pipeCells(raw){
  const line=raw.trim()
  const cells=[]
  let start=0,escaped=false,pipe=false
  for(let i=0;i<line.length;i++){
    if(line[i]==='|'&&!escaped){
      if(i>0)cells.push(line.slice(start,i).trim().replaceAll('\\|','|'))
      start=i+1
      pipe=true
    }
    escaped=!escaped&&line[i]==='\\'
  }
  if(!pipe)return
  if(start<line.length)cells.push(line.slice(start).trim().replaceAll('\\|','|'))
  return cells
}
function replyTable(lines,index,budget){
  if(!lines[index].includes('|')||!lines[index+1]?.includes('-'))return
  const header=pipeCells(lines[index]),rule=pipeCells(lines[index+1])
  if(!header?.length||header.length>32||header.length!==rule?.length||
     !rule.every(cell=>/^:?-+:?$/.test(cell)))return
  const align=rule.map(cell=>cell.endsWith(':')?cell.startsWith(':')?'center':'right':'left')
  const rows=[header]
  let next=index+2
  for(;next<lines.length;next++){
    const cells=pipeCells(lines[next])
    // Preserve malformed or over-wide rows as ordinary text instead of
    // silently dropping values or allocating a huge padded grid.
    if(!cells?.length||cells.length>header.length)break
    rows.push(cells)
    if(rows.length*header.length>budget)return
  }
  const size=rows.length*header.length
  if(size>budget)return
  const wrap=node('div','','reply-table'),table=node('table'),head=node('thead'),body=node('tbody')
  wrap.tabIndex=0
  wrap.setAttribute('role','region')
  wrap.setAttribute('aria-label',t('表格，可横向滑动','Table, scroll horizontally'))
  rows.forEach((cells,i)=>{
    const tr=node('tr')
    for(let j=0;j<header.length;j++){
      const cell=node(i?'td':'th','','align-'+align[j])
      if(!i)cell.scope='col'
      inlineReply(cell,cells[j]||'')
      tr.append(cell)
    }
    ;(i?body:head).append(tr)
  })
  table.append(head,body)
  wrap.append(table)
  return {wrap,next,size}
}
function replyCode(text,lang){
  const box=node('div','','reply-code'),bar=node('div','','code-tools')
  bar.append(node('span',/^[\w.+#-]{1,32}$/.test(lang)?lang:t('代码','Code')))
  if(!guest&&navigator.clipboard?.writeText){
    const label=t('复制代码','Copy code')
    const copy=button(label,async()=>{
      if(guest)return
      try{
        await navigator.clipboard.writeText(text)
        copy.textContent=t('已复制','Copied')
      }catch{copy.textContent=t('请长按选取','Select to copy')}
      setTimeout(()=>{copy.textContent=label},2000)
    },'subtle')
    bar.append(copy)
  }
  box.append(bar,node('pre',text))
  return box
}
// Render a bounded text-only subset. Never interpret HTML, links or embedded media.
function formatReply(text){
  const body=node('div','','reply')
  const lines=text.split(/\r?\n/)
  let budget=2048
  for(let index=0;index<lines.length;index++){
    const line=lines[index]
    const fence=/^\s*(`{3,}|~{3,})\s*(.*)$/.exec(line)
    if(fence){
      const end=new RegExp('^\\s*'+fence[1][0]+'{'+fence[1].length+',}\\s*$')
      const start=index+1
      while(++index<lines.length&&!end.test(lines[index])){}
      body.append(replyCode(lines.slice(start,index).join('\n'),fence[2].trim()))
      continue
    }
    const table=budget>0&&replyTable(lines,index,budget)
    if(table){
      budget-=table.size
      index=table.next-1
      body.append(table.wrap)
      continue
    }
    const heading=/^#{1,6} +/.exec(line)
    const part=node(heading?'strong':'span')
    if(heading)part.className='reply-heading'
    const value=heading?line.slice(heading[0].length):line
    inlineReply(part,value)
    body.append(part,'\n')
  }
  if(body.lastChild?.nodeType===Node.TEXT_NODE)body.lastChild.remove()
  return body
}
function displayMessage(message,row){
  const article=node('article')
  if(message.role==='user')article.className='mine'
  const content=message.role==='assistant'&&typeof message.text==='string'&&message.text.length<=60000&&
    /\*\*|`|^#{1,6} |^[ \t]*~~~|\|/m.test(message.text)?formatReply(message.text):node('span',message.text)
  content.dir='auto'
  article.append(content)
  if(message.role==='assistant'){
    article.prepend(logo())
    const actions=node('div','','message-actions')
    if(navigator.clipboard?.writeText){
      const copy=button(t('复制','Copy'),async()=>{
        try{
          await navigator.clipboard.writeText(message.text)
          copy.textContent=t('已复制','Copied')
        }catch{copy.textContent=t('请长按选取','Select to copy')}
        setTimeout(()=>copy.replaceChildren(icon('copy'),t('复制','Copy')),2000)
      })
      copy.prepend(icon('copy'))
      actions.append(copy)
    }
    if(!guest&&row&&typeof message.branchId==='string'&&message.branchId){
      const branch=button(t('从这里创建分支','Branch from here'),()=>confirmAction('branch',row,message),'subtle branch')
      branch.prepend(icon('fork'))
      actions.append(branch)
      lastReply=message
    }
    article.append(actions)
  }
  return article
}
el('send').onsubmit=e=>{
  e.preventDefault()
  if(!queueButton.hidden)return startControl('queue')
  if(mutating||!input.value.trim()||input.value.length>input.maxLength||!link||!verified||readOnly()||pending(session))return
  commandNotes.delete(session)
  const turn=turns.begin(session,input.value.trim(),select.selectedOptions[0]?.text)
  drafts.delete(session)
  input.value=''
  rememberDraft()
  paint(turn)
  controls()
  jump()
  void refresh()
}
function resetTransport(){
  generation++
  connecting=null
  probing=false
  link?.close()
  clearTimeout(timer)
}
async function resumeTransport(){
  if(document.hidden||signInNeeded||!navigator.onLine||probing)return
  if(!ownsTab())return pauseTab()
  if(!link)return connect()
  // A sleeping mobile browser can report an open data channel after NAT
  // expiry. Invalidate pending replies, recheck access, then read receipts.
  const channel=link,epoch=++generation
  measureStart()
  historyRead++
  probing=true
  verified=false
  channel.cancelPending()
  controls()
  let deadline
  try{
    const list=await Promise.race([rpc('conversation',{action:'list'}),
      new Promise((_,reject)=>{deadline=setTimeout(()=>reject(Error('Probe timeout')),1800)})])
    if(epoch!==generation||link!==channel)return
    probing=false
    lastCheck=Date.now()
    await load(null,list)
    if(epoch===generation){void refresh();pollControls()}
  }catch{
    if(epoch===generation){resetTransport();void connect()}
  }finally{clearTimeout(deadline);if(epoch===generation)probing=false}
}
window.addEventListener('online',()=>{resetTransport();void connect()})
window.addEventListener('offline',resetTransport)
document.addEventListener('visibilitychange',()=>{if(!document.hidden)void resumeTransport()})
setInterval(()=>{if(!document.hidden){void refresh();void watch();pollControls()}},600)
setInterval(()=>{if(!document.hidden)void displayPath()},2500)
localStorage.setItem(activeTab,tab)
controls()
void connect()
