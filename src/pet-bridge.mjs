// SPDX-License-Identifier: MIT
import {createInterface} from 'node:readline'
import {lstat,readFile,mkdir,realpath} from 'node:fs/promises'
import {join,resolve} from 'node:path'
import {directory,save} from './profile.mjs'
import {checkSession} from './workspace.mjs'
import {request} from './ipc.mjs'
import {themes} from './pet-themes.mjs'

const defaults={enabled:false,character:'weite',topmost:true,x:null,y:null,session:'main',notifications:true}
const fail=msg=>{throw new Error(msg)}
function patch(input){
  if(!input||typeof input!=='object'||Array.isArray(input))fail('请检查桌宠设置。')
  for(const [name,value] of Object.entries(input)){
    if(name==='session')checkSession(value)
    else if(name==='character'&&themes.some(t=>t.id===value))continue
    else if(['x','y'].includes(name)&&(value===null||Number.isSafeInteger(value)&&Math.abs(value)<=1000000))continue
    else if(['enabled','topmost','notifications'].includes(name)&&typeof value==='boolean')continue
    else fail('请检查桌宠设置。')
  }
  return input
}

export function settings(home){
  const path=join(home,'pet.json')
  let writing=Promise.resolve()
  async function read(){
    try{
      const stat=await lstat(path)
      if(!stat.isFile()||stat.nlink!==1||stat.size>4096)fail('桌宠配置文件无效。')
      return {...defaults,...patch(JSON.parse(await readFile(path,'utf8')))}
    }catch(e){
      if(e.code==='ENOENT')return {...defaults}
      fail('请检查本实例的 pet.json 文件。')
    }
  }
  return async data=>{
    if(data===undefined){await writing;return {...await read(),themes}}
    const clean=patch(data)
    const update=writing.then(async()=>{
      await mkdir(home,{recursive:true,mode:0o700})
      const root=await realpath(home)
      if(process.platform==='win32'?root.toLowerCase()!==resolve(home).toLowerCase():root!==resolve(home))fail('数据目录不可使用链接。')
      const next={...await read(),...clean}
      await save(path,next)
      return {...next,themes}
    })
    writing=update.catch(()=>{})
    return update
  }
}
function requestKey(id){
  if(typeof id!=='string'||!/^[a-f0-9]{32}$/i.test(id.replaceAll('-','')))fail('请求编号无效。')
  return id.replaceAll('-','').replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/,'$1-$2-$3-$4-$5')
}

