// SPDX-License-Identifier: MIT
// Explicit, source-only integration. No npm lifecycle hook, no binary patching.
import { readFile, writeFile } from 'node:fs/promises'
import { resolve, join } from 'node:path'
import { pathToFileURL } from 'node:url'

export async function integrate(root, check=false) {
  const base=join(resolve(root),'apps','desktop')
  if (JSON.parse(await readFile(join(base,'package.json'),'utf8')).name!=='@opencot/desktop') {
    throw Error('Expected the OpenCoT source root.')
  }
  const writes=new Map()
  for (const name of ['agent-profile.ts','agent-connection.ts']) {
    const source=await readFile(new URL(name,import.meta.url),'utf8')
    const target=join(base,'src','main',name)
    const current=await readFile(target,'utf8').catch(e=>{if(e.code!=='ENOENT')throw e})
    if (current==null) writes.set(target,source)
    else if (current.replaceAll('\r\n','\n')!==source.replaceAll('\r\n','\n')) throw Error('Existing adapter differs: '+name)
  }
  async function inject(path,pattern,snippet) {
    const target=join(base,'src',path)
    const current=writes.get(target)??await readFile(target,'utf8')
    const insertion=snippet.replaceAll('\n',current.includes('\r\n')?'\r\n':'\n')
    if (current.includes(insertion)) return
    const matches=[...current.matchAll(pattern)]
    if (matches.length!==1) throw Error('Incompatible integration point: '+path)
    const offset=matches[0].index+matches[0][0].length
    writes.set(target,current.slice(0,offset)+insertion+current.slice(offset))
  }
  await inject('main/index.ts',/^import \{ app, .* from 'electron';/gm,
    "\nimport { openAgentMode } from './agent-connection.js';")
  await inject('main/index.ts',/app\.whenReady\(\)\.then\(async \(\) => \{\s*let stage = 'protocol';\s*try \{/g,
    '\n    if (await openAgentMode(getHostWindow)) return;')
  await inject('preload/index.ts',/contextBridge\.exposeInMainWorld\('opencot', api\);/g,
    "\ncontextBridge.exposeInMainWorld('opencotMode', { open: () => ipcRenderer.send('opencot/agent/choose') });")
  await inject('renderer/src/components/settings/AppearanceSettings.tsx',/<section className="oct-appearance [^"]+">/g,`
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h3 className="text-sm font-medium">运行模式 · 独立模式</h3>
          <p className="mt-1 text-xs text-muted-foreground">连接本机或远程的 OpenCoT Agent，关闭桌面后服务继续运行。</p>
        </div>
        <button type="button" className="rounded-md border px-3 py-2 text-sm hover:bg-accent"
          onClick={() => (window as Window & { opencotMode?: { open(): void } }).opencotMode?.open()}>
          切换模式 · Ctrl+Alt+M
        </button>
      </div>`)
  // Validate every anchor and existing module before the first write.
  if (!check) for (const [file,body] of writes) await writeFile(file,body)
  return [...writes.keys()]
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href===import.meta.url) {
  const [, ,root,flag,...extra]=process.argv
  if (!root || root.startsWith('-') || (flag && flag!=='--check') || extra.length) throw Error('Usage: node desktop/install.mjs OPENCOT_SOURCE [--check]')
  const files=await integrate(root,!!flag)
  console.log((flag?'Planned changes: ':'Updated files: ')+files.length)
  for(const file of files) console.log(file)
}
