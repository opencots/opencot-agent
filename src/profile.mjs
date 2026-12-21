import { mkdir, readFile, realpath, stat, writeFile, rename, readdir, unlink } from 'node:fs/promises'
import { homedir } from 'node:os'
import { join, resolve, relative, isAbsolute, sep } from 'node:path'
import { randomUUID, createHash } from 'node:crypto'
import { fileURLToPath } from 'node:url'

export const binary = fileURLToPath(new URL(
  '../runtime/opencot-host-core' + (process.platform === 'win32' ? '.exe' : ''), import.meta.url))
export const version = JSON.parse(await readFile(new URL('../package.json', import.meta.url))).version

export function directory(override) {
  return resolve(override || process.env.OPENCOT_AGENT_HOME || join(homedir(), '.opencot-agent'))
}

export async function save(path, data) {
  const temp = path + '.' + randomUUID() + '.tmp'
  await writeFile(temp, JSON.stringify(data, null, 2) + '\n', { flag: 'wx', mode: 0o600 })
  await rename(temp, path)
}

export async function lockHome(home) {
  // An OS-backed lock is released even if the supervisor is killed. The file
  // contains no runtime data and never opens the kernel's own SQLite database.
  const { DatabaseSync } = await import('node:sqlite')
  const db = new DatabaseSync(join(home, 'instance.lock.sqlite'))
  try {
    db.exec('BEGIN EXCLUSIVE')
    return () => db.close()
  } catch (e) {
    db.close()
    if (e.errcode === 5) throw new Error('Instance busy. Stop it before reconfiguring or starting another service.')
    throw e
  }
}

function validate(config) {
  if (config?.product !== 'opencot-agent') throw new Error('Not an opencot-agent profile.')
  if (typeof config.workspace !== 'string' || !isAbsolute(config.workspace)) throw new Error('Invalid workspace path.')
  if (config.version !== 1 || typeof config.model !== 'string' ||
      !config.model.trim() || /[\x00-\x1f]/.test(config.model) || config.model.length > 256) {
    throw new Error('Invalid profile version or model.')
  }
  const url = new URL(config.baseUrl)
  const loopback = ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname)
  if (url.username || url.password || url.search || url.hash ||
      (url.protocol !== 'https:' && !(loopback && url.protocol === 'http:'))) {
    throw new Error('Use an HTTPS base URL without secrets or query parameters. HTTP is allowed on localhost.')
  }
  if (!['stored', 'env', 'none'].includes(config.auth)) throw new Error('Use --auth env or --auth none.')
  if (config.auth === 'stored' && process.platform !== 'win32') throw new Error('Use --auth env on this platform.')
  const baseUrl = url.href.replace(/\/+$/, '')
  const id = createHash('sha256').update(JSON.stringify([baseUrl, config.model, config.auth])).digest('hex').slice(0, 24)
  return { ...config, baseUrl, providerId: 'agent-' + id }
}

async function checkWorkspace(home, workspace) {
  const root = await realpath(workspace)
  const path = relative(root, await realpath(home))
  if (!isAbsolute(path) && path !== '..' && !path.startsWith('..' + sep)) {
    throw new Error('Workspace must not expose the profile directory. Choose a separate folder.')
  }
  if (!(await stat(root)).isDirectory()) throw new Error('Workspace is not a directory.')
  return root
}

export async function load(home) {
  const raw = await readFile(join(home, 'config.json'), 'utf8').catch(e => {
    if (e.code === 'ENOENT') throw new Error('No profile here. Run opencot-agent init first.')
    throw e
  })
  const config = validate(JSON.parse(raw))
  config.workspace = await checkWorkspace(home, config.workspace)
  return config
}

export async function initialize(home, flags, storeKey) {
  await mkdir(home, { recursive: true, mode: 0o700 })
  const checkHome = async () => {
    const contents = await readdir(home)
    const existing = contents.includes('config.json')
    if (existing && !flags.force) throw new Error('Already initialized. Stop the service and use init --force to replace settings.')
    if (existing || contents.includes('.initializing.json')) {
      const name = existing ? 'config.json' : '.initializing.json'
      const current = JSON.parse(await readFile(join(home, name), 'utf8'))
      if (current.product !== 'opencot-agent') throw new Error('Not an opencot-agent profile.')
    } else if (contents.some(f => !['workspace', 'instance.lock.sqlite', 'instance.lock.sqlite-journal'].includes(f))) {
      throw new Error('Select a dedicated, empty --home directory.')
    }
    return existing
  }
  await checkHome()
  const unlock = await lockHome(home)
  try {
    const existing = await checkHome()
    const url = flags['base-url'] || 'http://127.0.0.1:11434/v1'
    const local = ['localhost', '127.0.0.1', '[::1]'].includes(new URL(url).hostname)
    const auth = flags['key-stdin'] ? 'stored' : (flags.auth || (local ? 'none' : 'env'))
    const config = validate({
      product: 'opencot-agent', version: 1, baseUrl: url, model: flags.model || 'qwen2.5:7b', auth,
      workspace: resolve(flags.workspace || join(home, 'workspace')),
    })
    await mkdir(config.workspace, { recursive: true, mode: 0o700 })
    config.workspace = await checkWorkspace(home, config.workspace)
    const marker = join(home, '.initializing.json')
    if (auth === 'stored') {
      // Kernel bootstrap can create its databases even if the key is rejected.
      if (!existing) await save(marker, { product: config.product })
      await storeKey(config)
    }
    const { providerId, ...saved } = config
    await save(join(home, 'config.json'), saved)
    if (!existing) await unlink(marker).catch(e => { if (e.code !== 'ENOENT') throw e })
    return saved
  } finally {
    unlock()
  }
}
