// SPDX-License-Identifier: MIT
import {publicTools} from './goal-tools.mjs'
import {recipients} from './runtime-routing.mjs'
import {randomUUID} from 'node:crypto'
import {lstatSync,opendirSync} from 'node:fs'
import {ensure,prepareFile,snapshot,workspacePath} from './work-files.mjs'

const supported=/\.(?:md|txt|csv|json)$/i
const privateName=/(?:^|[\\/_. -])(?:passwords?|tokens?|credentials?|secrets?|api[-_]?keys?|private[-_]?keys?|id_rsa|id_ed25519|auth|cookies?|node_modules)(?:[\\/_. -]|$)|[\u200b-\u200f\ufeff]/i
const privateContent=/-----BEGIN [ A-Z]*PRIVATE KEY-----|(?:api[_-]?key|access[_-]?token|client[_-]?secret|password|密码|密钥)["']?\s*[:=：]\s*["']?\S+|bearer\s+\S{8,}|(?:sk-|gh[pousr]_|oct_)[a-zA-Z0-9_-]{16,}/iu
const stale='预览后文件已变化，请重新选择并核对。'
const badPath='请选择工作区内的普通 UTF-8 文本文件，避开隐藏目录、链接和敏感文件。'
const clean=path=>{
  ensure(typeof path==='string'&&path.length<=240&&!privateName.test(path),badPath)
  return path.replaceAll('\\','/')
}

// List only the requested directory. Never follow a link or recurse into a tree.
export function browse(root,directory=''){
  const dir=clean(directory)
  const handle=opendirSync(workspacePath(root,dir,true))
  const entries=[]
  let truncated=false
  try{
    for(let count=0;;count++){
      const item=handle.readSync()
      if(!item)break
      if(count>=2000||entries.length>=150){truncated=true;break}
      if(item.isSymbolicLink()||!(item.isDirectory()||item.isFile()&&supported.test(item.name)))continue
      try{
        const path=clean(dir?dir+'/'+item.name:item.name)
        const local=workspacePath(root,path,item.isDirectory())
        if(item.isFile()){
          const stat=lstatSync(local)
          if(!stat.isFile()||stat.nlink!==1||stat.size>512*1024)continue
        }
        entries.push({path,name:item.name,directory:item.isDirectory()})
      }catch{continue}
    }
  }finally{handle.closeSync()}
  entries.sort((a,b)=>Number(b.directory)-Number(a.directory)||a.name.localeCompare(b.name,'zh-CN',{numeric:true}))
  return {dir,entries,truncated}
}

export function readMaterials(root,files){
  ensure(Array.isArray(files)&&files.length>=1&&files.length<=4,'请选择 1 至 4 份材料。')
  const seen=new Set()
  let total=0
  return files.map(f=>{
    const path=clean(f?.path)
    ensure(supported.test(path),badPath)
    let file
    try{file=snapshot(root,path,false)}catch{throw Error(badPath)}
    const lines=file.text.replace(/^\uFEFF/,'').split(/\r\n?|\n/)
    if(lines.at(-1)==='')lines.pop()
    const first=f.first??1,last=f.last??lines.length
    ensure(Number.isSafeInteger(first)&&Number.isSafeInteger(last)&&first>=1&&last>=first&&last<=lines.length,
      path+' 共 '+lines.length+' 行，请核对起止行。')
    const key=JSON.stringify([path.toLowerCase(),first,last])
    ensure(!seen.has(key),'请移除重复材料。')
    seen.add(key)
    const text=lines.slice(first-1,last).join('\n')
    ensure(text.trim(),'所选文件或行范围为空。')
    ensure(!privateContent.test(text)&&!/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u202a-\u202e\u2066-\u2069]/u.test(text),
      '材料包含疑似凭据或隐藏控制字符，请改选不含这些内容的行。')
    total+=text.length
    ensure(total<=12000,'文件材料合计最多 12000 字，请缩小行范围。')
    return {path,first,last,text,sha256:file.digest}
  })
}

export function modelMaterials(files){
  return files.map(({path,first,last,text})=>({file:path.split('/').at(-1),first,last,text}))
}

// Tickets live only in the local owner process. Freeze both the displayed
// model choices and file contents. No client-supplied text can replace a preview.
export class FileReviews{
  #entries=new Map()
  constructor(root){this.root=root}
  #release(id){
    const pending=this.#entries.get(id)
    if(pending){
      clearTimeout(pending.timer)
      this.#entries.delete(id)
    }
    return pending
  }
  preview(request,files){
    const now=Date.now(),ticket=randomUUID(),expires=now+300000
    const materials=(request.engineRoutes||request.runtime||request.routing||request.memories||request.tools||request.routes||request.continuous||request.teamwork)&&(!files||files.length===0)?[]:readMaterials(this.root,files)
    if(this.#entries.size>=16)this.#release(this.#entries.keys().next().value)
    const timer=setTimeout(()=>this.#release(ticket),300000).unref()
    this.#entries.set(ticket,{expires,timer,request:{...request,materials}})
    const models=request.engineRoutes?recipients(request):[...new Set(Object.values(request.models).filter(Boolean).map(s=>s.name+' · '+s.model))]
    return {ticket,expires,models,engineRoutes:structuredClone(request.engineRoutes),offline:request.offline,runtime:request.runtime,roles:request.routing&&structuredClone(request.routing),continuous:request.continuous,teamwork:request.teamwork,
      routes:request.routes?.map(({channel,name,quiet,zone})=>({channel,name,quiet,zone})),memories:request.memories?.map(m=>m.note),tools:publicTools(request.tools),limit:request.limit,input:request.input,
      ...structuredClone({required:request.required,sum:request.sum,rates:request.rates,revision:request.revision,materials,reference:request.reference?.steps})}
  }
  take(ticket){
    const pending=this.#release(ticket)
    ensure(pending&&pending.expires>Date.now(),'预览已过期或已提交，请重新核对。')
    const {request}=pending
    let current
    try{current=request.materials.length?readMaterials(this.root,request.materials):[]}catch{throw Error(stale)}
    ensure(current.every((m,i)=>m.sha256===request.materials[i].sha256),stale)
    return {...request,materials:current}
  }
}

export async function saveAnswer(root,run,options){
  ensure(run.kind==='goal'&&run.state==='completed'&&run.answer,'仅可创建已通过复核的目标成果。')
  const path=clean(options.path)
  ensure(/\.(txt|md)$/i.test(path),'仅支持新建 .txt 或 .md 文件。')
  ensure(options.confirm===true,'请确认新文件名和成果后再保存。')
  const operation=prepareFile(root,'work_create',{path,content:run.answer})
  return operation.run(new AbortController().signal)
}
