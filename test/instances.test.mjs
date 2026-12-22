// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import test from 'node:test'
import {execFileSync} from 'node:child_process'
import {join,dirname} from 'node:path'
import {readFile,writeFile,mkdir,readdir,symlink,realpath} from 'node:fs/promises'
import {sandbox} from './fixture.mjs'
import {openConsole} from './web-tls.mjs'
import {instanceRoot,resolveInstance} from '../src/instances.mjs'
import {deploymentName} from '../src/windows.mjs'

const act=(action,name)=>['instance',action,name,'--confirm']
const create=name=>act('create',name)
const selected=(name,...args)=>[...args,'--instance',name]
const list=['instance','list']

async function web(home){
  const app=await openConsole(home,0)
  const {origin,hash}=new URL(app.url)
  let token=hash.slice(1)
  const call=async (route,body={},bearer=token)=>{
    const response=await fetch(origin+'/api/'+route,{method:'POST',body:JSON.stringify(body),
      headers:{'Content-Type':'application/json',Origin:origin,Authorization:'Bearer '+bearer}})
    if(bearer!==token){assert.ok([401,403].includes(response.status));return}
    const result=await response.json()
    assert.equal(response.status,200,route+' '+(result.error||''))
    return result
  }
  token=(await call('login')).session
  return {call,origin,token,close:app.close}
}

test('the default and two named profiles use separate kernels, browser sessions, notes and chats',{timeout:90000},async t=>{
  const {run,init,home}=await sandbox(t)
  const before=await run(list)
  assert.equal(before.instances.length,1)
  assert.equal(before.instances[0].name,'默认')
  assert.equal(before.instances[0].home,home)
  assert.ok(before.instances[0].primary&&!before.instances[0].configured)
  const names=['小棠','Blue 2']
  const [a,b]=await Promise.all(names.map(name=>run(create(name))))
  assert.equal(a.home,join(home,'instances',a.name))
  assert.equal(instanceRoot(b.home),home)
  assert.equal(instanceRoot(home),home)
  assert.notEqual(deploymentName(a.home),deploymentName(b.home))
  assert.equal((await run(['instance','resolve','blue 2'])).home,b.home)
  await run(act('start',a.name),{fail:true})
  for(const dir of [home,a.home,b.home])await writeFile(join(dir,'pet.json'),'{}')
  const pages=[]
  try{
    for(const dir of [home,a.home,b.home])pages.push(await web(dir))
    const [root,left,right]=pages
    assert.notEqual(left.origin,right.origin)
    assert.equal((await left.call('overview')).instance.name,names[0])
    assert.equal((await right.call('overview')).instance.name,names[1])
    await right.call('overview',{},left.token)
    const setup={revision:null,baseUrl:init[2],model:'fixture',auth:'none',workspace:''}
    await left.call('configure',setup)
    await root.call('configure',setup)
    await run(selected(b.name,...init))
    const starts=await Promise.all(names.map(name=>run(act('start',name))))
    assert.ok(starts.every(s=>s.state==='ready'&&s.configured))
    const [s1,s2]=await Promise.all(names.map(name=>run(selected(name,'status'))))
    assert.notEqual(s1.kernelPid,s2.kernelPid)
    assert.notEqual(s1.workspace,s2.workspace)
    assert.equal((await run(['status'])).state,'stopped')
    await run(act('archive',a.name),{fail:true})
    const chat=(client,prompt)=>client.call('conversation',{action:'send',session:'pet',prompt})
    const replies=await Promise.all([chat(left,'slow-one'),chat(right,'fast-two')])
    assert.deepEqual(replies.map(r=>r.reply),['alpha','beta'])
    const read=async c=>JSON.stringify(await c.call('conversation',{action:'history',session:'pet'}))
    const [h1,h2]=await Promise.all([read(left),read(right)])
    assert.ok(h1.includes('alpha')&&!h1.includes('beta')&&h2.includes('beta')&&!h2.includes('alpha'))
    await left.call('notes',{action:'add',text:'only-profile-a'})
    const notes=async c=>JSON.stringify(await c.call('notes',{action:'list'}))
    assert.ok((await notes(left)).includes('only-profile-a')&&!(await notes(right)).includes('only-profile-a'))
    await run(act('stop',a.name))
    assert.equal((await run(selected(b.name,'status'))).kernelPid,s2.kernelPid)
    assert.equal((await chat(right,'fast-two')).reply,'beta')
    const archived=await run(act('archive',a.name))
    assert.equal(archived.id,a.id)
    assert.equal(archived.archived,true)
    await run(selected(a.name,'start'),{fail:true})
    await run(['start','--home',a.home],{fail:true})
    await run(create(a.name),{fail:true})
    assert.equal((await run(act('restore',a.name))).archived,false)
    await run(selected(a.name,'start'))
    assert.ok((await read(left)).includes('alpha')&&(await notes(left)).includes('only-profile-a'))
  }finally{
    for(const p of pages)await p.close()
    for(const name of names)await run(act('stop',name)).catch(()=>{})
  }
})

