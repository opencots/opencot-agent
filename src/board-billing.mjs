// SPDX-License-Identifier: MIT
// The only input trusted as a debit is a sibling of payload.usage emitted by
// AccountPort. A serialized task reply, CLI estimate or provider JSON cannot
// carry this in-process capability. Replay the original run after a crash.
import {createHash} from 'node:crypto'
import {platformURL,validateSource} from './profile.mjs'
import {rejectedBeforeStream} from './board-auth-rejection.mjs'
import {usageCollector} from './route-usage.mjs'

const proof=Symbol('native account debit')
const amount=s=>typeof s==='string'&&/^(?:0|[1-9][0-9]{0,19})\.[0-9]{8}$/.test(s)
const units=s=>BigInt(s.replace('.',''))
const usd=n=>String(n/100000000n)+'.'+String(n%100000000n).padStart(8,'0')
const ceilMicros=n=>Number((n+99n)/100n)
const bill=(total,items,expected,complete)=>({version:1,currency:'USD',charge:items?usd(total):null,items,expected,complete})
export const routeIdentity=r=>createHash('sha256').update(JSON.stringify([r?.providerId,r?.baseUrl,r?.accountId,
  r?.model,r?.grant,r?.sha256])).digest('hex').slice(0,16)
export const accountRoute=r=>r?.auth==='account'&&r.baseUrl===platformURL&&typeof r.accountId==='string'&&
  /^[A-Za-z0-9_-]{1,128}$/.test(r.accountId)&&typeof r.model==='string'&&/^[\w.:/-]{1,128}$/.test(r.model)&&
  !['codex','claude'].includes(r.kind)

export function billingSchema(db){
  db.exec(`CREATE TABLE IF NOT EXISTS board_account_debits(
      owner TEXT NOT NULL,scope TEXT NOT NULL,job TEXT NOT NULL,event_hash TEXT NOT NULL,charge TEXT NOT NULL,
      PRIMARY KEY(owner,event_hash)) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS board_debit_job ON board_account_debits(owner,job);
    CREATE TABLE IF NOT EXISTS board_account_runs(
      owner TEXT NOT NULL,scope TEXT NOT NULL,job TEXT NOT NULL,run TEXT NOT NULL,session TEXT NOT NULL,
      PRIMARY KEY(owner,job),UNIQUE(owner,run));
    CREATE TABLE IF NOT EXISTS board_debit_retry(owner TEXT,job TEXT,delay INTEGER,next INTEGER,
      PRIMARY KEY(owner,job));
    CREATE TABLE IF NOT EXISTS board_debit_cursor(owner TEXT,job TEXT,event_hash TEXT,cursor TEXT,
      PRIMARY KEY(owner,job,event_hash));
    CREATE TRIGGER IF NOT EXISTS board_debit_complete AFTER DELETE ON board_account_runs BEGIN
      DELETE FROM board_debit_retry WHERE owner=old.owner AND job=old.job;
      DELETE FROM board_debit_cursor WHERE owner=old.owner AND job=old.job;
    END;
    CREATE TABLE IF NOT EXISTS board_account_corrections(owner TEXT,scope TEXT,round TEXT,job TEXT,at INTEGER,
      kind TEXT,original TEXT,current TEXT,UNIQUE(owner,job,current));`)
}

// Append a new view of the charges alongside the evidence frozen at close.
// Neither event identifiers nor wallet pages are part of the public audit.
export function recordCorrection(db,args,round,kind,original,current){
  if(!round||JSON.stringify(original)===JSON.stringify(current))return
  const [owner,scope,job]=args
  db.prepare('INSERT OR IGNORE INTO board_account_corrections VALUES(?,?,?,?,?,?,?,?)')
    .run(owner,scope,round,job,Date.now(),kind,JSON.stringify(original),JSON.stringify(current))
}

