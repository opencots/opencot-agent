// SPDX-License-Identifier: MIT
// The registered program only receives the explicitly previewed file. A
// detached Git worktree is the local, disposable staging area for its edit.
import {execFile} from 'node:child_process'
import {promisify} from 'node:util'
import {createHash} from 'node:crypto'
import {tmpdir} from 'node:os'
import {join,dirname,resolve,normalize} from 'node:path'
import {lstatSync,realpathSync,readFileSync,existsSync,mkdirSync,rmdirSync} from 'node:fs'
import {readSource,checkPublished,stageSource,discardStaged} from './project-change-files.mjs'

const conflict='Git 基线、暂存区、工作树或文件已变化。请保留现场，重新核对。'
const check=v=>{if(!v)throw Error(conflict)}
const win=process.platform==='win32'
const binary=win?join(process.env.ProgramFiles??'C:\\Program Files','Git','cmd','git.exe'):'/usr/bin/git'
const fixed=['-c','core.hooksPath='+join(dirname(binary),'opencot-no-hooks'),'-c','core.fsmonitor=false',
  '-c','submodule.recurse=false','-c','core.untrackedCache=false','-c','protocol.allow=never','-c','gc.auto=0']
const options=cwd=>{
  const env={GIT_CONFIG_GLOBAL:win?'NUL':'/dev/null',GIT_CONFIG_NOSYSTEM:'1',GIT_NO_LAZY_FETCH:'1',
    GIT_TERMINAL_PROMPT:'0',GIT_OPTIONAL_LOCKS:'0',GIT_LITERAL_PATHSPECS:'1',GIT_ALLOW_PROTOCOL:'',
    PATH:win?dirname(binary):'/usr/bin:/bin',LANG:'C'}
  for(const name of ['SystemRoot','SystemDrive','WINDIR','TEMP','TMP'])if(process.env[name])env[name]=process.env[name]
  return {cwd,env,timeout:12000,maxBuffer:1024*1024,windowsHide:true,stdio:['ignore','pipe','pipe'],encoding:'utf8'}
}
async function git(cwd,...args){
  try{return (await promisify(execFile)(binary,[...fixed,...args],options(cwd))).stdout}
  catch{throw Error(conflict)}
}
const sha=s=>createHash('sha256').update(s).digest('hex')
const stamp=p=>{
  const s=lstatSync(p,{bigint:true})
  check(s.isDirectory()&&!s.isSymbolicLink()&&realpathSync.native(p)===p)
  return sha([s.dev,s.ino,s.birthtimeNs].join('/'))
}
const samePath=(a,b)=>normalize(a.trim())===normalize(b)
const oid=/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/

function metadata(root,name,optional=false){
  const path=join(root,'.git',name)
  if(optional&&!existsSync(path))return ''
  const stat=lstatSync(path)
  check(stat.isFile()&&stat.nlink===1&&stat.size<64*1024*1024&&realpathSync.native(path)===path)
  return readFileSync(path)
}
// Read immutable fingerprints without spawning Git on the daemon event
// loop. Both the original index and the branch tip are checked at handoff,
// approval, publication and the owner's final board signature.
function snapshot(root){
  const meta=stamp(join(root,'.git'))
  check(!existsSync(join(root,'.git','index.lock')))
  const head=metadata(root,'HEAD').toString('utf8').trim()
  const ref=head.startsWith('ref: ')?head.slice(5):''
  check(oid.test(head)||/^refs\/heads\/[^\\:\p{C}]+$/u.test(ref)&&!ref.includes('..'))
  const tip=ref?metadata(root,ref,true):head
  const stampKey=sha(JSON.stringify([meta,head,sha(tip||metadata(root,'packed-refs')),
    sha(metadata(root,'index')),sha(metadata(root,'config')),sha(metadata(root,'config.worktree',true))]))
  return {meta,stamp:stampKey}
}
async function repository(root){
  // A directory above a project cannot silently become the authorized repo.
  stamp(root)
  const meta=stamp(join(root,'.git'))
  const state=snapshot(root)
  // Never run a repository-defined clean/smudge process during checkout.
  const config=await git(root,'config','--name-only','--list')
  check(!/^(?:filter\.|core\.(?:worktree|sparsecheckout)|extensions\.partialclone|remote\..*\.promisor)/im.test(config))
  const [top,id]=(await git(root,'rev-parse','--show-toplevel','HEAD')).trim().split(/\r?\n/)
  check(samePath(top,root)&&oid.test(id)&&state.meta===meta)
  return {...state,head:id}
}

