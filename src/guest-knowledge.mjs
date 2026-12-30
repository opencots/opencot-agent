// SPDX-License-Identifier: MIT
// A local owner publishes an immutable selection of indexed SAG2 documents.
// The service never opens the desktop database or a path supplied by a peer.
import {createHash,randomUUID} from 'node:crypto'
import {createRequire} from 'node:module'
import {closeSync,existsSync,fstatSync,lstatSync,openSync,readFileSync,realpathSync} from 'node:fs'
import {isAbsolute,join,relative,resolve,sep} from 'node:path'

const require=createRequire(import.meta.url)
const hash=data=>createHash('sha256').update(data).digest('hex')
const uuid=value=>typeof value==='string'&&/^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i.test(value)
const sourceId=value=>typeof value==='string'&&/^ksrc_[a-f0-9]{12}$/.test(value)
const digest=value=>typeof value==='string'&&/^[a-f0-9]{64}$/.test(value)
const name=value=>typeof value==='string'&&value.trim()===value&&value.length>0&&value.length<=128&&!/[\p{C}\\/]/u.test(value)
const fields=(value,keys)=>value&&typeof value==='object'&&!Array.isArray(value)&&Object.keys(value).every(k=>keys.includes(k))
const check=(ok,reason='已授权的客服知识库已变更或不可用，请在本机重新核对。')=>{if(!ok)throw Error(reason)}
const budget=256*1024
const checkSize=data=>check(Buffer.byteLength(JSON.stringify(data))<=budget,'请缩小客服资料范围，单次发布上限为 256 KiB。')
function selection(ids){
  check(Array.isArray(ids)&&ids.length&&ids.length<=16&&ids.every(sourceId)&&new Set(ids).size===ids.length)
  return [...ids].sort()
}
function pathOf(input){
  check(typeof input==='string')
  const path=input.replace(/^[\\/]{2}\?[\\/](?=[a-z]:[\\/])/i,'')
  check(isAbsolute(path)&&!/^[/\\]{2}/.test(path)&&!path.includes('\0')&&relative(realpathSync.native(path),path)==='')
  return resolve(path)
}
function child(root,path){
  const rel=relative(root,path)
  check(rel&&!isAbsolute(rel)&&rel.split(sep).every(part=>!part.startsWith('.')&&!part.includes(':')))
}
function file(path,maxBytes){
  const before=lstatSync(pathOf(path),{bigint:true})
  check(before.isFile()&&before.nlink===1n&&before.size<=maxBytes)
  const fd=openSync(path,'r')
  try{
    const after=fstatSync(fd,{bigint:true})
    check(after.ino===before.ino&&after.dev===before.dev&&after.size===before.size&&after.nlink===1n)
    return readFileSync(fd)
  }finally{closeSync(fd)}
}
function readDatabase(path){
  const stat=lstatSync(pathOf(path))
  check(stat.isFile()&&stat.nlink===1)
  const {DatabaseSync}=require('node:sqlite')
  const db=new DatabaseSync(path,{readOnly:true})
  db.exec('PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN')
  return db
}

function readExpert(runtime,root,workspaceId,expertUid,ids){
  check(uuid(expertUid))
  const row=runtime.prepare('SELECT agent_id FROM agent_identities WHERE uid=? AND workspace_id=? AND retired_at IS NULL').get(expertUid,workspaceId)
  return readSupportExpert(root,row?.agent_id,expertUid,ids)
}
export function readSupportExpert(root,alias,expertUid,ids){
  check(uuid(expertUid)&&typeof alias==='string'&&/^[\p{L}\p{N}_-][\p{L}\p{N}_.-]{0,159}$/u.test(alias)&&!alias.endsWith('.'))
  const raw=file(join(root,'.opencot','agents',alias,'AGENT.md'),128*1024)
  const doc=new TextDecoder('utf8',{fatal:true}).decode(raw).replaceAll('\r\n','\n')
  const end=doc.indexOf('\n---\n')
  check(doc.startsWith('---\n')&&end>4)
  const fields=new Map()
  for(const line of doc.slice(4,end).split('\n')){
    const match=/^([a-zA-Z0-9_-]+):[ \t]*(.*)$/.exec(line)
    check(match&&!fields.has(match[1]))
    fields.set(match[1],match[2].trim())
  }
  check(fields.get('permission')==='plan'&&fields.get('tools')==='knowledge_search'&&
    fields.get('skills')===''&&fields.get('plugins')==='none'&&fields.get('connectors')==='none'&&fields.get('intents')==='none')
  check(selection(fields.get('knowledge')?.split(/\s*,\s*/)).join()===selection(ids).join())
  return {expertUid,name:fields.get('name'),fingerprint:hash(raw),body:doc.slice(end+5).trim()}
}

