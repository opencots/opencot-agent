// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {link,mkdir,readFile,writeFile} from 'node:fs/promises'
import {createHash} from 'node:crypto'
import {join} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {FileReviews,browse,readMaterials,saveAnswer} from '../src/goal-files.mjs'
import {operation,permitted} from '../src/web-access.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'

const spec={input:'整理周报',limit:5,models:{main:{name:'demo',model:'test-model'}}}
const files=[{path:'notes/进度.md',first:2,last:3}]
async function fixture(t){
  const f=await sandbox(t,(_,prompt)=>({role:'assistant',content:prompt.includes('【规划】')?
    JSON.stringify({steps:[{title:'整理',task:'起草',method:'提炼摘要',level:'simple'}],checks:['内容完整']}):
    prompt.includes('【复核】')?JSON.stringify({results:[{pass:true,note:'已核对',quote:'成果正文',sourceQuote:'完成设计'}]}):'成果正文'}))
  await f.run([...f.init,'--auth','none'])
  const root=join(f.home,'workspace'),dir=join(root,'notes')
  await mkdir(dir,{recursive:true})
  const path=join(dir,'进度.md')
  await writeFile(path,'内部材料\r\n完成设计\r\n完成验收\r\n末尾备注\r\n')
  return {...f,root,dir,path}
}

test('folder navigation and line previews block out-of-scope paths, linked files, credentials and excessive input',async t=>{
  const {root,dir,path}=await fixture(t)
  for(const [name,content] of Object.entries({
    '.env.txt':'blocked','credentials.json':'{}','demo.csv':'x,2','demo.html':'ignored','auth.json':'{}',
    'large.md':'a'.repeat(12001),'sample.txt':'api_key=not-a-real-key','bytes.txt':Buffer.from([0,255])})){
    await writeFile(join(dir,name),content)
  }
  await link(join(dir,'demo.csv'),join(dir,'link.txt'))
  assert.deepEqual(browse(root).entries.map(e=>e.path),['notes'])
  const entries=browse(root,'notes').entries.map(e=>e.name)
  assert.ok(entries.includes('进度.md')&&!entries.includes('auth.json')&&!entries.includes('demo.html')&&!entries.includes('.env.txt')&&!entries.includes('link.txt'))
  for(const name of ['..','../','notes/..','notes/.git','C:\\','\\\\server\\share'])assert.throws(()=>browse(root,name))
  for(const name of ['../config.json',path,'notes/sample.txt','notes/link.txt','notes/bytes.txt','notes/credentials.json',
    'notes/.env.txt','notes/large.md','notes/demo.html','notes/进度.md:stream.md','notes/../notes/进度.md']){
    assert.throws(()=>readMaterials(root,[{path:name}]))
  }
  for(const selection of [[],[...files,...files],[{...files[0],first:0}],[{...files[0],last:5}],[{...files[0],last:1}]]){
    assert.throws(()=>readMaterials(root,selection))
  }
  assert.equal(readMaterials(root,files)[0].text,'完成设计\n完成验收')
})

test('one-time review expires and rechecks the whole file before accepting any selected range',async t=>{
  const {root,path}=await fixture(t)
  const reviews=new FileReviews(root)
  const first=reviews.preview(spec,files)
  await writeFile(path,'变更题头\n完成设计\n完成验收\n末尾备注\n')
  assert.throws(()=>reviews.take(first.ticket),/变化/)
  assert.throws(()=>reviews.take(first.ticket),/过期/)
  const next=reviews.preview(spec,files)
  const frozen=reviews.take(next.ticket)
  assert.throws(()=>reviews.take(next.ticket),/过期/)
  await writeFile(path,'新材料')
  assert.equal(frozen.materials[0].text,next.materials[0].text)
  const expired=reviews.preview(spec,[{path:files[0].path}])
  t.mock.method(Date,'now',()=>expired.expires)
  assert.throws(()=>reviews.take(expired.ticket),/过期/)
})

test('saving a verified answer only creates a new local text file and checks its bytes',async t=>{
  const {root}=await fixture(t)
  const result={kind:'goal',state:'completed',answer:'新成果\n第二行'}
  const write=(path,run=result,confirm=true)=>saveAnswer(root,run,{path,confirm,content:'不能覆盖模型成果'})
  for(const path of ['a.js','../a.txt','a.exe','secret.md','notes/.env.md','missing/new.txt'])await assert.rejects(write(path))
  await assert.rejects(write('a.txt',{...result,state:'needs_review'}))
  await assert.rejects(write('a.txt',result,false))
  const receipt=await write('notes/成果.md')
  assert.equal(receipt.sha256,createHash('sha256').update(result.answer).digest('hex'))
  await assert.rejects(write('notes/成果.md',{...result,answer:'覆盖'}))
  assert.equal(await readFile(join(root,'notes','成果.md'),'utf8'),result.answer)
})

test('local IPC and CLI confirm the exact workspace materials, hide them in lists and do not call a model for preview or save',async t=>{
  const {run,home,calls,root}=await fixture(t)
  await run(['start'])
  for(const action of ['files','preview','submit','write']){
    const op=operation('studio',{action})
    assert.equal(op,'studio.'+action)
    for(const role of ['owner','viewer','operator'])assert.equal(permitted(role,op),false)
    await assert.rejects(request(home,'studio',{action,remote:true}))
  }
  const input=JSON.stringify({input:spec.input,files})
  const browse=await run(['studio','files','notes'])
  assert.equal(browse.entries[0].path,files[0].path)
  await run(['studio','goal'],{input,fail:true})
  const review=await run(['studio','preview'],{input})
  assert.equal(review.materials[0].text,'完成设计\n完成验收')
  assert.equal(calls.length,0)
  const {id}=await run(['studio','submit',review.ticket])
  await run(['studio','submit',review.ticket],{fail:true})
  let details
  for(let i=0;i<80;i++){
    details=await request(home,'studio',{action:'show',id})
    if(details.state==='completed')break
    await wait(120)
  }
  assert.equal(details.state,'completed',JSON.stringify(details))
  assert.equal(details.materials[0].sha256,review.materials[0].sha256)
  assert.doesNotMatch(JSON.stringify(await run(['studio','list'])),/完成设计|进度.md/)
  for(const c of calls){
    const body=JSON.stringify(c.messages)
    assert.match(body,/完成验收/)
    assert.doesNotMatch(body,/内部材料|末尾备注|notes\/进度/)
    assert.deepEqual(c.tools,[])
  }
  await run(['studio','write',id,'notes/out.txt'],{fail:true})
  const receipt=await run(['studio','write',id,'notes/out.txt','--confirm'])
  assert.equal(receipt.verified,true)
  assert.equal(await readFile(join(root,'notes','out.txt'),'utf8'),'成果正文')
  assert.equal(calls.length,3)
})
