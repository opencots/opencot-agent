// SPDX-License-Identifier: MIT
import {createHash} from 'node:crypto'

const short=(parts,n)=>createHash('sha256').update(JSON.stringify(parts)).digest('hex').slice(0,n)
const channels=new Set(['desktop','paired','local'])
const states=new Set(['accepted','outbound','external','pending','applying','verifying','rolling-back','done',
  'rejected','aborted','failed','expired','conflict','rolled-back','rollback-conflict','unknown'])
const steps=['started','sent','decision']

// A code identifies an authenticated browser registration or this instance's
// local workbench. It is a display label only, never a credential or a claim
// about hardware. No user agent, IP, account, raw ID or grant enters history.
export function changeDevice(instance,channel,device){
  if(!instance||!channels.has(channel)||typeof device!=='string'||!/^[a-f0-9]{16}$/.test(device))return
  return {channel,code:short(['change-device-v1',instance,channel,device],8).toUpperCase()}
}

export function projectDevice(value){
  if(channels.has(value?.channel)&&typeof value.code==='string'&&/^[A-F0-9]{8}$/.test(value.code))
    return {channel:value.channel,code:value.code}
}

const isRef=value=>typeof value==='string'&&/^[a-f0-9]{12}$/.test(value)
export function projectAudit(value){
  if(!isRef(value?.ref)||!states.has(value.state))return
  const result={ref:value.ref,state:value.state}
  if(isRef(value.revision))result.revision=value.revision
  if(['approve-change','reject-change'].includes(value.choice))result.choice=value.choice
  for(const step of steps){
    const device=projectDevice(value[step]),at=value[step]?.at
    if(device&&Number.isSafeInteger(at)&&at>0&&at<=8640000000000000)result[step]={...device,at}
  }
  return result
}

export class ChangeAudit{
  constructor(db,profile){
    this.db=db
    this.profile=profile
    // Side table keeps older Runtimes able to read, write, and recover
    // their original journals after a rollback. Never infer legacy actors.
    db.exec('CREATE TABLE IF NOT EXISTS project_change_origins('+
      'profile TEXT NOT NULL,id TEXT NOT NULL,step TEXT NOT NULL,channel TEXT NOT NULL,code TEXT NOT NULL,at INTEGER NOT NULL,'+
      'PRIMARY KEY(profile,id,step),FOREIGN KEY(profile,id) REFERENCES project_changes(profile,id) ON DELETE CASCADE)')
    this.insert=db.prepare('INSERT INTO project_change_origins(profile,id,step,channel,code,at) VALUES(?,?,?,?,?,?)')
    db.exec('CREATE INDEX IF NOT EXISTS project_changes_history ON project_changes(profile,session,scope)')
    const query=filter=>db.prepare('SELECT p.id,p.state,p.revision,p.decision,o.step,o.channel,o.code,o.at FROM '+
      '(SELECT rowid AS seq,id,profile,state,revision,decision FROM project_changes WHERE profile=? AND session=? AND scope=? '+
      filter+') p LEFT JOIN project_change_origins o USING(profile,id) ORDER BY p.seq DESC')
    this.list=query('ORDER BY rowid DESC LIMIT 20')
    this.single=query('AND id=?')
  }
  // Exactly the request winning the underlying transition records its
  // origin. A crash, duplicate delivery or secondary device cannot replace it.
  record(id,step,origin,transition){
    const device=projectDevice(origin)
    if(!device||!steps.includes(step))throw Error('Missing authenticated change origin.')
    const at=Date.now()
    this.db.exec('SAVEPOINT change_origin')
    try{
      transition(at)
      this.insert.run(this.profile,id,step,device.channel,device.code,at)
      this.db.exec('RELEASE change_origin')
    }catch(error){
      this.db.exec('ROLLBACK TO change_origin; RELEASE change_origin')
      throw error
    }
  }
  recent(session,scope,id){
    const history=new Map()
    const rows=id===undefined?this.list.all(this.profile,session,scope):this.single.all(this.profile,session,scope,id)
    for(const row of rows){
      if(!history.has(row.id))history.set(row.id,{
        ref:short(['change-ref-v1',this.profile,row.id],12),state:row.state,
        revision:row.revision?.slice(0,12),choice:row.decision
      })
      if(steps.includes(row.step))history.get(row.id)[row.step]={channel:row.channel,code:row.code,at:row.at}
    }
    return history
  }
}
