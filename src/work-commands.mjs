// SPDX-License-Identifier: MIT
import { lstatSync, readFileSync, realpathSync } from 'node:fs'
import { basename, isAbsolute, join, relative, sep } from 'node:path'
import { spawn } from 'node:child_process'
import { ensure } from './work-files.mjs'

// The model can select a name only. Paths and argument vectors live outside
// the workspace, are scoped to the exact workspace and never interpolated.
export function commands(home,root){
  const file=join(home,'work-commands.json')
  const rows=new Map()
  const info=lstatSync(file,{throwIfNoEntry:false})
  if(!info)return rows
  try{
    ensure(info.isFile()&&info.nlink===1&&info.size<=32768)
    const policy=JSON.parse(readFileSync(file,'utf8'))
    ensure(policy.workspace===root&&Array.isArray(policy.commands)&&policy.commands.length<=16)
    for(const {name,executable,args} of policy.commands){
      ensure(typeof name==='string'&&/^[a-zA-Z][a-zA-Z0-9_-]{0,39}$/.test(name)&&!rows.has(name))
      ensure(typeof executable==='string'&&isAbsolute(executable)&&!executable.startsWith('\\\\'))
      ensure(Array.isArray(args)&&args.length<=24&&args.every(a=>typeof a==='string'&&a.length<=512&&!/[\x00-\x1f]/.test(a)))
      const path=realpathSync.native(executable)
      const meta=lstatSync(path)
      const rel=relative(root,path)
      ensure(meta.isFile()&&(isAbsolute(rel)||rel.startsWith('..'+sep)))
      ensure(process.platform!=='win32'||/\.exe$/i.test(path))
      ensure(!/^(?:cmd|powershell|pwsh|sh|bash|wscript|cscript|zsh|fish|dash)(?:\.exe)?$/i.test(basename(path)))
      rows.set(name,{name,executable:path,args,workspace:root,size:meta.size,modified:meta.mtimeMs})
    }
    return rows
  }catch{return new Map()}
}

export function prepareCommand(home,root,name,approved){
  ensure(typeof name==='string'&&approved.has(name))
  const review=approved.get(name)
  return {review,run:async signal=>{
    ensure(JSON.stringify(commands(home,root).get(name))===JSON.stringify(review)&&realpathSync.native(root)===root)
    signal.throwIfAborted()
    const env={}
    for(const key of ['SystemRoot','TEMP','TMP','TMPDIR','LANG','LC_ALL'])if(process.env[key])env[key]=process.env[key]
    return new Promise((resolve,reject)=>{
      const child=spawn(review.executable,review.args,{cwd:root,env,windowsHide:true,shell:false,
        stdio:['ignore','pipe','pipe'],signal,timeout:15000,killSignal:'SIGKILL'})
      let bytes=0
      const chunks=[]
      const collect=b=>{
        if(bytes<8192)chunks.push(b.subarray(0,8192-bytes))
        bytes+=b.length
        if(bytes>1024*1024)child.kill('SIGKILL')
      }
      child.stdout.on('data',collect)
      child.stderr.on('data',collect)
      const deadline=setTimeout(()=>{
        child.kill('SIGKILL')
        child.stdout.destroy()
        child.stderr.destroy()
        reject(Error('Command deadline exceeded'))
      },16000)
      child.once('error',()=>{clearTimeout(deadline);reject(Error('Command unavailable'))})
      child.once('close',(code,reason)=>{
        clearTimeout(deadline)
        if(reason||!Number.isInteger(code))return reject(Error('Command interrupted'))
        resolve({verified:code===0,exitCode:code,output:Buffer.concat(chunks).toString('utf8'),truncated:bytes>8192})
      })
    })
  }}
}
