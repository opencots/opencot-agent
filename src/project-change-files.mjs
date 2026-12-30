// SPDX-License-Identifier: MIT
import {createHash} from 'node:crypto'
import {closeSync,fchmodSync,fstatSync,fsyncSync,lstatSync,openSync,readFileSync,realpathSync,
  renameSync,unlinkSync,writeFileSync} from 'node:fs'
import {dirname,join} from 'node:path'
import util from 'node:util'
import {ensure,snapshot,workspacePath} from './work-files.mjs'

const sourceLimit=32*1024,diffLimit=48*1024
const invalid='请选择已有的单个普通源码文件。仅限 32 KiB 以内的 UTF-8 文本，不能含凭据、混合行尾或不可见控制字符。'
const conflict='文件版本冲突，请保留当前文件并重新核对。'
const unsupported=/[\p{Cf}\p{Cs}\p{Zl}\p{Zp}\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]|\r(?!\n)/u
const extensions=/\.(?:md|txt|ts|tsx|js|jsx|mjs|cjs|rs|go|py|java|cpp|c|h|css|html|vue)$/i
const privateName=/(?:credential|secret|password|token|private[-_]?key|api[-_]?key|id_rsa|id_ed25519|密码|密钥)|(?:^|[\\/. _-])(?:auth|cookies?)(?:[\\/. _-]|$)/iu
const privateText=/-----BEGIN [ \w]*PRIVATE KEY|(?:sk-|gh[pousr]_|github_pat_|oct_|AKIA|ASIA)[\w-]{16,}|(?:bearer|basic)\s+[\w.+/=-]{8,}|(?:api[_-]?key|(?:access|refresh|auth)[_-]?token|client[_-]?secret|secret[_-]?access[_-]?key|password|private[_-]?key|密码|密钥)["']?\s*[:=：]\s*["']?\S+|\b(?:secret|token|authorization|passwd)["']?\s*[:=：]\s*["'`]\S+|:\/\/[^\s/:@]+:[^\s/@]+@/iu
const hash=data=>createHash('sha256').update(data).digest('hex')

export function validateInstruction(text){
  ensure(typeof text==='string'&&text.trim()&&text.length<=1000&&!unsupported.test(text)&&!privateText.test(text),invalid)
  return text.trim()
}

function body(text){
  ensure(typeof text==='string'&&text.length<=sourceLimit&&Buffer.byteLength(text)<=sourceLimit&&text.trim(),invalid)
  const value=text.replace(/^\uFEFF/,'')
  ensure(!unsupported.test(value)&&!privateText.test(value),invalid)
  return value
}

function original(root,file){
  ensure(typeof file==='string'&&file.length<=240&&extensions.test(file)&&!unsupported.test(file)&&!privateName.test(file),invalid)
  // Reuse the workspace path, regular file, inode, hardlink and UTF-8 checks.
  let row
  try{row=snapshot(root,file,false)}catch{throw Error(invalid)}
  body(row.text)
  ensure(!row.text.includes('\r\n')||!/(?<!\r)\n/.test(row.text),invalid)
  return row
}

export function readSource(root,file,pin=false){
  const {text,digest,path}=original(root,file)
  if(!pin)return {text,digest}
  const stat=info(path)
  ensure(stat.isFile()&&stat.nlink===1n&&realpathSync.native(path)===path,conflict)
  return {text,digest,identity:{file,...stamp(stat)}}
}

// Keep the line terminators in the comparison. In particular, inserting a
// new final line in an unterminated file changes the preceding line as well.
function unified(before,after){
  const lines=s=>s.match(/[^\n]*\n|[^\n]+$/g)
  const a=lines(before),b=lines(after)
  let start=0,end=0
  while(start<Math.min(a.length,b.length)&&a[start]===b[start])start++
  while(start+end<Math.min(a.length,b.length)&&a.at(-1-end)===b.at(-1-end))end++
  const left=a.slice(start,a.length-end),right=b.slice(start,b.length-end)
  // Bound the synchronous diff work even with thousands of one-byte lines.
  // A larger rewrite is shown in full or declined, never abbreviated.
  const edits=left.length+right.length<=1024&&typeof util.diff==='function'?
    util.diff(left,right):[...left.map(s=>[1,s]),...right.map(s=>[-1,s])]
  const context=rows=>rows.map(s=>[0,s])
  const first=Math.max(0,start-3)
  const rows=[...context(a.slice(first,start)),...edits,...context(a.slice(a.length-end,a.length-end+3))]
  const hunks=[]
  for(let i=0;i<rows.length;i++){
    if(!rows[i][0])continue
    const from=Math.max(0,i-3),to=Math.min(rows.length,i+4)
    if(hunks.length&&from<=hunks.at(-1).to)hunks.at(-1).to=to
    else hunks.push({from,to})
  }
  let old=first,next=first,previous=0
  const out=['--- a/source\n+++ b/source\n']
  for(const {from,to} of hunks){
    old+=from-previous
    next+=from-previous
    const x=old,y=next,header=out.length
    out.push('')
    for(let i=from;i<to;i++){
      const [kind,line]=rows[i]
      if(kind>=0)old++
      if(kind<=0)next++
      out.push(kind===1?'-':kind===-1?'+':' ',line)
      if(!line.endsWith('\n'))out.push('\n\\ No newline at end of file\n')
    }
    out[header]='@@ -'+(x+1)+','+(old-x)+' +'+(y+1)+','+(next-y)+' @@\n'
    previous=to
  }
  const diff=out.join('')
  ensure(hunks.length&&Buffer.byteLength(diff)<=diffLimit,'完整差异超过 48 KiB，请缩小修改范围。')
  return diff
}

export function propose(beforeText,afterText){
  const before=body(beforeText).replaceAll('\r\n','\n')
  const crlf=beforeText.includes('\r\n')
  ensure(!crlf||!/(?<!\r)\n/.test(beforeText),invalid)
  let after=body(afterText).replaceAll('\r\n','\n')
  if(before.endsWith('\n')){
    if(!after.endsWith('\n'))after+='\n'
  }else if(after.endsWith('\n')){
    let end=after.length
    while(after[end-1]==='\n')end--
    after=after.slice(0,end)
  }
  ensure(before!==after,'没有可写入的变化。')
  const text=(beforeText.startsWith('\uFEFF')?'\uFEFF':'')+(crlf?after.replaceAll('\n','\r\n'):after)
  body(text)
  return {text,digest:hash(text),diff:unified(before,after)}
}

const same=(a,b)=>a.dev===b.dev&&a.ino===b.ino
const info=path=>lstatSync(path,{bigint:true})
const stagePath=(path,digest)=>join(dirname(path),'.opencot-change-'+hash(path+'\0'+digest).slice(0,32)+'.tmp')
// NTFS IDs often exceed Number.MAX_SAFE_INTEGER. Keep the full identity
// through JSON/SQLite and distinguish a different file with identical bytes.
const stamp=stat=>({dev:String(stat.dev),ino:String(stat.ino),mtimeNs:String(stat.mtimeNs),mode:String(stat.mode)})
const matches=(stat,receipt)=>Object.entries(stamp(stat)).every(([k,v])=>v===receipt[k])

export function checkPublished(root,file,digest,receipt){
  const row=original(root,file)
  ensure(row.digest===digest&&receipt?.file===file&&matches(info(row.path),receipt),conflict)
}

// A crash between journaling and rename can leave a staged file. Never
// unlink a newer writer's stage, even if its contents happen to match.
export function discardStaged(root,file,base,receipt){
  const path=stagePath(workspacePath(root,file),base)
  const stat=lstatSync(path,{bigint:true,throwIfNoEntry:false})
  if(stat&&stat.isFile()&&stat.nlink===1n&&matches(stat,receipt)&&realpathSync.native(path)===path)unlinkSync(path)
}

// Both commit and rollback are conditional replacements. The exclusive,
// same-directory stage serializes writers of this path and base revision.
// Atomic rename is the publication point. Node cannot lock unrelated editors.
export function stageSource(root,file,expectedDigest,newText,expectedIdentity){
  body(newText)
  ensure(!newText.includes('\r\n')||!/(?<!\r)\n/.test(newText),invalid)
  const old=original(root,file),digest=hash(newText)
  ensure(old.digest===expectedDigest&&old.digest!==digest,conflict)
  const parent=dirname(old.path),dir=info(parent),base=info(old.path)
  ensure((old.mode&0o222)!==0&&(base.mode&0o7000n)===0n,invalid)
  if(expectedIdentity)ensure(matches(base,expectedIdentity),conflict)
  const stage=stagePath(old.path,expectedDigest)
  let owner,published=false
  const owned=()=>same(dir,info(parent))&&realpathSync.native(stage)===stage&&same(owner,info(stage))
  const discard=()=>{
    if(owner&&!published){
      try{if(owned())unlinkSync(stage)}catch{/* Never unlink an unverified replacement. */}
    }
  }
  try{
    const fd=openSync(stage,'wx',0o600)
    try{
      owner=fstatSync(fd,{bigint:true})
      ensure(owned()&&owner.isFile()&&owner.nlink===1n,conflict)
      writeFileSync(fd,newText,'utf8')
      if(process.platform!=='win32')fchmodSync(fd,old.mode)
      fsyncSync(fd)
    }finally{closeSync(fd)}
    const ready=info(stage)
    ensure(same(owner,ready)&&ready.nlink===1n&&owned(),conflict)
    const receipt={file,...stamp(ready)}
    const verify=()=>{
      const staged=info(stage)
      ensure(owned()&&matches(staged,receipt)&&staged.nlink===1n&&staged.size<=BigInt(sourceLimit)&&
        hash(readFileSync(stage))===digest,conflict)
      const current=original(root,file)
      ensure(current.digest===expectedDigest&&current.path===old.path&&current.mode===old.mode&&
        matches(info(old.path),stamp(base))&&owned(),conflict)
    }
    const commit=()=>{
      try{
        verify()
        renameSync(stage,old.path)
        published=true
        ensure(original(root,file).digest===digest&&matches(info(old.path),receipt),conflict)
        return {digest}
      }catch(error){
        if(error.code)throw Error(conflict)
        throw error
      }
    }
    return {receipt,verify,commit,discard}
  }catch(error){
    discard()
    if(error.code)throw Error(conflict)
    throw error
  }
}

export function replaceSource(root,file,expectedDigest,newText,expectedIdentity){
  const stage=stageSource(root,file,expectedDigest,newText,expectedIdentity)
  try{return stage.commit()}finally{stage.discard()}
}
