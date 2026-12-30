// SPDX-License-Identifier: MIT
import {createHmac,randomBytes} from 'node:crypto'
import {join} from 'node:path'
import {DatabaseSync} from 'node:sqlite'
import {peerGrant} from './remote-peer.mjs'

const hex=n=>randomBytes(n).toString('hex')
const ttl=10*60_000
const stale=()=>Error('手机登记已过期或发生变化，请刷新后重试。')
const digest=(config,...parts)=>createHmac('sha256',config.secret)
  .update(JSON.stringify([config.agent,config.owner,...parts])).digest('hex')

// Only the host can mint a device identity. The signaling device tag is an
// index, not a credential. The extra browser secret travels inside WebRTC,
// never in the portal token, link, local roster, backup or receipt.
export class PublicPhones{
  constructor(home,remote,getComputer){
    this.home=home
    this.remote=remote
    this.getComputer=getComputer
    this.peers=new Map()
  }
  get store(){
    if(!this.db){
      const db=new DatabaseSync(join(this.home,'public-phones.sqlite'))
      try{
        db.exec(`CREATE TABLE IF NOT EXISTS phones(
          epoch INTEGER PRIMARY KEY AUTOINCREMENT, scope TEXT, id TEXT UNIQUE,
          verifier TEXT UNIQUE, code TEXT, state TEXT, created INTEGER, seen INTEGER);
          CREATE INDEX IF NOT EXISTS phones_state ON phones(scope,state);
           CREATE TABLE IF NOT EXISTS phone_projects(owner TEXT,device TEXT,epoch INTEGER,project TEXT,scope TEXT,session TEXT,
           reference TEXT,PRIMARY KEY(owner,device,epoch,project));
          CREATE TABLE IF NOT EXISTS phone_notices(
          scope TEXT PRIMARY KEY,route TEXT,quiet TEXT,zone TEXT,revision TEXT,dispatch TEXT,queued INTEGER,at INTEGER)`)
      }catch(error){db.close();throw error}
      this.db=db
    }
    return this.db
  }
  scope(){
    const cfg=this.remote.config
    if(!cfg||cfg.invalid)return
    return digest(cfg,'phones')
  }
  clear(){
    this.peers.clear()
  }
  disconnect(id){
    for(const [grant,peer] of this.peers)if(peer.id===id){
      delete peer.id
      try{this.remote.peer?.disconnect?.(grant)}catch{/* Authorization is already invalid. */}
    }
  }
  close(){
    this.clear()
    this.db?.close()
    this.db=undefined
  }
  // grant.id is unique per signed SDP exchange. Never promote a pending
  // channel in place or accept a different credential on an open channel.
  pair(proof,key,now=Date.now()){
    const cfg=this.remote.config
    const grant=cfg?.enabled&&peerGrant(proof,cfg)
    if(grant?.kind!=='peer'||typeof key!=='string'||!/^[a-f0-9]{64}$/.test(key))return {state:'denied'}
    for(const [id,row] of this.peers)if(row.until<=now)this.peers.delete(id)
    if(this.peers.has(grant.id)||this.peers.size>=512)return {state:'denied'}
    const scope=this.scope(),db=this.store
    const verifier=digest(cfg,'credential',grant.device,key)
    const peer={scope,proof,until:grant.until*1000}
    this.peers.set(grant.id,peer)
    db.prepare("DELETE FROM phones WHERE scope=? AND state='pending' AND created<=?").run(scope,now-ttl)
    const row=db.prepare('SELECT * FROM phones WHERE scope=? AND verifier=?').get(scope,verifier)
    if(row?.state==='revoked')return {state:'revoked'}
    if(row?.state==='approved'){
      Object.assign(peer,{id:row.id,epoch:row.epoch})
      db.prepare('UPDATE phones SET seen=? WHERE epoch=?').run(now,row.epoch)
      return {state:'approved'}
    }
    if(row?.state==='pending')return {state:'pending',code:row.code}
    if(db.prepare("SELECT count(*) AS n FROM phones WHERE scope=? AND state='pending'").get(scope).n>=16)
      return {state:'full'}
    let code
    do{code=hex(4).toUpperCase()}while(db.prepare('SELECT 1 FROM phones WHERE scope=? AND code=?').get(scope,code))
    db.prepare("INSERT INTO phones(scope,id,verifier,code,state,created,seen) VALUES(?,?,?,?,'pending',?,?)")
      .run(scope,hex(8),verifier,code,now,now)
    return {state:'pending',code}
  }
  authorize(proof,device,method){
    const cfg=this.remote.config
    const grant=cfg?.enabled&&peerGrant(proof,cfg)
    const peer=this.peers.get(grant?.id)
    if(grant?.kind!=='peer'||grant.device!==device||!peer?.id||peer.proof!==proof||!['chat','conversation'].includes(method))
      throw Error('Phone access changed.')
    const verify=()=>{
      if(cfg!==this.remote.config||!cfg.enabled||this.peers.get(grant.id)!==peer||peer.until<=Date.now()||
        !this.store.prepare("SELECT 1 FROM phones WHERE scope=? AND epoch=? AND id=? AND state='approved'")
          .get(peer.scope,peer.epoch,peer.id))throw Error('Phone access changed.')
    }
    verify()
    const now=Date.now()
    this.store.prepare('UPDATE phones SET seen=? WHERE epoch=? AND seen<?').run(now,peer.epoch,now-15000)
    return {device:peer.id,verify}
  }
  view(now=Date.now()){
    const scope=this.scope()
    if(!scope)return []
    return this.store.prepare(`SELECT id,epoch,state,code,created,seen FROM phones WHERE scope=?
      AND (state!='pending' OR created>?) ORDER BY state='pending' DESC,state='approved' DESC,epoch DESC LIMIT 96`)
      .all(scope,now-ttl)
  }
  manage(action,{id,epoch,code}={},now=Date.now()){
    const scope=this.scope()
    if(!scope||typeof id!=='string'||!Number.isSafeInteger(epoch))throw stale()
    const db=this.store
    if(action==='approve'){
      if(!this.remote.config.enabled||typeof code!=='string'||
          db.prepare("SELECT count(*) AS n FROM phones WHERE scope=? AND state='approved'").get(scope).n>=64||
          !db.prepare("UPDATE phones SET state='approved',code=NULL WHERE scope=? AND id=? AND epoch=? AND state='pending' AND code=? AND created>?")
            .run(scope,id,epoch,code,now-ttl).changes)throw stale()
    }else if(action==='revoke'){
      if(!db.prepare("UPDATE phones SET state='revoked',code=NULL WHERE scope=? AND id=? AND epoch=? AND state IN ('pending','approved')")
        .run(scope,id,epoch).changes)throw stale()
      this.disconnect(id)
      db.prepare('DELETE FROM phone_projects WHERE owner=? AND device=? AND epoch=?').run(scope,id,epoch)
      const phone=this.getComputer?.()
      if(phone?.active?.device===id)phone.revoke()
      // Older retired credentials can at most create a fresh pending request.
      db.prepare("DELETE FROM phones WHERE scope=? AND state='revoked' AND epoch NOT IN (SELECT epoch FROM phones WHERE scope=? AND state='revoked' ORDER BY epoch DESC LIMIT 128)").run(scope,scope)
    }else throw stale()
    return {ok:true}
  }
}
