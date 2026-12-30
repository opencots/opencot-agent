import { spawnSync } from 'node:child_process'
import { chmod, copyFile, mkdir, writeFile } from 'node:fs/promises'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { binary } from '../src/profile.mjs'

const root = fileURLToPath(new URL('../', import.meta.url))
const target = resolve(process.env.CARGO_TARGET_DIR || join(root, 'target'))
const args = ['build', '--manifest-path', 'kernel/native/Cargo.toml', '--locked',
  '--release', '--bin', 'opencot-host-core', '--target-dir', target]
const result = spawnSync('cargo', args, { cwd: root, stdio: 'inherit', windowsHide: true })
if (result.error) throw result.error
if (result.status !== 0) process.exit(result.status ?? 1)
const name = process.platform === 'win32' ? 'opencot-host-core.exe' : 'opencot-host-core'
await mkdir(dirname(binary), { recursive: true })
await copyFile(join(target, 'release', name), binary)
await chmod(binary, 0o755)
await import('./build-remote.mjs')
if (process.platform === 'darwin' && process.arch === 'arm64') await import('./build-desktop-mac.mjs')
if (process.platform === 'win32') {
  await import('./build-service.mjs')
  await import('./build-desktop.mjs')
}
await writeFile(join(dirname(binary), 'platform.json'),
  JSON.stringify({ platform: process.platform, arch: process.arch }) + '\n')
console.log('Built ' + binary)