export function nativeUsage(route){
  return accountRoute(route)?accountMeter(route.model,routeIdentity(route)):usageCollector()
}
function accountMeter(model,identity){
  const meter=usageCollector(),seen=new Map(),entries=new Map()
  let conflict=false,missing=0,finished=false
  return {
    add(u,id,debit){
      const verified=debit?.version===1&&debit.pending!==true&&debit.currency==='USD'&&debit.model===model&&
        typeof debit.eventHash==='string'&&/^[a-f0-9]{64}$/.test(debit.eventHash)&&amount(debit.charge)&&debit.charge.length<=19
      const hash=verified?debit.eventHash:null
      const key=(typeof id==='string'&&id||Number.isSafeInteger(id))?String(id):null
      if(key!==null&&seen.has(key)){
        if(seen.get(key)!==hash||hash&&entries.get(hash)!==debit.charge)conflict=true
        return
      }
      if(key!==null)seen.set(key,hash)
      if(hash){
        if(entries.has(hash)){
          if(entries.get(hash)!==debit.charge)conflict=true
          return
        }
        entries.set(hash,debit.charge)
      }else missing++
      meter.add(u,id)
    },
    finish(){finished=true},
    result(){
      const result=meter.result()
      delete result.totalCost
      return {...result,[proof]:{model,identity,entries,missing,finished,conflict}}
    }
  }
}

export function bindAccountRun(db,owner,scope,job,run,session,route){
  if(!accountRoute(route))return
  const row=db.prepare("SELECT route FROM board_calls WHERE owner=? AND scope=? AND job=? AND status='reserved'").get(owner,scope,job)
  if(!row)return
  const reserved=JSON.parse(row.route)
  if(reserved.accountBilling!==1||reserved.identity!==routeIdentity(route)||reserved.model!==route.model||
     reserved.accountOrigin&&reserved.accountOrigin!==(route.desktop?'desktop':'agent')||
     typeof run!=='string'||!run||typeof session!=='string'||!session)return
  db.prepare('INSERT INTO board_account_runs(owner,scope,job,run,session) VALUES (?,?,?,?,?)')
    .run(owner,scope,job,run,session)
}

// Never let a retry or replay charge another card for the same ledger event.
// Keep insertion of event identities and the visible call summary atomic.
export function settleBilling(db,owner,scope,job,route,usage,save,replayed=false){
  if(route.accountBilling!==1)return save()
  const p=usage?.[proof]
  const valid=p?.identity===route.identity&&p.model===route.model&&!p.conflict
  const args=[owner,scope,job]
  db.exec('SAVEPOINT board_billing')
  try{
    let conflict=false
    if(valid){
      const insert=db.prepare('INSERT OR IGNORE INTO board_account_debits(owner,scope,job,event_hash,charge) VALUES(?,?,?,?,?)')
      for(const [hash,charge] of p.entries){
        if(!insert.run(...args,hash,charge).changes){
          const old=db.prepare('SELECT scope,job,charge FROM board_account_debits WHERE owner=? AND event_hash=?').get(owner,hash)
          if(old?.scope!==scope||old.job!==job||old.charge!==charge)conflict=true
        }
      }
    }
    const rows=db.prepare('SELECT event_hash,charge FROM board_account_debits WHERE owner=? AND scope=? AND job=?').all(...args)
    const total=rows.reduce((n,r)=>n+units(r.charge),0n)
    // A shorter replay must not turn a partially observed multi-call run into
    // a fully reconciled one. Never shrink the known receipt count.
    const prior=JSON.parse(db.prepare("SELECT usage FROM board_calls WHERE owner=? AND scope=? AND job=?").get(...args)?.usage??'{}').accountDebit
    const expected=Math.max(1,prior?.expected??0,rows.length,valid?p.entries.size+p.missing:0)
    const complete=!!(valid&&p.finished&&!conflict&&!p.missing&&rows.length===expected&&rows.every(r=>p.entries.has(r.event_hash)))
    const accountDebit=bill(total,rows.length,expected,complete)
    const changed=save(accountDebit)
    if(!changed.changes)throw Error('扣费记录已变化。')
    if(replayed||prior)recordCorrection(db,args,route.round,'automatic',{accountDebit:prior},{accountDebit})
    if(complete)db.prepare('DELETE FROM board_account_runs WHERE owner=? AND scope=? AND job=?').run(...args)
    db.exec('RELEASE board_billing')
    return changed
  }catch(e){
    db.exec('ROLLBACK TO board_billing; RELEASE board_billing')
    throw e
  }
}

