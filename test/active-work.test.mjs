// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {DatabaseSync} from 'node:sqlite'
import {mkdir,writeFile,readFile,stat} from 'node:fs/promises'
import {join,dirname} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {remoteCall} from '../src/remote-peer.mjs'
import {Continuity} from '../src/continuity.mjs'

test('automatic maintenance yields without losing the thread or retrying a useless summary',async()=>{
  const db=new DatabaseSync(':memory:')
  const controller=Object.create(Continuity.prototype)
  Object.assign(controller,{scope:'isolated',db,folding:new Set(),tasks:{}})
  db.exec('CREATE TABLE threads(root TEXT,scope TEXT,target TEXT,turns INTEGER,chars INTEGER,rotate INTEGER,compact INTEGER, PRIMARY KEY(scope,root))')
  const id='agent-receipts'
  const t=controller.save(id,{target:id,turns:4,chars:5000,rotate:0,compact:4000})
  let calls=0
  const core={call:async()=>{calls++;return {ok:false,reason:'no_compression_gain'}}}
  for(let i=0;i<3;i++)assert.deepEqual({...await controller.manage(core,id,'auto')},t)
  assert.equal(calls,1)
  await assert.rejects(controller.manage(core,id,'compact'),/没有缩短/)
  const race=Promise.withResolvers()
  const before=controller.manage({call:()=>race.promise},id,'rotate')
  await assert.rejects(controller.manage(core,id,'compact'),/正在整理/)
  controller.record(id,'fresh','ok',false)
  race.resolve({ok:true,session:{id:id+'-rot-1'}})
  await assert.rejects(before,/内容已变化/)
  assert.equal(controller.thread(id).turns,5)
  assert.equal(controller.thread(id).target,id)
  assert.equal(controller.folding.size,0)
  db.close()
})

test('project thread: three folds, restart, phone replay and a real read receipt survive a lossy summary',{timeout:180000},async t=>{
  let reads=0
  const f=await sandbox(t,(data,prompt)=>{
    if(data.messages.at(-1).role==='tool')return {role:'assistant',content:'- [x] 读取清单\n- [ ] 复核清单'}
    if(prompt.includes('请读取清单')&&data.tools?.length){
      reads++
      return {role:'assistant',tool_calls:[{index:0,id:'read-'+randomUUID(),type:'function',
        function:{name:'work_text',arguments:JSON.stringify({input:'read checklist.md'})}}]}
    }
    return {role:'assistant',content:'Acknowledged.'}
  })
  await f.run(f.init)
  await f.run(['start'])
  const call=(action,options)=>request(f.home,'workbench',{action,options})
  const {instance,assistantUid:agentUid}=await call('catalog')
  const base={instance,folder:'base',workspaceId:'agent',agentUid}
  const projectId=randomUUID(),projectRoot=join(dirname(f.home),'硬件')
  await mkdir(join(projectRoot,'.opencot'),{recursive:true})
  await writeFile(join(projectRoot,'.opencot','workspace.json'),JSON.stringify({id:projectId,registrationId:randomUUID(),rootPath:projectRoot}))
  await writeFile(join(projectRoot,'checklist.md'),'fixture check 1')
  const {name:session}=await call('create-project',{...base,projectRoot,projectId,title:'验收清单',requestId:randomUUID()})
  const phone=(action,options)=>remoteCall(f.home,'beef123456781234',{action,session,...options})
  const send=async (prompt,mobile=false)=>{
    const args={requestId:randomUUID(),prompt}
    const channel=mobile?phone:(action,options)=>call(action,{...base,session,...options})
    await channel('send',args)
    for(let i=0;i<160;i++){
      const r=await channel('receipt',{requestId:args.requestId})
      if(r.state==='done')return args
      assert.equal(r.state,'accepted')
      await wait(50)
    }
    assert.fail('missing turn receipt')
  }
  const thread=action=>request(f.home,'thread',{action,session})
  for(let round=1;round<=3;round++){
    for(let n=0;n<4;n++)await send('资料 '+round+'/'+n+' '+'sample '.repeat(145))
    await send('请读取清单 '+round+'\n- [ ] 复核清单')
    const before=await phone('history')
    const folded=await thread('compact')
    assert.equal(folded.target,'agent-'+session)
    const gain=folded.compaction
    assert.equal(gain.status,'saved')
    assert.ok(gain.savedTokens>0&&gain.savedTokens===gain.tokensBefore-gain.tokensAfter)
    const after=await phone('history')
    assert.deepEqual(after.messages,before.messages)
    assert.deepEqual(after.recovery.compaction,gain)
    assert.deepEqual((await call('history',{...base,session})).recovery.compaction,gain)
    if(round===1){
      const boundary=before.messages[3]
      assert.ok(boundary.branchId)
      const split={requestId:randomUUID(),metadataRev:0,messageId:boundary.branchId,title:'早期分支'}
      const copy=await phone('branch',split)
      assert.equal((await phone('branch',split)).name,copy.name)
      const history=await phone('history',{session:copy.name})
      assert.equal(history.recovery.compaction,undefined)
      assert.deepEqual(history.messages.map(m=>m.text),before.messages.slice(0,4).map(m=>m.text))
      const db=new DatabaseSync(join(f.home,'runtime.sqlite'),{readOnly:true})
      try{
        const row=db.prepare('SELECT work_json, pending,claimed_by FROM session_active_work WHERE session_id=?').get('agent-'+copy.name)
        assert.equal(row.pending,1)
        assert.equal(row.claimed_by,null)
        assert.ok(!row.work_json.includes('复核清单'))
        assert.equal(db.prepare('SELECT count(*) n FROM runs WHERE session_id=?').get('agent-'+copy.name).n,0)
      }finally{db.close()}
    }
    if(round===2){
      await f.run(['stop'])
      await f.run(['start'])
      assert.deepEqual((await thread('status')).compaction,gain)
      assert.deepEqual((await phone('history')).recovery.compaction,gain)
    }
    const turn=await send('接着复核 '+round,true)
    const projected=JSON.stringify(f.calls.at(-1).messages.filter(m=>m.role==='system'))
    assert.ok(projected.includes('ActiveWork')&&projected.includes('复核清单'),'lost work on round '+round)
    assert.ok(projected.includes('confirmed'),'a real read should have a receipt')
    const calls=f.calls.length
    if(round===3){
      for(let i=0;i<100;i++){
        await phone('send',turn)
        assert.equal((await phone('receipt',{requestId:turn.requestId})).state,'done')
      }
      assert.equal(f.calls.length,calls)
      assert.deepEqual((await phone('history')).messages,(await call('history',{...base,session})).messages)
    }
    await send('已收到')
    assert.ok(!JSON.stringify(f.calls.at(-1).messages).includes('ActiveWork (historical'))
  }
  assert.equal(reads,3)
  const db=new DatabaseSync(join(f.home,'runtime.sqlite'),{readOnly:true})
  try{
    assert.equal(db.prepare('SELECT count(*) n FROM session_context_folds WHERE session_id=?').get('agent-'+session).n,3)
  }finally{db.close()}
  const original=await phone('history')
  const next=await thread('rotate')
  assert.ok(next.target.startsWith('agent-'+session+'-rot-'))
  assert.equal((await thread('status')).compaction,undefined)
  await send('接着上一轮',true)
  assert.ok(JSON.stringify(f.calls.at(-1).messages).includes('ActiveWork (historical'))
  const visible=(await phone('history')).messages
  assert.ok(!JSON.stringify(visible).includes('Context handoff from session'))
  assert.equal(visible.at(-3).text,original.messages.at(-1).text)
  assert.equal(visible.at(-2).text,'接着上一轮')
})

