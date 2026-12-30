// SPDX-License-Identifier: MIT
import {spawnSync} from 'node:child_process'
import {mkdir,readdir,readFile,writeFile} from 'node:fs/promises'
import {dirname,join} from 'node:path'
import {fileURLToPath} from 'node:url'

const source=fileURLToPath(new URL('../remote/',import.meta.url))
const target=fileURLToPath(new URL('../runtime/opencot-remote'+(process.platform==='win32'?'.exe':''),import.meta.url))
const platform=process.platform==='win32'?'windows':process.platform
const arch=process.arch==='x64'?'amd64':process.arch
function go(args){
  const result=spawnSync('go',args,{cwd:source,encoding:'utf8',windowsHide:true,env:{...process.env,CGO_ENABLED:'0',GOOS:platform,GOARCH:arch}})
  if(result.error)throw result.error
  if(result.status!==0)throw Error(result.stderr||'Go build failed.')
  return result.stdout
}

await mkdir(dirname(target),{recursive:true})
go(['build','-trimpath','-mod=readonly','-o',target,'.'])
const format='{{with .Module}}{{if not .Main}}{{.Path}}{{"\\t"}}{{.Dir}}{{end}}{{end}}'
const modules=[...new Set(go(['list','-mod=readonly','-deps','-f',format,'.']).split(/\r?\n/).filter(Boolean))].sort()
const notices=[]
for(const module of modules){
  const [name,dir]=module.split('\t')
  const licenses=(await readdir(dir)).filter(x=>/^(?:LICENSE|COPYING|NOTICE)(?:[.-].*)?$/i.test(x)).sort()
  if(!licenses.length)throw Error('No license file for '+name)
  for(const file of licenses)notices.push(name+' / '+file+'\n\n'+await readFile(join(dir,file),'utf8'))
}
await writeFile(join(dirname(target),'opencot-remote-LICENSES.txt'),notices.join('\n\n'))
console.log('Built '+target)
