// SPDX-License-Identifier: MIT
import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { createInterface } from 'node:readline'
import { join } from 'node:path'
import { binary, checkKey, sourceKind } from './profile.mjs'

const id = value => typeof value === 'string' && /^[A-Za-z0-9_-]{1,128}$/.test(value)
const clean = value => typeof value==='string'?value.replace(/[\x00-\x1f\x7f]/g,'').slice(0,128):''
const unavailable = () => new Error('OpenCoT ID 或钱包暂不可用，请检查连接、授权、凭据和 Windows 用户身份。')
export function loginAddress(raw) {
  const url=URL.parse(raw)
  if (!url || !['https://dev.opencot.ai','https://opencot.ai'].includes(url.origin) ||
      url.pathname!=='/agent/authorize' || url.username || url.password || url.search) throw unavailable()
  const p=new URLSearchParams(url.hash.slice(1))
  const callback=URL.parse(p.get('redirect_uri'))
  if (p.size!==9 || new Set(p.keys()).size!==9 || p.get('client_id')!=='opencot-agent' ||
      p.get('response_type')!=='code' || p.get('code_challenge_method')!=='S256' ||
      p.get('scope')!=='openid profile offline_access' || p.get('prompt')!=='consent' ||
      !['nonce','state','code_challenge'].every(k=>/^[a-zA-Z0-9_-]{43}$/.test(p.get(k)||'')) ||
      !callback || Number(callback.port)<1024 ||
      p.get('redirect_uri')!=='http://127.0.0.1:'+callback.port+'/callback') throw unavailable()
  return url.href
}

function accountView(data) {
  if (data.cancelled===true) return {signedIn:false,cancelled:true}
  if (data.signedIn===false) return {signedIn:false,expired:!!data.expired,pending:!!data.pending}
  if (!data.signedIn || !id(data.accountId)) throw unavailable()
  return {signedIn:true,provider:data.provider==='casdoor'?'casdoor':'legacy',offline:data.offline===true,accountId:data.accountId,displayName:clean(data.displayName),canBind:!!data.canBind,
    current:id(data.current)?data.current:null,devices:(data.devices||[]).filter(d=>id(d.deviceId)).map(d=>({
      id:d.deviceId,name:clean(d.deviceName),status:clean(d.status),
    })),models:data.accountModels,inputs:data.accountInputs,balance:data.accountBalance}
}

// The native process owns the loopback receiver, PKCE, token validation,
// credential encryption, rotation and fixed-origin wallet requests.
function invoke(home, service, args, input, onURL, signal, options={}) {
  const env={OPENCOT_CLOUD_LOGIN:service?'agent-service':'agent',OPENCOT_RUNTIME_DB:join(home,'runtime.sqlite'),OPENCOT_HOME:home}
  if (options.desktop!==undefined) {
    const pin=options.desktop
    const status=args.length===1&&args[0]==='status'
    const balance=args[0]==='wallet'&&args[1]==='account'&&args[2]===pin
    if (service||process.platform!=='win32'||onURL||input!=null||
        !(status&&(pin==='@discover'||id(pin))||balance&&id(pin))) throw unavailable()
    env.OPENCOT_AGENT_DESKTOP_ACCOUNT=pin
  }
  if (onURL) {
    if (options.site) env.OPENCOT_AGENT_LOGIN_SITE=options.site
    if (options.port) env.OPENCOT_AGENT_RETURN_PORT=String(options.port)
  }
  for (const k of ['PATH','SystemRoot','USERPROFILE','APPDATA','LOCALAPPDATA','TEMP','TMP','ProgramData']) {
    if (process.env[k]) env[k]=process.env[k]
  }
  return new Promise((resolve,reject)=>{
    const child=spawn(binary,['--cloud',...args],{cwd:home,env,windowsHide:true,stdio:['pipe','pipe','ignore'],
      signal,timeout:onURL?390000:60000})
    let result, sent=false
    child.on('error',()=>reject(unavailable()))
    child.stdin.on('error',()=>{})
    child.stdin.end(input || '')
    const lines=createInterface({input:child.stdout})
    lines.on('line',line=>{
      try {
        if (line.length>256*1024 || result) throw unavailable()
        const value=JSON.parse(line)
        if (value.loginUrl && onURL && !sent) {
          sent=true
          onURL(loginAddress(value.loginUrl))
        } else result=value
      } catch { child.kill();reject(unavailable()) }
    })
    child.once('close',code=>{
      if (code!==0 || !result || result.error || (onURL && !sent) ||
          options.desktop!==undefined&&args[0]==='wallet'&&result.desktop!==true) return reject(unavailable())
      resolve(result)
    })
  })
}

