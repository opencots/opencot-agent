// SPDX-License-Identifier: MIT
import {createHash,randomUUID} from 'node:crypto'
import {lstat,mkdir,mkdtemp,readdir,rename,rm,unlink,writeFile} from 'node:fs/promises'
import {dirname,join,relative,resolve} from 'node:path'
import {artifactPath,unpack} from './release.mjs'
import {catalog,regular,readRelease,verifiedRef,machineCatalog,serviceCatalog,userCatalog} from './runtime-catalog.mjs'
import {instanceRoot} from './instances.mjs'
import {releaseKey} from './runtime-key.mjs'

const hash=b=>createHash('sha256').update(b).digest('hex')
const check=ok=>{if(!ok)throw Error('Unexpected runtime repository entry.')}
const stat=p=>lstat(p).catch(e=>{if(e.code!=='ENOENT')throw e})
const directory=async p=>{const s=await stat(p);if(s)check(s.isDirectory());return !!s}
const targetName=ref=>ref.version+'-'+ref.digest

export function installedFeed(home,service) {
  if(!releaseKey||process.platform!=='win32'||process.arch!=='x64')return
  return {key:releaseKey,production:true,service,dir:service?serviceCatalog(home):userCatalog(),
    shared:machineCatalog(instanceRoot(home))}
}

// A publisher builds a complete version beside its destination and then
// renames it. No partial tree can be selected by a concurrent boot.
async function validateTree(dir,entries){
  check(await directory(dir))
  const dirs=new Set([...entries.keys()].map(dirname).filter(d=>d!=='.'))
  const seen=new Set()
  const visit=async(path,prefix)=>{
    for(const file of await readdir(path,{withFileTypes:true})){
      const name=prefix+file.name, full=join(path,file.name)
      if(file.isDirectory()){
        check(dirs.has(name)&&await directory(full))
        await visit(full,name+'/')
      }else{
        const expected=entries.get(name)
        check(expected && file.isFile() && !seen.has(name))
        check((await regular(full,expected.length)).equals(expected))
        seen.add(name)
      }
    }
  }
  await visit(dir,'')
  check(seen.size===entries.size)
}

export async function materialize(base,ref,entries,{create=true}={}){
  check(await directory(base))
  const parent=join(base,'versions')
  if(!await directory(parent)){
    if(!create)return
    await mkdir(parent,{recursive:true})
    check(await directory(parent))
  }
  const target=join(parent,targetName(ref))
  if(!await directory(target)){
    if(!create)return
    const draft=await mkdtemp(join(parent,'.incoming-'))
    try{
      for(const [name,data] of entries){
        const path=join(draft,name)
        check(relative(draft,path).replaceAll('\\','/')===name)
        await mkdir(dirname(path),{recursive:true})
        await writeFile(path,data,{flag:'wx',mode:0o700})
      }
      await validateTree(draft,entries)
      try{await rename(draft,target)}
      catch(e){if(!await directory(target))throw e}
    }finally{await rm(draft,{recursive:true,force:true})}
  }
  await validateTree(target,entries)
  return target
}

export async function mountRelease(cache,feed,ref){
  verifiedRef(ref,feed.key)
  const entries=unpack(await readRelease(cache,ref),ref)
  if(feed.shared && await directory(dirname(feed.shared)) && await directory(feed.shared)){
    const path=await materialize(feed.shared,ref,entries,{create:false})
    if(path)return {path,repository:'shared'}
  }
  // An SCM worker may read a signed user-delivered archive but may only
  // execute the copy that it validated in its own protected directory.
  const root=feed.service ? cache : feed.dir
  await mkdir(root,{recursive:true})
  return {path:await materialize(root,ref,entries),repository:feed.service?'isolated':'shared'}
}

export async function publishTree(dir,ref,bytes,key=releaseKey){
  verifiedRef(ref,key)
  const entries=unpack(bytes,ref)
  return materialize(dir,ref,entries)
}

// Retain all active, queued, previous and trial releases, including those of
// stopped profiles. A damaged or inaccessible state file cancels collection.
export function protectedVersions(refs,states){
  const keep=new Set(refs.slice(0,3).map(x=>x.version))
  for(const channel of ['stable','dev']){
    const top=refs.find(x=>x.channel===channel)
    if(top)keep.add(top.version)
  }
  for(const s of states){
    check(s && typeof s==='object' && !Array.isArray(s))
    for(const r of [s.active,s.previous,s.trial?.candidate])if(r)keep.add(r.version)
    for(const v of [s.queued,s.pinned,s.last?.from,s.last?.to])if(v)keep.add(v)
  }
  return keep
}
export async function collectReleases(dir,states,{key=releaseKey,now=Date.now(),dryRun=false}={}){
  const refs=await catalog(dir,key)
  const keep=protectedVersions(refs,states),removed=[]
  const versions=join(dir,'versions')
  const hasTrees=await directory(versions)
  for(const ref of refs){
    if(keep.has(ref.version))continue
    const marker=join(dir,ref.version+'.json')
    const info=await stat(marker)
    if(!info?.isFile()||now-info.mtimeMs<7*86400000)continue
    const archive=artifactPath(dir,ref)
    const entries=unpack(await regular(archive),ref)
    const tree=join(versions,targetName(ref))
    const exists=hasTrees&&await directory(tree)
    if(exists)await validateTree(tree,entries)
    if(!dryRun){
      // Retire the whole tree before unlinking anything. On Windows a
      // running executable may still be locked even after an idle check.
      const retired=join(versions,'.retired-'+randomUUID())
      if(exists){
        try{await rename(tree,retired)}
        catch(e){if(['EPERM','EBUSY','EACCES','ENOENT'].includes(e.code))continue;throw e}
      }
      await unlink(marker)
      await unlink(archive)
      // Only explicitly validated files. Never recurse through a user path.
      if(exists){
        for(const name of entries.keys())await unlink(join(retired,name))
        const {rmdir}=await import('node:fs/promises')
        for(const name of new Set([...entries.keys()].map(dirname)))if(name!=='.')await rmdir(join(retired,name))
        await rmdir(retired)
      }
    }
    removed.push(ref.version)
  }
  return removed
}

export async function inventory(instances){
  const dirs=new Set()
  const parent=join(process.env.LOCALAPPDATA,'OpenCoTAgent')
  if(await directory(parent))for(const name of await readdir(parent)){
    if(/^[a-f0-9]{64}$/.test(name))dirs.add(join(parent,name))
  }
  for(const {home,service} of instances){
    if(service){
      const serviceRoot=join(process.env.ProgramFiles,'OpenCoTAgent-'+hash(resolve(home).toLowerCase()).slice(0,20))
      check(await directory(serviceRoot))
      dirs.add(join(serviceRoot,'updates'))
    }
  }
  const states=[]
  for(const dir of dirs){
    if(!await directory(dir))continue
    const file=join(dir,'state.json')
    if(await stat(file))states.push(JSON.parse(await regular(file,128*1024)))
  }
  return states
}
