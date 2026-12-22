// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {setTimeout as delay} from 'node:timers/promises'
import {readFile} from 'node:fs/promises'
import {join} from 'node:path'
import {randomUUID} from 'node:crypto'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {companion} from '../src/pet-bridge.mjs'

const tool=(id,path,content)=>({index:id,id:'op-'+id,type:'function',function:{
  name:'work_create',arguments:JSON.stringify({path,content})}})
async function instance(t,label){
  const f=await sandbox(t,(data,prompt)=>{
    const current=data.messages.slice(data.messages.findLastIndex(m=>m.role==='user'))
    if(prompt.includes('hello')||!data.tools?.length)return {role:'assistant',content:'继续聊天'}
    if(current.some(m=>m.role==='tool')){
      // Match the gateway response after a refusal in 0.9.43. No local
      // stop may depend on this request succeeding (or send it at all).
      if(prompt.includes('deny')||prompt.includes('defer'))return {fixtureBusy:true}
      return {role:'assistant',content:'完成 '+label}
    }
    const calls=[tool(0,'test.md',label)]
    if(prompt.includes('batch'))calls.push(tool(1,'forbidden.md',label))
    return {role:'assistant',tool_calls:calls}
  })
  await f.run(f.init);await f.run(['start'])
  const pet=companion(f.home)
  const desk=()=>request(f.home,'work',{session:'main',action:'inbox'})
  const pending=async()=>{
    for(let i=0;i<150;i++){
      const item=(await pet({op:'reviews'})).items[0]
      if(item)return item
      await delay(70)
    }
    throw Error('no pending review')
  }
  const send=(session,prompt)=>({op:'send',session,prompt,execute:true,requestId:randomUUID()})
  const act=(item,decision)=>pet({op:'decide',session:item.session,reviewId:item.id,decision})
  const file=(path='test.md')=>readFile(join(f.home,'workspace',path),'utf8')
  return {...f,label,pet,pending,desk,act,send,file}
}

test('denial closes all batched tools without a 409 follow-up and survives restart and replay',async t=>{
  const a=await instance(t,'A'),session='pet'
  const msg=a.send(session,'deny batch')
  const turn=a.pet(msg)
  turn.catch(()=>{})
  const item=await a.pending()
  await a.act(item,'deny')
  const answer=await turn
  assert.match(answer.reply,/已拒绝/)
  assert.equal(a.calls.length,1)
  assert.equal((await a.pet({...msg,op:'receipt'})).state,'done')
  const job=await request(a.home,'work',{action:'status',session})
  assert.equal(job.state,'denied')
  assert.equal(job.events.length,1)
  for(const path of ['test.md','forbidden.md'])await assert.rejects(a.file(path),{code:'ENOENT'})
  await a.run(['stop']);await a.run(['start'])
  const history=await a.pet({op:'history',session})
  assert.equal(history.messages.at(-1).text,answer.reply)
  const result=await request(a.home,'chat',{session,execute:true,prompt:msg.prompt,requestId:msg.requestId})
  assert.ok(result.replayed)
  assert.equal(result.reply,answer.reply)
  assert.equal(a.calls.length,1)
  assert.equal((await a.pet({...a.send(session,'hello'),execute:false})).reply,'继续聊天')
  assert.equal(a.calls.length,2)
})

for(const decisions of [['approve','approve'],['deny','deny'],['approve','deny']]){
  test('two simultaneous pet decisions on identical session and path · '+decisions.join(' + '),{timeout:45000},async t=>{
    const clients=await Promise.all(['A','B'].map(name=>instance(t,name)))
    const jobs=clients.map((c,i)=>c.send('pet',decisions[i]))
    const turns=clients.map((c,i)=>c.pet(jobs[i]))
    for(const job of turns)job.catch(()=>{})
    const cards=await Promise.all(clients.map(c=>c.pending()))
    assert.notEqual(cards[0].id,cards[1].id)
    await Promise.all(clients.map((c,i)=>assert.rejects(c.act(cards[1-i],'approve'))))
    await Promise.all(clients.map((c,i)=>c.act(cards[i],decisions[i])))
    const results=await Promise.all(turns)
    for(const [i,c] of clients.entries()){
      const allow=decisions[i]==='approve'
      const {pending,recent}=await c.desk()
      assert.equal(pending.length,0)
      assert.equal(recent.length,1)
      assert.equal(recent[0].via,'pet')
      assert.equal(recent[0].state,allow?'verified':'denied')
      assert.equal(c.calls.length,allow?2:1)
      assert.equal((await c.pet({...jobs[i],op:'receipt'})).state,'done')
      await assert.rejects(c.act(cards[i],'approve'))
      if(allow){
        assert.equal(await c.file(),c.label)
        assert.equal(results[i].reply,'完成 '+c.label)
      }else{
        assert.match(results[i].reply,/已拒绝/)
        await assert.rejects(c.file(),{code:'ENOENT'})
      }
    }
  })
}
