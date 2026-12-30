// SPDX-License-Identifier: MIT
// One read model for the desktop and the owner-only local console. Never
// return database rows, profile paths, chat text or authentication material.
import {spawn} from 'node:child_process'
import {dirname,join,resolve,relative} from 'node:path'
import {fileURLToPath} from 'node:url'
import {existsSync} from 'node:fs'
import {request,status} from './ipc.mjs'
import {instanceCommand,instanceLabel,instanceRoot,localInstances} from './instances.mjs'
import {activeDeviceCount} from './web-access.mjs'
import {manageAssistant} from './assistant.mjs'
import {expertModelMatches} from './project-experts.mjs'

const pages=['agents','workbench','conversation','models','library','memory','security','maintenance','settings','experts']
export const centerPage=page=>pages.includes(page)
const check=ok=>{if(!ok)throw Error('请选择有效的本机智能体和操作。')}
const version=s=>typeof s==='string'&&/^\d{1,8}\.\d{1,8}\.\d{1,8}$/.test(s)?s:undefined
const count=n=>Number.isSafeInteger(n)&&n>=0?n:0
const id=s=>typeof s==='string'&&/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i.test(s)?s:undefined
const label=s=>typeof s==='string'?s.slice(0,256):undefined
const code=s=>typeof s==='string'&&/^[a-z2-7]{25}[aeimquy4]$/.test(s)?s:undefined

function base(s,detail){
  const r=s.publicRemote??{}
  const state=label(r.state)??'unavailable',direct=count(r.direct),relay=count(r.relay)
  const view={state:label(s.state),service:!!s.service,active:count(s.active)+count(s.scheduler?.active),
    model:label(s.model),current:version(s.version),remoteState:state,direct,relay}
  if(detail){
    view.capabilities=s.capabilities
    const phone=typeof r.url==='string'&&/^https:\/\/agent\.dev\.opencot\.ai\/([a-z2-7]{25}[aeimquy4])\/?$/.exec(r.url)
    view.pid=count(s.pid)
    view.remote={state,direct,relay,enabled:r.enabled===true,code:code(r.code),
      url:phone?'https://agent.dev.opencot.ai/'+phone[1]:undefined}
  }
  return view
}

// Read only registered project and COT catalogs. A bundled expert is scoped
// to its original session and never registered as a workspace expert here.
function expertsFor(tasks,core,project){
  const experts=tasks.workbench?.experts
  if(!experts||!core.assistant)return []
  const rows=tasks.db.prepare('SELECT project,registration,fingerprint,NULL cotSession FROM project_experts WHERE profile=? AND (? IS NULL OR project=?) '+
    'UNION ALL SELECT project,registration,fingerprint,session FROM cot_bindings_v1 WHERE profile=? AND owner=? AND (? IS NULL OR project=?) LIMIT 256')
    .all(tasks.profile,project,project,tasks.profile,core.assistant.agentUid,project,project)
  const result=new Map()
  for(const directory of rows){
    if(directory.cotSession&&tasks.workbench.ownership?.historyOnly(directory.cotSession))continue
    for(const e of experts.list(directory)){
      if(!id(e.agentUid)||result.has(e.agentUid))continue
      const source=experts.runtime.source(e,core.config,expertModelMatches)
      result.set(e.agentUid,{uid:e.agentUid,name:label(e.name),model:label(source?.model||e.modelId),
        enabled:!!source,automatic:e.auto===true})
      if(result.size>=256)return [...result.values()]
    }
  }
  return [...result.values()]
}

