// SPDX-License-Identifier: MIT
import {isIP} from 'node:net'
import {randomUUID,createHash} from 'node:crypto'
import {join,basename} from 'node:path'
import {lstatSync,mkdirSync,readFileSync,writeFileSync} from 'node:fs'
import {ensure,snapshot} from './work-files.mjs'

const hash=b=>createHash('sha256').update(b).digest('hex')
const safeDigest=s=>typeof s==='string'&&/^[0-9a-f]{64}$/.test(s)
const validId=s=>typeof s==='string'&&/^[A-Za-z0-9][A-Za-z0-9._-]{3,95}$/.test(s)
const fields=(v,allowed)=>v&&typeof v==='object'&&!Array.isArray(v)&&Object.keys(v).every(k=>allowed.split(' ').includes(k))
const targets='selector role name'
const actions={open:'tab value',switch:'tab',read:targets,wait:targets,click:targets+' post receipt',
  fill:targets+' value',verify:targets+' value',upload:'path value field',download:'value sha256',screenshot:''}

export function inspectFlow(args,installed,review={}){
  ensure(installed&&installed.localeCompare('1.2.0','en',{numeric:true})>=0,'请先在插件页更新浏览器到 1.2.0 或更高版本。')
  ensure(fields(args,'url steps allowPost')&&typeof args.url==='string'&&args.url.length<=2000&&
    (!('allowPost' in args)||typeof args.allowPost==='boolean')&&Array.isArray(args.steps)&&args.steps.length&&args.steps.length<=16)
  ensure(!/bearer\s|sk-[\w-]{16,}|password|authorization|api[_-]?key|access[_-]?token|[\u202a-\u202e\u2066-\u2069\u200b-\u200f\ufeff]/iu.test(JSON.stringify(args)))
  const url=new URL(args.url)
  ensure(url.protocol==='https:'&&!url.password&&!url.username&&!url.port&&!isIP(url.hostname)&&
    url.hostname.includes('.')&&!url.hostname.endsWith('.local'))
  const endpoint=value=>{
    ensure(typeof value==='string'&&value.trim()&&value.length<=2000)
    const u=new URL(value,url)
    ensure(u.protocol==='https:'&&u.origin===url.origin&&!u.username&&!u.password&&!u.hash)
    return u.href
  }
  const tabs=new Set(['main'])
  let path,destination,downloads=0
  for(const s of args.steps){
    ensure(typeof s?.action==='string'&&Object.hasOwn(actions,s.action)&&fields(s,'action '+actions[s.action]))
    const {action,selector,role,name,tab,value,receipt}=s
    if('selector' in s)ensure(typeof selector==='string'&&selector.trim()&&selector.length<=512)
    if('role' in s||'name' in s)ensure(!selector&&['button','link','textbox','checkbox','combobox','heading','status'].includes(role)&&
      typeof name==='string'&&name.trim()&&name.length<=200)
    if(['fill','click','verify'].includes(action))ensure(selector||role)
    if(['fill','verify'].includes(action))ensure(typeof value==='string'&&value.length<=2000)
    if(action==='open'){
      endpoint(value)
      ensure(typeof tab==='string'&&/^[A-Za-z][\w-]{0,23}$/.test(tab)&&!tabs.has(tab)&&tabs.size<4)
      tabs.add(tab)
    }
    if(action==='switch')ensure(tabs.has(tab))
    if(action==='download'){
      endpoint(value)
      ensure(++downloads===1&&(!('sha256' in s)||safeDigest(s.sha256)))
    }
    if('post' in s||'receipt' in s||action==='upload'){
      ensure(!destination&&args.allowPost===true)
      if(action==='upload'){
        ensure(typeof s.path==='string'&&s.path&&(!('field' in s)||typeof s.field==='string'&&/^[a-zA-Z0-9_.-]{1,80}$/.test(s.field)))
        path=s.path
        destination=endpoint(value)
      }else{
        destination=endpoint(s.post)
        ensure(fields(receipt,'selector value')&&typeof receipt.selector==='string'&&receipt.selector.trim()&&receipt.selector.length<=512&&
          (!('value' in receipt)||validId(receipt.value)))
      }
    }
  }
  ensure(!args.allowPost||destination)
  Object.assign(review,{origin:url.origin,version:installed,methods:destination?'GET + 单次 POST':'GET',
    session:'临时浏览器，仅同源，页面脚本可读取填表内容。禁止填写密码和密钥。'})
  if(destination)review.destination=destination
  return path
}

