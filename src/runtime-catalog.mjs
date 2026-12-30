// SPDX-License-Identifier: MIT
import {createHash,randomUUID,verify} from 'node:crypto'
import {join,isAbsolute,resolve} from 'node:path'
import {lstat,mkdir,readFile,readdir,rename,unlink,writeFile} from 'node:fs/promises'
import {artifactPath,compare,unpack} from './release.mjs'
import {releaseKey} from './runtime-key.mjs'
import {version} from './profile.mjs'

const limit=96*1024*1024
const hash=data=>createHash('sha256').update(data).digest('hex')
const fields=['channel','protocol','schema','minLauncher','rollbackFloor','nodeHash','hostHash']
export const signedContent=ref=>ref.format===2
  ? Buffer.from('opencot-agent/runtime-v2/win32-x64\n'+JSON.stringify([ref.version,ref.digest,...fields.map(k=>ref[k])])+'\n')
  : Buffer.from('opencot-agent/runtime-v1/win32-x64\n'+ref.version+'\n'+ref.digest+'\n')
// Compatibility epoch 1 covers the old signed 0.9.56/57 bundles. Unknown
// epochs never execute. A later epoch needs a launcher with its migration.
export function compatible(ref,current=version){
  try{
    compare(ref.version,current)
    if(ref.format===undefined)return compare(ref.version,'0.9.56')>=0 && compare(ref.version,'0.9.58')<0
    return ref.format===2 && ref.protocol===1 && ref.schema===1 &&
      compare(ref.minLauncher,version)<=0 && compare(ref.rollbackFloor,current)<=0
  }catch{return false}
}
const check=ok=>{if(!ok)throw Error('运行时包未通过验证。')}
export function verifiedRef(ref,key=releaseKey){
  check(key && ref && typeof ref.version==='string' && typeof ref.digest==='string' && typeof ref.signature==='string')
  compare(ref.version,ref.version)
  artifactPath('.',ref)
  const checked={version:ref.version,digest:ref.digest,signature:ref.signature}
  if(ref.format===2){
    check(['dev','stable'].includes(ref.channel) && Number.isSafeInteger(ref.protocol) && Number.isSafeInteger(ref.schema))
    check(typeof ref.minLauncher==='string' && typeof ref.rollbackFloor==='string' &&
      compare(ref.minLauncher,ref.version)<=0 && compare(ref.rollbackFloor,ref.version)<=0)
    check([ref.hostHash,ref.nodeHash].every(s=>typeof s==='string' && /^[a-f0-9]{64}$/.test(s)))
    checked.format=2
    for(const k of fields)checked[k]=ref[k]
  }else check(ref.format===undefined && fields.every(k=>ref[k]===undefined))
  check(verify(null,signedContent(checked),key,Buffer.from(ref.signature,'base64')))
  return checked
}

export const userCatalog=()=> {
  const base=process.env.LOCALAPPDATA
  if(!base||!isAbsolute(base))throw Error('找不到当前用户的运行目录。')
  return join(base,'OpenCoT','RuntimeReleases')
}
export const serviceCatalog=home=>join(home,'runtime-releases')
// Never take this path from a profile or from the renderer. Windows services
// must not import modules from user-writable directories, even after a check.
export function machineCatalog(root,key=releaseKey) {
  if(!key || process.platform!=='win32'||!isAbsolute(process.env.ProgramFiles||''))return
  const scope=hash(resolve(root).toLowerCase()+'\n'+String(key)).slice(0,24)
  return join(process.env.ProgramFiles,'OpenCoT Runtime',scope)
}
const stores=new Map()
export function configureStore(cache,feed){
  if(feed)stores.set(cache,feed)
  return ()=>stores.delete(cache)
}
export async function readRelease(cache,ref){
  const feed=stores.get(cache)
  if(ref.signature && feed){
    verifiedRef(ref,feed.key)
    for(const base of [feed.shared,feed.dir].filter(Boolean)){
      const b=await regular(artifactPath(base,ref)).catch(()=>null)
      if(b && hash(b)===ref.digest)return b
    }
  }
  const bytes=await regular(artifactPath(cache,ref))
  check(hash(bytes)===ref.digest)
  return bytes
}
export async function regular(path,max=limit){
  const info=await lstat(path)
  check(info.isFile()&&info.size>0&&info.size<=max)
  return readFile(path)
}
export async function catalog(dir,key=releaseKey){
  if(!key || !dir)return []
  const stat=await lstat(dir).catch(e=>{if(e.code!=='ENOENT')throw e})
  if(!stat)return []
  check(stat.isDirectory())
  const versions=[]
  for(const file of await readdir(dir)){
    if(!/^\d+\.\d+\.\d+\.json$/.test(file))continue
    try{
      const ref=verifiedRef(JSON.parse(await regular(join(dir,file),2048)),key)
      check(file===ref.version+'.json')
      const info=await lstat(artifactPath(dir,ref))
      check(info.isFile()&&info.size<=limit)
      versions.push(ref)
    }catch{/* Ignore partial publications and releases from other publishers. */}
  }
  return versions.sort((a,b)=>compare(b.version,a.version))
}
async function atomic(path,bytes){
  const temp=path+'.'+randomUUID()+'.tmp'
  try{
    await writeFile(temp,bytes,{flag:'wx',mode:0o600})
    await rename(temp,path)
  }finally{await unlink(temp).catch(()=>{})}
}
export async function storeRelease(dir,ref,bytes,key=releaseKey){
  ref=verifiedRef(ref,key)
  check(bytes.length<=limit && hash(bytes)===ref.digest)
  await mkdir(dir,{recursive:true,mode:0o700})
  check((await lstat(dir)).isDirectory())
  const previous=await regular(join(dir,ref.version+'.json'),2048).catch(()=>null)
  let identical=false
  if(previous){
    let current
    try{current=verifiedRef(JSON.parse(previous),key)}catch{}
    check(!current||current.signature===ref.signature)
    identical=!!current
  }
  const dest=artifactPath(dir,ref)
  if(await regular(dest).then(b=>hash(b)!==ref.digest,()=>true))await atomic(dest,bytes)
  if(!identical)await atomic(join(dir,ref.version+'.json'),JSON.stringify(ref))
  return ref
}
export async function stageRelease(dir,cache,ref,key=releaseKey){
  const candidate=verifiedRef(ref,key)
  const bytes=await regular(artifactPath(dir,candidate))
  // Verify the exact bytes again in the receiving process before extracting.
  unpack(bytes,candidate)
  const feed=stores.get(cache)
  if(feed?.production && (dir===feed.shared || (dir===feed.dir && !feed.service)))return candidate
  await mkdir(cache,{recursive:true,mode:0o700})
  check((await lstat(cache)).isDirectory())
  await atomic(artifactPath(cache,candidate),bytes)
  return candidate
}
