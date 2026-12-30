// SPDX-License-Identifier: MIT
// Owner-only view of supervisor projections. Keep this separate from the
// searchable owner corpus, automatic recall, shared facts and editable files.
import {createHash} from 'node:crypto'
import {lstatSync,readFileSync,realpathSync} from 'node:fs'
import {join} from 'node:path'
import {skillVersion} from './opencot-memory.mjs'
import {ensure} from './work-files.mjs'

const digest=value=>createHash('sha256').update(JSON.stringify(value)).digest('hex')
const missing='文件已更新，请刷新监管记忆。'
export const supportPath=p=>typeof p==='string'&&/^(?:supervisor\/(?:profile|directives|decisions|(?:reports|reviews)\/customer-support)|services\/customer-support\/(?:identity|state|references|procedures|experience)|users\/[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\/(?:profile|state|preferences|(?:sessions|archive)\/[a-f0-9]{24}))\.md$/.test(p)

const grants=users=>digest(users.map(r=>[r.subject,r.service,r.status,r.changed]).sort(([a],[b])=>a.localeCompare(b)))

// Publish one complete manifest in memory. Rebuilding it in the background
// avoids rerunning the reviewer on each click and keeps it out of recall.
export function beginSupport(lib,scope,users){
  const pages=[],tree=lib.meta.tree,revision=grants(users)
  lib.supportPublished=null
  return {
    writeSupportPage(path,body){
      const hash=lib.writeSupportPage(path,body)
      pages.push({path,hash,bytes:Buffer.byteLength(body)})
    },
    finishSupport(){lib.supportPublished={scope,tree,revision,pages}}
  }
}

// Only read publisher-owned paths. Never enumerate disk: old grants,
// backups and hand-written files are outside the current manifest.
function verified(lib,path,expected){
  ensure(supportPath(path)&&/^local-[a-f0-9]{32}$/.test(lib.scope)&&/^[a-f0-9]{32}$/.test(lib.meta.tree),missing)
  let file=lib.home
  const parts=path.split('/')
  const leaf=parts.pop()
  for(const part of ['memory',lib.scope,lib.meta.tree,...parts]){
    file=join(file,part)
    ensure(lstatSync(file).isDirectory()&&realpathSync.native(file)===file,missing)
  }
  file=join(file,leaf)
  const stat=lstatSync(file)
  ensure(stat.isFile()&&stat.nlink===1&&stat.size<=524288&&realpathSync.native(file)===file,missing)
  const data=readFileSync(file)
  ensure(createHash('sha256').update(data).digest('hex')===expected,missing)
  return {body:data.toString('utf8'),at:stat.mtimeMs}
}

export async function supportLibrary(lib,action,key,options){
  const show=action==='support-show',search=action==='support-search'
  ensure(show?typeof key==='string'&&/^[0-9a-f]{64}$/.test(key):key==null,missing)
  const query=search&&typeof options?.query==='string'?options.query.trim().toLowerCase():''
  const offset=options?.offset??0
  ensure(!search||(query&&query.length<=100&&Number.isSafeInteger(offset)&&offset>=0),'请输入查询词。')
  const app=lib.tasks.support,env=app?.environment()
  if(!env&&!show&&!search)return {disabled:true}
  ensure(env&&!app.closed,missing)
  const owner=await app.remote.identity.command('status')
  ensure(owner.signedIn&&owner.accountId===env.config.owner&&!app.closed&&app===lib.tasks.support&&
    app.environment()?.scope===env.scope,'请在本机登录此实例的主人账号。')
  const published=lib.supportPublished
  const clients=app.clients(env).filter(row=>row.service&&row.binding)
  ensure(published?.scope===env.scope&&published.tree===lib.meta.tree&&published.revision===grants(clients),missing)
  const users=new Map(),docs=[],rows=[]
  const stats=lib.db.prepare("SELECT count(*) FILTER (WHERE event='question') questions,count(*) FILTER (WHERE event='expert-call') calls,max(at) last FROM support_events WHERE scope=? AND subject=? AND service=?")
  for(const row of clients){
    const b=JSON.parse(row.binding)
    const id=digest([row.scope,row.subject,row.service])
    users.set(row.subject.toLowerCase(),{id,name:row.name,uid:row.uid,alias:row.alias,status:row.status,workspace:b.workspaceName,
      expert:b.expertName,sources:b.sourceNames,...stats.get(env.scope,row.subject,row.service)})
  }
  let count=0
  for(const {path,hash,bytes} of published.pages){
    ensure(supportPath(path),missing)
    const [area,subject]=path.split('/'),user=area==='users'?users.get(subject):null
    ensure(area!=='users'||user,missing)
    const id=digest([env.scope,lib.meta.tree,path,user?.id])
    const meta={id,path,user:user?.id,bytes}
    if(show){
      if(id===key)return {...meta,...verified(lib,path,hash)}
    }else if(search){
      const {body}=verified(lib,path,hash)
      const at=body.toLowerCase().indexOf(query)
      if(at<0&&![user?.name,user?.alias,user?.uid,path].some(v=>v?.toLowerCase().includes(query)))continue
      if(count++<offset)continue
      if(rows.length>=50)break
      rows.push({...meta,excerpt:body.slice(Math.max(0,at-35),Math.max(0,at)+85)})
    }else docs.push(meta)
  }
  if(show)throw Error(missing)
  if(search)return {rows,more:count>offset+rows.length}
  return {version:skillVersion,users:[...users.values()].sort((a,b)=>b.last-a.last),docs,problem:app.pageProblem}
}
