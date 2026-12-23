// SPDX-License-Identifier: MIT
import {randomUUID,randomBytes} from 'node:crypto'
import {qr} from './qr.mjs'
import {ensure} from './work-files.mjs'

const base='https://ilinkai.weixin.qq.com'
export function server(value){
  const url=new URL(value||base)
  ensure(url.protocol==='https:'&&/^[a-z0-9-]+\.weixin\.qq\.com$/.test(url.hostname)&&!url.port&&!url.username&&!url.password&&url.pathname==='/'&&!url.search&&!url.hash)
  return url.origin
}

export class Pairing{
  constructor(transport=fetch){this.fetch=transport}
  async command(plugins,action,options){
    const row=plugins.row('wechat')
    ensure(row?.meta,'请先安装微信插件。')
    const headers={'iLink-App-Id':'bot','iLink-App-ClientVersion':'65536'}
    const send=async(url,opt={})=>{
      try{
        const r=await this.fetch(url,{headers,redirect:'error',signal:AbortSignal.timeout(24000),...opt})
        if(r.ok)return await r.json()
      }catch(e){if(e.name==='TimeoutError'&&action==='poll')return {status:'wait'}}
      throw Error('微信配对请求失败，请稍后重试。')
    }
    if(action==='pair'){
      this.session=null
      const body=JSON.stringify({local_token_list:[]})
      const data=await send(base+'/ilink/bot/get_bot_qrcode?bot_type=3',{method:'POST',body,headers:{...headers,
        AuthorizationType:'ilink_bot_token','Content-Type':'application/json',
        'X-WECHAT-UIN':Buffer.from(String(randomBytes(4).readUInt32BE())).toString('base64')}})
      ensure(typeof data.qrcode==='string'&&data.qrcode&&typeof data.qrcode_img_content==='string'&&/^[\x21-\x7e]{1,1800}$/.test(data.qrcode_img_content),'微信未提供可用的本人绑定二维码。')
      const ticket=randomUUID(),matrix=qr(data.qrcode_img_content)
      const session=this.session={ticket,code:data.qrcode,host:base,expires:Date.now()+240000,binding:row.binding}
      setTimeout(()=>{if(session===this.session)this.session=null},240000).unref()
      return {ticket,matrix}
    }
    const p=this.session
    const valid=()=>ensure(p&&this.session===p&&p.ticket===options.ticket&&p.expires>Date.now()&&p.binding===plugins.row('wechat')?.binding,'配对已失效，请重新扫码。')
    valid()
    if(action==='bind'){
      ensure(p.config&&p.config.owner===options.owner)
      this.session=null
      return plugins.command('configure','wechat',p.config)
    }
    ensure(action==='poll'&&!p.busy&&!p.config)
    const q=new URLSearchParams({qrcode:p.code})
    if(options.pin){ensure(/^\d{1,12}$/.test(options.pin));q.set('verify_code',options.pin)}
    p.busy=true
    try{
      const data=await send(p.host+'/ilink/bot/get_qrcode_status?'+q)
      valid()
      if(data.status==='confirmed'){
        ensure(typeof data.bot_token==='string'&&data.bot_token&&typeof data.ilink_user_id==='string'&&data.ilink_user_id)
        p.config={owner:data.ilink_user_id,token:data.bot_token,baseurl:server(data.baseurl)}
        return {status:'confirmed',owner:data.ilink_user_id}
      }
      if(data.status==='scaned_but_redirect'&&data.redirect_host)p.host=server('https://'+data.redirect_host)
      if(data.status?.includes('need_verifycode'))return {status:'pin'}
      if(['scaned','scaned_but_redirect'].includes(data.status))return {status:'wait',scanned:true}
      if(data.status==='wait')return {status:'wait'}
      this.session=null
      return {status:'expired'}
    }finally{p.busy=false}
  }
}