function aggregate(rows,totals){
  let total=0n,items=0,expected=0,complete=true,covered=0n,manualTotal=0n,manualCount=0,unresolved=0
  for(const row of rows){
    if(row.rejected===1&&row.debit===null&&row.manual===null){
      totals.unknown--
      totals.heldMicros-=row.held
      totals.accountRejected=(totals.accountRejected??0)+1
      continue
    }
    const debit=JSON.parse(row.debit??'null')
    const valid=debit?.version===1&&debit.currency==='USD'&&Number.isSafeInteger(debit.items)&&debit.items>=0&&
      Number.isSafeInteger(debit.expected)&&debit.expected>=Math.max(1,debit.items)
    const value=valid&&debit.items&&amount(debit.charge)?units(debit.charge):null
    expected+=valid?debit.expected:1
    if(value!==null){total+=value;items+=debit.items}
    const automatic=value!==null&&debit.complete===true&&debit.items===debit.expected
    const review=JSON.parse(row.manual??'null')
    const manual=valid&&debit.items===0&&debit.expected===1&&review?.method==='owner'&&
      review.version===1&&review.currency==='USD'&&amount(review.charge)
    if(!automatic)complete=false
    if(manual){
      manualTotal+=units(review.charge)
      manualCount++
    }
    if(automatic||manual){
      if(totals){
        totals.unknown--
        totals.heldMicros-=row.held
      }
    }else{
      unresolved++
      const held=BigInt(row.held??0)*100n
      if(value!==null)covered+=value<held?value:held
    }
  }
  if(totals&&manualCount){
    totals.manualDebit=bill(manualTotal,manualCount,manualCount,true)
    totals.reconciledDebit=bill(total+manualTotal,items+manualCount,expected,unresolved===0)
  }
  if(totals){
    totals.spentMicros=Math.min(Number.MAX_SAFE_INTEGER,totals.reportedMicros+Number((total+manualTotal)/100n))
    totals.settlement={automatic:items,manual:manualCount,pending:expected-items-manualCount,complete:totals.unknown===0}
  }
  return {debit:expected?bill(total,items,expected,complete):undefined,micros:ceilMicros(total+manualTotal-covered)}
}

// Record the assignment before the request leaves the board. A later team
// rebind or model change must not relabel a previous call. Model output and
// incoming chat metadata never supply a charge or a stage.
export function costAssignment(board,job,uid){
  const role=board.team?.crew?.roles.find(r=>r.uid===uid)?.roleName
  const stage=job.op==='probe'?'probe':job.id.endsWith('/review')||job.op==='review'?'review':
    ['plan','member','review','report'].includes(job.leadStage)?job.leadStage:
    job.op==='plan'?'plan':job.card?'member':'other'
  const kind=['decision','code','analysis','test','review','report','plan'].includes(job.developmentKind)?job.developmentKind:undefined
  return {stage,...(kind?{developmentKind:kind}:{}),...(role?{role}:{}),...(board.round?{round:board.round}:{})}
}

function summarize(rows){
  const totals={calls:rows.length,unknown:0,heldMicros:0,reportedMicros:0}
  const account=[]
  for(const row of rows){
    if(row.route.accountBilling===1)account.push(row)
    if(row.charge==null){
      totals.unknown++
      totals.heldMicros+=row.held
    }else totals.reportedMicros+=row.charge
  }
  const {debit,micros}=aggregate(account,totals)
  if(debit)totals.accountDebit=debit
  totals.micros=Math.min(Number.MAX_SAFE_INTEGER,totals.reportedMicros+totals.heldMicros+micros)
  return totals
}

