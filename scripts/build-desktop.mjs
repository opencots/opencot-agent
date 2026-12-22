// SPDX-License-Identifier: MIT
import { spawnSync } from 'node:child_process'
import { mkdir } from 'node:fs/promises'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

if (process.platform !== 'win32' || process.arch !== 'x64') throw new Error('Use Windows x64 to build the interactive controller.')
const root = fileURLToPath(new URL('../', import.meta.url))
const framework = join(process.env.SystemRoot, 'Microsoft.NET', 'Framework64', 'v4.0.30319')
await mkdir(join(root,'runtime'), { recursive:true })
const compiler=spawnSync(join(framework,'csc.exe'), [
  '/nologo','/target:exe','/platform:x64','/optimize+','/warnaserror+','/codepage:65001','/utf8output',
  '/reference:System.Drawing.dll','/reference:System.Windows.Forms.dll','/reference:System.Web.Extensions.dll',
  ...['WindowsBase','UIAutomationClient','UIAutomationTypes'].map(name=>'/reference:'+join(framework,'WPF',name+'.dll')),
  '/out:'+join('runtime','opencot-desktop.exe'),join('windows','NativeDesktop.cs')
], {cwd:root,stdio:'inherit',windowsHide:true})
if (compiler.error) throw compiler.error
if (compiler.status!==0) throw new Error('Windows desktop helper compilation failed.')
