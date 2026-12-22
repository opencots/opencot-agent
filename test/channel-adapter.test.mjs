// SPDX-License-Identifier: MIT
import {createConnection} from 'node:net'
import {createHmac,generateKeyPairSync,randomBytes,sign} from 'node:crypto'
import {createInterface} from 'node:readline'
import {setTimeout as wait} from 'node:timers/promises'
import {join} from 'node:path'
import {readFile} from 'node:fs/promises'
import {spawn} from 'node:child_process'
import {once} from 'node:events'
import {pathToFileURL} from 'node:url'
import assert from 'node:assert/strict'
import test from 'node:test'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {signedBytes} from '../src/plugin-bundle.mjs'
import {examples} from '../src/plugin-examples.mjs'

const send=(socket,value)=>socket.write(JSON.stringify(value)+'\n')
async function exchange({token,endpoint,protocol},body){
  const hash=(...parts)=>createHmac('sha256',token).update(JSON.stringify([protocol,...parts])).digest('hex')
  const socket=createConnection(endpoint)
  socket.setTimeout(5500,()=>socket.destroy())
  try{
    await once(socket,'connect')
    const lines=createInterface({input:socket})[Symbol.asyncIterator]()
    const next=async()=>JSON.parse((await lines.next()).value)
    const client=randomBytes(32).toString('hex')
    send(socket,{client})
    const {server,proof}=await next()
    assert.equal(proof,hash('host',client,server))
    send(socket,{body,proof:hash('request',client,server,body)})
    const reply=await next()
    assert.equal(reply.proof,hash('response',client,server,reply.result))
    if(!reply.result.ok)throw Error('refused')
    return reply.result.data
  }finally{socket.destroy()}
}
const local={owner:'personal-id',conversation:'private-inbox'}
const entry={op:'inbound',senderId:local.owner,conversationId:local.conversation,messageId:'one',text:'Hello!'}
async function poll(read){
  for(let i=0;i<100;i++){
    const result=await read()
    if(result)return result
    await wait(100)
  }
  throw Error('No response')
}
const yes={confirm:true}
const sample=examples.find(x=>x.bundle.manifest.id==='courier').bundle
async function setup(t,bundle=sample){
  const x=await sandbox(t)
  await x.run([...x.init,'--auth','none'])
  await x.run(['start'])
  const id=bundle.manifest.id
  const command=(action,options=yes)=>request(x.home,'plugin',{action:'external-'+action,id,options})
  const install=async bundle=>{
    const {author,review}=await command('review',{bundle})
    return command('install',{...yes,author,review})
  }
  const enroll=()=>command('bind',{...yes,...local})
  await install(bundle)
  await assert.rejects(command('enable'))
  await assert.rejects(command('bind',{...local}))
  await assert.rejects(command('bind',{...yes,...local,groups:['all']}))
  const port=await x.run(['plugin','external-bind',id,'--confirm'],{input:JSON.stringify(local)})
  assert.equal((await command('enable')).bound,true)
  return {...x,id,command,install,enroll,port}
}
const ping={op:'ping'}
const pull=async port=>(await exchange(port,{op:'pull'})).delivery
const ack=(port,{attempt,deliveryId},status='sent')=>exchange(port,{op:'ack',attempt,deliveryId,status})

