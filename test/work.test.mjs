import test from 'node:test'
import assert from 'node:assert/strict'
import {readFile,writeFile,link,mkdir} from 'node:fs/promises'
import {join} from 'node:path'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'
import {prepareFile} from '../src/work-files.mjs'
import {commands,prepareCommand} from '../src/work-commands.mjs'
import {Work} from '../src/work.mjs'
import {operation,permitted} from '../src/web-access.mjs'

const final={role:'assistant',content:'完成本次处理'}
function sequence(actions){
  return data=>{
    const n=data.messages.filter(m=>m.role==='tool').length
    if(!actions[n]||!data.tools?.length)return final
    const [name,args]=actions[n]
    return {role:'assistant',tool_calls:[{index:0,id:'invocation-'+n,type:'function',function:{name,arguments:JSON.stringify(args)}}]}
  }
}
async function approval(home,session,promise){
  for(let i=0;i<100;i++){
    const s=await request(home,'work',{action:'status',session})
    if(s.pending)return s.pending
    if(s.state!=='idle'&&s.state!=='running')throw Error(JSON.stringify([s,await promise]))
    await wait(100)
  }
  const active=await request(home,'work',{action:'status',session})
  if(active.state==='running')await request(home,'work',{action:'cancel',session,id:active.id})
  throw Error('No pending action '+JSON.stringify([active,await promise]))
}

test('execution roundtrip through the Rust broker, owner approval, file and syntax verification',async t=>{
  const {run,home,init,calls}=await sandbox(t,sequence([
    ['work_plan',{steps:['写入','校验'],current:1}],
    ['work_create',{path:'demo.js',content:'export const value=12'}],
    ['work_check',{path:'demo.js',kind:'javascript'}],
  ]))
  await run([...init,'--auth','none'])
  await run(['start'])
  const promise=run(['chat','--execute','请新建 demo.js 并检查语法']).catch(e=>({error:e.message}))
  const session='main'
  const p=await approval(home,session,promise)
  assert.equal(p.tool,'work_create')
  assert.ok(calls.some(c=>c.tools.includes('work_create')&&!c.tools.includes('work_browser')))
  const path=join(home,'workspace','demo.js')
  await assert.rejects(readFile(path),{code:'ENOENT'})
  await assert.rejects(request(home,'work',{session:'other',id:p.id,action:'approve'}))
  await assert.rejects(request(home,'work',{session,id:p.id,action:'approve',remote:true}))
  await run(['work','approve',p.id])
  await assert.rejects(request(home,'work',{session,id:p.id,action:'approve'}))
  const check=await approval(home,session,promise)
  assert.equal(check.tool,'work_check')
  await run(['work','approve',check.id])
  const result=await promise
  assert.ok(result.execution,JSON.stringify(result))
  assert.deepEqual(result.execution.events.map(e=>e.status),['planned','verified','verified'])
  assert.equal(await readFile(path,'utf8'),'export const value=12')
  assert.equal(result.execution.events[1].sha256,result.execution.events[2].sha256)
  assert.ok(JSON.stringify(calls.at(-1).messages).includes('verified'))
  await run(['stop'])
  await run(['start'])
  assert.equal((await run(['work','status'])).state,'completed')
  await run(['chat','普通对话'])
  assert.ok(!calls.at(-1).tools.some(x=>x.startsWith('work_')))
})

test('enabled text plugin can be selected by a model, then a fixed approved project command',async t=>{
  const {run,home,init,calls}=await sandbox(t,sequence([
    ['work_text',{input:'count 中文'}],
    ['work_command',{name:'version'}],
  ]))
  await run([...init,'--auth','none'])
  const workspace=join(home,'workspace')
  const file=join(home,'work-commands.json')
  const policy=args=>writeFile(file,JSON.stringify({workspace,commands:[{name:'version',executable:process.execPath,args}]}))
  await policy(['--version'])
  await run(['start'])
  await run(['plugin','install','tools'])
  await run(['plugin','enable','tools'])
  await run(['plugin','probe','tools'])
  const job=run(['chat','--execute','帮我统计中文字数并查看运行版本']).catch(e=>({error:e.message}))
  const approvalView=await approval(home,'main',job)
  assert.equal(approvalView.tool,'work_command')
  assert.deepEqual(approvalView.details.args,['--version'])
  assert.ok(calls.some(c=>c.tools.includes('work_text')&&c.tools.includes('work_command')))
  assert.match(JSON.stringify(calls.at(-1).messages),/characters/)
  await run(['work','approve',approvalView.id])
  const result=await job
  assert.equal(result.execution?.events[1].exitCode,0,JSON.stringify(result))
  assert.ok(JSON.stringify(calls.at(-1).messages).includes(process.version))
  const before=commands(home,workspace)
  assert.throws(()=>prepareCommand(home,workspace,'other',before))
  const pending=prepareCommand(home,workspace,'version',before)
  await policy(['--bad-flag-for-exit-code'])
  const signal=new AbortController().signal
  await assert.rejects(pending.run(signal))
  const bad=await prepareCommand(home,workspace,'version',commands(home,workspace)).run(signal)
  assert.notEqual(bad.exitCode,0)
  assert.equal(bad.verified,false)
})

