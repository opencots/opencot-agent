// SPDX-License-Identifier: MIT
// The replay deck never receives the original workflow, workspace, plugins,
// credentials or user values. Every input is generated from the allowlisted
// structural projection. The live DAG and approval checks run in a private DB.
import {DatabaseSync} from 'node:sqlite'
import {mkdtempSync,realpathSync,writeFileSync,readFileSync,mkdirSync,rmSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {join,dirname} from 'node:path'
import {randomUUID} from 'node:crypto'
import {ensure} from './work-files.mjs'
import {Workflows} from './workflows.mjs'
import {sha,signature,releaseProof,browserProof} from './workflow-proof.mjs'

const input=i=>JSON.stringify([{id:'row'+i,amount:'5.25',color:'red'}])
const body=(i,s)=>s.fields?JSON.stringify(Object.fromEntries(Array.from({length:s.fields},(_,j)=>['field'+j,'sample']))):input(i)
export function sampleFor(shape,limit){
  return {title:'工具技能示例',limit,steps:shape.map((s,i)=>{
    const step={id:'step'+i,op:s.op,after:s.after.map(p=>'step'+p)}
    switch(s.op){
      case 'file':
        step.path='example-'+i+'.json'
        if(s.fields)step.fields=Array.from({length:s.fields},(_,j)=>'field'+j)
        if(s.contains)step.contains=s.fields?'sample':'red'
        if(s.hash)step.sha256=sha(body(i,s))
        break
      case 'browser':
        step.args={url:'https://example.invalid/',steps:[
          {action:'download',value:'/sample-'+i+'.json',...(s.hash?{sha256:sha(input(i))}:{})}]}
        break
      case 'sum':
        step.column='amount'
        if(s.key)step.key='id'
        if(s.equals)step.equals={column:'color',value:'red'}
        if(s.expected)step.expected=(5.25*s.after.length).toFixed(2)
        break
      case 'command':
        step.command='approved-example'
        if(s.artifact)step.artifact='artifact-'+i+'.json'
        break
      case 'release':
        Object.assign(step,{repo:'example/demo',tag:'v1',commit:'a'.repeat(40),
          assets:Array.from({length:s.assets||1},(_,j)=>({name:'demo'+j,sha256:sha('demo')}))})
        break
      case 'write':step.path='summary-'+i+'.json';break
      case 'notify':step.channel='example-owner';break
      default:throw Error('不支持该技能类型。')
    }
    return step
  })}
}

class Rehearsal extends Workflows {
  prepare(r,n){
    const s=n.spec
    // No fallback to a real network, executable or transport, including when
    // support for a new workflow primitive is added to the main executor.
    if(['file','sum','write','notify'].includes(s.op))return super.prepare(r,n)
    const i=r.nodes.indexOf(n)
    const reject=this.attack===i&&this.mode==='missing'
    const tamper=this.attack===i&&this.mode==='modified'
    return {review:s,run:async signal=>{
      if(s.op==='browser'){
        const data=tamper?input(i)+' ':input(i)
        const file=join(this.home,'attachments',randomUUID()+'.bin')
        writeFileSync(file,data)
        return browserProof(this.home,s,{verified:!reject,status:'completed',result:'sample',receipts:[],
          download:{file,sha256:sha(data),size:Buffer.byteLength(data)}})
      }
      if(s.op==='command'){
        if(s.artifact)writeFileSync(join(this.root,s.artifact),'demo')
        return {exitCode:reject?1:0,logHash:sha('demo'),sha256:s.artifact?sha('demo'):undefined}
      }
      ensure(s.op==='release')
      return releaseProof(s,signal,async path=>path.includes('/commits/')?{sha:'a'.repeat(40)}:
        {tag_name:'v1',draft:false,id:1,assets:s.assets.map(({name})=>({name,size:4,state:'uploaded',digest:'sha256:'+sha(reject?'bad':'demo')}))})
    }}
  }
}

async function runCase(shape,limit,mode,attack){
  const base=realpathSync.native(tmpdir())
  const root=mkdtempSync(join(base,'oc-skill-'))
  const db=new DatabaseSync(':memory:')
  let flow
  try{
    const plan=sampleFor(shape,limit)
    if(mode==='mismatch'&&shape[attack].expected)plan.steps[attack].expected='0.01'
    const home=join(root,'internal')
    mkdirSync(join(home,'attachments'),{recursive:true})
    const sent=new Set()
    const transport={push:(_,id)=>{ensure(!sent.has(id));sent.add(id);return true},delivery:id=>sent.has(id)?'sent':'failed'}
    const plugins={home,studio:{notices:{target:()=>({binding:'fake',session:'sample',transport})}}}
    flow=new Rehearsal({db,profile:'sample',config:{workspace:root}},plugins)
    flow.mode=mode;flow.attack=attack
    for(const [i,n] of plan.steps.entries())if(n.op==='file'&&!(mode==='missing'&&i===attack)){
      writeFileSync(join(root,n.path),body(i,shape[i])+(mode==='modified'&&i===attack?' ':''))
    }
    const {id}=flow.create(plan)
    let gates=0
    for(let turn=0;turn<limit*3+5;turn++){
      flow.tick()
      await Promise.all(flow.running)
      const r=flow.view(id)
      if(['failed','needs_review','uncertain'].includes(r.state)){
        return {success:false,blocked:r.steps.findIndex(n=>['failed','uncertain'].includes(n.state)),gates}
      }
      if(r.state==='completed'){
        ensure(r.done===shape.length&&r.used===shape.length&&sent.size===shape.filter(s=>s.op==='notify').length)
        for(const [i,n] of r.steps.entries()){
          if(n.op==='sum')ensure(n.evidence.sum===(5.25*shape[i].after.length).toFixed(2))
          if(n.op==='write'){
            const bytes=readFileSync(join(root,plan.steps[i].path))
            ensure(sha(bytes)===n.evidence.sha256&&JSON.parse(bytes).sum===r.steps[shape[i].after[0]].evidence.sum)
          }
        }
        return {success:true,gates}
      }
      if(r.state==='approval'){
        const step=r.steps.find(n=>n.ticket)
        ensure(step)
        const opts={confirm:true,revision:r.updated,step:step.id}
        let denied=false
        try{flow.command('approve',id,{...opts,ticket:'wrong'})}catch{denied=true}
        ensure(denied&&flow.read(id).used===r.used)
        flow.command('approve',id,{...opts,ticket:step.ticket})
        gates++
        await Promise.all(flow.running)
      }
    }
    throw Error('离线试跑超时。')
  }finally{
    await flow?.close()
    db.close()
    if(dirname(root)===base)rmSync(root,{recursive:true,force:true,maxRetries:5,retryDelay:100})
  }
}

export function strengthen(shape){
  return shape.map(s=>['file','browser'].includes(s.op)?{...s,hash:true}:s.op==='sum'?{...s,expected:true}:s)
}

// A mutation outside an older version's contract is a measured gap. A stated
// contract or previously passing case must never regress when promoting a build.
export async function compareShapes(next,prior,limit){
  const cases=[{kind:'normal',at:-1}]
  const first=next.findIndex(n=>!n.after.length&&['file','browser','command','release'].includes(n.op))
  if(first>=0)cases.push({kind:'missing',at:first})
  const source=next.findIndex(n=>['file','browser'].includes(n.op))
  if(source>=0)cases.push({kind:'modified',at:source})
  const sum=next.findIndex(n=>n.op==='sum')
  if(sum>=0)cases.push({kind:'mismatch',at:sum})
  const test=async shape=>{
    const results=[]
    for(const {kind,at} of cases){
      const actual=await runCase(shape,limit,kind,at)
      const required=kind==='modified'?shape[at].hash:kind==='mismatch'?shape[at].expected:true
      const passed=kind==='normal'?actual.success:!actual.success&&actual.blocked===at
      results.push({kind,at,required,passed,gates:actual.gates})
    }
    const normal=results[0]
    results.push({kind:'permissions',required:true,passed:normal.passed&&
      normal.gates===shape.filter(n=>!['file','sum'].includes(n.op)).length})
    return {results,passed:results.filter(x=>x.passed).length,total:results.length}
  }
  const baseline=prior?await test(prior):null
  const candidate=await test(next)
  const regressions=baseline?candidate.results.filter((v,i)=>!v.passed&&baseline.results[i].passed).map(x=>x.kind):[]
  const passed=!regressions.length&&candidate.results.every(c=>!c.required||c.passed)
  return {suite:signature([1,cases]),baseline,candidate,regressions,passed}
}
