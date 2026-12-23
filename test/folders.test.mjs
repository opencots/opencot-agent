// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {join,dirname} from 'node:path'
import {existsSync,mkdirSync,readFileSync,writeFileSync,renameSync} from 'node:fs'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {chooseFirstFolder} from '../src/folders.mjs'

test('first setup, approval of a new directory, scoped read/write and durable selection',async t=>{
  const model=data=>{
    const read=data.messages.some(m=>JSON.stringify(m).includes('inspect-asset'))
    if(data.messages.some(m=>m.role==='tool'))return {role:'assistant',content:'完成'}
    const args=read?{input:'read input.txt'}:{path:'result.txt',content:'ok'}
    return {role:'assistant',tool_calls:[{index:0,id:'invocation',type:'function',function:{name:read?'work_text':'work_create',arguments:JSON.stringify(args)}}]}
  }
  const {home,run,init,calls}=await sandbox(t,model)
  const base=join(dirname(home),'首个目录'),other=join(dirname(home),'项目 二')
  mkdirSync(base)
  chooseFirstFolder(home,base)
  await run(init);await run(['start'])
  assert.throws(()=>chooseFirstFolder(home,base))
  const call=(action,options)=>request(home,'folders',{action,options})
  assert.equal((await call('list')).folders[0].path,base)
  await assert.rejects(request(home,'folders',{action:'list',remote:true}))
  await assert.rejects(call('add',{path:base,confirm:true}))
  await assert.rejects(call('add',{path:home,confirm:true}))
  await assert.rejects(call('create',{path:other}))
  const chat=(prompt,session='main',execute=false)=>request(home,'chat',{prompt,session,execute})
  const answer=await chat('创建工作目录 '+other)
  assert.match(answer.reply,/确认工作目录 /)
  const cmd=answer.reply.match(/确认工作目录 \w+/)[0]
  await chat(cmd,'other')
  assert.equal(existsSync(other),false)
  assert.match((await chat(cmd)).reply,/已添加/)
  assert.ok(existsSync(other))
  assert.equal(calls.length,0)
  writeFileSync(join(other,'input.txt'),'this-project-only')
  const item=(await call('list')).folders[1]
  await call('use',{id:item.id,confirm:true})
  await chat('inspect-asset')
  assert.ok(calls.some(c=>c.tools.includes('work_text')&&!c.tools.includes('work_create')&&!c.tools.includes('read_file')))
  assert.ok(calls.some(c=>JSON.stringify(c).includes('this-project-only')))
  const job=chat('create the file','writing',true)
  let pending
  for(let n=0;n<75;n++){
    pending=(await request(home,'work',{action:'status',session:'writing'})).pending
    if(pending)break
    await wait(120)
  }
  assert.equal(pending?.workspace,other)
  await assert.rejects(call('use',{id:'base',confirm:true}))
  await request(home,'work',{action:'approve',session:'writing',id:pending.id})
  await job
  assert.equal(readFileSync(join(other,'result.txt'),'utf8'),'ok')
  assert.equal(existsSync(join(base,'result.txt')),false)
  await run(['stop']);await run(['start'])
  assert.equal((await call('list')).folders[1].active,true)
  await call('use',{id:'base',confirm:true})
  renameSync(other,other+'-old');mkdirSync(other)
  await assert.rejects(call('use',{id:item.id,confirm:true}))
  await call('remove',{id:item.id,confirm:true})
  assert.ok(existsSync(other))
})
