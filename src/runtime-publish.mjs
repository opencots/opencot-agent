// SPDX-License-Identifier: MIT
// Both per-user installers use this entry point. Service identities do not
// need access to the user's installation, build key or AppData.
import {homedir} from 'node:os'
import {join,resolve,dirname} from 'node:path'
import {fileURLToPath} from 'node:url'
import {lstat,mkdir,realpath} from 'node:fs/promises'
import {regular,userCatalog,serviceCatalog,storeRelease,catalog,machineCatalog,compatible,verifiedRef} from './runtime-catalog.mjs'
import {artifactPath} from './release.mjs'
import {releaseKey} from './runtime-key.mjs'
import {instanceCommand,instanceRoot} from './instances.mjs'
import {publishTree,inventory,collectReleases} from './runtime-repository.mjs'

const source=fileURLToPath(new URL('../runtime/',import.meta.url))
const embedded=async()=>verifiedRef(JSON.parse(await regular(join(source,'agent-release.json'),2048)))
async function publishOne(dir,ref,bytes){
  await mkdir(dir,{recursive:true})
  if(!(await lstat(dir)).isDirectory())throw Error('Unexpected repository path.')
  // Publish the version marker last, after the immutable executable tree.
  await publishTree(dir,ref,bytes)
  await storeRelease(dir,ref,bytes)
}
async function systemStore(root){
  const dir=machineCatalog(root)
  if(!dir)return
  for(const part of [dirname(dir),dir]){
    await mkdir(part,{recursive:true})
    if(!(await lstat(part)).isDirectory())throw Error('Unexpected system store path.')
  }
  return dir
}

async function migrate(dir,originals){
  for(const from of originals){
    if(dir===from)continue
    for(const ref of await catalog(from)){
      if(!compatible(ref))continue
      await publishOne(dir,ref,await regular(artifactPath(from,ref)))
    }
  }
}

export async function seedService(home){
  if(!releaseKey)return
  const dir=await systemStore(instanceRoot(home))
  await migrate(dir,[userCatalog()])
  const ref=await embedded()
  await publishOne(dir,ref,await regular(join(source,'agent-release.tgz')))
}

export async function publish(root,ensure=false){
  const ref=await embedded()
  const stat=await lstat(root).catch(e=>{if(e.code!=='ENOENT')throw e})
  if(stat && !stat.isDirectory())throw Error('Invalid instance root.')
  if(stat)root=await realpath(root)
  const local=userCatalog()
  if(ensure){
    for(const dir of [machineCatalog(root),local]){
      if((await catalog(dir)).some(r=>r.signature===ref.signature))return
    }
  }
  const bytes=await regular(join(source,'agent-release.tgz'))
  const instances=stat?(await instanceCommand(root,['list'],false)).instances:[]
  const services=instances.filter(x=>x.service&&!x.archived)
  let system
  if(services.length){
    try{
      system=await systemStore(root)
      await migrate(system,[local,...services.map(s=>serviceCatalog(s.home))])
      await publishOne(system,ref,bytes)
    }catch(error){
      if(!['EACCES','EPERM','EROFS'].includes(error.code))throw error
      system=undefined
    }
  }
  if(!system){
    await publishOne(local,ref,bytes)
    let failed=false
    for(const {home} of services){
      try{await storeRelease(serviceCatalog(home),ref,bytes)}catch{failed=true}
    }
    if(failed)throw Error('Service update unavailable.')
  }
  if(!ensure){
    // Collection is optional and fail-closed. Never infer that a service is
    // unreferenced when its protected state can't be read.
    try{
      const states=await inventory(instances)
      if(system)await collectReleases(system,states)
      await collectReleases(local,states)
    }catch{/* Retry collection at the next installation. */}
  }
}

if(process.argv[1]&&resolve(process.argv[1])===fileURLToPath(import.meta.url)){
  const root=resolve(process.env.OPENCOT_AGENT_HOME||join(homedir(),'.opencot-agent'))
  publish(root,process.argv[2]==='--ensure').then(async()=>{
    if(process.platform!=='win32'||root!==join(homedir(),'.opencot-agent'))return
    // Both installers and the optional desktop client share this hook. The
    // scheduler, headless agents and future logins do not depend on Electron.
    try{
      const {manageExecutor}=await import('./user-executor.mjs')
      await manageExecutor(root,'ensure')
    }catch{console.error('Windows user executor unavailable. Check Computer control in Agents.')}
  }).catch(()=>{
    console.error('Could not distribute the bundled Agent runtime.')
    process.exitCode=1
  })
}