// Project, conversation and Crew views share these reservations. Aggregate
// every call in this round, independently of the rolling 40-row UI window.
// A legacy row with no round uses the board's original reservation order.
export function roundLedger(db,owner,scope,board,exact=false){
  const {used,round,team}=board
  if(!Number.isInteger(used)||used<0||used>100)return
  const rows=db.prepare(`SELECT route,uid,held,charge,json_extract(usage,'$.accountDebit') debit,json_extract(usage,'$.manualDebit') manual,
    (status='failed' AND charge IS NULL AND json_extract(usage,'$.dispatch')='account-rejected') rejected
    FROM board_calls WHERE owner=? AND scope=? ${exact?"AND json_extract(route,'$.round')=? ORDER BY rowid DESC LIMIT 101":"ORDER BY rowid DESC LIMIT ?"}`)
    .all(owner,scope,exact?round:used)
  const groups=new Map()
  for(const row of rows.reverse()){
    const route=row.route=JSON.parse(row.route)
    if(route.round&&route.round!==round)return
    const stage=route.stage??(route.probe?'probe':'other')
    const {identity,model,provider,role}=route
    const key=JSON.stringify([stage,row.uid,role,identity])
    if(!groups.has(key))groups.set(key,{stage,role,provider,model,rows:[]})
    groups.get(key).rows.push(row)
  }
  if(!exact&&rows.length!==used||rows.length>100)return
  return {...summarize(rows),limit:team?.budget,softMicros:team?.softMicros??0,
    breakdown:[...groups.values()].map(({rows,...group})=>({...group,...summarize(rows)}))}
}

export function dailyCosts(db,owner,day){
  const totals=db.prepare(`SELECT COUNT(*) calls,COALESCE(SUM(charge),0) reportedMicros,
    COALESCE(SUM(held) FILTER(WHERE charge IS NULL),0) heldMicros,
    COUNT(*) FILTER(WHERE charge IS NULL) unknown FROM board_calls WHERE owner=? AND day=?`).get(owner,day)
  const rows=db.prepare(`SELECT held,json_extract(usage,'$.accountDebit') debit,json_extract(usage,'$.manualDebit') manual,
    (status='failed' AND charge IS NULL AND json_extract(usage,'$.dispatch')='account-rejected') rejected FROM board_calls
    WHERE owner=? AND day=? AND json_extract(route,'$.accountBilling')=1`).all(owner,day)
  const {debit,micros}=aggregate(rows,totals)
  if(debit)totals.accountDebit=debit
  // Only the legacy budget counter rounds up. A hold and its partial debit
  // overlap. Never count both towards the spending limit.
  totals.micros=Math.min(Number.MAX_SAFE_INTEGER,totals.reportedMicros+totals.heldMicros+micros)
  return totals
}

export function walletMatch(row,model,u){
  return row?.model===model&&typeof row.eventHash==='string'&&/^[a-f0-9]{64}$/.test(row.eventHash)&&
    amount(row.charge)&&row.charge.length<=19&&[row.prompt,row.completion,row.cached].every(n=>Number.isSafeInteger(n)&&n>=0)&&
    row.cached<=row.prompt&&row.prompt===u?.inputTokens&&row.completion===u.outputTokens&&row.cached===u.cacheReadTokens
}

// Wallet pages are private to this pass. The active account, desktop grant
// and original model route must match, including when another tab switched
// the default model. Never consult an unrelated fallback provider.
export function accountWallet(core,profiles=[],verify=()=>{}){
  const source=core.config
  const identity=source?.accountId,desktop=!!source?.desktop
  const routes=[source,...profiles]
  const pages=new Map()
  const valid=route=>accountRoute(core.config)&&core.config.accountId===identity&&!!core.config.desktop===desktop&&
    (!route.accountOrigin||route.accountOrigin===(desktop?'desktop':'agent'))&&
    routes.some(r=>accountRoute(r)&&r.model===route.model&&r.accountId===identity&&!!r.desktop===desktop&&routeIdentity(r)===route.identity)
  return async(route,stop,scan)=>{
    if(!valid(route))return
    let before=scan?.before
    const rows=[]
    for(let i=0;i<(scan?3:12);i++){
      verify()
      if(!valid(route)||pages.size>=12&&!pages.has(before))return
      const page=pages.get(before)??(await core.balance(before))?.usage
      verify()
      if(!valid(route)||page?.currency!=='USD'||!Array.isArray(page.items))return
      pages.set(before,page)
      rows.push(...page.items)
      if(!page.next||stop(page.items)){
        scan?.move(null)
        return rows
      }
      if(typeof page.next!=='string'||!/^[\w.:-]{1,160}$/.test(page.next)||page.next===before){
        scan?.move(null)
        return
      }
      before=page.next
      scan?.move(before)
    }
  }
}