export function companion(home,ask=request){
  const config=settings(home)
  const active=new Map()
  return async ({op,session,taskId,location,prompt,requestId,reviewId,decision,challenge,values,name,execute,patch:changes,quote,attachment,attachmentModel,draftId})=>{
    if(op==='get')return config()
    if(op==='set')return config(changes)
    if(op==='state'){
      if(session!==undefined)checkSession(session)
      try{return await ask(home,'pet',{session:session||'main',draftId})}
      catch(e){return {state:['ENOENT','ECONNREFUSED'].includes(e.code)?'stopped':'offline',model:'',notifications:[],approvals:[]}}
    }
    if(op==='reviews'){
      const list=await ask(home,'work',{session:'main',action:'inbox'})
      return {items:list.pending.map(r=>({id:r.id,session:r.session,title:r.title+' · '+r.session+' · '+r.id.slice(0,8)}))}
    }
    if(op==='inspect'||op==='decide'){
      checkSession(session)
      const action=op==='inspect'?'inspect':decision
      if(op==='decide'&&!['approve','deny','defer','resume','dismiss'].includes(action))fail('未知审批选择。')
      const data=await ask(home,'work',{session,id:reviewId,action,options:{via:'pet',challenge}})
      if(op==='decide')return {reply:({approve:'已允许本次操作，等待执行结果。',deny:'已拒绝。',defer:'已暂存，24 小时内可再次核对。',resume:'文件已写入并验证。',dismiss:'已放弃。'})[action]}
      if(!['pending','deferred'].includes(data.state)||data.expires<=Date.now())fail('此项审批已结束。')
      const {state,recoverable,goal,workspace,tool,details,expires}=data
      const params=JSON.stringify({任务:goal,工作区:workspace,动作:tool,参数:details},null,2)
        .replace(/[\u202a-\u202e\u2066-\u2069\u200b-\u200f\ufeff]/g,c=>'\\u'+c.charCodeAt(0).toString(16))
      return {state,challenge:data.challenge,recoverable,text:'发起会话 · '+session+'\n有效期至 '+new Date(expires).toLocaleString('zh-CN',{hour12:false})+
        (state==='deferred'?'\n仅执行此文件操作，不继续原任务。':'\n请核对下列操作，允许后将立即执行。')+'\n\n'+params}
    }
    if(op==='sessions'){
      const {sessions}=await ask(home,'conversation',{action:'list'})
      return {items:sessions.map(({name,title,unread,snippet,updated,archived,boundFolder})=>({id:name,title:(unread?'●  ':'')+(archived?'[归档] ':'')+(title||name),
        detail:[boundFolder,updated?new Date(updated).toLocaleString('zh-CN',{hour12:false}):'',snippet?.slice(0,25)].filter(Boolean).join(' · ')}))}
    }
    checkSession(session)
    if(op==='source')return ask(home,'conversation',{action:'source',session,options:{taskId,location}})
    if(op==='setup-state'||op==='setup-act'){
      return ask(home,'plugin',{session,action:op,options:{op:decision,proof:challenge,values}})
    }
    if(op==='seen')return ask(home,'conversation',{action:'seen',session,options:{rev:changes?.rev}})
    if(op==='history'||op==='models'){
      const {messages,chatModel,rev,boot,busy,hasSetup,folder,folderBound}=await ask(home,'conversation',{action:'history',session})
      if(op==='history')return {rev,boot,busy,hasSetup,folder,folderBound,messages:messages.map(({role,text,id,choices,task,unanswered,control})=>({
        role,id,kind:control,choices,taskId:task?.id,task,retry:unanswered?text:undefined,
        text:unanswered?text+'\n['+({cancelled:'已停止',interrupted:'已中断'}[unanswered]||'发送失败')+' · 未收到完整回复]':text
      }))}
      return {current:chatModel.unavailable?'':chatModel.name||'',model:chatModel.model,inputs:chatModel.inputs,items:chatModel.choices.map(({name,model,inputs,kind})=>({name,model,inputs,kind}))}
    }
    if(op==='model'){
      if(typeof name!=='string'||name&&!/^[a-z0-9_-]{1,40}$/i.test(name))fail('请重新选择模型。')
      const data=await ask(home,'chat',{session,prompt:name?'/model use '+name:'/model reset',requestId:requestId?requestKey(requestId):undefined})
      if(data.control!=='model')fail('模型未切换，请在控制台检查可用模型和授权。')
      const view=data.chatModel||(await ask(home,'conversation',{action:'history',session})).chatModel
      return {current:view?.name||'',reply:data.reply}
    }
    const key=requestKey(requestId)
    if(op==='receipt')return ask(home,'conversation',{action:'receipt',session,options:{requestId:key}})
    if(op==='progress'||op==='cancel'){
      if(active.get(key)!==session)return {status:'idle',text:''}
      const result=await ask(home,'progress',{action:op,session,requestId:key})
      return {status:result.status,text:result.text||''}
    }
    if(op!=='send'||typeof prompt!=='string'||!prompt.trim()||prompt.length>12000||prompt.includes('\0'))fail('请提供 1 到 12000 字的消息。')
    if(active.size>=6&&!active.has(key))fail('当前正在处理多个请求，请稍后再试。')
    const first=!active.has(key)
    if(first)active.set(key,session)
    try{
      const {reply}=await ask(home,'chat',{session,prompt,requestId:key,execute:execute===true,draftId:draftId??undefined,quote:quote??undefined,attachment:attachment??undefined,attachmentModel:attachmentModel??undefined})
      return {reply}
    }finally{if(first)active.delete(key)}
  }
}

export async function runPet(args=process.argv.slice(2),home=directory()){
  if(args.length===1&&['enable','disable'].includes(args[0])){
    await settings(home)({enabled:args[0]==='enable'})
    return
  }
  if(args.length)fail('无效桌宠命令。')
  const handle=companion(home)
  const lines=createInterface({input:process.stdin,crlfDelay:Infinity})
  const pending=new Set()
  const send=msg=>process.stdout.write(JSON.stringify(msg)+'\n')
  process.stdout.on('error',()=>process.exit(0))
  lines.on('line',async line=>{
    let id
    try{
      if(line.length>15*1024*1024)return
      const data=JSON.parse(line.replace(/^\uFEFF/,''))
      if(!Number.isSafeInteger(data.id)||pending.has(data.id))return
      id=data.id
      if(pending.size>=32)fail('桌宠忙，请稍后重试。')
      pending.add(id)
      send({id,ok:true,data:await handle(data)})
    }catch(e){
      if(id===undefined)return
      const msg=String(e.message||'')
      const error=/^(?:[一-鿿]|请)/u.test(msg)&&msg.length<=150&&!/https?:|[\\\/]|bearer|token|sk-/i.test(msg)?msg:
        ['ENOENT','ECONNREFUSED'].includes(e.code)?'实例未启动，请先打开本机控制台配置并启动。':
        '请求未完成，请核对实例状态、登录和会话记录。'
      send({id,ok:false,error})
    }finally{if(id!==undefined)pending.delete(id)}
  })
  // The daemon owns the submitted chat. Disconnecting never replays it.
  lines.on('close',()=>{
    if(pending.size)setTimeout(()=>process.exit(0),1500).unref()
  })
}
