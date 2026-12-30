// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {join} from 'node:path'
import {createHash,generateKeyPairSync,sign} from 'node:crypto'
import {mkdtemp,rm,writeFile,readFile,stat} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {archive} from './release-fixture.mjs'
import {catalog,compatible,configureStore,storeRelease,signedContent,verifiedRef,stageRelease} from '../src/runtime-catalog.mjs'
import {collectReleases,mountRelease,publishTree} from '../src/runtime-repository.mjs'
import {artifactPath} from '../src/release.mjs'
import {manage} from '../src/windows.mjs'

const {publicKey:key,privateKey}=generateKeyPairSync('ed25519')
test('service start checks registration before attempting launcher changes',{skip:process.platform!=='win32'},async t=>{
  const home=await sandbox(t)
  await assert.rejects(manage(home,'start'),/Windows service not installed\./)
})
async function sandbox(t){
  const root=await mkdtemp(join(tmpdir(),'cot-repo-'))
  t.after(()=>rm(root,{recursive:true,force:true,maxRetries:3}))
  return root
}
function release(version){
  const bytes=archive({
    'package.json':Buffer.from(JSON.stringify({name:'opencot-agent',version,opencotRuntime:1})),
    'runtime/platform.json':Buffer.from(JSON.stringify({platform:'win32',arch:'x64'})),
    'runtime/opencot-host-core.exe':Buffer.from('fixture'),
    'src/service.mjs':Buffer.from('export const marker=true')
  })
  const ref={version,digest:createHash('sha256').update(bytes).digest('hex'),
    format:2,channel:'stable',schema:1,protocol:1,rollbackFloor:'0.9.56',minLauncher:'0.9.58',
    nodeHash:'1'.repeat(64),hostHash:'2'.repeat(64)}
  ref.signature=sign(null,signedContent(ref),privateKey).toString('base64')
  return {ref,bytes}
}
test('compatibility, native launcher and channel fields are bound to the release signature',()=>{
  const {ref}=release('0.9.58')
  assert.equal(compatible(ref),true)
  for(const change of [{hostHash:'0'.repeat(64)},{channel:'dev'},{schema:2},{protocol:2},{minLauncher:'0.9.57'},{rollbackFloor:'0.9.57'}])
    assert.throws(()=>verifiedRef({...ref,...change},key))
  assert.equal(compatible({...ref,schema:2}),false)
  assert.equal(compatible({...ref,minLauncher:'7.0.0'}),false)
})
test('worker and service mount one verified tree, refuse modified executable or extra modules',async t=>{
  const root=await sandbox(t), shared=join(root,'system'),{ref,bytes}=release('0.9.58')
  await storeRelease(shared,ref,bytes,key)
  const [a,b]=await Promise.all([publishTree(shared,ref,bytes,key),publishTree(shared,ref,bytes,key)])
  assert.equal(a,b)
  for(const service of [false,true]){
    const feed={production:true,key,dir:join(root,'inbox'),shared,service}
    const cache=join(root,String(service)),detach=configureStore(cache,feed)
    try{
      await stageRelease(shared,cache,ref,key)
      await assert.rejects(stat(artifactPath(cache,ref)),{code:'ENOENT'})
      const {path,repository}=await mountRelease(cache,feed,ref)
      assert.equal(path,a)
      assert.equal(repository,'shared')
      if(service){
        const entry=join(path,'src','service.mjs'),orig=await readFile(entry)
        await writeFile(entry,'changed')
        await assert.rejects(mountRelease(cache,feed,ref))
        await writeFile(entry,orig)
        await writeFile(join(path,'src','extra.mjs'),'extra')
        await assert.rejects(mountRelease(cache,feed,ref))
      }
    }finally{detach()}
  }
})
test('service falls back to protected isolated storage when common tree is unavailable',async t=>{
  const root=await sandbox(t),dir=join(root,'inbox'),cache=join(root,'protected')
  const {ref,bytes}=release('0.9.58')
  const feed={production:true,service:true,key,dir}
  await storeRelease(dir,ref,bytes,key)
  const detach=configureStore(cache,feed)
  try{
    await stageRelease(dir,cache,ref,key)
    const mounted=await mountRelease(cache,feed,ref)
    assert.equal(mounted.repository,'isolated')
    assert.ok(mounted.path.startsWith(join(cache,'versions')))
  }finally{detach()}
})
test('GC retains current, prior, trial, queued, pinned, new and unrecognized files',async t=>{
  const root=await sandbox(t)
  for(let i=58;i<=66;i++){
    const {ref,bytes}=release('0.9.'+i)
    await storeRelease(root,ref,bytes,key)
    await publishTree(root,ref,bytes,key)
  }
  const states=[{active:{version:'0.9.58'},previous:{version:'0.9.59'},queued:'0.9.60',
    trial:{candidate:{version:'0.9.61'}}},{pinned:'0.9.62'}]
  await writeFile(join(root,'unrelated.txt'),'unchanged')
  assert.deepEqual(await collectReleases(root,states,{key}),[])
  const now=Date.now()+8*86400000
  assert.deepEqual(await collectReleases(root,states,{key,now,dryRun:true}),['0.9.63'])
  assert.equal((await catalog(root,key)).length,9)
  assert.deepEqual(await collectReleases(root,states,{key,now}),['0.9.63'])
  assert.equal((await catalog(root,key)).length,8)
  assert.equal(await readFile(join(root,'unrelated.txt'),'utf8'),'unchanged')
})
