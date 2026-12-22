// SPDX-License-Identifier: MIT
import { createHash,randomBytes,createCipheriv,createDecipheriv } from 'node:crypto'
import { gunzipSync } from 'node:zlib'
import { join } from 'node:path'
import { lstatSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { spawnSync } from 'node:child_process'
import { bundled,payload } from './plugin-index.mjs'

const origin='https://raw.githubusercontent.com/opencots/opencot-plugins/main/'
export const official=new Map(bundled.map(row=>[row.id,row]))
const embedded=JSON.parse(gunzipSync(Buffer.from(payload,'base64')))
export const digest=data=>createHash('sha256').update(data).digest('hex')
const sha=/^[a-f0-9]{64}$/
const newer=(a,b)=>a.localeCompare(b,'en',{numeric:true})>0
const requireValue=(ok,msg)=>{if(!ok)throw Error(msg)}

async function download(path){
  const response=await fetch(origin+path,{redirect:'error',signal:AbortSignal.timeout(16000)})
  requireValue(response.ok,'GitHub 下载失败，请稍后重试。')
  const list=[]
  let n=0
  for await(const chunk of response.body){
    if((n+=chunk.length)>262144)throw Error('插件文件过大。')
    list.push(chunk)
  }
  return Buffer.concat(list).toString()
}
export function validate(row){
  const base=official.get(row?.id)
  requireValue(base&&row.kind===base.kind&&row.protocol===base.protocol&&row.license==='MIT'&&
    row.name===base.name&&JSON.stringify(row.permissions)===JSON.stringify(base.permissions)&&
    /^[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}$/.test(row.version)&&sha.test(row.sha256)&&sha.test(row.worker)&&
    Number.isSafeInteger(row.size)&&row.size>0&&row.size<=262144,'插件与当前宿主不兼容。')
  return {...base,version:row.version,sha256:row.sha256,worker:row.worker,size:row.size}
}

export async function discover(){
  const data=JSON.parse(await download('registry.json'))
  if(data.schemaVersion!==1||!Array.isArray(data.adapters))throw Error('无法读取官方目录。')
  const catalog=new Map(official)
  for(const item of data.adapters){
    if(!official.has(item.id))continue
    const meta=validate(item)
    if(newer(meta.version,catalog.get(item.id).version))catalog.set(item.id,meta)
  }
  catalog.skills=data.skills??[]
  catalog.packages=data.packages??[]
  return catalog
}

function folder(path){
  mkdirSync(path,{recursive:true,mode:0o700})
  requireValue(lstatSync(path).isDirectory(),'拒绝使用链接目录。')
}
export function verify(path,hash){
  const s=lstatSync(path)
  requireValue(s.isFile()&&s.nlink===1&&s.size<=262144&&digest(readFileSync(path))===hash,'插件校验失败。')
}

export function location(home,meta) {
  validate(meta)
  const root=join(home,'plugins')
  const dir=join(root,digest(meta.id+meta.sha256+meta.worker))
  folder(root)
  folder(dir)
  return dir
}

export async function stage(home,meta){
  const dir=location(home,meta)
  const local=official.get(meta.id).version===meta.version
  for(const [file,name,hash] of [['worker','worker',meta.worker],['plugin',meta.id,meta.sha256]]){
    const path=join(dir,file+'.mjs')
    // An earlier release may no longer be available under main. Recheck the pinned cached bytes.
    if(lstatSync(path,{throwIfNoEntry:false})){verify(path,hash);continue}
    const data=local?embedded[name]:await download('plugins/'+name+'.mjs')
    requireValue(digest(data)===hash&&(file!=='plugin'||Buffer.byteLength(data)===meta.size),'插件内容与官方索引不匹配。')
    try{writeFileSync(path,data,{flag:'wx',mode:0o600})}catch(e){if(e.code!=='EEXIST')throw e}
    verify(path,hash)
  }
  return dir
}

// Protect a random local data key with the account's DPAPI. The encryption
// key, channel credentials and receipts are never included in portable backups.
function protect(text,decrypt){
  if(process.platform!=='win32')return text
  const exe=join(process.env.SystemRoot,'System32','WindowsPowerShell','v1.0','powershell.exe')
  const script="$ErrorActionPreference='Stop'; Add-Type -AssemblyName System.Security; "+
    '$b=[Convert]::FromBase64String([Console]::In.ReadToEnd());'+
    '[Console]::Write([Convert]::ToBase64String([Security.Cryptography.ProtectedData]::'+
    (decrypt?'Unprotect':'Protect')+'($b,$null,[Security.Cryptography.DataProtectionScope]::CurrentUser)))'
  const r=spawnSync(exe,['-NoProfile','-NonInteractive','-Command',script],{input:text,encoding:'utf8',windowsHide:true,timeout:10000})
  if(r.status!==0||!r.stdout.trim())throw Error('当前账户无法保护或解锁渠道密钥。')
  return r.stdout.trim()
}
export function vault(home) {
  const file=join(home,'channel.key')
  let key
  function secret(){
    if(key)return key
    try{
      const s=lstatSync(file)
      if(!s.isFile()||s.nlink!==1||(process.platform!=='win32'&&(s.mode&0o077)))throw Error('请保护渠道密钥文件。')
      key=Buffer.from(protect(readFileSync(file,'utf8'),true),'base64')
    }catch(e){
      if(e.code!=='ENOENT')throw e
      const value=randomBytes(32)
      writeFileSync(file,protect(value.toString('base64'),false),{flag:'wx',mode:0o600})
      key=value
    }
    return key
  }
  return {
    seal(data,scope){
      const iv=randomBytes(12),cipher=createCipheriv('aes-256-gcm',secret(),iv)
      cipher.setAAD(Buffer.from(scope))
      return Buffer.concat([iv,cipher.update(JSON.stringify(data)),cipher.final(),cipher.getAuthTag()]).toString('base64')
    },
    open(text,scope){
      const b=Buffer.from(text,'base64'),cipher=createDecipheriv('aes-256-gcm',secret(),b.subarray(0,12))
      cipher.setAAD(Buffer.from(scope))
      cipher.setAuthTag(b.subarray(-16))
      return JSON.parse(Buffer.concat([cipher.update(b.subarray(12,-16)),cipher.final()]))
    }
  }
}