function readSource(db,root,id,limits){
  const src=db.prepare("SELECT label,kind,location FROM knowledge_sources WHERE id=? AND enabled=1 AND status='ready'").get(id)
  check(src&&['folder','file'].includes(src.kind)&&name(src.label))
  const base=pathOf(src.location)
  child(root,base)
  check(src.kind==='folder'?lstatSync(base).isDirectory():lstatSync(base).isFile())
  const chunks=[]
  const docs=db.prepare('SELECT id,uri,status,content_hash FROM knowledge_documents WHERE source_id=? ORDER BY id LIMIT 1025').all(id)
  check(docs.length>0&&docs.length<=1024)
  const read=db.prepare('SELECT ordinal,content,content_hash FROM knowledge_chunks WHERE document_id=? ORDER BY ordinal')
  for(const doc of docs){
    check(doc.status==='ready'&&digest(doc.content_hash))
    const path=pathOf(doc.uri)
    if(src.kind==='folder')child(base,path)
    else check(relative(base,path)==='')
    const bytes=file(path,16*1024*1024)
    limits.bytes+=bytes.length
    check(limits.bytes<=64*1024*1024&&hash(bytes)===doc.content_hash)
    let ordinal=0
    for(const chunk of read.iterate(doc.id)){
      check(chunk.ordinal===ordinal++&&chunk.content_hash===doc.content_hash)
      check(++limits.count<=1024)
      limits.text+=Buffer.byteLength(chunk.content)
      check(limits.text<=budget,'请缩小客服资料范围，单次发布上限为 256 KiB。')
      const ref=hash(JSON.stringify([id,doc.id,doc.content_hash,chunk.ordinal])).slice(0,16)
      chunks.push({ref,text:chunk.content})
    }
    check(ordinal>0)
  }
  return {id,name:src.label,chunks}
}

export function guestDirectoryIdentity(workspaceId,registration,root){
  const stat=lstatSync(root,{bigint:true})
  return hash([workspaceId,registration,root,stat.dev,stat.ino,stat.birthtimeNs].join('\0'))
}
function registered(runtime,workspaceId){
  check(uuid(workspaceId))
  const ws=runtime.prepare('SELECT w.name,w.root_path,c.registration_id FROM workspaces w JOIN workspace_claims c ON w.id=c.workspace_id WHERE w.id=?').get(workspaceId)
  check(ws&&uuid(ws.registration_id))
  const root=pathOf(ws.root_path)
  const meta=JSON.parse(file(join(root,'.opencot','workspace.json'),65536))
  check(meta.id===workspaceId&&meta.registrationId===ws.registration_id&&relative(root,pathOf(meta.rootPath))==='')
  return {root,name:ws.name,identity:guestDirectoryIdentity(workspaceId,ws.registration_id,root)}
}

