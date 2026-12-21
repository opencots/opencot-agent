// SPDX-License-Identifier: MIT
import { createHash } from 'node:crypto'
import { gzipSync } from 'node:zlib'
import { dirname, join } from 'node:path'
import { readFile, readdir } from 'node:fs/promises'
import { fileURLToPath } from 'node:url'
import { releaseInfo, fetchRelease } from '../src/release.mjs'
const digest = data => createHash('sha256').update(data).digest('hex')

export const candidate = '88.1.2'

export function metadata(bytes) {
  const repository = 'https://github.com/opencots/opencot-agent/releases/'
  const url = repository + 'download/v' + candidate + '/'
  const name = 'opencot-agent-' + candidate + '-win32-x64.tgz'
  const sums = Buffer.from(digest(bytes) + '  ' + name + '\n')
  const asset = (name, data) => ({ name, state: 'uploaded', digest: 'sha256:' + digest(data),
    browser_download_url: url + name, size: data.length })
  return { sums, data: { tag_name: 'v' + candidate, draft: false, prerelease: false, html_url: repository + 'tag/v' + candidate,
    assets: [asset(name, bytes), asset('SHA256SUMS', sums)] } }
}

export function archive(files) {
  const blocks = []
  for (const [path, data] of Object.entries(files)) {
    const h = Buffer.alloc(512)
    h.write('package/' + path)
    h.write(data.length.toString(8).padStart(11, '0'), 124)
    h.fill(32, 148, 156)
    h[156] = 48
    h.write(h.reduce((sum, x) => sum + x, 0).toString(8).padStart(6, '0') + '\0 ', 148)
    blocks.push(h, data, Buffer.alloc((512 - data.length % 512) % 512))
  }
  return gzipSync(Buffer.concat([...blocks, Buffer.alloc(1024)]), { level: 1 })
}

export async function fixture(broken) {
  const app = dirname(dirname(process.env.TEST_AGENT_CLI ?? fileURLToPath(new URL('../src/cli.mjs', import.meta.url))))
  const files = {
    'package.json': Buffer.from(JSON.stringify({ name: 'opencot-agent', opencotRuntime: 1, version: candidate })),
    'runtime/platform.json': Buffer.from(JSON.stringify({ platform: 'win32', arch: 'x64' })),
    'runtime/opencot-host-core.exe': broken ? Buffer.from('invalid') : await readFile(join(app, 'runtime', 'opencot-host-core.exe')),
  }
  for (const f of await readdir(join(app, 'src'), { recursive: true, withFileTypes: true })) {
    if (!f.isFile()) continue
    const path = join(f.parentPath, f.name)
    files[path.slice(app.length + 1).replaceAll('\\', '/')] = await readFile(path)
  }
  if (broken) files['src/service.mjs'] = Buffer.from(
    "import { writeFile } from 'node:fs/promises'; import { join } from 'node:path';" +
    "export async function serve(home) { await writeFile(join(home, 'config.json'), '{}'); throw new Error('failed startup') }")
  const bytes = archive(files)
  const { data, sums } = metadata(bytes)
  return { latest: async () => releaseInfo(data), fetchRelease: info =>
    fetchRelease(info, undefined, url => url.endsWith('SHA256SUMS') ? sums : bytes) }
}
