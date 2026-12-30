// SPDX-License-Identifier: MIT
// Local owner IPC only. Store text snapshots, never load a package module or resolve its paths.
import {createHash,createPublicKey,randomUUID,verify} from 'node:crypto'
import {skill} from './skill.mjs'
import {expertDefaults} from './expert-defaults.mjs'

const hash=value=>createHash('sha256').update(JSON.stringify(value)).digest('hex')
const check=(ok,message='托管应用声明或资源无效。')=>{if(!ok)throw Error(message)}
const valid=(s,n)=>typeof s==='string'&&s.trim()&&s.length<=n&&!s.includes('\0')
function fields(o,names){
  check(o&&typeof o==='object'&&!Array.isArray(o)&&Object.keys(o).every(k=>names.split(' ').includes(k)))
}
function parse(text,role){
  check(valid(text,32768))
  const normalized=text.replace(/\r\n/g,'\n')
  const end=normalized.indexOf('\n---\n')
  check(normalized.startsWith('---\n')&&end>4)
  const attrs=Object.create(null)
  for(const line of normalized.slice(4,end).split('\n')){
    const m=line.match(/^([A-Za-z]+):[ \t]*(.+)$/)
    check(m&&!Object.hasOwn(attrs,m[1]))
    attrs[m[1]]=m[2].trim()
  }
  fields(attrs,role?'name description model permission':'name description')
  check(valid(attrs.name,48)&&!/[\p{C}@＠]/u.test(attrs.name))
  if(role)check(attrs.permission==='ask'&&valid(attrs.model,256))
  const body=normalized.slice(end+5).trim()
  check(valid(body,role?16000:1200))
  const description=attrs.description||attrs.name
  check(valid(description,240)&&!/[\p{C}]/u.test(description))
  return {name:attrs.name,description,body}
}

// The hosted signature covers the exact portable declaration and text files.
// It never certifies desktop scripts or the ZIP container.
const canonical=value=>Array.isArray(value)?value.map(canonical):value&&typeof value==='object'?
  Object.fromEntries(Object.keys(value).sort().map(k=>[k,canonical(value[k])])):value
