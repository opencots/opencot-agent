// SPDX-License-Identifier: MIT
// Shared by the author SDK and the agent. No package-supplied module imports.
import {createHash,createPublicKey,verify} from 'node:crypto'

export const format='opencot.package/1'
const version=/^(?:0|[1-9]\d{0,3})\.(?:0|[1-9]\d{0,3})\.(?:0|[1-9]\d{0,3})$/
const id=/^[a-z][a-z0-9-]{1,39}$/
const string=(s,n)=>typeof s==='string'&&s.length<=n&&!!s.trim()&&!/[\x00-\x08\x0b-\x1f\x7f-\x9f\u200b-\u200f\u202a-\u202e\u2066-\u2069]/u.test(s)
const record=v=>v&&typeof v==='object'&&!Array.isArray(v)&&Object.getPrototypeOf(v)===Object.prototype
const fields=(o,keys)=>record(o)&&Object.keys(o).length===keys.split(' ').length&&keys.split(' ').every(k=>Object.hasOwn(o,k))
const required=(ok,msg='插件格式或权限声明不符合 opencot.package/1。')=>{if(!ok)throw Error(msg)}
export const sha=bytes=>createHash('sha256').update(bytes).digest('hex')
export function compareVersions(a,b){
  required(typeof a==='string'&&typeof b==='string'&&version.test(a)&&version.test(b))
  const right=b.split('.').map(Number)
  for(const [index,value] of a.split('.').entries()){
    const delta=Number(value)-right[index]
    if(delta)return delta
  }
  return 0
}
const ops=['trim','trim-lines','drop-blank','unique-lines','sort-lines','number-lines','bullet-lines',
  'split-comma','join-comma','upper','lower','count-lines','json-pretty','json-compact']
export function manifest(m){
  required(fields(m,'format repository id name description kind version permissions requires steps example')&&m.format===format)
  required(string(m.repository,170)&&/^[a-z0-9][a-z0-9-]{0,38}\/[a-z0-9][a-z0-9_.-]{0,99}$/.test(m.repository))
  required(string(m.id,40)&&id.test(m.id)&&m.id!=='constructor'&&string(m.name,48)&&!m.name.includes('\n'))
  required(string(m.description,240)&&string(m.version,20)&&version.test(m.version)&&string(m.example,500))
  required(['tool','skill','channel','adapter'].includes(m.kind))
  if(m.kind==='adapter'){
    required(JSON.stringify(m.permissions)===JSON.stringify(['owner-dm','model','reply']))
    required(fields(m.requires,'agent plugins')&&compareVersions(m.requires.agent,'0.9.23')>=0&&
      record(m.requires.plugins)&&Object.keys(m.requires.plugins).length===0)
    required(JSON.stringify(m.steps)===JSON.stringify(['opencot.channel/1']))
    return m
  }
  const model=m.kind==='skill',channel=m.kind==='channel'
  const scopes=model?['text','model']:channel?['text','owner-message']:['text']
  required(JSON.stringify(m.permissions)===JSON.stringify(scopes))
  const req=m.requires
  required(fields(req,channel?'agent plugins channel':'agent plugins')&&string(req.agent,20)&&version.test(req.agent)&&record(req.plugins))
  if(channel)required(['loopback','feishu','wechat','wecom','dingtalk'].includes(req.channel))
  const deps=Object.entries(req.plugins)
  required(deps.length<=4&&deps.every(([k,v])=>id.test(k)&&k!==m.id&&k!=='constructor'&&string(v,20)&&version.test(v)))
  required(Array.isArray(m.steps)&&m.steps.length>=1&&m.steps.length<=(model?5:16)&&m.steps.every(s=>string(s,model?1200:160)))
  if(model)required(!deps.length&&m.steps[0].includes('{{input}}'))
  else{
    required(m.steps.every(s=>ops.includes(s)||/^prefix-lines:[^\n]{1,80}$/u.test(s)||
      (s.startsWith('use:')&&Object.hasOwn(req.plugins,s.slice(4)))))
    required(deps.every(([k])=>m.steps.includes('use:'+k)))
  }
  return m
}

// Fixed fields and recursively sorted object keys. JSON serialization never
// depends on the insertion order used by the producer of the manifest.
function canonical(v){
  if(Array.isArray(v))return v.map(canonical)
  if(record(v))return Object.fromEntries(Object.keys(v).sort().map(k=>[k,canonical(v[k])]))
  return v
}
export const signedBytes=m=>Buffer.from(JSON.stringify(canonical(manifest(m))),'utf8')
export function inspect(bundle){
  required(fields(bundle,'manifest publicKey signature'))
  required(typeof bundle.publicKey==='string'&&typeof bundle.signature==='string'&&bundle.publicKey.length===60&&bundle.signature.length===88)
  const bytes=signedBytes(bundle.manifest)
  let author
  try{
    const der=Buffer.from(bundle.publicKey,'base64')
    const sig=Buffer.from(bundle.signature,'base64')
    const key=createPublicKey({key:der,type:'spki',format:'der'})
    required(key.asymmetricKeyType==='ed25519'&&sig.length===64&&sig.toString('base64')===bundle.signature)
    required(key.export({type:'spki',format:'der'}).toString('base64')===bundle.publicKey)
    required(verify(null,bytes,key,sig))
    author=sha(der)
  }catch{throw Error('插件 Ed25519 签名无效。')}
  return {...bundle.manifest,author,digest:sha(bytes)}
}

// Input is the entire capability. No URLs, filesystem handles, regular
// expressions or program text are accepted by the interpreter.
export function transform(steps,input){
  if(typeof input==='string')input=input.replaceAll('\r\n','\n')
  required(string(input,8000),'请输入 1 至 8000 字的普通文本。')
  let value=input
  for(const step of steps){
    switch(step){
      case 'trim':value=value.trim();break
      case 'trim-lines':value=value.split(/\r?\n/).map(l=>l.trim()).join('\n');break
      case 'drop-blank':value=value.split(/\r?\n/).filter(l=>l.trim()).join('\n');break
      case 'unique-lines':value=[...new Set(value.split(/\r?\n/))].join('\n');break
      case 'sort-lines':value=value.split(/\r?\n/).sort().join('\n');break
      case 'number-lines':value=value.split(/\r?\n/).map((l,i)=>(i+1)+'. '+l).join('\n');break
      case 'bullet-lines':value=value.split(/\r?\n/).map(l=>'- '+l).join('\n');break
      case 'split-comma':value=value.split(/[,，]/).join('\n');break
      case 'join-comma':value=value.split(/\r?\n/).join(', ');break
      case 'upper':value=value.toUpperCase();break
      case 'lower':value=value.toLowerCase();break
      case 'count-lines':value=String(value?value.split(/\r?\n/).length:0);break
      case 'json-pretty':case 'json-compact':{
        // Bound pretty printing of deeply nested user input.
        let containers=0
        for(const c of value){
          if(c==='['||c==='{')containers++
          required(containers<=256,'JSON 结构过大。')
        }
        try{value=JSON.stringify(JSON.parse(value),null,step==='json-pretty'?2:0)}
        catch{throw Error('请输入有效 JSON。')}
        break
      }
      default:
        required(/^prefix-lines:[^\n]{1,80}$/u.test(step))
        value=value.split(/\r?\n/).map(l=>step.slice(13)+l).join('\n')
    }
    required(value.length<=16000,'工具结果超过 16000 字。')
  }
  return value
}
