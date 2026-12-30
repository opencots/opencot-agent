// SPDX-License-Identifier: MIT
// Offline packaging. Verify the official Node archive, then stage an explicit
// list of runtime files. No global installation or npm lifecycle hooks.
import {webview} from './webview.mjs'
import {bundle} from './runtime-bundle.mjs'
import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { copyFile, mkdir, mkdtemp, readFile, readdir, writeFile } from 'node:fs/promises'
import { dirname, join, resolve, relative } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../', import.meta.url))
if (process.platform !== 'win32' || process.arch !== 'x64') throw new Error('Windows x64 required.')
const { version } = JSON.parse(await readFile(join(root,'package.json')))
if (!/^\d+\.\d+\.\d+$/.test(version)) throw new Error('Stable release version required.')
// The desktop embeds this exact runtime, without registering a second
// application, changing file associations or running the standalone installer.
const runtimeOnly = process.argv[2] === '--runtime-only'
if (runtimeOnly && (!process.argv[3] || process.argv.length !== 4)) {
  throw new Error('Expected --runtime-only NEW_DIRECTORY')
}
if (!process.env.OPENCOT_NODE_ZIP || (!runtimeOnly && !process.env.OPENCOT_NSIS)) {
  throw new Error('Set OPENCOT_NODE_ZIP to node-v22.24.0-win-x64.zip and OPENCOT_NSIS to the NSIS directory.')
}
const archive = resolve(process.env.OPENCOT_NODE_ZIP)
const nsis = runtimeOnly ? undefined : resolve(process.env.OPENCOT_NSIS)
const output = join(root,'dist','v'+version)
if (!runtimeOnly) await mkdir(output,{recursive:true})
const scratch = join(root,'.artifacts')
await mkdir(scratch,{recursive:true})
const build = await mkdtemp(join(scratch,'build-'))
const app = join(build,'payload')
const hash = async file => createHash('sha256').update(await readFile(file)).digest('hex')
if (await hash(archive) !== '4263b6f719b291ceec663d4416100e745429f3981e76eb97d362409e635e3366')
  throw new Error('Unexpected Node.js archive checksum.')
const run = (exe,args,cwd=build) => {
  const result = spawnSync(exe,args,{stdio:'inherit',windowsHide:true,cwd})
  if (result.error || result.status !== 0) throw result.error || new Error(exe+' failed.')
}
const node = 'node-v22.24.0-win-x64'
const system = process.env.SystemRoot
const csc = join(system,'Microsoft.NET','Framework64','v4.0.30319','csc.exe')
run(join(system,'System32','tar.exe'),['-xf',archive,node+'/node.exe',node+'/LICENSE'])
await mkdir(app)
const files = []
async function stage(from,name) {
  const path = join(app,name)
  await mkdir(dirname(path),{recursive:true})
  await copyFile(from,path)
  files.push(name)
}
const readerRefs=await webview(build,app,stage)
run(process.execPath,[join(root,'scripts','build-memory.mjs'),'--check'],root)
const skillDir='skills/opencot-memory'
for(const entry of await readdir(join(root,skillDir),{recursive:true,withFileTypes:true})){
  if(!entry.isFile())continue
  const path=join(entry.parentPath,entry.name)
  await stage(path,relative(root,path).replaceAll('\\','/'))
}
await stage(join(build,node,'node.exe'),'node.exe')
await stage(join(build,node,'LICENSE'),'LICENSE-NODE.txt')
if (!runtimeOnly) await stage(join(nsis,'COPYING'),'LICENSE-NSIS.txt')
for (const name of ['package.json','LICENSE','README.md','windows/shell.mjs','windows/pet.mjs','windows/Computer.ps1','runtime/opencot-host-core.exe',
  'runtime/opencot-service.exe','runtime/opencot-desktop.exe','runtime/opencot-remote.exe','runtime/opencot-remote-LICENSES.txt','runtime/platform.json','kernel/LICENSE','kernel/LICENSE-GPL-3.0',
  'kernel/NOTICE','kernel/THIRD-PARTY-RUST.html','kernel/native/opencot-llm-rs/NOTICE',
  'src/web/reader.js','src/web/reader.css','src/web/vendor-marked.js','src/web/vendor-highlight.js','src/web/pet.html','src/web/pet.js','src/web/pet.css','src/web/remote-chat.js',
  'src/web/index.html','src/web/app.js','src/web/capabilities.js','src/web/models.js','src/web/extensions.js','src/web/work.js','src/web/owner.js','src/web/transcript.js','src/web/inbox.js','src/web/channel-center.js','src/web/folders.js','src/web/inbox.css','src/web/engines.js','src/web/tool-skills.js','src/web/flows.js','src/web/projects.js','src/web/roles.js','src/web/computer.js','src/web/fleet.js','src/web/library.js','src/web/dispatch.js','src/web/workbench.js','src/web/chat-tools.js','src/web/setup.js','src/web/market.js','src/web/theme.css',
  ...(await readdir(join(root,'src'))).filter(name=>/^[a-z][a-z0-9-]*\.mjs$/.test(name)).map(name=>'src/'+name)]) {
  await stage(join(root,name),name)
}
const shim = '@echo off\r\n"%~dp0node.exe" "%~dp0src\\cli.mjs" %*\r\n'
await writeFile(join(app,'opencot-agent.cmd'),shim)
files.push('opencot-agent.cmd')
const compile = ['/nologo','/platform:x64','/optimize+','/warnaserror+','/utf8output','/codepage:65001']
run(csc,[...compile,'/out:artwork.exe',join(root,'windows','Artwork.cs')])
run(join(build,'artwork.exe'),[])
await writeFile(join(build,'Version.cs'),'using System.Reflection;\n[assembly: AssemblyTitle("OpenCoT Agent")]\n'+
  '[assembly: AssemblyProduct("OpenCoT Agent")]\n[assembly: AssemblyCompany("OpenCoT")]\n'+
  '[assembly: AssemblyVersion("'+version+'.0")]\n[assembly: AssemblyInformationalVersion("'+version+'")]\n')
