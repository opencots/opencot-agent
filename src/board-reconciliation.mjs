// SPDX-License-Identifier: MIT
// Legacy AccountPort completions can have usage but no remote event ID. A
// unique wallet match is only a suggestion. The owner must confirm the exact
// item after a fresh lookup, and it remains separate from native receipts.
import {randomUUID} from 'node:crypto'
import {accountWallet,walletMatch,recordCorrection,roundLedger} from './board-billing.mjs'

const tickets=new WeakMap()
const check=ok=>{if(!ok)throw Error('账单、授权或核对请求已变化，请重新读取钱包。')}
const incomplete=c=>c.status==='completed'&&c.route.accountBilling===1&&c.usage.messages===1&&
  c.usage.wireModel===c.route.model&&!c.usage.manualDebit&&c.usage.accountDebit?.items===0&&c.usage.accountDebit.expected===1
const compatible=(row,c)=>{
  const at=Date.parse(row.created)
  return at>=c.started&&at<=c.finished&&walletMatch(row,c.route.model,c.usage)
}
const projection=row=>[row.eventHash,row.model,row.prompt,row.completion,row.cached,row.charge,row.created]

async function untagged(b,core,data,c,verify){
  // Older services removed the live run binding on completion. Cross-check
  // the original task, round, registered project, child and kernel run.
  const job=data.board.attempts?.find(j=>j.id===c.job)
  if(!job||job.uid!==c.uid||job.round!==data.board.round||job.state!=='done'||!job.run)return false
  const d=b.db.prepare('SELECT * FROM expert_delegations WHERE profile=? AND task=? AND uid=? AND state=?')
    .get(b.profile,c.job,c.uid,'done')
  // Historical receipts intentionally don't export session/parent. Only
  // follow the original delegation if the immutable round retained its run,
  // UID, task and revision, and the registered project is still accessible.
  if(!d||d.child!==d.parent+':subagent:'+c.job||d.run!==job.run||d.project!==data.directory.project||
    !data.sealed&&(d.session!==job.session||d.parent!==job.parent)||d.revision!==job.revision)return false
  if(b.context(core,d.session).scope!==data.scope)return false
  const {status}=await core.call('run.status',{runId:d.run})
  verify()
  if(status!=='completed')return false
  const page=await core.call('event.replay',{sessionId:d.child,runId:d.run,afterSeq:0,limit:200})
  verify()
  if(page.has_more)return false
  const completions=page.events.filter(e=>e.runId===d.run&&e.type==='assistant.completed'&&!e.payload?.ownerReceipt)
  const result=completions[0]?.payload
  return completions.length===1&&result?.accountDebit==null&&
    ['inputTokens','outputTokens','cacheReadTokens'].every(k=>c.usage[k]===result?.usage?.[k])
}

