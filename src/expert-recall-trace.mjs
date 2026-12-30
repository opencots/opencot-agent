// SPDX-License-Identifier: MIT
// Owner only. Keep opaque references to the selection made at dispatch,
// never a second copy of a prompt, note, journal or review. Resolve a label
// only if that exact source is still visible in the same memory scope.
import {createHash,randomUUID} from 'node:crypto'
import {safeMemory} from './memory-signal.mjs'

const digest=value=>createHash('sha256').update(JSON.stringify(value)).digest('hex')
const sources=new Set(['preference','journal','project','review','expert','workspace'])
const duration=60*60*1000
const limit=12

function summary(text){
  if(!safeMemory(text)||!safeMemory(text.normalize('NFKC'))||
    /[\\/@]|[\w-]{24,}|凭证|敏感|账号|帐号|手机号码|住址|邮箱|电话|证件|登录|-----BEGIN|private key|access key|passwd|credential|\bpin\b|\bssh-|\d+\.\d+\.\d+\.\d+/iu.test(text))return ''
  return text.length>96?text.slice(0,95)+'…':text
}

function key(kind,ref,text){
  return digest([kind,ref,text])
}

export class ExpertRecallTrace{
  #pending=new Map()
  constructor(db){
    this.db=db
    db.exec('CREATE TABLE IF NOT EXISTS expert_recall_calls(scope TEXT,id TEXT,at INTEGER,via TEXT,refs TEXT,PRIMARY KEY(scope,id))')
  }
  // The desktop read and commit RPCs are separated by a local model run.
  // Older clients can save their journals but cannot prove a selection.
  begin(scope,input,refs){
    if(typeof input.session!=='string'||!input.session||input.session.length>180)return
    const now=Date.now()
    for(const [id,p] of this.#pending)if(p.expires<=now)this.#pending.delete(id)
    if(this.#pending.size>=256)this.#pending.delete(this.#pending.keys().next().value)
    const id=randomUUID()
    this.#pending.set(id,{expires:now+duration,refs,match:digest([scope,input.revision,input.session,input.prompt])})
    return id
  }
  finish(scope,input,run){
    const saved=this.#pending.get(input.traceId)
    if(!saved||saved.expires<=Date.now()||saved.match!==digest([scope,input.revision,input.session,input.prompt]))return
    this.#pending.delete(input.traceId)
    this.record(scope,run,'desktop',saved.refs)
  }
  record(scope,run,via,refs){
    if(!scope||!run||!refs)return
    const id=digest([scope,run]).slice(0,16)
    this.db.prepare('INSERT OR IGNORE INTO expert_recall_calls VALUES(?,?,?,?,?)')
      .run(scope,id,Date.now(),via,JSON.stringify(refs))
    this.db.prepare('DELETE FROM expert_recall_calls WHERE scope=? AND rowid NOT IN ('+
      'SELECT rowid FROM expert_recall_calls WHERE scope=? ORDER BY rowid DESC LIMIT ?)')
      .run(scope,scope,limit)
  }
  history(scope,getSources){
    const rows=this.db.prepare('SELECT id,at,via,refs FROM expert_recall_calls WHERE scope=? ORDER BY rowid DESC LIMIT ?')
      .all(scope,limit)
    if(!rows.length)return []
    const labels=new Map()
    getSources((kind,ref,text)=>labels.set(key(kind,ref,text),summary(text)))
    return rows.map(({id,at,via,refs})=>({id,at,via,entries:JSON.parse(refs)
      .filter(([kind,ref])=>sources.has(kind)&&/^[0-9a-f]{8,10}$/.test(ref))
      .map(([kind,ref,k])=>({kind,ref,summary:labels.get(k)??''}))}))
  }
}

export function recallRefs(notes,memory){
  const refs=[]
  for(const {id,body} of notes)refs.push(['preference',id,key('preference',id,body)])
  for(const {kind,ref,text} of memory.selected)refs.push([kind,ref,key(kind,ref,text)])
  return refs
}
