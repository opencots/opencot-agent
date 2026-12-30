// SPDX-License-Identifier: MIT
// The Windows installer carries this manifest. SCM snapshots, portable CLI
// packages and the desktop's already staged copies run in place.
import {createHash} from 'node:crypto'
import {createReadStream} from 'node:fs'
import {copyFile,link,lstat,mkdir,mkdtemp,readFile,readdir,rename,rm,writeFile} from 'node:fs/promises'
import {join,dirname,isAbsolute} from 'node:path'
import {fileURLToPath} from 'node:url'

const invalid=()=>Error('Agent 运行时校验失败，请修复安装。')
export async function detachedRuntime(){
  const source=fileURLToPath(new URL('../',import.meta.url))
  let raw
  try{raw=await readFile(join(source,'agent-runtime.json'))}
  catch(e){if(e.code==='ENOENT')return null;throw e}
  const local=process.env.LOCALAPPDATA
  if(!local||!isAbsolute(local))throw invalid()
  const cache=join(local,'OpenCoT','AgentRuntime')
  const target=join(cache,createHash('sha256').update(raw).digest('hex').slice(0,32))
  const manifest=JSON.parse(raw)
  if(manifest?.product!=='opencot-agent'||manifest.format!==1||manifest.platform!=='win32-x64'||
     !['node.exe','src/daemon.mjs','runtime/opencot-host-core.exe','package.json'].every(f=>manifest.files?.[f]))throw invalid()
  const entries=Object.entries(manifest.files)
  for(const [name,hash] of entries){
    if(!name.split('/').every(part=>/^[\w-][\w .-]*$/.test(part)&&!/[. ]$/.test(part))||
      typeof hash!=='string'||!/^[a-f0-9]{64}$/.test(hash))throw invalid()
  }
  const verify=async dir=>{
    if(!(await lstat(dir)).isDirectory())throw invalid()
    for(const [name,expected] of entries){
      const path=join(dir,name)
      if(!(await lstat(path)).isFile())throw invalid()
      const h=createHash('sha256')
      for await(const chunk of createReadStream(path))h.update(chunk)
      if(h.digest('hex')!==expected)throw invalid()
    }
  }
  const existing=await lstat(target).catch(e=>{if(e.code!=='ENOENT')throw e})
  if(existing)await verify(target)
  else{
    await mkdir(cache,{recursive:true})
    const peers=[]
    for(const item of await readdir(cache,{withFileTypes:true})){
      if(!item.isDirectory()||!/^[a-f0-9]{32}$/.test(item.name))continue
      const dir=join(cache,item.name)
      try{
        const bytes=await readFile(join(dir,'.cache-manifest.json'))
        if(createHash('sha256').update(bytes).digest('hex').slice(0,32)===item.name)
          peers.push({dir,files:JSON.parse(bytes).files})
      }catch{/* Old cache without a manifest. */}
    }
    const temp=await mkdtemp(join(cache,'.stage-'))
    try{
      for(const [name,digest] of entries){
        await mkdir(dirname(join(temp,name)),{recursive:true})
        const peer=peers.find(p=>p.files?.[name]===digest)
        if(peer){
          try{
            const file=join(peer.dir,name)
            if((await lstat(file)).isFile()&&createHash('sha256').update(await readFile(file)).digest('hex')===digest){
              await link(file,join(temp,name))
              continue
            }
          }catch{/* Fall back to copying the original file. */}
        }
        await copyFile(join(source,name),join(temp,name))
      }
      await writeFile(join(temp,'.cache-manifest.json'),raw,{flag:'wx'})
      await verify(temp)
      try{await rename(temp,target)}
      catch(e){
        if(!['EEXIST','ENOTEMPTY','EPERM','EACCES'].includes(e.code))throw e
        await verify(target)
      }
    }finally{
      await rm(temp,{recursive:true,force:true})
    }
  }
  if(manifest.files['runtime/agent-release.json']){
    const {directory}=await import('./profile.mjs')
    const {publish}=await import('./runtime-publish.mjs')
    await publish(directory(),true).catch(()=>{})
  }
  return {dir:target,node:join(target,'node.exe'),daemon:join(target,'src','daemon.mjs')}
}