// Run only on the desktop, where the owner has chosen explicit source IDs.
// A shared index has no workspace column: require a registered root, a
// matching marker and canonical files strictly inside that workspace.
export function makeGuestSnapshot({profileDir,workspaceId,sourceIds,expertUid,expertWorkspaceId}){
  const ids=selection(sourceIds)
  check(uuid(workspaceId))
  const profile=pathOf(profileDir)
  let runtime,db
  try{
    const desktop=join(profile,'opencot.db')
    runtime=readDatabase(existsSync(desktop)?desktop:join(profile,'runtime.sqlite'))
    const {root,name:workspaceName,identity}=registered(runtime,workspaceId)
    const snapshot={version:1,workspaceId,workspaceName,identity}
    if(expertUid!==undefined){
      const home=expertWorkspaceId===undefined?workspaceId:expertWorkspaceId
      snapshot.expert=readExpert(runtime,home===workspaceId?root:registered(runtime,home).root,home,expertUid,ids)
      if(expertWorkspaceId!==undefined)snapshot.expert.workspaceId=home
    }
    db=readDatabase(join(profile,'knowledge.sqlite'))
    const limits={bytes:0,text:0,count:0}
    snapshot.sources=ids.map(id=>readSource(db,root,id,limits))
    validate(snapshot)
    return snapshot
  }finally{db?.close();runtime?.close()}
}

function validate(snapshot){
  // Do not accidentally persist a complete desktop export, file paths,
  // credentials or model settings alongside the approved evidence.
  check(fields(snapshot,['version','workspaceId','workspaceName','identity','expert','sources'])&&
    snapshot.version===1&&uuid(snapshot.workspaceId)&&name(snapshot.workspaceName)&&digest(snapshot.identity))
  checkSize(snapshot)
  const {expert,sources}=snapshot
  if(expert!==undefined)check(fields(expert,['expertUid','name','fingerprint','body','workspaceId'])&&
    (expert.workspaceId===undefined||uuid(expert.workspaceId))&&
    uuid(expert.expertUid)&&name(expert.name)&&digest(expert.fingerprint)&&
    typeof expert.body==='string'&&expert.body.trim().length&&expert.body.length<=16000)
  check(Array.isArray(sources))
  selection(sources.map(s=>s?.id))
  const refs=new Set()
  for(const source of sources){
    check(fields(source,['id','name','chunks'])&&name(source.name)&&Array.isArray(source.chunks)&&source.chunks.length)
    for(const item of source.chunks){
      check(fields(item,['ref','text'])&&typeof item.ref==='string'&&/^[a-f0-9]{16}$/.test(item.ref)&&!refs.has(item.ref)&&refs.size<1024)
      check(typeof item.text==='string'&&item.text.trim()&&item.text.length<=8192&&!item.text.includes('\0'))
      refs.add(item.ref)
    }
  }
}
function table(tasks){
  check(typeof tasks?.profile==='string'&&tasks.profile.length)
  tasks.db.exec('CREATE TABLE IF NOT EXISTS guest_knowledge(profile TEXT, workspace TEXT, salt TEXT NOT NULL, payload TEXT NOT NULL, PRIMARY KEY(profile,workspace))')
  return tasks.db
}
function describe(profile,row){
  const value=JSON.parse(row.payload)
  validate(value)
  check(value.workspaceId===row.workspace)
  const {workspaceId,workspaceName,sources,expert}=value
  const revision=hash(JSON.stringify([profile,row.salt,row.payload]))
  const binding={workspaceId,workspaceName,revision,sourceIds:sources.map(s=>s.id),sourceNames:sources.map(s=>s.name)}
  if(expert)Object.assign(binding,{expertUid:expert.expertUid,expertName:expert.name,label:expert.name})
  if(expert?.workspaceId)binding.expertWorkspaceId=expert.workspaceId
  return {binding,value}
}

