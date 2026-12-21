// SPDX-License-Identifier: MIT
import { spawnSync } from 'node:child_process'
import { mkdir } from 'node:fs/promises'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

if (process.platform !== 'win32' || process.arch !== 'x64') throw new Error('Use Windows x64 for the service host.')
const root = fileURLToPath(new URL('../', import.meta.url))
const csc = join(process.env.SystemRoot, 'Microsoft.NET', 'Framework64', 'v4.0.30319', 'csc.exe')
await mkdir(join(root, 'runtime'), { recursive: true })
const result = spawnSync(csc, ['/nologo', '/target:exe', '/platform:x64', '/optimize+', '/warnaserror+',
  '/reference:System.ServiceProcess.dll', '/reference:System.Security.dll', '/reference:System.Web.Extensions.dll',
  '/utf8output', '/out:' + join('runtime', 'opencot-service.exe'), join('windows', 'Manager.cs'), join('windows', 'Host.cs')],
{ cwd: root, stdio: 'inherit', windowsHide: true })
if (result.error) throw result.error
if (result.status !== 0) throw new Error('Windows service host compilation failed.')
