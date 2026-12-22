// SPDX-License-Identifier: MIT
import {createHash} from 'node:crypto'
import {basename} from 'node:path'
import {ensure,snapshot} from './work-files.mjs'

export const sha=b=>createHash('sha256').update(b).digest('hex')
export const signature=data=>sha(JSON.stringify(data))
export const digestPattern=/^[a-f0-9]{64}$/
const invalid='表格格式错误、列缺失或超出限制。'
const limit=512*1024
const field=(r,key)=>{
  ensure(r&&typeof r==='object'&&!Array.isArray(r)&&Object.hasOwn(r,key),invalid)
  const v=r[key]
  ensure((typeof v==='string'||Number.isSafeInteger(v))&&String(v).length<=200&&String(v).trim(),invalid)
  return String(v)
}
// Strict UTF-8 CSV. Never evaluate formulas. Support escaped quotes, CRLF,
// commas and line breaks in quoted cells. Refuse ambiguous duplicate headers.
function csv(text){
  const rows=[]
  let row=[],v='',quoted=false,end=false
  for(let i=0;i<text.length;i++){
    const c=text[i]
    if(quoted){
      if(c!=='"')v+=c
      else if(text[i+1]==='"'){v+='"';i++}
      else {quoted=false;end=true}
    }else if(c===','||c==='\n'||c==='\r'){
      ensure(row.length<128&&rows.length<=10000,invalid)
      row.push(v);v='';end=false
      if(c!==','){
        rows.push(row);row=[]
        if(c==='\r'&&text[i+1]==='\n')i++
      }
    }else{
      ensure(!end,invalid)
      if(c==='"'){ensure(!v,invalid);quoted=true}
      else v+=c
    }
  }
  ensure(!quoted,invalid)
  if(v||end||row.length)rows.push([...row,v])
  const keys=rows.shift()
  ensure(keys?.length&&keys.every(k=>k.trim())&&new Set(keys).size===keys.length,invalid)
  return rows.map(r=>{
    ensure(r.length===keys.length,invalid)
    return Object.fromEntries(keys.map((k,i)=>[k,r[i]]))
  })
}
function rows(text){
  ensure(typeof text==='string'&&Buffer.byteLength(text)<=limit&&!text.includes('\0'),invalid)
  text=text.replace(/^\uFEFF/u,'')
  const data=text.trimStart().startsWith('[')?JSON.parse(text):csv(text)
  ensure(Array.isArray(data)&&data.length&&data.length<=10000,invalid)
  return data
}
export function aggregate(texts,{column,key,equals,expected}){
  const seen=new Map()
  let total=0n,count=0,duplicates=0
  for(const text of texts)for(const r of rows(text)){
    if(equals&&field(r,equals.column)!==equals.value)continue
    const raw=field(r,column)
    ensure(/^-?\d{1,18}(?:\.\d{1,2})?$/.test(raw),invalid)
    const [whole,fraction='']=raw.replace(/^-/,'').split('.')
    const cents=BigInt(whole+fraction.padEnd(2,'0'))*(raw.startsWith('-')?-1n:1n)
    if(key){
      const id=field(r,key)
      if(seen.has(id)){
        ensure(seen.get(id)===cents,'同一编号对应不同数值，需核对来源。')
        duplicates++;continue
      }
      seen.set(id,cents)
    }
    count++;total+=cents
  }
  ensure(count>0,invalid)
  const abs=total<0n?-total:total
  const sum=(total<0n?'-':'')+String(abs/100n)+'.'+String(abs%100n).padStart(2,'0')
  ensure(expected==null||sum===expected,'原始行重算结果与指定总额不一致。')
  return {column,count,duplicates,sum}
}
export function verifyFile(root,s){
  const {text,digest}=snapshot(root,s.path,false)
  ensure(!s.sha256||s.sha256===digest,'文件摘要不符。')
  if(s.contains)ensure(text.includes(s.contains),'缺少指定内容。')
  if(s.fields){
    const r=JSON.parse(text)
    ensure(r&&typeof r==='object'&&!Array.isArray(r)&&s.fields.every(k=>Object.hasOwn(r,k)),invalid)
  }
  return {file:s.path,bytes:Buffer.byteLength(text),sha256:digest,fields:s.fields}
}
export function reportSource(root,home,node){
  const {spec:s,evidence:e}=node
  const path=s.op==='file'?s.path:e.attachment
  const local=s.op==='file'?root:home
  const {text,digest}=snapshot(local,path,false)
  ensure(digest===e.sha256,'原始文件已变化。')
  return text
}
export function browserProof(home,s,result){
  ensure(result?.verified===true&&result.status==='completed','网页缺少有效回执。')
  const proof={status:'verified',receipt:signature(result.receipts??[]),resultHash:signature(result.result??'')}
  const step=s.args.steps.find(x=>x.action==='download')
  if(step){
    const d=result.download
    const file=basename(d.file)
    ensure(/^[a-f0-9-]{36}\.bin$/.test(file))
    const attachment='attachments/'+file
    const {digest,bytes}=snapshot(home,attachment,false,true)
    ensure(d.sha256===digest&&(!step.sha256||step.sha256===digest)&&bytes.length===d.size,'下载文件摘要不符。')
    Object.assign(proof,{attachment,bytes:d.size,sha256:digest})
  }
  return proof
}
async function github(path,signal){
  const r=await fetch('https://api.github.com/repos/'+path,{redirect:'error',signal,headers:{Accept:'application/vnd.github+json'}})
  ensure(r.ok&&r.body)
  const chunks=[]
  let size=0
  for await(const chunk of r.body){
    size+=chunk.length;ensure(size<=1024*1024);chunks.push(chunk)
  }
  return JSON.parse(Buffer.concat(chunks).toString('utf8'))
}
// No credentials or arbitrary URLs. Resolve annotated tags through the commits API.
export async function releaseProof(s,signal,get=github){
  const tag=encodeURIComponent(s.tag)
  const [r,c]=await Promise.all([get(s.repo+'/releases/tags/'+tag,signal),get(s.repo+'/commits/refs%2Ftags%2F'+tag,signal)])
  ensure(r.tag_name===s.tag&&!r.draft&&c.sha===s.commit&&Array.isArray(r.assets)&&r.assets.length===s.assets.length,'发布标签、提交或附件数不一致。')
  for(const a of s.assets){
    const match=r.assets.filter(x=>x.name===a.name)
    ensure(match.length===1&&match[0].state==='uploaded'&&match[0].size>0&&match[0].digest==='sha256:'+a.sha256,'发布附件未就绪或摘要不一致。')
  }
  return {commit:c.sha,release:r.id,assets:r.assets.length,manifest:signature(s.assets)}
}