export async function reconcileBoard(b,core,data,o,recheck,currentOwner){
  const owner=currentOwner(),{scope,stamp}=data
  const round=o.id
  let board=data.board,ledger=data.extras.execution.roundLedger
  if(round!==undefined){
    check(typeof round==='string'&&!!round&&round!==board.round)
    const stored=b.db.prepare('SELECT body FROM project_board_history WHERE profile=? AND scope=? AND id=?').get(b.profile,scope,round)
    check(stored)
    board={...JSON.parse(stored.body),round}
    ledger=roundLedger(b.db,owner,scope,board,true)
  }
  const linking=o.op==='project-link-debit'
  const cache=tickets.get(b)??new Map()
  tickets.set(b,cache)
  const saved=linking&&cache.get(o.ticket)
  if(linking){
    check(o.confirm===true&&o.revision===stamp&&saved&&saved.expires>Date.now()&&saved.owner===owner&&
      saved.scope===scope&&saved.stamp===stamp&&saved.round===round&&saved.job===o.job)
    cache.delete(o.ticket)
  }
  const verify=()=>{recheck();check(currentOwner()===owner)}
  check(ledger&&ledger.calls===board.used)
  const calls=b.db.prepare(`SELECT job,uid,route,usage,status,started,finished FROM board_calls
    WHERE owner=? AND scope=? AND json_extract(route,'$.round')=? ORDER BY rowid DESC LIMIT ?`).all(owner,scope,board.round,board.used)
    .map(c=>({...c,route:JSON.parse(c.route),usage:JSON.parse(c.usage??'{}')})).filter(incomplete)
  const claimed=b.db.prepare('SELECT 1 FROM board_account_debits WHERE owner=? AND event_hash=?')
  const ambiguous=b.db.prepare(`SELECT 1 FROM board_calls WHERE owner=? AND job<>? AND started<=?
    AND (finished IS NULL OR finished>=?) AND json_extract(route,'$.accountBilling')=1
    AND json_extract(route,'$.model')=? AND json_extract(usage,'$.manualDebit') IS NULL
    AND coalesce(json_extract(usage,'$.accountDebit.complete'),0)=0 AND
    (usage IS NULL OR (json_extract(usage,'$.inputTokens')=? AND json_extract(usage,'$.outputTokens')=?
    AND json_extract(usage,'$.cacheReadTokens')=?)) LIMIT 1`)
  const wallet=accountWallet(core,b.wb.models?.profiles,verify)
  const rows=[]
  for(const c of calls){
    if(linking&&c.job!==o.job)continue
    if(!await untagged(b,core,{...data,board,sealed:!!round},c,verify))continue
    const items=await wallet(c.route,page=>page.some(r=>Date.parse(r.created)<c.started))
    check(items)
    const matches=items.filter(r=>compatible(r,c)&&!claimed.get(owner,r.eventHash))
    for(const item of matches){
      const {model,charge,created,prompt,completion,cached,eventHash}=item
      const unique=matches.length===1&&items.filter(r=>r.eventHash===eventHash).length===1&&
        !ambiguous.get(owner,c.job,Date.parse(created),Date.parse(created),model,prompt,completion,cached)
      const proof=JSON.stringify(projection(item))
      if(linking){
        check(unique&&saved.proof===proof&&saved.expires>Date.now())
        verify()
        check(b.data(data).stamp===stamp)
        const info={method:'owner',version:1,currency:'USD',charge,created,linkedAt:Date.now(),items:1,expected:1,complete:true}
        b.wb.tasks.transaction(()=>{
          const args=[owner,scope,c.job]
          check(!b.db.prepare('SELECT 1 FROM board_account_debits WHERE owner=? AND scope=? AND job=?').get(...args))
          b.db.prepare('INSERT INTO board_account_debits(owner,scope,job,event_hash,charge) VALUES(?,?,?,?,?)')
            .run(...args,eventHash,charge)
          check(b.db.prepare(`UPDATE board_calls SET usage=json_set(usage,'$.manualDebit',json(?))
            WHERE owner=? AND scope=? AND job=? AND status='completed' AND json_extract(usage,'$.manualDebit') IS NULL
            AND json_extract(usage,'$.accountDebit.items')=0`).run(JSON.stringify(info),...args).changes===1)
          const original={accountDebit:c.usage.accountDebit}
          recordCorrection(b.db,args,c.route.round,'owner',original,{...original,manualDebit:info})
          b.db.prepare('DELETE FROM board_account_runs WHERE owner=? AND scope=? AND job=?').run(...args)
        })
        return b.view(data)
      }
      const ticket=unique?randomUUID():undefined
      if(ticket){
        while(cache.size>=100)cache.delete(cache.keys().next().value)
        cache.set(ticket,{owner,scope,stamp,job:c.job,round,proof,expires:Date.now()+300000})
      }
      rows.push({job:c.job,role:c.route.role,stage:c.route.stage,model,amount:charge,created,prompt,completion,cached,ticket})
    }
  }
  verify()
  check(!linking&&b.data(data).stamp===stamp)
  const view=b.view(data)
  view.reconciliation=view.execution.reconciliation={rows,...(round?{round}:{})}
  return view
}
