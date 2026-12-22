// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {once} from 'node:events'
import {createServer} from 'node:http'
import test from 'node:test'
import {setTimeout as wait} from 'node:timers/promises'
import {LiveChat,readUpload} from '../src/live-chat.mjs'
import {request} from '../src/ipc.mjs'
import {sandbox} from './fixture.mjs'

test('attachments are bounded, typed and canonical, with no path option',()=>{
  const file={name:'note.md',type:'text/markdown',data:Buffer.from('一段话').toString('base64')}
  assert.match(readUpload(file).suffix,/一段话/)
  for(const change of [{name:'../note.md'},{name:'a.png'},{type:'image/png'},{data:file.data+' '},{path:'a'},
    {data:Buffer.alloc(32769,1).toString('base64')},{data:'/w=='},{data:'AA=='},{type:'image/jpeg',name:'bad.jpg'}]){
    assert.throws(()=>readUpload({...file,...change}))
  }
})
test('only current session and run response deltas plus safe tool labels are visible',async()=>{
  const streams=new LiveChat(), id=randomUUID()
  const live=streams.begin('red',id)
  assert.throws(()=>streams.begin('blue',id))
  assert.equal((await streams.command('blue',id,'cancel')).status,'idle')
  assert.equal(live.signal.aborted,false)
  const events=[
    {runId:'other',payload:{text:'private'}},{sessionId:'other',payload:{text:'private'}},
    {payload:{thinking:'private'}},{type:'tool.started',payload:{args:'private'}},
    {payload:{text:'answer',thinking:'private'}}
  ].map((e,i)=>({type:'assistant.delta',runId:'1',sessionId:'a',sessionSeq:i+1,...e}))
  live.started({call:async()=>({events})},'1','a')
  for(let i=0;i<2;i++){
    const view=await streams.command('red',id,'progress')
    assert.equal(view.text,'answer')
    assert.doesNotMatch(JSON.stringify(view),/private/)
    assert.ok(view.events.some(e=>e.label.includes('工具')))
  }
  await streams.command('red',id,'cancel')
  assert.equal(live.signal.aborted,true)
  live.close()
  assert.equal((await streams.command('red',id,'progress')).status,'idle')
})

test('live progress returns the first actual provider delta before the second arrives',{timeout:30000},async t=>{
  const x=await sandbox(t)
  const next=Promise.withResolvers()
  const server=createServer(async(req,res)=>{
    for await(const _ of req){}
    res.writeHead(200,{'Content-Type':'text/event-stream'})
    const send=(delta,finish_reason=null)=>res.write('data: '+JSON.stringify({id:'test',object:'chat.completion.chunk',created:1,model:'test-model',choices:[{index:0,delta,finish_reason}]})+'\n\n')
    send({role:'assistant',content:'第一'})
    await next.promise
    send({content:'段'})
    send({},'stop')
    res.end('data: [DONE]\n\n')
  })
  server.listen(0,'127.0.0.1')
  await once(server,'listening')
  t.after(()=>{next.resolve();server.closeAllConnections();server.close()})
  await x.run(['init','--auth','none','--model','test-model','--base-url','http://127.0.0.1:'+server.address().port+'/v1'])
  await x.run(['start'])
  const ids={session:'red',requestId:randomUUID()}
  const reply=request(x.home,'chat',{...ids,prompt:'live response'})
  reply.catch(()=>{})
  try{
    let snapshot
    for(let i=0;i<60;i++){
      await wait(100)
      snapshot=await request(x.home,'progress',{...ids,action:'progress'})
      if(snapshot.text)break
    }
    assert.equal(snapshot.text,'第一')
  }finally{next.resolve()}
  assert.equal((await reply).reply,'第一段')
  assert.equal((await request(x.home,'progress',{...ids,action:'progress'})).status,'idle')
})