// Reactivate no tasks. Only the exact enrolled owner's bound native run
// can supply evidence. Its pending hash can be resolved by a read-only
// wallet lookup. A local response ID or token-count similarity never suffices.
export async function recoverAccountRuns(db,owner,core,currentOwner,eligible=()=>true,profiles=[],startup=false){
  const wallet=accountWallet(core,profiles,()=>{if(currentOwner()!==owner)throw Error('Owner changed.')})
  const pending=db.prepare(`SELECT r.*,c.route,c.status,c.started,t.delay,t.next FROM board_account_runs r JOIN board_calls c
    ON c.owner=r.owner AND c.scope=r.scope AND c.job=r.job LEFT JOIN board_debit_retry t ON t.owner=r.owner AND t.job=r.job
    WHERE r.owner=? AND (t.next IS NULL OR t.next<=? OR (? AND c.status='failed'))
    ORDER BY t.next,r.rowid DESC`).all(owner,Date.now(),Number(startup))
  for(const {scope,job,run,session,route:raw,status:callState,started,delay:previous,next} of pending){
    if(currentOwner()!==owner)return
    if(!eligible(scope,job,callState,started))continue
    const route=JSON.parse(raw)
    if(route.accountBilling!==1)continue
    const delay=Math.min((previous??7500)*2,1800000)
    // On restart only the local, authoritative preflight evidence can be
    // read before the next scheduled lookup. Never advance a wallet retry.
    const localOnly=next>Date.now()
    const reserved=!localOnly&&db.prepare(`INSERT INTO board_debit_retry VALUES(?,?,?,?)
      ON CONFLICT(owner,job) DO UPDATE SET delay=excluded.delay,next=excluded.next WHERE next<=?`)
      .run(owner,job,delay,Date.now()+delay,Date.now())
    if(!localOnly&&!reserved.changes)continue
    const meter=accountMeter(route.model,route.identity)
    try{
      let afterSeq=0
      const record=await core.call('run.status',{runId:run})
      const {status}=record
      if(!['completed','failed','cancelled','interrupted'].includes(status))continue
      if(localOnly&&status!=='failed')continue
      let rejected=false
      for(;;){
        if(currentOwner()!==owner)return
        const page=await core.call('event.replay',{sessionId:session,runId:run,afterSeq,limit:200})
        if(currentOwner()!==owner)return
        if(!afterSeq&&status==='failed'&&callState==='failed'&&accountRoute(core.config)){
          const source=core.config
          const matching=[source,...profiles,validateSource({...source,model:route.model})].some(r=>accountRoute(r)&&
            r.accountId===source.accountId&&!!r.desktop===!!source.desktop&&routeIdentity(r)===route.identity)
          if(matching&&(!route.accountOrigin||route.accountOrigin===(source.desktop?'desktop':'agent'))&&
            rejectedBeforeStream(core.home,source.accountId,route.model,run,session,record,page)){
            rejected=true
            break
          }
        }
        if(localOnly)break
        for(const e of page.events){
          const p=e.payload
          if(e.runId!==run||e.type!=='assistant.completed'||p?.ownerReceipt)continue
          let receipt=p?.accountDebit
          if(receipt?.pending===true){
            const {eventHash,version,currency,model}=receipt
            receipt=undefined
            if(version===1&&currency==='USD'&&model===route.model&&typeof eventHash==='string'&&/^[a-f0-9]{64}$/.test(eventHash)){
              const key=[owner,job,eventHash]
              const paid=db.prepare('SELECT charge FROM board_account_debits WHERE owner=? AND job=? AND event_hash=?').get(...key)
              if(paid)receipt={version,currency,model,eventHash,charge:paid.charge}
              else{
                const scan={before:db.prepare('SELECT cursor FROM board_debit_cursor WHERE owner=? AND job=? AND event_hash=?').get(...key)?.cursor??undefined,
                  move:cursor=>db.prepare(`INSERT OR REPLACE INTO board_debit_cursor SELECT ?,?,?,?
                    WHERE EXISTS(SELECT 1 FROM board_account_runs WHERE owner=? AND job=? AND run=?)`).run(...key,cursor,owner,job,run)}
                const rows=await wallet(route,items=>items.some(x=>x.eventHash===eventHash),scan)
                const hits=rows?.filter(x=>x.eventHash===eventHash)
                if(hits?.length===1&&walletMatch(hits[0],model,p.usage))
                  receipt={version,currency,model,eventHash,charge:hits[0].charge}
              }
            }
          }
          meter.add(p?.usage,p?.responseId||e.id,receipt)
        }
        if(!page.has_more)break
        if(!(page.next_cursor>afterSeq))throw Error('Invalid replay cursor.')
        afterSeq=page.next_cursor
      }
      if(rejected){
        confirmRejection(db,owner,scope,job,run,session,raw,route)
        continue
      }
      if(localOnly)continue
      if(status==='completed')meter.finish()
    }catch{continue}
    if(currentOwner()!==owner)return
    const args=[owner,scope,job]
    const row=db.prepare(`SELECT c.status,c.usage FROM board_calls c JOIN board_account_runs r
      ON r.owner=c.owner AND r.scope=c.scope AND r.job=c.job
      WHERE c.owner=? AND c.scope=? AND c.job=? AND r.run=? AND r.session=? AND c.route=?`).get(...args,run,session,raw)
    if(!row)continue
    const evidence=meter.result()
    const stat={...evidence,...JSON.parse(row.usage??'{}')}
    settleBilling(db,owner,scope,job,route,evidence,accountDebit=>
      db.prepare(`UPDATE board_calls SET usage=?,status=?,finished=COALESCE(finished,?) WHERE owner=? AND scope=? AND job=?`)
        .run(JSON.stringify({...stat,accountDebit}),row.status==='reserved'?'unknown':row.status,Date.now(),...args),true)
  }
}

