// SPDX-License-Identifier: MIT
import {spawn} from 'node:child_process'
import {createHmac,randomBytes,timingSafeEqual} from 'node:crypto'
import {once} from 'node:events'
import {readFile} from 'node:fs/promises'
import {createServer} from 'node:http'
import {fileURLToPath} from 'node:url'
import {Identity} from './cloud.mjs'
import {request} from './ipc.mjs'
import {checkSession} from './workspace.mjs'
import {validResume} from './chat-recovery.mjs'

const uuid=/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i
const invalid=()=>Object.assign(Error('Remote operation is unavailable.'),{status:400})

function equal(a,b){
  if(typeof a!=='string'||typeof b!=='string')return false
  const left=Buffer.from(a),right=Buffer.from(b)
  return left.length===right.length&&timingSafeEqual(left,right)
}

export function peerGrant(token,config){
  if(typeof token!=='string'||!/^[A-Za-z0-9_-]{1,1024}\.[0-9a-f]{64}$/.test(token))return null
  const [body,signature]=token.split('.')
  const expected=createHmac('sha256',config.secret).update(body).digest('hex')
  if(!equal(signature,expected))return null
  try{
    const g=JSON.parse(Buffer.from(body,'base64url').toString('utf8'))
    const now=Math.floor(Date.now()/1000)
    if(g.agent!==config.agent||g.owner!==config.owner||!/^[a-f0-9]{16}$/.test(g.device)||
      !/^[a-f0-9]{32}$/.test(g.id)||!Number.isSafeInteger(g.until)||g.until<=now||g.until>now+600)return null
    if(g.kind==='peer'&&g.subject===undefined&&g.serviceId===undefined&&/^[a-f0-9]{64}$/.test(g.offer))return g
    if(!uuid.test(g.subject)||g.subject.toLowerCase()===g.owner.toLowerCase())return null
    if(g.kind==='guest-check'&&!g.offer&&!g.serviceId&&g.until<=now+20)return g
    if(g.kind==='guest-peer'&&uuid.test(g.serviceId)&&/^[a-f0-9]{64}$/.test(g.offer))return g
  }catch{/* Invalid signed content is a denied grant. */}
  return null
}

export async function remoteCall(home,device,body,call=request){
  const {action,session,requestId,prompt}=body??{}
  const operation=['action','session','requestId','metadataRev']
  const allowed={list:['action'],history:['action','session','requestId','resume'],send:['action','session','requestId','prompt'],receipt:['action','session','requestId'],
    control:['action','session','requestId','mode','runToken','prompt','changeRevision'],
    branch:[...operation,'messageId','title'],trash:operation,restore:operation,purge:[...operation,'confirm']}
  if(!Object.hasOwn(allowed,action)||Object.keys(body).some(key=>!allowed[action].includes(key)))throw invalid()
  if(action!=='list')checkSession(session)
  if((requestId!==undefined||action==='send'||action==='receipt')&&(typeof requestId!=='string'||!uuid.test(requestId)))throw invalid()
  if(action==='send'){
    if(typeof prompt!=='string'||!prompt.trim()||prompt.length>12000)throw invalid()
    return call(home,'chat',{session,requestId,prompt:prompt.trim(),remote:true,device,channel:'paired'})
  }
  if(action==='control'){
    const {mode,runToken}=body
    const message=mode==='queue'||mode==='stop-send'
    const decision=mode==='send-change'||mode==='approve-change'||mode==='reject-change'
    if(decision?typeof body.changeRevision!=='string'||!/^[a-f0-9]{64}$/.test(body.changeRevision):body.changeRevision!==undefined)throw invalid()
    if((!message&&!decision&&!['stop','drop','stop-review','ack-review','stop-change','ack-change'].includes(mode))||typeof requestId!=='string'||!uuid.test(requestId)||
       typeof runToken!=='string'||!uuid.test(runToken)||
       (message?typeof prompt!=='string'||!prompt.trim()||prompt.length>12000:prompt!==undefined))throw invalid()
    return call(home,'conversation',{action,session,remote:true,device,channel:'paired',
      options:{requestId,mode,runToken,...(decision?{changeRevision:body.changeRevision}:{}),...(message?{prompt:prompt.trim()}:{})}})
  }
  if(allowed[action].includes('metadataRev')){
    const {metadataRev,messageId,title,confirm}=body
    if(typeof requestId!=='string'||!uuid.test(requestId)||!Number.isSafeInteger(metadataRev)||metadataRev<0||
       (action==='purge'&&confirm!==true)||(action==='branch'&&(typeof messageId!=='string'||!messageId||messageId.length>512||
       title!==undefined&&(typeof title!=='string'||!title.trim()||title.length>100))))throw invalid()
    return call(home,'conversation',{action,session,remote:true,device,channel:'paired',options:{requestId,metadataRev,messageId,title,confirm}})
  }
  if(body.resume!==undefined&&(requestId!==undefined||!validResume(body.resume)))throw invalid()
  return call(home,'conversation',{action,session,remote:true,device,channel:'paired',options:{requestId,...(body.resume?{resume:body.resume}:{})}})
}

