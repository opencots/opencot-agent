// SPDX-License-Identifier: MIT
import { createHash } from 'node:crypto'
import { gunzipSync } from 'node:zlib'
import { setTimeout as wait } from 'node:timers/promises'
import { join } from 'node:path'
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'

const repo = 'opencots/opencot-agent'
const api = 'https://api.github.com/repos/' + repo + '/releases/latest'
const hosts = new Set(['github.com', 'release-assets.githubusercontent.com', 'objects.githubusercontent.com'])
const limit = 96 * 1024 * 1024
const hash = bytes => createHash('sha256').update(bytes).digest('hex')
const stable = /^(0|[1-9]\d{0,7})\.(0|[1-9]\d{0,7})\.(0|[1-9]\d{0,7})$/

export function compare(a, b) {
  if (!stable.test(a) || !stable.test(b)) throw new Error('Expected a stable release version.')
  const next = a.split('.'), old = b.split('.')
  for (let i = 0; i < 3; i++) if (next[i] !== old[i]) return Number(next[i]) - Number(old[i])
  return 0
}

function asset(release, name) {
  const expected = 'https://github.com/' + repo + '/releases/download/' + release.tag_name + '/' + name
  const matches = release.assets.filter(x => x.name === name)
  const item = matches[0]
  if (matches.length !== 1 || item.state !== 'uploaded' || item.browser_download_url !== expected ||
      !Number.isSafeInteger(item.size) || item.size <= 0 || item.size > limit ||
      !/^sha256:[a-f0-9]{64}$/.test(item.digest)) throw new Error('Missing or invalid release asset.')
  return { url: expected, name, size: item.size, digest: item.digest.slice(7) }
}

export function releaseInfo(data, signed = false) {
  const tag = data.tag_name
  if (!/^v/.test(tag) || !stable.test(tag.slice(1)) || data.draft !== false || data.prerelease !== false ||
      data.html_url !== 'https://github.com/' + repo + '/releases/tag/' + tag || !Array.isArray(data.assets)) {
    throw new Error('Expected an official stable GitHub release.')
  }
  const version = tag.slice(1)
  // Packaged launchers trust the same signed artifacts as the installers.
  // A legacy tarball + SHA256SUMS alone cannot satisfy this mode.
  if (signed) return { version, bundle: asset(data, 'agent-release.tgz'),
    manifest: asset(data, 'agent-release.json') }
  return { version, bundle: asset(data, 'opencot-agent-' + version + '-win32-x64.tgz'),
    checksums: asset(data, 'SHA256SUMS') }
}

async function download(url, max, signal) {
  for (let n = 0; ; n++) {
    try { return await transfer(url, max, signal) }
    catch (e) {
      if (n === 1 || signal?.aborted || !(e instanceof TypeError)) throw e
      await wait(1200, undefined, { signal })
    }
  }
}

async function transfer(url, max, signal) {
  const timeout = AbortSignal.any([AbortSignal.timeout(max > 1024 * 1024 ? 120000 : 20000), ...(signal ? [signal] : [])])
  for (let n = 0; n < 5; n++) {
    const parsed = new URL(url)
    if (url !== api && (parsed.protocol !== 'https:' || parsed.username || parsed.password ||
        parsed.port || !hosts.has(parsed.hostname))) throw new Error('Unexpected release redirect.')
    const r = await fetch(url, { redirect: 'manual', signal: timeout, headers: { 'User-Agent': 'opencot-agent-updater' } })
    if (url !== api && [301, 302, 303, 307, 308].includes(r.status)) {
      await r.body?.cancel()
      url = new URL(r.headers.get('location'), url).href
      continue
    }
    if (!r.ok || !r.body || Number(r.headers.get('content-length')) > max) {
      await r.body?.cancel()
      throw new Error('GitHub release request failed (' + r.status + ').')
    }
    const chunks = []
    let size = 0
    for await (const part of r.body) {
      size += part.length
      if (size > max) throw new Error('Oversized release response.')
      chunks.push(part)
    }
    return Buffer.concat(chunks)
  }
  throw new Error('Too many redirects.')
}

export async function latest(signal, signed = false) {
  return releaseInfo(JSON.parse(await download(api, 1024 * 1024, signal)), signed)
}

