// SPDX-License-Identifier: MIT
import { delimiter, dirname, isAbsolute, join, parse, relative, resolve, sep } from 'node:path'
import { homedir } from 'node:os'
import { existsSync, readFileSync, realpathSync } from 'node:fs'

export type Profile = { mode:'standalone' } | { mode:'local', home:string } | { mode:'remote', origin:string }

export function parseProfile(input:unknown, userData:string):Profile {
  if (!input || typeof input !== 'object') throw Error('无效的连接配置')
  const {mode, home, origin}=input as Record<string,unknown>
  if (mode==='standalone') return {mode}
  if (mode==='local') {
    const path=typeof home==='string' && home.trim() || process.env.OPENCOT_AGENT_HOME || join(homedir(),'.opencot-agent')
    if (!isAbsolute(path) || /[\x00-\x1f]/.test(path) || (process.platform==='win32' && !/^[a-z]:[\\/]/i.test(path))) {
      throw Error('请输入本机数据目录的绝对路径')
    }
    const dir=resolve(path)
    const canonical=(p:string)=>existsSync(p)?realpathSync(p):p
    const rel=relative(canonical(userData),canonical(dir))
    if (dir===parse(dir).root || (!isAbsolute(rel) && rel!=='..' && !rel.startsWith('..'+sep))) {
      throw Error('智能体需要独立的数据目录，请勿使用桌面数据目录')
    }
    return {mode,home:dir}
  }
  if (mode==='remote' && typeof origin==='string' && /^https:\/\/[^\/\\@?#\s]+\/?$/i.test(origin.trim())) {
    const url=URL.parse(origin.trim())
    if (url && url.protocol==='https:' && !url.username && !url.password && url.pathname==='/') {
      return {mode,origin:url.origin}
    }
  }
  throw Error('请输入 HTTPS 根地址，不能包含凭据、路径或参数')
}

// Only a local administrator's environment or their installed npm package
// can select an executable. Preferences and network input never supply it.
export function localCommand(home:string) {
  const paths=(process.env.PATH||'').split(delimiter).filter(isAbsolute)
  const node=paths.map(p=>join(p,process.platform==='win32'?'node.exe':'node')).find(p=>existsSync(p))
  if (!node) throw Error('请安装 Node.js 22.16 或更新版本并重启桌面')
  const candidates=process.env.OPENCOT_AGENT_CLI?[process.env.OPENCOT_AGENT_CLI]:[
    ...paths.map(p=>join(p,'node_modules','opencot-agent','src','cli.mjs')),
    ...(process.env.APPDATA?[join(process.env.APPDATA,'npm','node_modules','opencot-agent','src','cli.mjs')]:[]),
    ...paths.map(p=>join(p,'opencot-agent')),
  ]
  for (const path of candidates) {
    if (!isAbsolute(path) || !existsSync(path)) continue
    try {
      const cli=realpathSync(path)
      const root=dirname(dirname(cli))
      const pkg=JSON.parse(readFileSync(join(root,'package.json'),'utf8'))
      if (pkg.name==='opencot-agent' && cli===join(root,'src','cli.mjs') && !/^0\.[0-7]\./.test(pkg.version)) {
        return {node, args:[cli,'web','--desktop','--json','--home',home]}
      }
    } catch { /* Try the next npm prefix. */ }
  }
  throw Error('未找到 opencot-agent 0.8.0 或更新版本。请检查安装位置，或设置 OPENCOT_AGENT_CLI 指向 src/cli.mjs。')
}

export function localAddress(line:string):string {
  const url=JSON.parse(line).url
  if (typeof url!=='string' || !/^http:\/\/127\.0\.0\.1:\d{1,5}\/#[a-f0-9]{64}$/.test(url) || !URL.canParse(url)) {
    throw Error('本机控制台返回了无效地址')
  }
  return url
}