export async function centerView({home,core,tasks,chatModels,ops,status:s},action,projectId){
  const detail=action==='detail'
  check(projectId===undefined||id(projectId))
  const view=base(s,detail)
  const runtime=ops?.summary()
  view.agentUid=id(core.assistant?.agentUid)
  view.health=runtime?.health?.status
  view.policy=runtime?.policy
  if(!detail)return view
  view.runtime={current:view.current,launcher:version(runtime?.launcher),policy:view.policy,
    health:view.health,previous:version(runtime?.previous),repository:runtime?.repository}
  view.auth=s.auth!=='account'?'local':chatModels.loginNeeded?'login-required':chatModels.accountOffline?'offline':'account'
  view.modelCount=chatModels.view('agent-main').choices.length
  // Missing optional modules must not take the entire management UI offline.
  if(core.assistant)try{view.displayName=(await manageAssistant(core)).name}catch{}
  if(tasks.library){
    const scope=tasks.library.scope
    view.memory={items:tasks.db.prepare("SELECT count(*) n FROM facts WHERE scope=? AND state IN ('private','shared')").get(scope).n,
      pages:tasks.db.prepare('SELECT count(*) n FROM library_docs WHERE scope=?').get(scope).n,
      review:!!tasks.conversationMemory?.review?.settings()?.enabled}
  }
  try{view.devices=activeDeviceCount(home)}catch{}
  try{view.experts=expertsFor(tasks,core,projectId??null)}catch{}
  return view
}

async function read(item,detail){
  if(!item.configured)return {state:'setup'}
  try{
    return await request(item.home,'agent-center',{action:detail?'detail':'summary'})
  }catch{
    // Keep older or pinned daemons visible without starting or migrating them.
    try{
      const s=await status(item.home)
      check(!relative(item.home,s.home))
      return base(s,detail)
    }catch{return {state:'unknown'}}
  }
}

function launch(root,args){
  const app=dirname(dirname(fileURLToPath(import.meta.url)))
  const exe=join(app,'OpenCoT Agent.exe')
  if(process.platform!=='win32'||!existsSync(exe))throw Error('请使用已安装的 Windows 版打开本机管理器。')
  const env={...process.env,OPENCOT_AGENT_HOME:root}
  for(const key of Object.keys(env)){
    if(/^(NODE_OPTIONS|NODE_PATH|ELECTRON_RUN_AS_NODE|OPENCOT_AGENT_(API_KEY|TELEGRAM_TOKEN|FALLBACK_API_KEY|BINARY))$/i.test(key))delete env[key]
  }
  return new Promise((done,fail)=>{
    const child=spawn(exe,args,{cwd:app,env,stdio:'ignore',detached:true})
    child.once('error',()=>fail(Error('未能启动本机控制台。')))
    child.once('spawn',()=>{child.unref();done()})
  })
}

export async function localCenter(home,body){
  const {action,profile,page}=body
  const root=instanceLabel(home)==='默认'?resolve(home):instanceRoot(home)
  const rows=localInstances(root).filter(r=>!r.primary||r.configured||!relative(r.home,home))
  const key=item=>item.primary?'default':item.id
  const selected=item=>!relative(item.home,home)
  check(rows.some(selected))
  if(action==='list'){
    const profiles=[]
    for(let i=0;i<rows.length;i+=6){
      profiles.push(...await Promise.all(rows.slice(i,i+6).map(async item=>({
        ...await read(item,false),profile:key(item),name:item.name,label:item.name,selected:selected(item)
      }))))
    }
    return {profiles}
  }
  if(action==='manager'){
    await launch(root,['--manager'])
    return {ok:true}
  }
  const item=rows.find(r=>key(r)===profile)
  check(item)
  if(action==='detail')return {...await read(item,true),profile,label:item.name,selected:selected(item)}
  if(action==='console'){
    check(centerPage(page??'agents'))
    await launch(root,['--page-'+(page??'agents'),'--instance',item.name])
  }else{
    check(action==='start'||action==='stop')
    const current=await read(item,false)
    if(action==='stop'&&(current.state!=='ready'||current.active||current.direct||current.relay))
      throw Error('智能体正在工作或有手机连接，请稍后再试。')
    if(action==='start'&&current.state!=='stopped')throw Error('请先配置账号或检查运行状态。')
    await instanceCommand(root,[action,item.name],true)
  }
  return {ok:true}
}
