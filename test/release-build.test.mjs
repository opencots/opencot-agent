// SPDX-License-Identifier: MIT
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {mkdtemp,rm,writeFile} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
import {nativeTarget} from '../scripts/release-build.mjs'
import {validateArchive,scmAllowed} from '../scripts/release-install.mjs'
test('hosted service gate and archive identity reject wrong targets, missing packages and digest drift before installation',async t=>{
  assert.equal(scmAllowed({}),false)
  assert.equal(scmAllowed({GITHUB_ACTIONS:'true',RUNNER_ENVIRONMENT:'self-hosted',RUNNER_OS:'Windows',
    GITHUB_EVENT_NAME:'workflow_dispatch',RUNNER_TEMP:'/tmp'}),false)
  const home=await mkdtemp(join(tmpdir(),'oc-artifacts-'))
  t.after(()=>rm(home,{recursive:true,force:true}))
  const name='opencot-agent-1.0.0.tgz'
  const build={format:1,kind:'unsigned-rehearsal',platform:'other',version:'1.0.0',files:{[name]:{size:1,sha256:'f'.repeat(64)}}}
  const write=()=>writeFile(join(home,'agent-build.json'),JSON.stringify(build))
  await write()
  await assert.rejects(validateArchive(home),/Wrong target/)
  build.platform=process.platform+'-'+process.arch
  await write()
  await assert.rejects(validateArchive(home),/ENOENT/)
  await writeFile(join(home,name),'x')
  await assert.rejects(validateArchive(home),/equal/)
})

test('architecture evidence is read from the binary, not the platform label',async t=>{
  const home=await mkdtemp(join(tmpdir(),'oc-native-'))
  t.after(()=>rm(home,{recursive:true,force:true}))
  const file=join(home,'claimed-win32-x64.exe')
  const bytes=Buffer.alloc(4096)
  bytes.writeUInt32BE(0x7f454c46,0)
  bytes[4]=2
  bytes[5]=1
  for(const [machine,target] of [[62,'linux-x64'],[183,'linux-arm64']]){
    bytes.writeUInt16LE(machine,18)
    await writeFile(file,bytes)
    assert.equal(await nativeTarget(file),target)
  }
  bytes.writeUInt16LE(40,18)
  await writeFile(file,bytes)
  await assert.rejects(nativeTarget(file))
  bytes.fill(0)
  bytes.writeUInt32LE(0xfeedfacf,0)
  bytes.writeUInt32LE(0x100000c,4)
  await writeFile(file,bytes)
  assert.equal(await nativeTarget(file),'darwin-arm64')
  bytes.fill(0)
  bytes.write('MZ')
  bytes.writeUInt32LE(128,60)
  bytes.writeUInt32LE(0x4550,128)
  bytes.writeUInt16LE(0x8664,132)
  await writeFile(file,bytes)
  assert.equal(await nativeTarget(file),'win32-x64')
  await writeFile(file,'not an executable')
  await assert.rejects(nativeTarget(file))
})
test('current Node executable agrees with the host on supported native targets',async()=>{
  const target=process.platform+'-'+process.arch
  // Some macOS installations use a universal Node binary.
  if(['linux-x64','linux-arm64','win32-x64'].includes(target))assert.equal(await nativeTarget(process.execPath),target)
})