export function hostedBytes({publisher,name,version,opencot,files}){
  return Buffer.from('opencot.hosted/1\n'+JSON.stringify(canonical({publisher,name,version,opencot,files})))
}
// Keep the pre-v2 snapshot digest byte-for-byte for existing chats and forks.
export function hostedDigest({publisher,name,version,opencot,files}){
  return hash([publisher+'.'+name,version,opencot,Object.entries(files).sort(([a],[b])=>a.localeCompare(b,'en'))])
}
function publisherKey(bundle){
  if(bundle.proof===undefined)return null
  const invalid='托管文本签名无效。'
  try{
    fields(bundle.proof,'key signature')
    const {key,signature}=bundle.proof
    check(typeof key==='string'&&key.length===60&&typeof signature==='string'&&signature.length===88)
    const der=Buffer.from(key,'base64'),sig=Buffer.from(signature,'base64')
    const pub=createPublicKey({key:der,format:'der',type:'spki'})
    check(pub.asymmetricKeyType==='ed25519'&&der.toString('base64')===key&&sig.toString('base64')===signature&&
      verify(null,hostedBytes(bundle),pub,sig))
    return createHash('sha256').update(der).digest('hex')
  }catch{throw Error(invalid)}
}
function crewTemplate(crew,experts){
  fields(crew,'name lead members budget minutes objective')
  const {name,lead,members,budget,minutes,objective}=crew
  const plain=(value,n)=>valid(value,n)&&!/[\\/:=\p{C}<>]|(?:\b(?:sk-|bearer |ghp_|token|password|secret|api.key)|密码|令牌|密钥)/iu.test(value)
  check(plain(name,64)&&plain(objective,1000)&&Array.isArray(members)&&members.length>0&&members.length<=8&&
    new Set(members).size===members.length&&members.every(id=>experts.some(e=>e.id===id))&&members.includes(lead)&&
    Number.isInteger(budget)&&budget>=1&&budget<=100&&Number.isInteger(minutes)&&minutes>=1&&minutes<=1440,
    '团队模板只能使用包内专家、纯文本任务目标和有限预算。')
  return {name,lead,members,budget,minutes,objective}
}
export function compileCot(bundle){
  fields(bundle,'publisher name version opencot files proof')
  const {publisher,name,version,opencot:app,files}=bundle
  check([publisher,name].every(s=>valid(s,63)&&/^[a-z0-9][a-z0-9-]*$/.test(s)))
  check(valid(version,14)&&/^(?:0|[1-9]\d{0,3})(?:\.(?:0|[1-9]\d{0,3})){2}$/.test(version))
  fields(app,'specVersion agent agentId model capabilities experts skillResources hosted crew')
  check(files&&typeof files==='object'&&!Array.isArray(files))
  fields(app.hosted,'remote')
  check(app.specVersion==='1.0'&&app.hosted.remote===true&&Array.isArray(app.capabilities)&&
    JSON.stringify([...app.capabilities].sort())==='["agent.hosted","session.remote"]')
  check(Array.isArray(app.experts)&&app.experts.length>0&&app.experts.length<=8)
  check(Array.isArray(app.skillResources??[])&&(app.skillResources??[]).length<=16)
  const paths=new Set()
  const read=(path,role)=>{
    check(valid(path,128)&&!paths.has(path)&&Object.hasOwn(files,path))
    paths.add(path)
    return parse(files[path],role)
  }
  const id=publisher+'.'+name
  const skills=new Map()
  for(const resource of app.skillResources??[]){
    fields(resource,'id source')
    const {id,source}=resource
    check(typeof id==='string'&&/^[a-z][a-z0-9-]{1,39}$/.test(id)&&!skills.has(id)&&source==='skills/'+id+'/SKILL.md')
    const {name,description,body}=read(source,false)
    skills.set(id,skill({id,name,description,version,example:'Review the current task.',
      steps:['Apply the following checklist to {{input}}.',body]}))
  }
  const alias=path=>{
    check(typeof path==='string'&&/^agents\/(?:agent\.)?[a-z0-9][a-z0-9_-]{0,62}\.md$/.test(path))
    return 'agent.'+path.slice(7,-3).replace(/^agent\./,'')
  }
  const lead=read(app.agent,true)
  const primary=alias(app.agent)
  check(app.agentId===undefined||app.agentId===primary)
  const names=new Set([primary,lead.name.toLowerCase()])
  const experts=app.experts.map(item=>{
    fields(item,'agent skillIds')
    const {agent,skillIds=[]}=item
    const id=alias(agent),role=read(agent,true)
    check(Array.isArray(skillIds)&&skillIds.length<=4&&new Set(skillIds).size===skillIds.length)
    check(!names.has(id)&&!names.has(role.name.toLowerCase()))
    names.add(id)
    names.add(role.name.toLowerCase())
    const bundled=skillIds.map(s=>{check(skills.has(s));return skills.get(s)})
    return {id,...role,bundled,revision:hash([role,bundled]),agentUid:randomUUID(),
      modelId:'',read:false,create:false,edit:false,pinned:skillIds}
  })
  check(Object.keys(files).length===paths.size)
  const publisherKeyId=publisherKey(bundle)
  return {id,version,lead,experts,...(publisherKeyId?{publisherKeyId}:{}),
    ...(app.crew===undefined?{}:{crew:crewTemplate(app.crew,experts)})}
}

