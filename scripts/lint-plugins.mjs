// SPDX-License-Identifier: MIT
// Author preflight. No signing, downloads, plugin imports or writes.
import {lstat,readFile,realpath} from 'node:fs/promises'
import {basename,join,resolve} from 'node:path'
import {pathToFileURL} from 'node:url'
import {parseArgs} from 'node:util'
import {version} from '../src/profile.mjs'
import {inspect} from '../src/plugin-bundle.mjs'
import {parseRef} from '../src/plugin-source.mjs'
import {checkUpgrade,expandPackage,matchListing,supported} from '../src/plugin-compat.mjs'

const check=(ok,error)=>{if(!ok)throw Error(error)}
async function readFileAt(dir,name,max){
  const file=join(dir,name),stat=await lstat(file)
  check(stat.isFile()&&!stat.isSymbolicLink()&&stat.size<=max&&await realpath(file)===file,'文件缺失、越界或过大。')
  const bytes=await readFile(file)
  check(bytes.length<=max,'文件过大。')
  return new TextDecoder('utf8',{fatal:true}).decode(bytes)
}
const json=async(...args)=>{
  const text=await readFileAt(...args)
  try{return JSON.parse(text)}catch{throw Error('JSON 格式无效。')}
}
export async function lintRegistry(root,{against,agent=version,capabilities=supported}={}){
  const rootDir=await realpath(resolve(root))
  const index=await json(rootDir,'catalog.json',256*1024)
  check(Array.isArray(index)&&index.length>0&&index.length<=100,'目录应包含 1 到 100 个包。')
  const entries=new Map(),refs=new Set()
  for(const item of index){
    check(typeof item?.id==='string'&&/^[a-z][a-z0-9-]{1,39}$/.test(item.id)&&!entries.has(item.id),'目录 ID 重复或无效。')
    const ref=parseRef(item.ref)
    check(ref.folder==='/'+item.id&&ref.repository===item.repository&&!refs.has(item.ref),'仓库路径、目录 ID 或入口不一致。')
    refs.add(item.ref)
    const dir=join(rootDir,item.id)
    check((await lstat(dir)).isDirectory()&&await realpath(dir)===dir,'包目录不能是链接。')
    const meta=inspect(await json(dir,'opencot.plugin.json',65536))
    matchListing(meta,item)
    const notes=await readFileAt(dir,'CHANGELOG.md',65536)
    check(notes.split(/\r?\n##\s+/).some(s=>{
      const [title,...body]=s.replace(/^##\s+/,'').split(/\r?\n/)
      return title.trim()===meta.version&&!!body.join('').trim()
    }),'缺少对应版本变更记录。')
    entries.set(item.id,{meta,enabled:true})
  }
  if(against){
    const previous=await lintRegistry(against,{agent,capabilities})
    for(const old of previous.entries){
      const current=entries.get(old.id)?.meta
      check(current,'目录缺少已发布条目，须另行核对下架。')
      checkUpgrade(current,old)
    }
  }
  const reports=[]
  for(const {meta} of entries.values()){
    const steps=expandPackage(meta,{agent,active:true,resolve:id=>entries.get(id),capabilities})
    const {id,repository,version,kind,author,digest,permissions,requires}=meta
    reports.push({id,repository,version,kind,author,digest,permissions,requires,steps:steps.length,state:'installable'})
  }
  return {version:1,agent,offline:true,entries:reports}
}
if(process.argv[1]&&pathToFileURL(process.argv[1]).href===import.meta.url){
  try{
    const {values,positionals}=parseArgs({allowPositionals:true,options:{agent:{type:'string'},against:{type:'string'},capabilities:{type:'string'}}})
    check(positionals.length===1,'node scripts/lint-plugins.mjs ROOT [--against OLD] [--agent 0.9.91] [--capabilities text,model]')
    console.log(JSON.stringify(await lintRegistry(positionals[0],{...values,capabilities:values.capabilities?.split(',')}),null,2))
  }catch(e){console.error(e.code?'无法读取作者目录、包入口或变更记录。':e.message);process.exitCode=1}
}
