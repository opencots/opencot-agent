// SPDX-License-Identifier: MIT
import {createHash} from 'node:crypto'
import {ensure} from './work-files.mjs'
import {readSource,propose,stageSource,replaceSource,discardStaged} from './project-change-files.mjs'

const digest=text=>createHash('sha256').update(text).digest('hex')
const unavailable='每次请选择 1 至 6 个不同的现有源码文件。'
const stale='修改批次与已确认版本不一致。'
const validFiles=files=>{
  ensure(Array.isArray(files)&&files.length>=1&&files.length<=6,unavailable)
  const unique=new Set()
  for(const file of files){
    ensure(typeof file==='string'&&file.length<=240,unavailable)
    // Do not admit slash, case or Unicode aliases as independent edits.
    const key=file.replaceAll('\\','/').normalize('NFC').toLowerCase()
    ensure(!unique.has(key),unavailable)
    unique.add(key)
  }
}

export function readBatch(root,files,pin=false){
  validFiles(files)
  return files.map(file=>({file,...readSource(root,file,pin)}))
}

// The durable journal contains a prefix of staged file identities. An
// identity is recorded before publication, so an interrupted apply can be
// recovered without guessing from contents alone. No candidate text needed.
export function rollbackBatch(root,entries,receipts){
  validFiles(entries.map(e=>e.file))
  ensure(Array.isArray(receipts)&&receipts.length<=entries.length,stale)
  const conflicts=[]
  for(let i=receipts.length-1;i>=0;i--){
    const {file,before,candidate}=entries[i],receipt=receipts[i]
    try{
      ensure(receipt?.file===file&&typeof before.text==='string'&&digest(before.text)===before.digest&&
        receipt.base===before.digest&&receipt.candidate===candidate.digest,stale)
      discardStaged(root,file,before.digest,receipt)
      const now=readSource(root,file)
      if(now.digest!==before.digest){
        // Condition the inverse on both the exact bytes and the inode we
        // staged. A matching third-party edit is still a different revision.
        replaceSource(root,file,candidate.digest,before.text,receipt)
      }
    }catch{
      conflicts.push(file)
    }
  }
  return {ok:conflicts.length===0,conflicts}
}

// All checks and disk operations are synchronous. Persist each complete
// receipt prefix before any rename. There is no all-file atomic rename:
// if publication fails, restore the unchanged subset in reverse order.
export function applyBatch(root,entries,save){
  ensure(Array.isArray(entries)&&typeof save==='function',stale)
  const sources=readBatch(root,entries.map(e=>e.file))
  for(const [i,{before,candidate}] of entries.entries()){
    ensure(before.text===sources[i].text&&before.digest===sources[i].digest,stale)
    const checked=propose(before.text,candidate.text)
    ensure(checked.digest===candidate.digest&&checked.text===candidate.text&&
      (candidate.diff===undefined||checked.diff===candidate.diff),stale)
  }
  const stages=[],receipts=[]
  try{
    for(const {file,before,candidate,receipt} of entries){
      const stage=stageSource(root,file,before.digest,candidate.text,receipt)
      stages.push(stage)
      receipts.push({...stage.receipt,base:before.digest,candidate:candidate.digest})
      const persisted=save(structuredClone(receipts))
      ensure(persisted!==false&&typeof persisted?.then!=='function','回滚记录未能同步保存。')
    }
    for(const stage of stages)stage.verify()
    for(const stage of stages)stage.commit()
    // A competing writer can touch a previously committed file while the
    // remaining files publish. Detect it before starting expert acceptance.
    for(const {file,candidate} of entries)ensure(readSource(root,file).digest===candidate.digest,stale)
    return receipts
  }catch(error){
    const {conflicts}=rollbackBatch(root,entries,receipts)
    throw Object.assign(Error(conflicts.length?'部分文件已被其他程序改动，请手动核对。':'文件修改未完成。',{cause:error}),{conflicts})
  }finally{
    for(const stage of stages)stage.discard()
  }
}