async function runFlow(plugins,worker,args,file,signal,check,sessionGrant){
  const token=randomUUID()
  const cancel=()=>{void worker.request('cancelFlow',token).catch(()=>{})}
  const uncertain={status:'uncertain',verified:false,retry:false,receipts:[],result:'操作结果待核对，请勿重复提交。'}
  signal.addEventListener('abort',cancel,{once:true})
  try{
    const response=await worker.request('flow',{...args,file,token,...(sessionGrant?{sessionGrant}:{})})
    check()
    signal.throwIfAborted()
    const {image,download,results,receipts,status,verified}=response
    if(status==='uncertain')return uncertain
    ensure(status==='completed'&&typeof verified==='boolean'&&Array.isArray(results)&&Array.isArray(receipts))
    let count=0,attachment=null
    for(const [step,s] of args.steps.entries()){
      const action=s.post?'post':s.action
      if(!['verify','post','upload','download'].includes(action))continue
      const proof=receipts[count++]
      ensure(proof?.step===step&&proof.action===action&&safeDigest(proof.sha256))
      if(action==='verify')ensure(proof.sha256===hash(s.value))
      else ensure([200,201].includes(proof.status))
      if(action==='post')ensure(validId(proof.id)&&(!s.receipt.value||proof.id===s.receipt.value))
      if(action==='download'){
        const bytes=Buffer.from(download,'base64')
        ensure(proof.status===200&&proof.bytes===bytes.length&&proof.sha256===hash(bytes)&&(!s.sha256||s.sha256===proof.sha256))
        attachment=bytes
      }
    }
    ensure(count===receipts.length&&(!verified||count>0)&&!!attachment===!!download)
    return {status,verified,receipts,result:JSON.stringify(results).slice(0,12000),
      screenshot:image?save(plugins.home,Buffer.from(image,'base64'),'.png'):null,
      download:attachment?save(plugins.home,attachment,'.bin'):null}
  }catch(e){
    if(args.allowPost===true)return uncertain
    throw e
  }finally{signal.removeEventListener('abort',cancel)}
}

function save(home,bytes,extension){
  ensure(bytes.length&&bytes.length<=3000000)
  const dir=join(home,'attachments')
  mkdirSync(dir,{recursive:true,mode:0o700})
  ensure(lstatSync(dir).isDirectory())
  const file=join(dir,randomUUID()+extension)
  writeFileSync(file,bytes,{flag:'wx',mode:0o600})
  const sha256=hash(bytes)
  ensure(hash(readFileSync(file))===sha256)
  return {file,size:bytes.length,sha256}
}

export function prepareExtension(plugins,action,args,sessionGrant){
  ensure(['channel_send','browser_flow','office'].includes(action))
  const id=action==='channel_send'?args.channel:action==='office'?'feishu':'browser'
  const worker=plugins.workers.get(id)
  const check=()=>ensure(worker?.state==='ready'&&worker===plugins.workers.get(id))
  check()
  const binding=plugins.binding(id)
  const direct=action==='channel_send'||['card','send_file','send_image'].includes(args.action)
  const dest=direct?plugins.destination(id):null
  if(direct)ensure(binding&&dest)
  if(action==='browser_flow')args=structuredClone(args)
  const review={plugin:id,parameters:args,...(direct?{recipient:'已绑定的主人私聊'}:{})}
  const receive=['ocr','speech'].includes(args.action)&&action==='office'
  const decoder=receive&&args.action==='speech'?plugins.workers.get('browser'):null
  if(receive&&args.action==='speech'){
    ensure(decoder?.state==='ready')
    review.decoder='本机浏览器音频转换，最长 60 秒'
  }
  let resource,path
  if(action==='browser_flow'){
    path=inspectFlow(args,plugins.list().find(p=>p.id==='browser')?.installed,review)
  }else if(action==='channel_send'){
    ensure(typeof args.text==='string'&&args.text.trim()&&args.text.length<=8000)
  }else{
    ensure(['doc_read','doc_create','doc_append','base_list','base_add','calendar_add','card','send_image','send_file','ocr','speech'].includes(args.action))
    if(receive){
      ensure(Number.isSafeInteger(args.seq))
      const row=plugins.db.prepare("SELECT route FROM mail WHERE binding=? AND seq=? AND attachment=1 AND json_extract(payload,'$.conversationKind')='dm'").get(binding,args.seq)
      ensure(row)
      resource=plugins.vault.open(row.route,binding)
      ensure(resource.type===(args.action==='ocr'?'image':'audio'))
    }
    if(['send_image','send_file'].includes(args.action)){
      path=args.path
      ensure(path&&(args.action!=='send_image'||/\.(?:png|jpe?g|gif|webp)$/i.test(path)))
    }
  }
  const read=()=>snapshot(plugins.tasks.config.workspace,path,false,true)
  if(path){
    const {digest,bytes}=read()
    review.file={path,bytes:bytes.length,sha256:digest}
  }
  const pin=action==='browser_flow'?JSON.stringify(args):null
  let consumed=false
  return {review,run:async signal=>{
    if(pin){
      ensure(!consumed&&pin===JSON.stringify(args))
      consumed=true
    }
    signal.throwIfAborted()
    check()
    if(direct)ensure(dest.session&&plugins.destination(id)?.session===dest.session&&plugins.binding(id)===binding)
    let file
    if(path){
      const {digest,bytes}=read()
      ensure(review.file.sha256===digest,'文件已变化，请重新读取和申请。')
      file={name:basename(path),data:bytes.toString('base64')}
    }
    if(action==='channel_send'){
      const dispatch='owner-'+randomUUID()
      ensure(plugins.push(binding,dispatch,args.text))
      return {queued:true,dispatch}
    }
    if(action==='browser_flow'){
      return runFlow(plugins,worker,args,file,signal,check,sessionGrant)
    }
    let data=receive?await worker.request('download',resource):file?.data
    check()
    signal.throwIfAborted()
    if(decoder){
      ensure(decoder===plugins.workers.get('browser'))
      data=await decoder.request('pcm',data)
      check()
      signal.throwIfAborted()
    }
    const result=await worker.request('office',{...args,data,name:file?.name,deliveryId:randomUUID(),
      conversationId:direct?JSON.parse(dest.payload).conversationId:undefined})
    ensure(result!=null)
    return {result:JSON.stringify(result).slice(0,12000)}
  }}
}