test('preserve an initialized root, serialize creates and reject duplicate bot claims',{timeout:60000},async t=>{
  const {run,home,init}=await sandbox(t)
  await run(init)
  const cfg=join(home,'config.json')
  const before=await readFile(cfg,'utf8')
  const raced=await Promise.allSettled(['worker','Worker','Other'].map(n=>run(create(n))))
  assert.equal(raced.filter(r=>r.status==='fulfilled').length,2)
  const entries=(await run(list)).instances
  assert.equal(entries.length,3)
  assert.equal(entries[0].configured,true)
  assert.equal(before,await readFile(cfg,'utf8'))
  await run(selected('worker',...init))
  const bind=['telegram','bind','--owner','123','--bot','899']
  const claims=await Promise.allSettled([run(bind),run(selected('worker',...bind))])
  assert.equal(claims.filter(r=>r.status==='fulfilled').length,1)
  const winner=claims[0].status==='fulfilled'?'默认':'worker'
  const other=winner==='默认'?'worker':'默认'
  assert.match(await run(selected(other,...bind),{fail:true}),/Telegram/)
  await run(selected(winner,'telegram','unbind'))
  assert.equal((await run(selected(other,...bind))).state,'bound')
})

test('instance names, registry paths, workspace boundaries and archived data fail closed',{timeout:50000},async t=>{
  const {run,home,init}=await sandbox(t)
  await run(['instance','create','NoConsent'],{fail:true})
  await run(create('默认'),{fail:true})
  await run(act('archive','默认'),{fail:true})
  const a=await run(create('A'))
  for(const s of ['','../../sibling','..',' .','NUL','Com1','Lpt9','A.','a/b','a\\b','-x','a:aa',' a','a ','x'.repeat(33),'a\u202eb'])
    assert.throws(()=>resolveInstance(home,s),/名称/)
  const b=await run(create('B'))
  await run(selected('A',...init,'--workspace',join(b.home,'private')),{fail:true})
  assert.deepEqual(await readdir(b.home),['instance.json'])
  await run([...init,'--workspace',b.home],{fail:true})
  await run([...create('nested'),'--home',a.home],{fail:true})
  await mkdir(join(home,'instances','orphan'))
  await run(create('orphan'),{fail:true})
  const outside=join(dirname(home),'unmanaged')
  await mkdir(outside)
  await symlink(outside,join(home,'instances','linked'),process.platform==='win32'?'junction':'dir')
  await run(create('linked'),{fail:true})
  const path=join(home,'instances.json')
  const data=JSON.parse(await readFile(path,'utf8'))
  data.instances[0].name='linked'
  await writeFile(path,JSON.stringify(data))
  await run(['instance','resolve','linked'],{fail:true})
  data.instances[0].name='../escape'
  await writeFile(path,JSON.stringify(data))
  await run(list,{fail:true})
  assert.deepEqual(await readdir(outside),[])
})

test('Windows user-only instances boundary has protected ACL and does not modify the root ACL',
  {timeout:30000,skip:process.platform!=='win32'},async t=>{
    const {run,home,init}=await sandbox(t)
    await run(init)
    const acl=path=>execFileSync(join(process.env.SystemRoot,'System32','WindowsPowerShell','v1.0','powershell.exe'),
      ['-NoProfile','-NonInteractive','-Command',
       '$acl=[IO.Directory]::GetAccessControl($env:OC_TEST_ACL_DIR);'+
       '[Console]::WriteLine($acl.AreAccessRulesProtected);'+
       '[Console]::WriteLine($acl.GetSecurityDescriptorSddlForm([Security.AccessControl.AccessControlSections]::Access))'],
      {encoding:'utf8',env:{...process.env,OC_TEST_ACL_DIR:path},windowsHide:true}).trim().split(/\r?\n/)
    const before=acl(home)
    const a=await run(create('private'))
    assert.deepEqual(before,acl(home))
    assert.equal(acl(dirname(a.home))[0],'True')
    assert.equal(await realpath(a.home),a.home)
  })