// Only the local supervisor IPC may invoke these writes. An identical retry
// is idempotent. Revoke + republish must invalidate even a byte-identical ACL.
export function publishGuestKnowledge(tasks,snapshot){
  validate(snapshot)
  const db=table(tasks)
  const row=db.prepare('INSERT INTO guest_knowledge(profile,workspace,salt,payload) VALUES(?,?,?,?) '+
    'ON CONFLICT(profile,workspace) DO UPDATE SET salt=CASE WHEN payload=excluded.payload THEN salt ELSE excluded.salt END,payload=excluded.payload '+
    'RETURNING workspace,salt,payload').get(tasks.profile,snapshot.workspaceId,randomUUID(),JSON.stringify(snapshot))
  return describe(tasks.profile,row).binding
}
export function revokeGuestKnowledge(tasks,workspaceId){
  check(uuid(workspaceId))
  return table(tasks).prepare('DELETE FROM guest_knowledge WHERE profile=? AND workspace=?').run(tasks.profile,workspaceId).changes===1
}
export function listGuestKnowledge(tasks,workspaceName){
  const output=[]
  for(const row of table(tasks).prepare('SELECT workspace,salt,payload FROM guest_knowledge WHERE profile=? ORDER BY workspace').iterate(tasks.profile)){
    const {binding}=describe(tasks.profile,row)
    if(workspaceName===undefined||binding.workspaceName.toLowerCase()===workspaceName.trim().toLowerCase())output.push(binding)
  }
  return output
}
export function authorizedGuestSnapshot(tasks,scope){
  check(uuid(scope?.workspaceId)&&digest(scope.revision))
  const row=table(tasks).prepare('SELECT workspace,salt,payload FROM guest_knowledge WHERE profile=? AND workspace=?').get(tasks.profile,scope.workspaceId)
  check(row)
  const {binding,value}=describe(tasks.profile,row)
  check(binding.revision===scope.revision&&binding.expertUid===scope.expertUid&&binding.expertWorkspaceId===scope.expertWorkspaceId&&
    selection(scope.sourceIds).join()===selection(binding.sourceIds).join())
  return value
}
export function guestExpert(tasks,binding){
  const {expert}=authorizedGuestSnapshot(tasks,binding)
  if(expert)return {expertUid:expert.expertUid,name:expert.name,body:expert.body}
}

// Revalidate the current immutable release once per review. Use the response
// solely to locate an exact span in the same public text the model could
// see. The review receives no question, guest profile or generated prose.
export function guestCitations(tasks,binding){
  const {sources}=authorizedGuestSnapshot(tasks,binding)
  return quote=>{
    if(typeof quote!=='string'||quote.length<2||quote.length>900)return
    let match
    for(const source of sources){
      for(const chunk of source.chunks){
        const text=chunk.text.slice(0,1800),start=text.indexOf(quote)
        if(start<0)continue
        // A historical receipt has no source selection id. Multiple matching
        // chunks cannot establish which source supplied the actual answer.
        if(match)return
        match={ref:chunk.ref,sourceId:source.id,text,ranges:[[start,start+quote.length]]}
      }
    }
    return match
  }
}

// Mirror SAG2's fast index tokenizer (individual Han characters, adjacent
// bigram queries). BM25 sees only a single, validated release. No raw FTS
// expressions, filenames or document IDs cross the visitor boundary.
function tokens(text,query){
  const terms=[]
  for(const [part] of text.toLowerCase().matchAll(/[\p{Script=Han}]+|(?:(?!\p{Script=Han})[\p{L}\p{N}]){2,}/gu)){
    if(!/\p{Script=Han}/u.test(part))terms.push(part)
    else if(!query)terms.push(...part)
    else {
      const chars=Array.from(part)
      for(let i=1;i<chars.length;i++)terms.push(chars[i-1]+' '+chars[i])
    }
  }
  return terms
}
export function searchGuestKnowledge(tasks,binding,query){
  const {sources}=authorizedGuestSnapshot(tasks,binding)
  check(typeof query==='string'&&query.length<=12000)
  const terms=[...new Set(tokens(query,true))].slice(0,48)
  if(!terms.length)return []
  const {DatabaseSync}=require('node:sqlite')
  const index=new DatabaseSync(':memory:')
  try{
    index.exec('CREATE VIRTUAL TABLE evidence USING fts5(body)')
    const insert=index.prepare('INSERT INTO evidence(rowid,body) VALUES(?,?)')
    const entries=[]
    for(const source of sources){
      for(const {ref,text} of source.chunks){
        const id=entries.push({text,sourceId:source.id,ref})
        insert.run(id,tokens(text,false).join(' '))
      }
    }
    const queryText=terms.map(t=>'"'+t+'"').join(' OR ')
    return index.prepare('SELECT rowid FROM evidence WHERE evidence MATCH ? ORDER BY bm25(evidence),rowid LIMIT 3')
      .all(queryText).map(row=>entries[row.rowid-1])
  }finally{index.close()}
}
