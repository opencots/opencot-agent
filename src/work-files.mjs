// SPDX-License-Identifier: MIT
import { closeSync, fstatSync, lstatSync, openSync, readFileSync, realpathSync,
  renameSync, unlinkSync, writeFileSync, fsyncSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { createHash, randomUUID } from 'node:crypto'
import { spawn } from 'node:child_process'

export const ensure=(condition,message='无效的执行请求。')=>{if(!condition)throw Error(message)}
const hash=bytes=>createHash('sha256').update(bytes).digest('hex')
const textLimit=512*1024
const denied='只能操作工作区已有目录内的普通文本文件，请避开隐藏路径、链接和敏感文件。'
const invalid=/[<>:"|?*\x00-\x1f\u202a-\u202e\u2066-\u2069]|^[. ]|[. ]$|^(?:con|aux|prn|nul|com\d|lpt\d)(?:\.|$)/iu

export function workspacePath(root,name,directory=false){
  ensure(typeof name==='string'&&name.length<=240,denied)
  let dir=resolve(root)
  ensure(lstatSync(dir).isDirectory()&&realpathSync.native(dir)===dir,denied)
  if(directory&&!name)return dir
  const parts=name.split(/[\\/]/)
  ensure(parts.every(p=>p&&!invalid.test(p)&&!p.includes('~')&&!/^(?:node_modules|credentials|secrets?|id_rsa|id_ed25519|desktop.ini|autorun.inf)$/i.test(p)),denied)
  ensure(!/\.(?:pem|key|pfx|crt|sqlite|db|lnk|url|exe|dll|com|msi|scr|sys|bat|cmd|ps1|vbs|reg|hta|cpl|scf)$/i.test(parts.at(-1)),denied)
  for(const p of directory?parts:parts.slice(0,-1)){
    dir=join(dir,p)
    ensure(lstatSync(dir).isDirectory()&&realpathSync.native(dir)===dir,denied)
  }
  return directory?dir:join(dir,parts.at(-1))
}

export function snapshot(root,name,create,binary=false){
  const limit=binary?5*1024*1024:textLimit
  const path=workspacePath(root,name)
  const stat=lstatSync(path,{throwIfNoEntry:false})
  if(create){
    ensure(!stat,'目标文件已存在，无法新建。')
    return {path}
  }
  ensure(stat?.isFile()&&stat.nlink===1&&stat.size<=limit&&realpathSync.native(path)===path,denied)
  const fd=openSync(path,'r')
  try {
    const opened=fstatSync(fd)
    ensure(opened.dev===stat.dev&&opened.ino===stat.ino&&opened.nlink===1&&opened.size<=limit,denied)
    const bytes=readFileSync(fd)
    if(binary){ensure(bytes.length>0&&bytes.length<=limit);return {bytes,digest:hash(bytes)}}
    const text=bytes.toString('utf8')
    ensure(bytes.length<=limit&&!text.includes('\0')&&bytes.equals(Buffer.from(text)),denied)
    return {path,text,digest:hash(bytes),mode:stat.mode&0o777,ino:stat.ino,dev:stat.dev}
  } finally { closeSync(fd) }
}

export function prepareFile(root,tool,args){
  const create=tool==='work_create', check=tool==='work_check'
  const old=snapshot(root,args.path,create)
  const {path}=old
  const review={...args}
  let output
  if(check){
    ensure(['javascript','json'].includes(args.kind))
    review.command=args.kind==='javascript'?'node --check --input-type='+(path.endsWith('.cjs')?'commonjs':'module')+' (stdin)':'JSON.parse'
  }else if(create){
    ensure(typeof args.content==='string'&&args.content.length<=16000)
    output=args.content
  }else{
    ensure(tool==='work_replace'&&typeof args.before==='string'&&args.before.length>0&&args.before.length<=8000&&typeof args.after==='string'&&args.after.length<=8000&&args.before!==args.after)
    const index=old.text.indexOf(args.before)
    ensure(index>=0&&index===old.text.lastIndexOf(args.before),'原文需要在文件中精确匹配一次。')
    output=old.text.slice(0,index)+args.after+old.text.slice(index+args.before.length)
    review.line=old.text.slice(0,index).split('\n').length
  }
  if(!check)ensure(!output.includes('\0')&&Buffer.byteLength(output)<=textLimit&&Buffer.from(output).toString()===output)
  if(!create)review.originalSha256=old.digest
  if(tool==='work_replace')review.targetVersion=hash(JSON.stringify([old.dev,old.ino,old.mode,old.digest]))
  const verifyOriginal=()=>{
    const now=snapshot(root,args.path,create)
    ensure(now.path===path&&now.digest===old.digest&&now.ino===old.ino&&now.dev===old.dev&&now.mode===old.mode,'文件已变化，请重新读取和申请。')
  }
  return {review,run:async signal=>{
    verifyOriginal()
    signal.throwIfAborted()
    if(check){
      if(args.kind==='json'){
        try{JSON.parse(old.text)}catch{throw Error('JSON 格式校验未通过。')}
      }else await checkScript(old.text,path.endsWith('.cjs'),signal)
      return {verified:true,kind:args.kind,sha256:old.digest}
    }
    // Exclusive create, or replace only the reviewed base after rechecking it.
    const dest=create?path:join(dirname(path),'.opencot-'+randomUUID()+'.tmp')
    const fd=openSync(dest,'wx',old.mode??0o600)
    let temporary=!create
    try{
      try {writeFileSync(fd,output);fsyncSync(fd)}finally{closeSync(fd)}
      if(!create){
        verifyOriginal()
        renameSync(dest,path)
        temporary=false
      }
      const saved=snapshot(root,args.path,false)
      ensure(saved.digest===hash(output),'写入后复核失败，请检查文件。')
      return {verified:true,path:args.path,bytes:Buffer.byteLength(output),sha256:saved.digest}
    } finally {if(temporary)unlinkSync(dest)}
  }}
}

// Never pass model input as flags, a path or executable source to a shell.
// Syntax checking stdin also avoids loading a workspace's Node configuration.
export function checkScript(text,cjs,signal){
  return new Promise((resolve,reject)=>{
    const child=spawn(process.execPath,['--check','--input-type='+(cjs?'commonjs':'module')],{
      shell:false,windowsHide:true,env:{SystemRoot:process.env.SystemRoot},timeout:8000,signal,stdio:['pipe','ignore','pipe']})
    child.stdin.on('error',()=>{})
    let diagnostic=''
    child.stderr.on('data',b=>{if(diagnostic.length<4096)diagnostic+=b})
    child.once('error',()=>reject(Error('语法检查未完成。')))
    child.once('close',code=>code===0?resolve():reject(Error('JavaScript 语法校验未通过 '+(diagnostic.match(/\[stdin\]:\d+/)?.[0]||''))))
    child.stdin.end(text)
  })
}
