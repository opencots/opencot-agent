// SPDX-License-Identifier: MIT
// This code only runs from a signed Windows distribution, with the service
// stopped. Never provision credentials, rewrite the profile or modify SCM.
import {createHash,randomUUID} from 'node:crypto'
import {lstat,readFile,writeFile,rename,unlink,realpath,mkdir} from 'node:fs/promises'
import {dirname,join,relative} from 'node:path'
import {fileURLToPath} from 'node:url'
import {version,lockHome} from './profile.mjs'
import {releaseKey} from './runtime-key.mjs'
import {verifiedRef,compatible,regular,machineCatalog} from './runtime-catalog.mjs'
import {instanceRoot} from './instances.mjs'
import {compare,unpack} from './release.mjs'

const digest=b=>createHash('sha256').update(b).digest('hex')
const stat=p=>lstat(p).catch(e=>{if(e.code!=='ENOENT')throw e})
const requireValid=ok=>{if(!ok)throw Error('启动器校验失败，已保留原服务。')}

export async function verifyLauncher(app,key=releaseKey){
  const ref=verifiedRef(JSON.parse(await regular(join(app,'runtime','agent-release.json'),2048)),key)
  requireValid(ref.format===2 && ref.version===version && compatible(ref))
  const files=unpack(await regular(join(app,'runtime','agent-release.tgz')),ref)
  const node=await regular(join(app,'node.exe'),160*1024*1024)
  const host=await regular(join(app,'runtime','opencot-service.exe'))
  requireValid(digest(host)===ref.hostHash && digest(node)===ref.nodeHash)
  requireValid(files.has('src/managed.mjs') && files.has('src/maintenance.mjs'))
  const result=new Map([['node.exe',node],['opencot-service.exe',host]])
  for(const [name,data] of files){
    if(name.startsWith('src/')||name==='package.json'||/^runtime\/(opencot-host-core.exe|platform.json|opencot-remote.exe|opencot-remote-LICENSES.txt)$/.test(name))
      result.set(name,data)
  }
  return result
}

async function replace(path,bytes){
  const tmp=path+'.'+randomUUID()+'.tmp'
  try{
    await writeFile(tmp,bytes,{flag:'wx'})
    await rename(tmp,path)
  }finally{await unlink(tmp).catch(()=>{})}
}

export async function promoteStopped(home,name){
  if(!releaseKey || process.platform!=='win32')return
  requireValid(name==='OpenCoTAgent-'+digest(home.toLowerCase()).slice(0,20))
  const root=join(process.env.ProgramFiles,name)
  for(const dir of [root,join(root,'src'),join(root,'runtime'),join(root,'updates')])
    requireValid((await lstat(dir)).isDirectory() && !relative(dir,await realpath(dir)))
  const registered=(await readFile(join(root,'deployment.txt'),'utf8')).replace(/^\uFEFF/,'').split(/\r?\n/)[0]
  requireValid(!relative(registered,home))
  const prior=JSON.parse(await regular(join(root,'package.json'))).version
  if(compare(version,prior)<=0)return
  // Existing, independently installed services only accept the publisher
  // already trusted by the fixed launcher. Leave unmatched installs alone.
  const app=fileURLToPath(new URL('../',import.meta.url))
  const oldKey=join(root,'src','runtime-key.mjs')
  if(!await stat(oldKey)||!(await regular(oldKey)).equals(await regular(join(app,'src','runtime-key.mjs'))))return
  const files=await verifyLauncher(app)
  const unlock=await lockHome(home)
  try{
    const stateFile=join(root,'updates','state.json')
    const state=await stat(stateFile)?JSON.parse(await regular(stateFile)):null
    if(state?.trial || !state?.active?.signature)return
    const active=verifiedRef(state.active)
    if(!compatible(active))return
    const backup=join(machineCatalog(instanceRoot(home)),'launchers',name,prior+'-'+randomUUID())
    const changes=[]
    for(const [file,data] of files){
      const dest=join(root,file),exists=await stat(dest)
      if(exists)requireValid(exists.isFile()&&exists.nlink===1)
      const old=exists?await regular(dest,160*1024*1024):null
      if(old?.equals(data))continue
      const copy=join(backup,file)
      if(old){
        await mkdir(dirname(copy),{recursive:true})
        await writeFile(copy,old,{flag:'wx'})
      }
      changes.push({file,dest,data,old})
    }
    // The version is the commit marker. If interrupted, the next start
    // can safely finish the same transition before dispatching to SCM.
    changes.sort((a,b)=>Number(a.file==='package.json')-Number(b.file==='package.json'))
    const done=[]
    try{
      for(const item of changes){
        await replace(item.dest,item.data)
        done.push(item)
      }
    }catch(e){
      for(const {dest,old} of done.reverse()){
        if(old)await replace(dest,old)
        else await unlink(dest)
      }
      throw e
    }
    return {from:prior,to:version}
  }finally{unlock()}
}