test('a pre-existing read-only thread can use execution for one turn, then returns to normal',async t=>{
  const {run,init,calls,home}=await sandbox(t,(data,prompt)=>{
    if(!prompt.includes('更新文件'))return final
    return sequence([['work_replace',{path:'settings.json',before:'false',after:'true'}],
      ['work_check',{kind:'json',path:'settings.json'}]])(data)
  })
  await run([...init,'--auth','none'])
  const path=join(home,'workspace','settings.json')
  await writeFile(path,'{"test":false}')
  await run(['start'])
  await run(['chat','普通模式'])
  assert.ok(!calls.at(-1).tools.some(x=>x.startsWith('work_')))
  const job=run(['chat','--execute','更新文件']).catch(e=>({error:e.message}))
  const p=await approval(home,'main',job)
  assert.equal(p.details.before,'false')
  await run(['work','approve',p.id])
  const result=await job
  assert.deepEqual(result.execution?.events.map(e=>e.status),['verified','verified'],JSON.stringify(result))
  assert.equal(await readFile(path,'utf8'),'{"test":true}')
  await run(['chat','普通模式'])
  assert.ok(!calls.at(-1).tools.some(x=>x.startsWith('work_')))
  const idle=await run(['chat','--execute','只回复文字'])
  assert.equal(idle.execution.state,'no_action')
})

test('expired and mismatched decisions cannot authorize an action',async t=>{
  const {DatabaseSync}=await import('node:sqlite')
  const db=new DatabaseSync(':memory:')
  t.after(()=>db.close())
  const work=new Work({profile:'test',config:{workspace:'example'},db},{list:()=>[]})
  const pendingTurn={id:'work-demo',session:'demo'}
  work.live.set('demo',pendingTurn)
  const result=work.request(pendingTurn,'work_create',{path:'demo.md'})
  const pending=pendingTurn.pending
  assert.throws(()=>work.command('approve','demo','wrong-id'))
  t.mock.method(Date,'now',()=>pending.view.expires+1)
  assert.throws(()=>work.command('approve','demo',pending.view.id))
  pending.resolve('approved')
  assert.equal(await result,'expired')
  assert.equal(pendingTurn.pending,null)
})

test('cancel at approval time leaves no file and makes the decision unusable',async t=>{
  const {run,init,home}=await sandbox(t,sequence([['work_create',{path:'never.txt',content:'cancel'}]]))
  await run([...init,'--auth','none'])
  await run(['start'])
  const job=run(['chat','--execute','创建文件'],{fail:true}).catch(e=>e.message)
  const p=await approval(home,'main',job)
  await run(['work','cancel',p.runId])
  await job
  assert.equal((await run(['work','status'])).state,'cancelled')
  await assert.rejects(readFile(join(home,'workspace','never.txt')),{code:'ENOENT'})
  await assert.rejects(request(home,'work',{session:'main',action:'approve',id:p.id}))
})

test('approval denial, remote isolation, and file drift',async t=>{
  const {run,home,init}=await sandbox(t,sequence([['work_replace',{path:'demo.txt',before:'old',after:'new'}]]))
  await run([...init,'--auth','none'])
  const root=join(home,'workspace')
  const path=join(root,'demo.txt')
  await writeFile(path,'old')
  await run(['start'])
  await assert.rejects(request(home,'chat',{session:'main',remote:true,execute:true,prompt:'test'}))
  for(const action of ['approve','deny','status','cancel','run']){
    assert.equal(permitted('owner',operation('work',{action})),false)
  }
  for(const action of ['deny','approve']){
    const session=action
    const task=run(['chat','--execute','--session',session,'替换内容']).catch(e=>({error:e.message}))
    const p=await approval(home,session,task)
    if(action==='approve')await writeFile(path,'changed')
    await run(['work',action,p.id,'--session',session])
    const result=await task
    assert.equal(result.execution?.state,action==='deny'?'denied':'issues',JSON.stringify(result))
    assert.equal(await readFile(path,'utf8'),action==='deny'?'old':'changed')
  }
  await link(path,join(root,'linked.txt'))
  await mkdir(join(root,'folder'))
  for(const path of ['linked.txt','/test','../test','.env','folder/../.env','C:\\temp','foo:ads','con.md','folder/.git/config']){
    assert.throws(()=>prepareFile(root,'work_check',{path,kind:'json'}))
  }
})
