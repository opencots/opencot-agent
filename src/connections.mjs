// SPDX-License-Identifier: MIT
import {randomUUID} from 'node:crypto'
import {join,basename} from 'node:path'
import {lstatSync,mkdirSync,writeFileSync} from 'node:fs'
import {ensure,snapshot} from './work-files.mjs'

function save(home,data,extension){
  const bytes=Buffer.from(data,'base64')
  ensure(bytes.length&&bytes.length<=3000000)
  const dir=join(home,'attachments')
  mkdirSync(dir,{recursive:true,mode:0o700})
  ensure(lstatSync(dir).isDirectory())
  const file=join(dir,randomUUID()+extension)
  writeFileSync(file,bytes,{flag:'wx',mode:0o600})
  return {file,size:bytes.length}
}

export function prepareExtension(plugins,action,args){
  ensure(['channel_send','browser_flow','office'].includes(action))
  const id=action==='channel_send'?args.channel:action==='office'?'feishu':'browser'
  const worker=plugins.workers.get(id)
  const check=()=>ensure(worker?.state==='ready'&&worker===plugins.workers.get(id))
  check()
  const binding=plugins.binding(id)
  const direct=action==='channel_send'||['card','send_file','send_image'].includes(args.action)
  const dest=direct?plugins.destination(id):null
  if(direct)ensure(binding&&dest)
  const review={plugin:id,parameters:args,...(direct?{recipient:'已绑定的主人私聊'}:{})}
  const receive=['ocr','speech'].includes(args.action)&&action==='office'
  const decoder=receive&&args.action==='speech'?plugins.workers.get('browser'):null
  if(receive&&args.action==='speech'){
    ensure(decoder?.state==='ready')
    review.decoder='本机浏览器音频转换，最长 60 秒'
  }
  let resource,path
  if(action==='browser_flow'){
    const url=new URL(args.url)
    ensure(url.protocol==='https:'&&!url.password&&!url.username&&Array.isArray(args.steps)&&args.steps.length&&args.steps.length<=16)
    const uploads=args.steps.filter(s=>s.action==='upload')
    ensure(uploads.length<=1&&args.steps.filter(s=>s.action==='download').length<=1)
    if(uploads.length){path=uploads[0].path;ensure(args.allowPost===true&&path)}
    review.origin=url.origin
    review.methods=args.allowPost===true?'GET + POST':'GET'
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
  return {review,run:async signal=>{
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
      const {image,download,results}=await worker.request('flow',{url:args.url,steps:args.steps,allowPost:args.allowPost===true,file})
      check()
      signal.throwIfAborted()
      return {result:JSON.stringify(results).slice(0,12000),screenshot:image?save(plugins.home,image,'.png'):null,
        download:download?save(plugins.home,download,'.bin'):null}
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
