// SPDX-License-Identifier: MIT


import {createHash} from 'node:crypto'
import {execFileSync} from 'node:child_process'
import {join} from 'node:path'
import {tmpdir} from 'node:os'
import {mkdtemp,readFile,realpath,rm,writeFile} from 'node:fs/promises'


// Local protocol doubles. No SDK credentials, cloud requests or CLI accounts.
export async function mockEngine(t){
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
    var data=new System.IO.StreamReader(Console.OpenStandardInput(),System.Text.Encoding.UTF8).ReadToEnd();
    bool repair=data.Contains("repair-fixture")&&data.Contains("return 2");
    bool proposal=data.StartsWith("Return one JSON object only")&&(data.Contains("return 1")||repair);
    bool batch=data.StartsWith("Return only JSON")&&data.Contains("codex/b.js");
    bool demo=data.StartsWith("Review the source below")||proposal||batch;
    if(demo && data.Contains("simulate-crash"))return 3;
    if(demo && data.Contains("simulate-late"))System.Threading.Thread.Sleep(1200);
    if(!valid||(!demo && data!="[task]")||Environment.GetEnvironmentVariable(codex?"CODEX_API_KEY":"ANTHROPIC_API_KEY")!=(demo?"test-only-project":"test-only")||
       Environment.GetEnvironmentVariable(codex?"ANTHROPIC_API_KEY":"CODEX_API_KEY")!=null||
       Environment.GetEnvironmentVariable("OPENCOT_AGENT_HOME")!=null||Environment.CurrentDirectory!=Environment.GetEnvironmentVariable("HOME"))return 1;
    var value=proposal?"{\\\"edits\\\":[{\\\"before\\\":\\\"return 1\\\",\\\"after\\\":\\\"return 2\\\"}]}":(codex?"codex":"claude");
    if(repair)value=value.Replace("return 2","return 3").Replace("return 1","return 2");
    if(batch){
      var edit="\\\"edits\\\":[{\\\"before\\\":\\\"return 1\\\",\\\"after\\\":\\\"return 2\\\"}]";
      value="{\\\"files\\\":[{\\\"file\\\":\\\"codex/a.js\\\","+edit+"},{\\\"file\\\":\\\"codex/b.js\\\","+edit+"}]}";
    }
    if(codex){
      Console.WriteLine("{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\""+value+"\"}}");
      Console.WriteLine("{\"type\":\"turn.completed\"}");
    }else Console.WriteLine("{\"type\":\"result\",\"subtype\":\"success\",\"result\":\""+value+"\"}");
    return 0;
  }
}`)
    execFileSync(join(process.env.SystemRoot,'Microsoft.NET/Framework64/v4.0.30319/csc.exe'),['/nologo','/out:mock.exe','mock.cs'],{cwd:root,windowsHide:true})
  }else{
    await writeFile(entry,'#!'+process.execPath+'\n'+String.raw`
const {readFileSync}=require('node:fs')
const codex=process.argv[2]==='exec'
const data=readFileSync(0,'utf8'),repair=data.includes('repair-fixture')&&data.includes('return 2')
const proposal=data.startsWith('Return one JSON object only')&&(data.includes('return 1')||repair)
const batch=data.startsWith('Return only JSON')&&data.includes('codex/b.js')
const demo=data.startsWith('Review the source below')||proposal||batch
const value=batch?JSON.stringify({files:['codex/a.js','codex/b.js'].map(file=>({file,edits:[{before:'return 1',after:'return 2'}]}))}):proposal?JSON.stringify({edits:[repair?{before:'return 2',after:'return 3'}:{before:'return 1',after:'return 2'}]}):codex?'codex':'claude'
if(demo && data.includes('simulate-crash'))process.exit(3)
if(demo && data.includes('simulate-late'))Atomics.wait(new Int32Array(new SharedArrayBuffer(4)),0,0,1200)
if(process.env[codex?'CODEX_API_KEY':'ANTHROPIC_API_KEY']!==(demo?'test-only-project':'test-only')||
  process.env[codex?'ANTHROPIC_API_KEY':'CODEX_API_KEY']||process.env.OPENCOT_AGENT_HOME||
  (!demo && data!=='[task]')||process.cwd()!==process.env.HOME)process.exit(1)
if(codex){
  console.log(JSON.stringify({type:'item.completed',item:{type:'agent_message',text:value}}))
  console.log(JSON.stringify({type:'turn.completed'}))
}else console.log(JSON.stringify({type:'result',subtype:'success',result:value}))
`,{mode:0o700})
  }
  const sha256=createHash('sha256').update(await readFile(entry)).digest('hex')
  return {entry,sha256,workspace:join(root,'workspace')}
}
