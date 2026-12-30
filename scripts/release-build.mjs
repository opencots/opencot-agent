// SPDX-License-Identifier: MIT
// Disposable unsigned native builds. Never use or mutate the installed runtime,
// a signing key, or an existing distribution directory.
import {createHash} from 'node:crypto'
import {createReadStream} from 'node:fs'
import {cp,mkdir,mkdtemp,readFile,writeFile,open,lstat} from 'node:fs/promises'
import {execFileSync} from 'node:child_process'
import {join,resolve,relative} from 'node:path'
import {fileURLToPath,pathToFileURL} from 'node:url'
import assert from 'node:assert/strict'

const repo=fileURLToPath(new URL('../',import.meta.url))
const platform=process.platform+'-'+process.arch
const suffix=process.platform==='win32'?'.exe':''
const node=process.execPath
const command=(bin,args,cwd,env=process.env)=>execFileSync(bin,args,{cwd,windowsHide:true,env,encoding:'utf8',stdio:['ignore','pipe','inherit']})
async function measure(path){
  const s=await lstat(path)
  assert.ok(s.isFile()&&s.size>0&&s.nlink===1)
  const bytes=createHash('sha256')
  for await(const chunk of createReadStream(path))bytes.update(chunk)
  return {size:s.size,sha256:bytes.digest('hex')}
}
export async function nativeTarget(file){
  const f=await open(file,'r')
  try{
    const head=Buffer.alloc(4096)
    await f.read(head,0,head.length,0)
    if(head.toString('ascii',0,2)==='MZ'){
      const ptr=head.readUInt32LE(60)
      assert.equal(head.readUInt32LE(ptr),0x4550)
      assert.equal(head.readUInt16LE(ptr+4),0x8664)
      return 'win32-x64'
    }
    if(head.readUInt32BE(0)===0x7f454c46){
      assert.equal(head[4],2)
      assert.equal(head[5],1)
      assert.ok([62,183].includes(head.readUInt16LE(18)))
      return head.readUInt16LE(18)===62?'linux-x64':'linux-arm64'
    }
    if(head.readUInt32LE(0)===0xfeedfacf&&head.readUInt32LE(4)===0x100000c)return 'darwin-arm64'
    throw Error('Unrecognized native architecture: '+file)
  }finally{await f.close()}
}
const omissions=new Set(['.git','node_modules','target','.artifacts','dist','runtime-cache'])
const inputs=['package.json','README.md','LICENSE','kernel','windows','deploy','desktop','docs','portable','remote','scripts','skills','src','test']
export async function stageSource(destination){
  await mkdir(destination)
  for(const path of inputs)
    await cp(join(repo,path),join(destination,path),{recursive:true,preserveTimestamps:true,filter:async file=>{
      const parts=relative(repo,file).split(/[\\/]/)
      if(parts[0]==='docs'&&parts[1]==='agents')return false
      if(parts[0]==='remote'&&parts[1]==='deploy')return false
      if(parts.some(p=>omissions.has(p)))return false
      const s=await lstat(file)
      assert.ok(!s.isSymbolicLink(),'Linked source cannot be staged: '+file)
      return true
    }})
}
export async function crossHelpers(out,verifyOnly=false){
  if(!verifyOnly)await mkdir(out)
  const files={}
  for(const [goos,goarch,target] of [
    ['linux','amd64','linux-x64'],['linux','arm64','linux-arm64'],['darwin','arm64','darwin-arm64']
  ]){
    const file=join(out,goos+'-'+goarch)
    if(!verifyOnly)command('go',['build','-p=1','-mod=readonly','-trimpath','-buildvcs=false','-o',file,'.'],
      join(repo,'remote'),{...process.env,GOOS:goos,GOARCH:goarch,CGO_ENABLED:'0',GOMAXPROCS:'1',GOPROXY:'off',GOTOOLCHAIN:'local'})
    assert.equal(await nativeTarget(file),target)
    files[target]=await measure(file)
  }
  return {kind:'cross-built-mobile-helpers',executed:false,files}
}
export async function packBuilt(app,out){
  await mkdir(out)
  const meta=JSON.parse(await readFile(join(app,'package.json'),'utf8'))
  const platformFile=JSON.parse(await readFile(join(app,'runtime','platform.json'),'utf8'))
  assert.equal(platformFile.platform+'-'+platformFile.arch,platform)
  const build={format:1,kind:'unsigned-rehearsal',version:meta.version,platform,files:{}}
  const runtime=join(app,'runtime')
  for(const name of ['opencot-host-core'+suffix,'opencot-remote'+suffix]){
    assert.equal(await nativeTarget(join(runtime,name)),platform)
    await cp(join(runtime,name),join(out,name))
    build.files[name]=await measure(join(out,name))
  }
  for(const name of ['opencot-remote-LICENSES.txt','platform.json']){
    await cp(join(runtime,name),join(out,name))
    build.files[name]=await measure(join(out,name))
  }
  const npm=process.env.npm_execpath&&/npm-cli\.js$/i.test(process.env.npm_execpath)?process.env.npm_execpath:null
  command(node,['scripts/build-memory.mjs','--check'],app)
  command(node,['scripts/check-pack.mjs'],app)
  const args=['pack','--offline','--ignore-scripts','--no-audit','--no-fund','--silent','--pack-destination',out]
  if(npm)command(node,[npm,...args],app)
  else if(process.platform==='win32'){
    const npmRoot=command('where.exe',['npm.cmd'],app).trim().split(/\r?\n/)[0]
    command(node,[resolve(npmRoot,'../node_modules/npm/bin/npm-cli.js'),...args],app)
  }else command('npm',args,app)
  const file='opencot-agent-'+meta.version+'.tgz'
  build.files[file]=await measure(join(out,file))
  const tmp=await mkdtemp(join(out,'reopened-'))
  const files=command('tar',['-tzf',join(out,file)],tmp).trim().split(/\r?\n/)
  assert.ok(files.every(p=>p.startsWith('package/')&&!p.includes('..')&&!p.includes('\\')))
  command('tar',['-xzf',join(out,file)],tmp)
  const pkg=join(tmp,'package')
  assert.equal(command(node,['src/cli.mjs','--version'],pkg).trim(),meta.version)
  command(node,['scripts/check-pack.mjs'],pkg)
  const {checkRemoteHelper}=await import(pathToFileURL(join(pkg,'src/public-remote.mjs')))
  await checkRemoteHelper()
  build.mobileProbe='offline-id'
  if(process.platform==='win32'){
    // Compile the user-session component without launching it or enrolling it at login.
    const csc=join(process.env.SystemRoot,'Microsoft.NET','Framework64','v4.0.30319','csc.exe')
    const launcher=join(out,'OpenCoT User Executor.exe')
    command(csc,['/nologo','/platform:x64','/target:winexe','/optimize+','/warnaserror+','/utf8output',
      '/codepage:65001','/out:'+launcher,join(pkg,'windows','UserExecutor.cs')],out)
    assert.equal(await nativeTarget(launcher),platform)
    build.userExecutor=await measure(launcher)
  }
  for(const [name,info] of Object.entries(build.files)){
    if(!name.endsWith('.tgz'))assert.deepEqual(await measure(join(pkg,'runtime',name)),info)
  }
  for(const path of ['src/maintenance.mjs','src/service-preflight.mjs','src/cot-runtime.mjs','src/service.mjs',
    'src/project-change-proof.mjs','src/board-integration.mjs','src/user-executor.mjs',
    'src/project-contracts.mjs','src/route-usage.mjs','src/plugin-compat.mjs','docs/project-contracts.json',
    'kernel/NOTICE','kernel/LICENSE','kernel/LICENSE-GPL-3.0','kernel/THIRD-PARTY-RUST.html'])
    assert.deepEqual(await measure(join(pkg,path)),await measure(join(app,path)))
  build.reopened=true
  await writeFile(join(out,'agent-build.json'),JSON.stringify(build,null,2)+'\n',{flag:'wx'})
  return build
}
if(process.argv[1]&&pathToFileURL(process.argv[1]).href===import.meta.url){
  const [verb,location,output,...rest]=process.argv.slice(2)
  assert.ok(location&&!rest.length,'build NEW_DIR | pack BUILT_APP NEW_DIR')
  const work=resolve(location)
  if(verb==='build'&&!output){
    await mkdir(work)
    const app=join(work,'agent')
    await stageSource(app)
    const env={...process.env,CARGO_TARGET_DIR:join(work,'target'),CARGO_BUILD_JOBS:'2',GOMAXPROCS:'2'}
    delete env.OPENCOT_RUNTIME_SIGNING_KEY_FILE
    command(node,['scripts/build.mjs'],app,env)
    console.log(JSON.stringify(await packBuilt(app,join(work,'artifacts'))))
  }else if(verb==='pack'&&output)console.log(JSON.stringify(await packBuilt(work,resolve(output))))
  else if(['helpers','inspect-helpers'].includes(verb)&&!output)
    console.log(JSON.stringify(await crossHelpers(work,verb==='inspect-helpers'),null,2))
  else throw Error('build NEW_DIR | pack BUILT_APP NEW_DIR | helpers NEW_DIR | inspect-helpers DIR')
}