export class CotRuntime {
  constructor(tasks){
    this.db=tasks.db
    this.profile=tasks.profile
    this.folders=tasks.folders
    this.db.exec('CREATE TABLE IF NOT EXISTS cot_bindings_v1(scope TEXT PRIMARY KEY,profile TEXT,owner TEXT,project TEXT,registration TEXT,fingerprint TEXT,app TEXT,session TEXT UNIQUE,digest TEXT,snapshot TEXT)')
    // The package remains installed when one of its chats is deleted. Each
    // child pins the existing installation, digest and exact expert snapshot.
    this.db.exec('CREATE TABLE IF NOT EXISTS cot_sessions(profile TEXT,session TEXT,scope TEXT,digest TEXT,PRIMARY KEY(profile,session))')
    this.db.exec('CREATE TABLE IF NOT EXISTS cot_reservations(scope TEXT PRIMARY KEY)')
    this.installing=new Set()
  }
  find(session){
    const link=this.db.prepare('SELECT scope,digest FROM cot_sessions WHERE profile=? AND session=?').get(this.profile,session)
    if(!link)return this.db.prepare('SELECT * FROM cot_bindings_v1 WHERE profile=? AND session=?').get(this.profile,session)
    const app=this.db.prepare('SELECT * FROM cot_bindings_v1 WHERE profile=? AND scope=? AND digest=?').get(this.profile,link.scope,link.digest)
    check(app,'托管应用已变化，请核对应用版本。')
    return {...app,session}
  }
  bindChild(name,source,expected){
    const app=this.find(source)
    check((app?.scope??null)===(expected?.scope??null)&&(app?.digest??null)===(expected?.digest??null))
    if(app)this.db.prepare('INSERT INTO cot_sessions VALUES(?,?,?,?)').run(this.profile,name,app.scope,app.digest)
  }
  read(d){
    if(!d?.cotSession)return
    const row=this.find(d.cotSession)
    check(row&&row.project===d.project&&row.registration===d.registration&&row.fingerprint===d.fingerprint,
      '托管应用工作区已变化。')
    return JSON.parse(row.snapshot)
  }
  // Resolve memory reviews by immutable UID, without adding app experts to a normal project chat.
  forMemory(d){
    const row=this.db.prepare('SELECT c.session FROM cot_bindings_v1 c,json_each(c.snapshot,\'$.experts\') e '+
      "WHERE c.profile=? AND c.project=? AND c.owner=? AND c.registration=? AND c.fingerprint=? AND json_extract(e.value,'$.agentUid')=?")
      .get(this.profile,d.project,d.owner,d.registration,d.fingerprint,d.uid)
    if(row)d.cotSession=row.session
  }
  projectCrews(d,owner){
    if(!owner||!d?.project||!d.registration||!d.fingerprint)return []
    this.folders.checkDesktop(d)
    const rows=this.db.prepare('SELECT snapshot,digest FROM cot_bindings_v1 WHERE profile=? AND owner=? AND project=? AND registration=? AND fingerprint=? AND scope NOT IN (SELECT scope FROM cot_reservations) ORDER BY rowid DESC')
      .all(this.profile,owner,d.project,d.registration,d.fingerprint)
    return rows.flatMap(({snapshot,digest})=>{
      const {id,version,crew,experts}=JSON.parse(snapshot)
      if(!crew)return []
      const template=crewTemplate(crew,experts)
      const roles=template.members.map(memberId=>({memberId,roleName:experts.find(e=>e.id===memberId).name,lead:memberId===template.lead}))
      return [{id,version,digest,crew:template,roles}]
    })
  }
  plan(d,owner,bundle){
    this.folders.checkDesktop(d)
    const {project,registration,fingerprint}=d
    const app=compileCot(bundle)
    const family=hash([this.profile,owner,project,registration,fingerprint,app.id])
    const digest=hostedDigest(bundle)
    const rows=this.db.prepare('SELECT * FROM cot_bindings_v1 WHERE profile=? AND owner=? AND project=? AND registration=? AND fingerprint=? AND app=? ORDER BY rowid')
      .all(this.profile,owner,project,registration,fingerprint,app.id)
    const versions=rows.map(r=>JSON.parse(r.snapshot))
    const index=versions.findIndex(item=>item.version===app.version)
    const previous=rows[index]
    const scope=previous?.scope??(rows.length?hash([family,app.version]):family)
    const lifecycle=previous&&this.db.prepare('SELECT * FROM chat_lifecycle WHERE scope=? AND name=?').get(this.profile,previous.session)
    const purged=!!lifecycle?.purged
    check(purged||!lifecycle?.deleted_at,'请先从回收站恢复该版本的原会话。')
    const reserved=!!(previous&&this.db.prepare('SELECT 1 FROM cot_reservations WHERE scope=?').get(scope))
    const changedKey=versions.some(v=>v.publisherKeyId!==app.publisherKeyId)
    const canCoexist=!previous&&!changedKey&&rows.length>0&&rows.length<32
    const decision=changedKey?'publisher-conflict':previous?previous.digest!==digest?'content-conflict':purged?'rebuild':reserved?'create':'resume':
      rows.length?'version-conflict':'create'
    const prior=versions.at(-1)
    const priorExperts=new Map(prior?.experts.map(e=>[e.id,e.revision]))
    const report={version:1,app:app.id,experts:app.experts.length,skills:bundle.opencot.skillResources?.length??0,
      decision,canCoexist,installed:versions.map(v=>v.version),digest,signer:app.publisherKeyId??null,
      trust:changedKey?'mismatch':!app.publisherKeyId?'unsigned':rows.length?'pinned':'first-use',
      crew:app.crew?.name,added:app.experts.filter(e=>!priorExperts.has(e.id)).map(e=>e.id),
      changed:app.experts.filter(e=>priorExperts.has(e.id)&&priorExperts.get(e.id)!==e.revision).map(e=>e.id),
      removed:[...priorExperts.keys()].filter(id=>!app.experts.some(e=>e.id===id)),
      revision:hash([family,digest,app.publisherKeyId,decision,rows.map(r=>[r.digest,r.session])])}
    return {report,scope,app,digest,previous,purged,family}
  }
  preview(d,owner,bundle,detailed=false){
    const {report}=this.plan(d,owner,bundle)
    if(detailed)return report
    check(!report.decision.endsWith('conflict'),'应用版本或来源冲突。请在新版桌面中检查版本，原会话已保留。')
    const {version,app,experts,skills}=report
    return {version,app,experts,skills}
  }
  async install(d,owner,bundle,create,options={}){
    const {project,registration,fingerprint}=d
    const {report,scope,app,digest,previous,purged,family}=this.plan(d,owner,bundle)
    const side=options.coexist===true
    if(options.cotProtocol===2||options.cotRevision!==undefined||side)
      check(options.cotRevision===report.revision,'应用或工作区已变化，请重新预检。')
    check(side?report.canCoexist:!report.decision.endsWith('conflict'),'同一应用已绑定不同内容，已保留原版本和会话。')
    check(!this.installing.has(family),'应用正在安装，请稍后重试。')
    this.installing.add(family)
    try{
      const saved=previous?JSON.parse(previous.snapshot):app
      const requestId=previous&&!purged?previous.session.slice(3).replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/,'$1-$2-$3-$4-$5'):randomUUID()
      const session='wb-'+requestId.replaceAll('-','')
      // Reserve the stable binding before creating the thread. A retry after a crash
      // reuses the same request and UIDs, including if the reply was lost.
      if(purged){
        this.db.prepare('UPDATE cot_bindings_v1 SET session=? WHERE scope=?').run(session,scope)
      }else if(!previous){
        this.db.exec('SAVEPOINT cot_bind')
        try{
          this.db.prepare('INSERT INTO cot_bindings_v1 VALUES(?,?,?,?,?,?,?,?,?,?)')
            .run(scope,this.profile,owner,project,registration,fingerprint,app.id,session,digest,JSON.stringify(app))
          this.db.prepare('INSERT INTO cot_reservations VALUES(?)').run(scope)
          for(const e of app.experts){
            this.db.prepare('INSERT INTO expert_auto_seen VALUES(?,?,?)').run(this.profile,project,e.agentUid)
            if(expertDefaults.automatic)this.db.prepare('INSERT INTO expert_auto_policy VALUES(?,?,?,?,?,?,?)')
              .run(this.profile,project,registration,fingerprint,e.agentUid,e.revision,e.description)
          }
          this.db.exec('RELEASE cot_bind')
        }catch(err){
          this.db.exec('ROLLBACK TO cot_bind; RELEASE cot_bind')
          throw err
        }
      }
      const title='COT · '+(scope===family?'':saved.version+' · ')+saved.lead.name
      const thread=await create(requestId,title)
      check(thread.name===session)
      this.db.prepare('DELETE FROM cot_reservations WHERE scope=?').run(scope)
      return {name:session,title,id:app.id,version:app.version,reused:!!previous,
        experts:saved.experts.map(({name,agentUid,pinned})=>({name,agentUid,skills:pinned}))}
    }finally{this.installing.delete(family)}
  }
}