test('a verified write stays a single historical receipt across fold and restart',{timeout:120000},async t=>{
  let calls=0
  const f=await sandbox(t,(data,prompt)=>{
    if(data.tools?.some(tool=>tool.function.name==='work_create')&&data.messages.at(-1).role==='user'&&prompt.includes('write-once')){
      calls++
      return {role:'assistant',tool_calls:[{index:0,id:'write-once',type:'function',function:{
        name:'work_create',arguments:JSON.stringify({path:'checklist.md',content:'check 1'})}}]}
    }
    return {role:'assistant',content:data.messages.at(-1).role==='tool'?'- [ ] Review checklist':'Noted.'}
  })
  await f.run([...f.init,'--auth','none'])
  await f.run(['start'])
  const session='main'
  for(let i=0;i<4;i++)await request(f.home,'chat',{session,prompt:'stage '+i+' '+'context '.repeat(200)})
  const writing=f.run(['chat','--execute','write-once checklist.md\n- [ ] Review checklist'])
  let pending
  for(let i=0;i<150&&!pending;i++){
    await wait(75)
    pending=(await request(f.home,'work',{action:'status',session})).pending
  }
  assert.equal(pending?.tool,'work_create')
  await f.run(['work','approve',pending.id])
  const result=await writing
  assert.equal(result.execution.events.filter(e=>e.status==='verified').length,1)
  const file=join(f.home,'workspace','checklist.md')
  const written=await stat(file)
  await request(f.home,'thread',{session,action:'compact'})
  await f.run(['stop'])
  await f.run(['start'])
  await assert.rejects(request(f.home,'work',{session,id:pending.id,action:'approve'}))
  await request(f.home,'chat',{session,prompt:'continue review, no writes'})
  const context=JSON.stringify(f.calls.at(-1).messages.filter(m=>m.role==='system'))
  assert.ok(context.includes('confirmed')&&context.includes('checklist.md')&&context.includes('Review checklist'))
  assert.equal((await stat(file)).mtimeMs,written.mtimeMs)
  assert.equal(await readFile(file,'utf8'),'check 1')
  assert.equal(calls,1)
})