run(csc,[...compile,...readerRefs,'/target:winexe','/resource:'+join(root,'windows','Ants.png')+',OpenCoT.Ants.png','/win32icon:agent.ico','/reference:System.Web.Extensions.dll','/reference:System.Xaml.dll',
      ...['WindowsBase','WindowsFormsIntegration','PresentationCore','PresentationFramework'].map(assembly=>'/reference:'+join(process.env.SystemRoot,'Microsoft.NET/Framework64/v4.0.30319/WPF',assembly+'.dll')),
  '/reference:System.IO.Compression.dll','/out:payload\\OpenCoT Agent.exe','Version.cs',join(root,'windows','Tray.cs'),
  ...(await readdir(join(root,'windows'))).filter(name=>/^(Instance|Pet)[A-Za-z]+\.cs$/.test(name)).sort().map(name=>join(root,'windows',name))])
files.push('OpenCoT Agent.exe')
run(csc,[...compile,'/target:winexe','/win32icon:agent.ico','/out:payload\\OpenCoT User Executor.exe',
  'Version.cs',join(root,'windows','UserExecutor.cs')])
files.push('OpenCoT User Executor.exe')
run(join(app,'node.exe'),['src/cli.mjs','--version'],app)
await bundle(app,join(app,'runtime'))
files.push('runtime/agent-release.json','runtime/agent-release.tgz')

// Both frontends launch detached daemons from a content-addressed copy,
// never from an installation directory that can disappear during an upgrade.
const entries = {}
for (const name of [...files].sort()) entries[name] = await hash(join(app,name))
await writeFile(join(app,'agent-runtime.json'), JSON.stringify({
  product:'opencot-agent', format:1, platform:'win32-x64', version, files:entries
})+'\n')
files.push('agent-runtime.json')
if (runtimeOnly) {
  const dest = resolve(process.argv[3])
  // Always publish into an empty directory. Never sweep the working tree,
  // installation, user profiles or their credentials into a package.
  await mkdir(dest)
  for (const name of files) {
    const path = join(dest,name)
    await mkdir(dirname(path),{recursive:true})
    await copyFile(join(app,name),path)
  }
  console.log('OpenCoT Agent runtime',version,files.length,'files')
} else {
// Generate a closed list for both rollback and uninstall. Never recursively
// remove a user-selected folder. Reject directory junctions before touching it.
const dirs = new Set(['.'])
for (const file of files) {
  for (let d=dirname(file);d!=='.';d=dirname(d)) dirs.add(d)
}
const paths = Array.from(dirs).sort((a,b)=>a.length-b.length)
const path = name=>name==='.'?'$R9':'$R9\\'+name.replaceAll('/','\\')
const lines = ['!macro CheckTree']
for (const dir of paths) lines.push('  !insertmacro CheckDir "'+path(dir)+'"')
lines.push('!macroend','!macro CleanTree')
for (const name of files) lines.push('  Delete "'+path(name)+'"')
for (const name of paths.reverse()) lines.push('  RMDir "'+path(name)+'"')
lines.push('!macroend')
await writeFile(join(build,'payload.nsh'),lines.join('\r\n'))
await copyFile(join(root,'windows','Installer.nsi'),join(build,'Installer.nsi'))
const name = 'OpenCoT-Agent-Setup-'+version+'-x64.exe'
run(join(nsis,'makensis.exe'),['/V2','/INPUTCHARSET','UTF8','/DVERSION='+version,'/DOUTPUT='+name,'Installer.nsi'])
await copyFile(join(build,name),join(output,name))
console.log(relative(root,join(output,name)),await hash(join(output,name)))
}
