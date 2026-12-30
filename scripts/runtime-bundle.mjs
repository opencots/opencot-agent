// SPDX-License-Identifier: MIT
import {createHash,createPrivateKey,createPublicKey,generateKeyPairSync,sign} from 'node:crypto'
import {execFileSync} from 'node:child_process'
import {join} from 'node:path'
import {gzipSync} from 'node:zlib'
import {readFile,writeFile,readdir,mkdir} from 'node:fs/promises'
import {signedContent} from '../src/runtime-catalog.mjs'
import {unpack} from '../src/release.mjs'

// CI supplies a stable Ed25519 PKCS#8 key *file* outside the build tree.
// Developer builds on the same Windows account share a DPAPI-protected key.
// Only the public key enters a package. Never import keys from an instance.
async function signingKey(){
  if(process.env.OPENCOT_RUNTIME_SIGNING_KEY_FILE)
    return createPrivateKey(await readFile(process.env.OPENCOT_RUNTIME_SIGNING_KEY_FILE))
  const dir=join(process.env.LOCALAPPDATA,'OpenCoT','BuildKeys')
  await mkdir(dir,{recursive:true})
  const file=join(dir,'runtime-ed25519.dpapi')
  const dpapi=(data,method)=>execFileSync(join(process.env.SystemRoot,'System32','WindowsPowerShell','v1.0','powershell.exe'),[
    '-NoProfile','-NonInteractive','-Command',
    "$ErrorActionPreference='Stop'; Add-Type -AssemblyName System.Security; $d=[Convert]::FromBase64String([Console]::In.ReadToEnd()); [Convert]::ToBase64String([Security.Cryptography.ProtectedData]::"+method+"($d,$null,'CurrentUser'))"
  ],{input:data.toString('base64'),windowsHide:true,encoding:'utf8',stdio:['pipe','pipe','ignore']}).trim()
  const read=async()=>createPrivateKey({key:Buffer.from(dpapi(await readFile(file),'Unprotect'),'base64'),format:'der',type:'pkcs8'})
  try{return await read()}catch(e){if(e.code!=='ENOENT')throw e}
  const key=generateKeyPairSync('ed25519').privateKey
  const sealed=Buffer.from(dpapi(key.export({type:'pkcs8',format:'der'}),'Protect'),'base64')
  try{await writeFile(file,sealed,{flag:'wx',mode:0o600})}catch(e){if(e.code!=='EEXIST')throw e}
  return read()
}

export async function bundle(app,destination,embed=true){
  const key=await signingKey()
  if(key.asymmetricKeyType!=='ed25519')throw Error('Expected Ed25519 runtime signing key')
  const pub=createPublicKey(key).export({type:'spki',format:'pem'})
  if(embed)await writeFile(join(app,'src','runtime-key.mjs'),'// SPDX-License-Identifier: MIT\nexport const releaseKey='+JSON.stringify(pub)+'\n')
  const names=['package.json','windows/Computer.ps1','runtime/platform.json','runtime/opencot-host-core.exe',
    'runtime/opencot-remote.exe','runtime/opencot-remote-LICENSES.txt','runtime/opencot-desktop.exe',
    ...(await readdir(join(app,'src'))).filter(f=>/^[a-z][a-z0-9-]*\.mjs$/.test(f)).map(f=>'src/'+f)]
  const blocks=[]
  for(const name of names.sort()){
    const data=await readFile(join(app,name)),h=Buffer.alloc(512)
    if(name.length>90)throw Error('Unexpected runtime filename')
    h.write('package/'+name)
    h.write(data.length.toString(8).padStart(11,'0'),124)
    h.fill(32,148,156);h[156]=48
    h.write(h.reduce((sum,n)=>sum+n,0).toString(8).padStart(6,'0')+'\0 ',148)
    blocks.push(h,data,Buffer.alloc((512-data.length%512)%512))
  }
  const bytes=gzipSync(Buffer.concat([...blocks,Buffer.alloc(1024)]),{level:3})
  const ref={version:JSON.parse(await readFile(join(app,'package.json'))).version,digest:createHash('sha256').update(bytes).digest('hex')}
  if(embed){
    const channel=process.env.OPENCOT_RUNTIME_CHANNEL||'stable'
    if(!['stable','dev'].includes(channel))throw Error('Unexpected runtime channel')
    const digest=async path=>createHash('sha256').update(await readFile(join(app,path))).digest('hex')
    Object.assign(ref,{format:2,channel,protocol:1,schema:1,minLauncher:'0.9.58',
      rollbackFloor:'0.9.56',nodeHash:await digest('node.exe'),hostHash:await digest('runtime/opencot-service.exe')})
  }
  unpack(bytes,ref)
  ref.signature=sign(null,signedContent(ref),key).toString('base64')
  await mkdir(destination,{recursive:true})
  await writeFile(join(destination,'agent-release.tgz'),bytes)
  await writeFile(join(destination,'agent-release.json'),JSON.stringify(ref))
}
