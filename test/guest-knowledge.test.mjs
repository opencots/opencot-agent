// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {randomUUID} from 'node:crypto'
import {mkdir,mkdtemp,readFile,rm,writeFile} from 'node:fs/promises'
import {join} from 'node:path'
import {tmpdir} from 'node:os'
import {DatabaseSync} from 'node:sqlite'
import {setTimeout as delay} from 'node:timers/promises'
import {Core} from '../src/core.mjs'
import {makeGuestSnapshot,publishGuestKnowledge,revokeGuestKnowledge,listGuestKnowledge,searchGuestKnowledge,guestExpert} from '../src/guest-knowledge.mjs'

const sample=()=>({
  version:1,workspaceId:randomUUID(),workspaceName:'worker',identity:'a'.repeat(64),
  expert:{expertUid:randomUUID(),name:'客服专家',fingerprint:'b'.repeat(64),body:'Read-only support.'},
  sources:[{id:'ksrc_123456abcdef',name:'客服',chunks:[
    {ref:'a'.repeat(16),text:'小维 X3 耳机保修 18 个月。'},
    {ref:'b'.repeat(16),text:'Hold the pairing button for six seconds.'}
  ]}]
})
const fixture=t=>{
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  return {profile:randomUUID(),db}
}

test('a service binding pins profile, exact workspace, source set, expert and publication',t=>{
  const tasks=fixture(t),other={db:tasks.db,profile:randomUUID()}
  const doc=sample(),binding=publishGuestKnowledge(tasks,doc)
  const unrelated=sample()
  unrelated.sources[0].chunks[0].text='另一项目的保修数据'
  publishGuestKnowledge(tasks,unrelated)
  assert.equal(listGuestKnowledge(tasks,'WORKER').length,2)
  assert.deepEqual(listGuestKnowledge(other),[])
  assert.deepEqual(listGuestKnowledge(tasks,'missing'),[])
  assert.equal(guestExpert(tasks,binding).body,doc.expert.body)
  assert.deepEqual(searchGuestKnowledge(tasks,binding,'X3 保修多久'),[{
    text:'小维 X3 耳机保修 18 个月。',sourceId:doc.sources[0].id,ref:'a'.repeat(16)
  }])
  assert.match(searchGuestKnowledge(tasks,binding,'pairing')[0].text,/six seconds/)
  assert.deepEqual(searchGuestKnowledge(tasks,binding,'写 Python 程序'),[])
  assert.deepEqual(searchGuestKnowledge(tasks,binding,'"* OR -NEAR SELECT \''),[])
  assert.throws(()=>searchGuestKnowledge(other,binding,'保修'))
  assert.throws(()=>searchGuestKnowledge(tasks,binding,{sourceIds:[],query:'保修'}))
  for(const delta of [{workspaceId:unrelated.workspaceId},{revision:'a'.repeat(64)},
    {sourceIds:[]},{sourceIds:['ksrc_111111111111']},{expertUid:randomUUID()}]){
    assert.throws(()=>searchGuestKnowledge(tasks,{...binding,...delta},'保修'))
    assert.throws(()=>guestExpert(tasks,{...binding,...delta}))
  }
  assert.deepEqual(publishGuestKnowledge(tasks,doc),binding)
  doc.sources[0].chunks[0].text='保修 24 个月'
  const updated=publishGuestKnowledge(tasks,doc)
  assert.notEqual(updated.revision,binding.revision)
  assert.throws(()=>searchGuestKnowledge(tasks,binding,'保修'))
  assert.equal(revokeGuestKnowledge(tasks,binding.workspaceId),true)
  assert.throws(()=>searchGuestKnowledge(tasks,updated,'保修'))
  assert.notEqual(publishGuestKnowledge(tasks,doc).revision,updated.revision)
  assert.throws(()=>searchGuestKnowledge(tasks,updated,'保修'))
})

test('invalid or oversized uploads never replace the last approved snapshot',t=>{
  const tasks=fixture(t),original=sample(),binding=publishGuestKnowledge(tasks,original)
  for(const mutate of [d=>{d.sources=[]},d=>d.sources.push(d.sources[0]),d=>{d.sources[0].chunks=[]},
    d=>{d.sources[0].name='C:\\hidden'},d=>{d.workspaceId='../worker'},d=>{d.expert.body=''},
    d=>{d.sources[0].location='local path'},d=>{d.expert.modelId='model identity'},
    d=>{d.sources[0].chunks[0].text='a'.repeat(300000)}]){
    const doc=structuredClone(original)
    mutate(doc)
    assert.throws(()=>publishGuestKnowledge(tasks,doc))
  }
  assert.deepEqual(listGuestKnowledge(tasks),[binding])
})

