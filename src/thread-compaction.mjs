// SPDX-License-Identifier: MIT
import {createHash} from 'node:crypto'

const positive=n=>Number.isSafeInteger(n)&&n>0
const outcomes=new Map([
  ['nothing_to_compact','insufficient'],['no_compression_gain','no_gain'],
  ['incomplete_window','incomplete'],['oversized_turn','oversized'],
  ['summary_failed','failed'],['source_changed','deferred'],['deferred_by_hook','deferred']
])

// The route is a local equality check, never part of a status response.
function routeId(route) {
  if(!route?.model)return ''
  const provider=route.auth==='account'?'opencot-account-'+route.accountId:route.providerId
  return createHash('sha256').update(JSON.stringify([provider,route.baseUrl,route.model])).digest('hex')
}

// A hot, accepted *final* provider request may bring an enabled policy
// forward. Observe/off, transient attachments and tool schemas alone never do.
function pressure(b) {
  return b?.mode==='on'&&b.sampleAccepted===true&&positive(b.limit)&&positive(b.actualInput)&&
    Number.isSafeInteger(b.outputReserve)&&b.outputReserve>=0&&b.outputReserve<b.limit&&
    (b.inputType==='text'||b.inputType==='tools')&&!b.attachmentTokens&&
    positive(b.historyTokens)&&b.historyTokens>=b.limit*0.2&&
    b.actualInput+b.outputReserve>=b.limit*0.8
}

function report(row) {
  if(!row?.status)return
  const {status,at,retryAt,tokensBefore,tokensAfter}=row
  const out={status,at}
  if(positive(retryAt))out.retryAt=retryAt
  if(positive(tokensBefore)&&positive(tokensAfter)&&tokensBefore>=tokensAfter){
    const savedTokens=tokensBefore-tokensAfter
    Object.assign(out,{tokensBefore,tokensAfter,savedTokens,savedPercent:Math.round(savedTokens*1000/tokensBefore)/10})
  }
  return out
}

// One bounded sidecar row per logical thread. The segment and route prevent
// carrying stale pressure or cooldowns into a rotated or reconfigured chat.
export class ThreadCompaction {
  constructor(db,scope) {
    this.scope=scope
    db.exec(`CREATE TABLE IF NOT EXISTS thread_compaction(
      scope TEXT,root TEXT,target TEXT,route TEXT,pressure INTEGER,
      turns INTEGER,status TEXT,at INTEGER,retryAt INTEGER,strikes INTEGER,
      tokensBefore INTEGER,tokensAfter INTEGER,PRIMARY KEY(scope,root),
      FOREIGN KEY(scope,root) REFERENCES threads(scope,root) ON DELETE CASCADE)`)
    this.read=db.prepare('SELECT * FROM thread_compaction WHERE scope=? AND root=? AND target=?')
    this.write=db.prepare('INSERT OR REPLACE INTO thread_compaction VALUES (?,?,?,?,?,?,?,?,?,?,?,?)')
    this.remove=db.prepare('DELETE FROM thread_compaction WHERE scope=? AND root=?')
  }
  get(root,t) {
    return this.read.get(this.scope,root,t.target)
  }
  clear(root) {
    this.remove.run(this.scope,root)
  }
  status(root,t) {
    return report(this.get(root,t))
  }
  observe(root,t,observation) {
    if(!t.compact)return
    const row=this.get(root,t)
    const route=routeId(observation?.route)
    const previous=!row?.route||row.route===route||row.status==='saved'?row:null
    const hot=route&&pressure(observation?.budget)
    this.write.run(this.scope,root,t.target,route,hot?1:0,previous?.turns??0,
      previous?.status??null,previous?.at??0,previous?.retryAt??0,previous?.strikes??0,
      previous?.tokensBefore??0,previous?.tokensAfter??0)
  }
  due(root,t,selection) {
    if(!t.compact)return false
    const row=this.get(root,t)
    if(row?.route&&row.route!==routeId(selection))return false
    if(t.chars<t.compact&&!(row?.pressure&&t.turns>=4))return false
    if(!row?.status||row.status==='saved')return true
    if(row.retryAt>Date.now())return false
    if(['insufficient','no_gain','incomplete','oversized'].includes(row.status)&&t.turns<=row.turns)return false
    return true
  }
  complete(root,t,result) {
    const status=result.ok?'saved':outcomes.get(result.reason)
    if(!status)return
    const prev=this.get(root,t)
    const at=result.ok&&positive(result.at)?result.at:Date.now()
    const strikes=result.ok?0:Math.min(7,1+(prev?.status===status?prev.strikes:0))
    // Short histories cost no summary call and may become eligible in the
    // very next turn. All other failures back off for 1, 2, ... 60 minutes.
    const retryAt=result.ok||status==='insufficient'?0:at+60000*Math.min(60,2**(strikes-1))
    const before=positive(result.tokensBefore)?result.tokensBefore:0
    const after=!result.ok?before:positive(result.tokensAfter)&&result.tokensAfter<before?result.tokensAfter:0
    this.write.run(this.scope,root,t.target,prev?.route??'',0,t.turns,status,at,retryAt,strikes,before,after)
    return this.status(root,t)
  }
}