export function gitBaseline(root,file,before,expected,written=false){
  try{
    const current=snapshot(root)
    check(current.meta===expected.meta&&current.stamp===expected.stamp&&file===expected.file)
    if(!written)check(before.digest===expected.digest&&sha(before.text)===expected.digest)
  }catch{throw Error(conflict)}
}
export async function inspectGit(root,file,before){
  try{
    const {meta,head,stamp}=await repository(root)
    check(typeof file==='string'&&file.length<=200&&!/[\\:\p{C}]/u.test(file)&&!file.split('/').some(p=>!p||p.startsWith('.')||/[. ]$/.test(p)))
    // Even with GIT_OPTIONAL_LOCKS=0, porcelain diff may refresh the index
    // after an editor restores unchanged bytes. Disable that refresh and
    // check the actual patch. --quiet/--exit-code can report a stat-only
    // change without comparing bytes when autoRefreshIndex is disabled.
    const [files,tree,original,patch]=await Promise.all([git(root,'ls-files','-z','--stage','--',file),
      git(root,'ls-tree','-z',head,'--',file),git(root,'cat-file','blob',head+':'+file),
      git(root,'-c','diff.autoRefreshIndex=false','diff','--patch','--no-color','--no-ext-diff','--no-textconv','HEAD','--',file)])
    check(patch==='')
    const row=files.split('\0')
    const [info,path]=row[0].split('\t'),[mode,blob,level]=info.split(' ')
    check(row.length===2&&path===file&&level==='0'&&/^100(?:644|755)$/.test(mode)&&oid.test(blob))
    check(tree===mode+' blob '+blob+'\t'+file+'\0')
    check(before.text.replaceAll('\r\n','\n')===original.replaceAll('\r\n','\n'))
    const proof={meta,head,blob,stamp,file,digest:before.digest}
    gitBaseline(root,file,before,proof)
    return proof
  }catch{throw Error(conflict)}
}

function location(id){
  check(typeof id==='string'&&/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(id))
  return join(realpathSync.native(tmpdir()),'opencot-candidate-'+id)
}
function identity(root,path){
  const dir=stamp(path)
  const file=join(path,'.git'),s=lstatSync(file)
  check(s.isFile()&&s.nlink===1&&s.size<4096&&realpathSync.native(file)===file)
  const ref=readFileSync(file,'utf8')
  check(ref.startsWith('gitdir: '))
  const repo=resolve(path,ref.slice(8).trim())
  check(dirname(repo)===join(root,'.git','worktrees'))
  const metadata=stamp(repo)
  check(samePath(readFileSync(join(repo,'gitdir'),'utf8'),file))
  return sha([dir,metadata,ref].join('/'))
}
export async function checkoutCandidate(root,row,before,checkpoint){
  const path=location(row.id)
  check(!existsSync(path)&&!path.toLowerCase().startsWith(root.toLowerCase()))
  mkdirSync(path,{mode:0o700})
  row.created=stamp(path)
  checkpoint?.()
  try{
    await promisify(execFile)(binary,[...fixed,'worktree','add','--quiet','--detach',path,row.git.head],
      {...options(root),timeout:90000,maxBuffer:1024*1024})
    row.tree=identity(root,path)
    checkpoint?.()
    const source=readSource(path,row.file,true)
    check(source.text.replaceAll('\r\n','\n')===before.text.replaceAll('\r\n','\n'))
    check((await git(path,'rev-parse','HEAD')).trim()===row.git.head)
    return source
  }catch{throw Error(conflict)}
}
export function publishCandidate(root,row,source,candidate,checkpoint){
  const path=location(row.id)
  check(identity(root,path)===row.tree)
  const stage=stageSource(path,row.file,source.digest,candidate.text,source.identity)
  row.baseline=source.digest
  row.baseFile=source.identity
  row.publication=stage.receipt
  row.digest=candidate.digest
  try{checkpoint?.();stage.commit()}finally{stage.discard()}
}
export function candidateText(root,row){
  const path=location(row.id)
  check(identity(root,path)===row.tree)
  const dot=readFileSync(join(path,'.git'),'utf8').slice(8).trim()
  check(readFileSync(join(resolve(path,dot),'HEAD'),'utf8').trim()===row.git.head)
  checkPublished(path,row.file,row.digest,row.publication)
  const source=readSource(path,row.file)
  check(source.digest===row.digest)
  return source.text
}
// Never prune the repository or recursively remove a user-selected path.
// A replacement directory, unknown edit or extra file requires manual review.
export async function releaseCandidate(root,row,verify=()=>{},checkpoint){
  try{
    const path=location(row.id)
    verify()
    if(!existsSync(path))return !existsSync(join(root,'.git','worktrees','opencot-candidate-'+row.id))
    if(!row.tree){
      check(row.created&&stamp(path)===row.created)
      if(!existsSync(join(path,'.git'))){rmdirSync(path);return true}
      // Git may have completed checkout just before daemon shutdown.
      row={...row,tree:identity(root,path)}
    }
    check((await repository(root)).meta===row.git.meta&&identity(root,path)===row.tree)
    const dot=readFileSync(join(path,'.git'),'utf8').slice(8).trim()
    check(readFileSync(join(resolve(path,dot),'HEAD'),'utf8').trim()===row.git.head)
    verify()
    if(row.digest&&readSource(path,row.file).digest===row.baseline){
      checkPublished(path,row.file,row.baseline,row.reset??row.baseFile)
      discardStaged(path,row.file,row.baseline,row.publication)
      row={...row,digest:undefined}
    }else if(row.reset)discardStaged(path,row.file,row.digest,row.reset)
    const status=await git(path,'status','--porcelain=v1','-z','--untracked-files=all','--ignored')
    if(row.digest)candidateText(root,row)
    check(status===''||row.digest&&status===' M '+row.file+'\0')
    if(row.digest){
      const original=await git(root,'cat-file','blob',row.git.blob)
      const base=[original,original.replaceAll('\r\n','\n').replaceAll('\n','\r\n')].find(text=>sha(text)===row.baseline)
      check(base)
      verify()
      const reset=stageSource(path,row.file,row.digest,base,row.publication)
      try{checkpoint?.(reset.receipt);reset.commit()}finally{reset.discard()}
    }
    check(identity(root,path)===row.tree)
    verify()
    await git(root,'worktree','remove',path)
    return true
  }catch{return false}
}