test('paired channel has one isolated DM, duplicate suppression and no control, credential or workspace access',{timeout:90000},async t=>{
  const {run,home,port,command,calls,enroll}=await setup(t)
  assert.equal((await exchange(port,ping)).protocol,'opencot.channel/1')
  const view=await command('list')
  assert.ok(view.packages[0].online)
  for(const value of [port.token,port.endpoint,local.owner])assert.ok(!JSON.stringify(view).includes(value))
  assert.ok(!(await readFile(join(home,'channels.sqlite'))).includes(port.token))
  for(const patch of [{owner:true},{senderId:'not-the-owner'},{conversationId:'another-inbox'},{session:'main'},
    {conversationKind:'group'},{op:'approve'},{op:'exec'},{text:'z'.repeat(16001)}]){
    await assert.rejects(exchange(port,{...entry,...patch}),/refused/)
  }
  await assert.rejects(command('run',{...yes,text:'reject'}))
  assert.equal(calls.length,0)
  assert.equal((await exchange(port,entry)).duplicate,false)
  assert.equal((await exchange(port,entry)).duplicate,true)
  await assert.rejects(exchange(port,{...entry,text:'different'}))
  const delivery=await poll(()=>pull(port))
  assert.equal(delivery.text,'本地回答 ✓')
  assert.equal(delivery.conversationId,local.conversation)
  assert.equal(delivery.last,true)
  assert.equal(calls.length,1)
  assert.deepEqual(calls[0].tools,[])
  assert.ok(!JSON.stringify(calls).includes(port.token))
  assert.equal(await pull(port),null)
  await assert.rejects(ack(port,{...delivery,attempt:'wrong'}))
  await ack(port,delivery)
  await assert.rejects(ack(port,delivery))
  assert.equal((await command('queue')).messages[0].state,'sent')
  await run(['stop'])
  await run(['start'])
  await poll(()=>exchange(port,ping).catch(()=>null))
  assert.equal((await exchange(port,entry)).duplicate,true)
  await command('disable')
  await assert.rejects(exchange(port,ping))
  await assert.rejects(command('enable'))
  const replaced=await enroll()
  const fresh=await enroll()
  assert.notEqual(fresh.token,replaced.token)
  await command('enable')
  await assert.rejects(exchange(replaced,ping))
  await exchange(fresh,ping)
  await command('unbind')
  await assert.rejects(exchange(fresh,ping))
})
test('unsubmitted sends retry with a stable delivery ID, uncertain ones wait for owner approval',{timeout:60000},async t=>{
  const {run,port,command,calls}=await setup(t)
  await exchange(port,entry)
  const first=await poll(()=>pull(port))
  await ack(port,first,'not-submitted')
  const second=await poll(()=>pull(port))
  assert.equal(second.deliveryId,first.deliveryId)
  assert.notEqual(second.attempt,first.attempt)
  await assert.rejects(ack(port,first))
  await ack(port,second,'unknown')
  const row=(await run(['plugin','external-queue','courier'])).messages[0]
  assert.equal(row.state,'uncertain')
  await assert.rejects(command('retry',{seq:row.seq}))
  await assert.rejects(command('retry',{...yes,seq:row.seq+1}))
  await run(['plugin','external-retry','courier',String(row.seq),'--confirm'])
  const verified=await poll(()=>pull(port))
  assert.equal(verified.deliveryId,first.deliveryId)
  await ack(port,verified)
  assert.equal((await command('queue')).messages[0].state,'sent')
  assert.equal(calls.length,1)
})
test('signed independent adapter updates and rollbacks revoke the old pairing',{timeout:60000},async t=>{
  const {privateKey,publicKey}=generateKeyPairSync('ed25519')
  const build=version=>{
    const manifest={...sample.manifest,id:'fresh-adapter',repository:'example/independent',version}
    return {manifest,publicKey:publicKey.export({type:'spki',format:'der'}).toString('base64'),
      signature:sign(null,signedBytes(manifest),privateKey).toString('base64')}
  }
  const {port,command,install,enroll}=await setup(t,build('1.0.0'))
  await exchange(port,ping)
  const update=await install(build('1.0.1'))
  assert.equal(update.bound,false)
  await assert.rejects(exchange(port,ping))
  const replacement=await enroll()
  await command('enable')
  await exchange(replacement,ping)
  const previous=await command('rollback')
  assert.equal(previous.version,'1.0.0')
  assert.equal(previous.bound,false)
  await assert.rejects(exchange(replacement,ping))
  const third=await enroll()
  await command('enable')
  await command('uninstall')
  await assert.rejects(exchange(third,ping))
})

// Optional cross-repository exercise with an explicitly selected SDK checkout.
// Passing a trusted checkout runs the demo as a separate process, with a clean
// environment and no agent profile location passed to that process.
const sdk=process.env.OPENCOT_TEST_CHANNEL_SDK
if(sdk)test('external SDK and standalone client exchange a real DM against the isolated daemon',{timeout:90000},async t=>{
  const {port,command,calls}=await setup(t)
  const {createChannel}=await import(pathToFileURL(join(sdk,'lib','channel-sdk.mjs')))
  const client=createChannel(port)
  await client.ping()
  await client.inbound({messageId:'demo',senderId:local.owner,conversationId:local.conversation,text:'sdk hello'})
  const item=await poll(()=>client.pull())
  assert.equal(item.text,'本地回答 ✓')
  await client.ack(item,'sent')
  const child=spawn(process.execPath,[join(sdk,'examples','courier','client.mjs')],{cwd:sdk,
    env:{SystemRoot:process.env.SystemRoot},windowsHide:true,timeout:20000})
  let out='',err=''
  child.stdout.on('data',x=>out+=x)
  child.stderr.on('data',x=>err+=x)
  child.stdin.end(JSON.stringify(port)+'\nStandalone demo\n')
  assert.equal((await once(child,'close'))[0],0,err)
  assert.equal(out.trim(),'本地回答 ✓')
  assert.equal(calls.length,2)
  assert.ok((await command('queue')).messages.every(x=>x.state==='sent'))
})