// Only failure evidence from the bound kernel may set dispatch. Never accept
// this field from task receipts, provider JSON, a CLI or manual reconciliation.
function confirmRejection(db,owner,scope,job,run,session,raw,route){
  const args=[owner,scope,job]
  const row=db.prepare(`SELECT c.usage FROM board_calls c JOIN board_account_runs r USING(owner,scope,job)
    WHERE c.owner=? AND c.scope=? AND c.job=? AND r.run=? AND r.session=? AND c.route=?
    AND c.status='failed' AND c.charge IS NULL AND NOT EXISTS
      (SELECT 1 FROM board_account_debits d WHERE d.owner=c.owner AND d.job=c.job)`).get(...args,run,session,raw)
  if(!row)return
  const old=JSON.parse(row.usage??'{}'),debit=old.accountDebit
  if(!debit||debit.expected!==1||debit.items!==0||debit.complete!==false||debit.charge!==null||
    old.wireModel&&old.wireModel!==route.model||Object.keys(old).some(k=>!['failure','accountDebit','wireModel'].includes(k)))return
  const current={failure:'login',dispatch:'account-rejected'}
  db.exec('SAVEPOINT account_rejection')
  try{
    const result=db.prepare('UPDATE board_calls SET usage=? WHERE owner=? AND scope=? AND job=? AND usage=?')
      .run(JSON.stringify(current),...args,row.usage)
    if(result.changes!==1)throw Error('扣费记录已变化。')
    recordCorrection(db,args,route.round,'account-rejected',old,current)
    db.prepare('DELETE FROM board_account_runs WHERE owner=? AND scope=? AND job=?').run(...args)
    db.exec('RELEASE account_rejection')
  }catch(e){
    db.exec('ROLLBACK TO account_rejection; RELEASE account_rejection')
    throw e
  }
}