// Export a reviewable git-am message, never update HEAD or the user's index.
// Read the immutable parent blob and exact approved content, not a shell diff
// that might include unrelated edits, rename guesses or local filters.
export async function deliveryPatch(root,joint){
  check(joint?.verified&&/^[0-9a-f]{64}$/.test(joint.receipt))
  const {spec}=joint
  const head=spec.cards[0].head
  check(oid.test(head)&&spec.cards.every(c=>c.head===head))
  const repo=await repository(root)
  check(repo.head===head)
  const lines=[ 'From '+head+' Mon Sep 17 00:00:00 2001',
    'From: OpenCoT Crew <crew@localhost.invalid>', 'Date: '+new Date(joint.finished).toUTCString(),
    'Subject: [PATCH] Apply verified project changes', 'Content-Type: text/plain; charset=UTF-8',
    'Content-Transfer-Encoding: 8bit','','Joint receipt '+joint.receipt,'---']
  function body(text,sign){
    const parts=text.split('\n')
    const length=parts.length-1+Number(!!parts.at(-1))
    return {length,hunk:[...parts.slice(0,length).map(l=>sign+l),...(parts.at(-1)?['\\ No newline at end of file']:[])]}
  }
  const paths=spec.cards.flatMap(c=>c.files)
  check(paths.length>0&&paths.length<=12&&new Set(paths.map(f=>f.file.toLowerCase())).size===paths.length)
  for(const {file,digest,base} of paths){
    check(/^[\p{L}\p{N}._/-]+$/u.test(file)&&file.split('/').every(s=>s&&!s.startsWith('.')))
    const before=await git(root,'cat-file','blob',head+':'+file)
    const {text}=readSource(root,file)
    check(sha(text)===digest&&(sha(before)===base||sha(before.replaceAll('\n','\r\n'))===base))
    const old=body(before,'-'),next=body(before.includes('\r\n')?text:text.replaceAll('\r\n','\n'),'+')
    lines.push('diff --git a/'+file+' b/'+file,'--- a/'+file,'+++ b/'+file,
      '@@ -1,'+old.length+' +1,'+next.length+' @@',...old.hunk,...next.hunk)
  }
  check(snapshot(root).stamp===repo.stamp)
  const patch=lines.join('\n')+'\n'
  check(Buffer.byteLength(patch)<=256*1024)
  return {patch,head,receipt:joint.receipt,files:paths.map(x=>x.file)}
}