export function wallet(home,source,{before,service=false,key}={}) {
  const kind=source.auth==='account'?'account':sourceKind(source)
  if (source.desktop && (service||!id(source.accountId)||kind!=='account')) throw unavailable()
  if (kind==='byok') throw new Error('BYOK 由所选服务商计费，请在服务商处查看余额。')
  if (before!=null && (typeof before!=='string'||!/^[\w.:-]{1,160}$/.test(before))) throw new Error('无效的账单游标。')
  const stored=source.auth==='stored' && !service
  const slot=kind==='account'?source.accountId:stored?source.providerId:'-'
  if (slot==='-') checkKey(source,key)
  return invoke(home,service,['wallet',kind,slot,...(before?[before]:[])],slot==='-'?key:undefined,
    undefined,undefined,source.desktop?{desktop:source.accountId}:{})
}

export class Identity {
  constructor(home, service=false, runner=invoke) {
    this.home=home
    this.service=service
    this.run=runner
  }
  close() {
    this.flow?.controller.abort()
    this.flow=null
  }
  // Desktop access is an explicit inference source, never the agent's
  // login, owning device, or a way to manage a desktop session.
  async desktop(pin) {
    if (this.service||process.platform!=='win32'||!(id(pin)||pin==='@discover')) throw unavailable()
    const raw=await this.run(this.home,false,['status'],undefined,undefined,undefined,{desktop:pin})
    if (raw.signedIn!==false&&raw.desktop!==true) throw Error('当前内核未确认桌面 DEV 登录来源，请升级完整运行时。')
    const result=accountView(raw)
    if (!result.signedIn||pin!=='@discover'&&result.accountId!==pin) return {signedIn:false}
    const models=Array.isArray(result.models)?result.models.filter(m=>typeof m==='string'&&/^[a-zA-Z0-9_.:/-]{1,128}$/.test(m)).slice(0,256):undefined
    const inputs=Object.fromEntries((models??[]).map(m=>[m,Array.isArray(result.inputs?.[m])?
      result.inputs[m].filter(v=>['text','image','document','audio','video'].includes(v)):['text']]))
    return {signedIn:true,accountId:result.accountId,models,inputs}
  }
  async command(action,target,options={}) {
    if (action==='poll') {
      const flow=this.flow
      if (!flow || flow.id!==target) throw new Error('登录请求已失效，请重试。')
      if (!flow.done) return {waiting:true}
      this.flow=null
      if (!flow.result) throw unavailable()
      return flow.result
    }
    if (action==='cancel') {
      if (!target || this.flow?.id===target) this.close()
      return {cancelled:true}
    }
    if (!['login','logout','status','bind','revoke'].includes(action)) throw new Error('Unknown account action.')
    if (action==='revoke' && !id(target)) throw new Error('Invalid device ID.')
    if (action==='logout') this.close()
    if (this.flow && !this.flow.done && action!=='status') throw new Error('正在等待浏览器授权。')
    if (action==='login') {
      if (process.platform!=='win32') throw new Error('OpenCoT ID login requires Windows credential storage.')
      const site=options.site || process.env.OPENCOT_AGENT_LOGIN_SITE || 'https://dev.opencot.ai'
      const port=options.port
      if (!['https://dev.opencot.ai','https://opencot.ai'].includes(site) ||
          (port!=null && (!Number.isInteger(port)||port<1024||port>65535))) throw unavailable()
      const flow=this.flow={id:randomUUID(),controller:new AbortController()}
      return new Promise((resolve,reject)=>{
        const ready=url=>resolve({loginUrl:url,id:flow.id})
        this.run(this.home,this.service,['login'],null,ready,flow.controller.signal,{site,port})
          .then(data=>{flow.result=accountView(data)})
          .catch(()=>reject(unavailable()))
          .finally(()=>{flow.done=true})
      })
    }
    if (action==='bind' && this.service) throw new Error('绑定设备需要本机交互式确认。')
    const args=action==='revoke'?[action,target]:[action]
    return accountView(await this.run(this.home,this.service,args))
  }
}