export async function openPeerBridge(home,config,{identity=new Identity(home),call=request,managed=false}={}){
  const token=randomBytes(32).toString('hex')
  let ownerCheck,checkedAt=0
  const generation=identity.generation
  const owner=(fresh=false)=>{
    if(generation!==identity.generation)return false
    if(fresh||Date.now()>=checkedAt){
      checkedAt=Date.now()+30000
      ownerCheck=identity.command('status').then(view=>view.signedIn&&view.accountId===config.owner).catch(()=>false)
    }
    return ownerCheck
  }
  if(!await owner())throw Object.assign(Error('The enrolled owner must be signed in to this agent.'),{code:'EREMOTEOWNER'})

  const server=createServer({requestTimeout:10000,headersTimeout:5000,maxHeaderSize:8192},async(req,res)=>{
    const json=(status,value)=>{
      res.writeHead(status,{'Content-Type':'application/json','Cache-Control':'no-store'})
      res.end(JSON.stringify(value))
    }
    if(req.method!=='POST'||req.url!=='/call'||!equal(req.headers.authorization,'Bearer '+token))return json(403,{error:'Access denied.'})
    const grant=peerGrant(req.headers['x-opencot-peer'],config)
    if(!grant||!await owner())return json(403,{error:'Owner authorization expired.'})
    try{
      const chunks=[]
      let used=0
      for await(const chunk of req){
        used+=chunk.length
        if(used>64*1024)throw invalid()
        chunks.push(chunk)
      }
      const body=JSON.parse(Buffer.concat(chunks).toString('utf8'))
      if(generation!==identity.generation||grant.until<=Date.now()/1000)return json(403,{error:'Owner authorization expired.'})
      if(grant.kind!=='peer'){
        // Transport and identity never come from the data channel body.
        // Forward the original signed grant for a fresh local policy check.
        const data=await call(home,'guest',{remote:true,channel:'guest',
          options:{proof:req.headers['x-opencot-peer'],body}})
        if(!data||data.denied||generation!==identity.generation)return json(403,{error:'Access denied.'})
        return json(200,data)
      }
      if(['pair','branch','trash','restore','purge','control'].includes(body?.action)&&(!await owner(true)||grant.until<=Date.now()/1000))
        return json(403,{error:'Owner authorization expired.'})
      if(managed&&body?.action==='pair'){
        if(Object.keys(body).length!==2||typeof body.key!=='string'||!/^[a-f0-9]{64}$/.test(body.key))throw invalid()
        const result=await call(home,'phone-entry',{remote:true,channel:'paired',proof:req.headers['x-opencot-peer'],key:body.key})
        if(generation!==identity.generation||!['approved','pending','revoked','full'].includes(result?.state))
          return json(403,{error:'Access denied.'})
        return json(200,result)
      }
      const invoke=managed?(home,method,packet)=>call(home,method,{...packet,proof:req.headers['x-opencot-peer']}):call
      const data=await remoteCall(home,grant.device,body,invoke)
      if(generation!==identity.generation)return json(403,{error:'Owner authorization expired.'})
      json(200,data)
    }catch(error){
      if(error.message==='Phone access changed.')return json(403,{error:'Phone access changed.',phone:true})
      if(!res.destroyed)json(error.code==='ENOENT'?503:400,{error:'Agent request unavailable.'})
    }
  })
  server.listen(0,'127.0.0.1')
  await once(server,'listening')
  return {url:'http://127.0.0.1:'+server.address().port+'/call',token,close:()=>{server.close();server.closeAllConnections()}}
}

async function main(){
  const [file]=process.argv.slice(2)
  if(!file)throw Error('A remote agent configuration is required.')
  const config=JSON.parse(await readFile(file,'utf8'))
  if(!config||!['agent','owner','secret','home','binary','signal'].every(key=>typeof config[key]==='string')||
    !/^[a-z2-7]{25}[aeimquy4]$/.test(config.agent)||!/^[a-f0-9]{64}$/.test(config.secret)||config.signal!=='https://dev.opencot.ai')throw invalid()
  const bridge=await openPeerBridge(config.home,config,{managed:true})
  const child=spawn(config.binary,['agent'],{windowsHide:true,stdio:['pipe','inherit','inherit']})
  const exit=once(child,'exit')
  child.stdin.on('error',()=>{})
  child.stdin.end(JSON.stringify({agent:config.agent,owner:config.owner,secret:config.secret,signal:config.signal,bridge:bridge.url,bridgeToken:bridge.token}))
  for(const signal of ['SIGTERM','SIGINT'])process.once(signal,()=>child.kill())
  try{
    const [code]=await exit
    process.exitCode=code??0
  }finally{bridge.close()}
}

if(process.argv[1]&&fileURLToPath(import.meta.url)===process.argv[1])main().catch(()=>{
  console.error('Could not start the OpenCoT remote peer.')
  process.exitCode=1
})
