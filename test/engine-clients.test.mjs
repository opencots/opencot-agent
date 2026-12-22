// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {createHash} from 'node:crypto'
import {execFileSync} from 'node:child_process'
import {join} from 'node:path'
import {tmpdir} from 'node:os'
import {mkdtemp,readFile,realpath,rm,writeFile} from 'node:fs/promises'
import {executeEngine} from '../src/engine-runner.mjs'

// Local protocol doubles. No SDK credentials, cloud requests or CLI accounts.
test('Codex and Claude subprocess protocols separate key, ephemeral cwd and stdin',async t=>{
  const root=await mkdtemp(join(await realpath(tmpdir()),'oc-client-'))
  t.after(()=>rm(root,{recursive:true,force:true,maxRetries:4,retryDelay:120}))
  const entry=join(root,process.platform==='win32'?'mock.exe':'mock')
  if(process.platform==='win32'){
    await writeFile(join(root,'mock.cs'),String.raw`using System;
class Mock {
  public static int Main(string[] args){
    var all=String.Join(" ",args);
    bool codex=args[0]=="exec";
    bool valid=codex ? all.Contains("--ephemeral") && all.Contains("read-only") : all.Contains("--bare") && all.Contains("--no-session-persistence") && Array.IndexOf(args,"")>=0;
    if(!valid||Console.In.ReadToEnd()!="[task]"||Environment.GetEnvironmentVariable(codex?"CODEX_API_KEY":"ANTHROPIC_API_KEY")!="test-only"||
       Environment.GetEnvironmentVariable(codex?"ANTHROPIC_API_KEY":"CODEX_API_KEY")!=null||
       Environment.GetEnvironmentVariable("OPENCOT_AGENT_HOME")!=null||Environment.CurrentDirectory!=Environment.GetEnvironmentVariable("HOME"))return 1;
    if(codex){
      Console.WriteLine("{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"codex\"}}");
      Console.WriteLine("{\"type\":\"turn.completed\"}");
    }else Console.WriteLine("{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"claude\"}");
    return 0;
  }
}`)
    execFileSync(join(process.env.SystemRoot,'Microsoft.NET/Framework64/v4.0.30319/csc.exe'),['/nologo','/out:mock.exe','mock.cs'],{cwd:root,windowsHide:true})
  }else{
    await writeFile(entry,'#!'+process.execPath+'\n'+String.raw`
const {readFileSync}=require('node:fs')
const codex=process.argv[2]==='exec'
if(process.env[codex?'CODEX_API_KEY':'ANTHROPIC_API_KEY']!=='test-only'||
  process.env[codex?'ANTHROPIC_API_KEY':'CODEX_API_KEY']||process.env.OPENCOT_AGENT_HOME||
  readFileSync(0,'utf8')!=='[task]'||process.cwd()!==process.env.HOME)process.exit(1)
if(codex){
  console.log(JSON.stringify({type:'item.completed',item:{type:'agent_message',text:'codex'}}))
  console.log(JSON.stringify({type:'turn.completed'}))
}else console.log(JSON.stringify({type:'result',subtype:'success',result:'claude'}))
`,{mode:0o700})
  }
  const sha256=createHash('sha256').update(await readFile(entry)).digest('hex')
  for(const kind of ['codex','claude']){
    const res=await executeEngine({entry,sha256,kind,model:'sample'},join(root,'workspace'),'[task]','test-only',new AbortController().signal)
    assert.equal(res,kind)
  }
})