test('SAG2 host publishes only selected workspace evidence and works with the host closed', {timeout:30000},async t=>{
  const profileDir=await mkdtemp(join(tmpdir(),'oct-guest-knowledge-'))
  t.after(()=>rm(profileDir,{recursive:true,force:true}))
  const root=join(profileDir,'worker'),location=join(root,'public'),other=join(profileDir,'worker-old')
  await mkdir(location,{recursive:true})
  await mkdir(other)
  const faq=join(location,'faq.md')
  await writeFile(faq,'# 售后保修\n\n小维 X3 的保修期为 18 个月。')
  await writeFile(join(other,'private.md'),'内部凭证与保修细节')
  const host=new Core(profileDir,{workspace:root})
  const workspaceId=randomUUID()
  let input,foreign,expertFile,raw
  try{
    const opened=await host.call('workspace.open',{rootPath:root,name:'worker',workspaceId})
    assert.equal(opened.workspace.id,workspaceId)
    const add=async (location,label)=>{
      const {source}=await host.call('knowledge.sources.add',{kind:'folder',label,location})
      for(let i=0;i<100;i++){
        const ready=(await host.call('knowledge.sources.list')).sources.find(s=>s.id===source.id&&s.status==='ready')
        if(ready)return source.id
        await delay(30)
      }
      assert.fail('Knowledge indexing did not finish')
    }
    const sourceIds=[await add(location,'客服')]
    foreign=await add(other,'其他')
    const hits=(await host.call('knowledge.search',{query:'保修',mode:'fast',sourceIds})).hits
    assert.ok(hits.length&&hits.every(hit=>hit.sourceId===sourceIds[0]))
    const {agent}=await host.call('agent.create',{workspaceId,id:'support-demo',name:'客服专家',modelId:'test',
      permissionLevel:'plan',skillMode:'pinned',pluginMode:'selected',pluginIds:['none'],connectorMode:'selected',
      connectorIds:['none'],intentMount:{mode:'off'},knowledgeSourceIds:sourceIds,body:'Use assigned knowledge only.'})
    input={profileDir,workspaceId,sourceIds,expertUid:agent.agentUid}
    expertFile=join(root,'.opencot','agents','support-demo','AGENT.md')
    raw=(await readFile(expertFile,'utf8')).replace('---\n','---\ntools: knowledge_search\n')
    await writeFile(expertFile,raw)
    const {agent:confirmed}=await host.call('agent.get',{workspaceId,agentUid:input.expertUid})
    assert.deepEqual(confirmed.toolPolicy.allow,['knowledge_search'])
  }finally{await host.close()}
  const snapshot=makeGuestSnapshot(input)
  assert.ok(!JSON.stringify(snapshot).includes('oct-guest-knowledge-'))
  assert.doesNotMatch(JSON.stringify(snapshot),/内部凭证|private\.md|AGENT\.md|\.opencot/)
  const tasks=fixture(t),binding=publishGuestKnowledge(tasks,snapshot)
  assert.equal(binding.expertUid,input.expertUid)
  assert.equal(searchGuestKnowledge(tasks,binding,'保修')[0].sourceId,input.sourceIds[0])
  assert.deepEqual(searchGuestKnowledge(tasks,binding,'凭证'),[])
  assert.throws(()=>makeGuestSnapshot({...input,sourceIds:[foreign],expertUid:undefined}))
  assert.throws(()=>makeGuestSnapshot({...input,workspaceId:randomUUID()}))
  assert.throws(()=>makeGuestSnapshot({...input,expertUid:randomUUID()}))
  for(const changed of [raw.replace('plan','auto'),raw.replace('knowledge_search','knowledge_search, read'),
    raw.replace('plugins: none','plugins: all'),raw.replace(input.sourceIds[0],foreign)]){
    await writeFile(expertFile,changed)
    assert.throws(()=>makeGuestSnapshot(input))
  }
  await writeFile(expertFile,raw)
  const db=new DatabaseSync(join(profileDir,'knowledge.sqlite'))
  try{
    const enable=db.prepare('UPDATE knowledge_sources SET enabled=? WHERE id=?')
    enable.run(0,input.sourceIds[0])
    assert.throws(()=>makeGuestSnapshot(input))
    enable.run(1,input.sourceIds[0])
  }finally{db.close()}
  assert.deepEqual(makeGuestSnapshot(input),snapshot)
  await writeFile(faq,'This change has not been indexed.')
  assert.throws(()=>makeGuestSnapshot(input))
  await writeFile(faq,'# 售后保修\n\n小维 X3 的保修期为 18 个月。')
  assert.deepEqual(makeGuestSnapshot(input),snapshot)
  const marker=join(root,'.opencot','workspace.json')
  const meta=JSON.parse(await readFile(marker,'utf8'))
  await writeFile(marker,JSON.stringify({...meta,registrationId:randomUUID()}))
  assert.throws(()=>makeGuestSnapshot(input))
  assert.match(searchGuestKnowledge(tasks,binding,'保修')[0].text,/18 个月/)
})