export async function fetchManifest({manifest}, signal, get = download) {
  if (!manifest || manifest.size > 2048) throw new Error('Missing signed release manifest.')
  const bytes = await get(manifest.url, manifest.size, signal)
  if (bytes.length !== manifest.size || hash(bytes) !== manifest.digest) throw new Error('Invalid release manifest.')
  return JSON.parse(bytes)
}

// Called only after verifying the manifest signature against the embedded
// publisher key and binding its digest and version to the release assets.
export async function fetchSignedRelease({bundle}, signal, get = download) {
  const data = await get(bundle.url, bundle.size, signal)
  if (data.length !== bundle.size || hash(data) !== bundle.digest) throw new Error('Package checksum mismatch.')
  return data
}

export async function fetchRelease(release, signal, get = download) {
  const { bundle, checksums } = release
  const sums = await get(checksums.url, 32768, signal)
  if (sums.length !== checksums.size || hash(sums) !== checksums.digest ||
      !sums.toString().split(/\r?\n/).includes(bundle.digest + '  ' + bundle.name)) {
    throw new Error('Invalid release checksums.')
  }
  return fetchSignedRelease(release, signal, get)
}

export function artifactPath(root, ref) {
  if (!stable.test(ref.version) || !/^[a-f0-9]{64}$/.test(ref.digest)) throw new Error('Invalid installed runtime reference.')
  return join(root, ref.version + '-' + ref.digest + '.tgz')
}

// Extract only the flat runtime layout. Ignore vendored source files. No
// links, lifecycle scripts, paths from extended headers or npm execution.
export function unpack(bytes, ref) {
  if (bytes.length > limit || hash(bytes) !== ref.digest) throw new Error('Runtime checksum mismatch.')
  const tar = gunzipSync(bytes, { maxOutputLength: 256 * 1024 * 1024 })
  const entries = new Map()
  let offset = 0
  while (offset + 512 <= tar.length && tar[offset]) {
    const h = tar.subarray(offset, offset + 512)
    const name = h.toString('utf8', 0, 100).split('\0')[0]
    const size = h.toString('ascii', 124, 136).replace(/\0.*$/, '').trim()
    const checksum = parseInt(h.toString('ascii', 148, 156), 8)
    if (!/^[0-7]+$/.test(size) || ![0, 48].includes(h[156]) ||
        checksum !== h.reduce((sum, byte, i) => sum + (i >= 148 && i < 156 ? 32 : byte), 0)) {
      throw new Error('Unsupported package entry.')
    }
    const length = parseInt(size, 8)
    offset += 512
    if (offset + length > tar.length) throw new Error('Truncated release.')
    if (!h[345] && /^package\/(package\.json|windows\/Computer\.ps1|src\/[a-z][a-z0-9-]*\.mjs|runtime\/(platform\.json|opencot-host-core\.exe|opencot-desktop\.exe|opencot-remote\.exe|opencot-remote-LICENSES\.txt))$/.test(name)) {
      const key = name.slice(8)
      if (entries.has(key)) throw new Error('Duplicate runtime file.')
      entries.set(key, tar.subarray(offset, offset + length))
    }
    offset += Math.ceil(length / 512) * 512
  }
  const pkg = JSON.parse(entries.get('package.json') ?? 'null')
  const platform = JSON.parse(entries.get('runtime/platform.json') ?? 'null')
  if (pkg?.name !== 'opencot-agent' || pkg.version !== ref.version || pkg.opencotRuntime !== 1 ||
      platform?.platform !== 'win32' || platform.arch !== 'x64' || !entries.has('src/service.mjs') ||
      !entries.has('runtime/opencot-host-core.exe') || offset + 1024 > tar.length) {
    throw new Error('Incompatible runtime. Check whether a newer launcher is required.')
  }
  return entries
}

export async function extract(root, ref) {
  const entries = unpack(await readFile(artifactPath(root, ref)), ref)
  const dir = await mkdtemp(join(root, 'run-'))
  try {
    await mkdir(join(dir, 'src'))
    if(entries.has('windows/Computer.ps1'))await mkdir(join(dir,'windows'))
    await mkdir(join(dir, 'runtime'))
    for (const [name, bytes] of entries) await writeFile(join(dir, name), bytes, { flag: 'wx', mode: 0o700 })
    return dir
  } catch (e) { await rm(dir, { recursive: true, force: true }); throw e }
}
