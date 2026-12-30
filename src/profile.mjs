import {firstFolder} from './folders.mjs'
import { availableHome, bootstrapEntry, claimBot, workspaceBoundary } from './instances.mjs'
import { mkdir, readFile, realpath, stat, lstat, writeFile, rename, readdir, unlink } from 'node:fs/promises'
import { homedir } from 'node:os'
import { join, resolve, relative, isAbsolute, sep } from 'node:path'
import { randomUUID, createHash, randomBytes } from 'node:crypto'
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

export async function lockHome(home, recover = false, archive = false) {
  // An OS-backed lock is released even if the supervisor is killed. The file
  // contains no runtime data and never opens the kernel's own SQLite database.
  const { DatabaseSync } = await import('node:sqlite')
  const lock = join(home, 'instance.lock.sqlite')
  // A second profile must not acquire its own lock while sharing the first
  // profile's writable SQLite files. Verify before any kernel can be spawned.
  const regular = async path => {
    const data = await lstat(path).catch(e => { if(e.code!=='ENOENT')throw e })
    if (data && (!data.isFile() || data.nlink !== 1)) throw Error('Refusing a linked Agent database or instance lock.')
  }
  await Promise.all(['','-wal','-journal','-shm'].map(suffix=>regular(lock+suffix)))
  const db = new DatabaseSync(lock)
  try {
    db.exec('BEGIN EXCLUSIVE')
    await Promise.all(['runtime','tasks','memory','chat-models','channels','knowledge','telegram']
      .flatMap(name=>['','-wal','-journal','-shm'].map(suffix=>regular(join(home,name+'.sqlite'+suffix)))))
    if(!archive) availableHome(home)
    if (!recover) await stat(join(home, 'restore.pending')).then(() => {
      throw new Error('Interrupted restore. Run opencot-agent backup recover before starting.')
    }, e => { if (e.code !== 'ENOENT') throw e })
    return () => db.close()
  } catch (e) {
    db.close()
    if (e.errcode === 5) throw Object.assign(new Error('Instance busy. Stop it before reconfiguring or starting another service.'), {code:'INSTANCE_BUSY'})
    throw e
  }
}

export const platformURL='https://dev.opencot.ai/v1'
export const sourceKind = src=>src.auth==='account'?(src.desktop?'desktop':'account'):src.baseUrl===platformURL?'token':'byok'

export function checkKey(src,key) {
  if (typeof key!=='string'||!key.trim()||/[\r\n\0]/.test(key)||key.length>16384) throw new Error('Set OPENCOT_AGENT_API_KEY or enter one API key.')
  if (src.auth==='account' || (sourceKind(src)==='token'?!/^oct_[!-~]+$/.test(key):key.trim().startsWith('oct_'))) {
    throw new Error('OpenCoT 独立 Token 仅可用于 https://dev.opencot.ai/v1，该地址不接受第三方密钥。')
  }
}

export function validateSource(config) {
  if (!config || typeof config.model!=='string' || !config.model.trim() || /[\x00-\x1f]/.test(config.model) ||
      config.model.length>256 || config.model.startsWith('opencot-account-')) throw new Error('Invalid model.')
  const url=new URL(config.baseUrl)
  const loopback=['localhost','127.0.0.1','[::1]'].includes(url.hostname)
  if (url.username || url.password || url.search || url.hash ||
      (url.protocol!=='https:' && !(loopback && url.protocol==='http:'))) {
    throw new Error('Use an HTTPS base URL without secrets or query parameters. HTTP is allowed on localhost.')
  }
  if (!['stored','env','none','account'].includes(config.auth)) throw new Error('Invalid authentication mode.')
  if (['account','stored'].includes(config.auth) && process.platform!=='win32') throw new Error('Use --auth env on this platform.')
  const baseUrl=url.href.replace(/\/+$/,'')
  const source={name:config.name??'default',baseUrl,model:config.model,auth:config.auth}
  if (typeof source.name!=='string'||!/^[A-Za-z0-9_-]{1,40}$/.test(source.name)||source.name==='off') throw new Error('模型配置名称需为 1 至 40 个英文字母、数字、短横线或下划线。')
  const parts=[baseUrl,source.model,source.auth]
  if (config.desktop!==undefined && (config.desktop!==true || source.auth!=='account')) throw new Error('桌面 DEV 登录仅限明确绑定的账号模型。')
  if (url.hostname.replace(/\.$/,'')==='dev.opencot.ai' || source.auth==='account') {
    if (baseUrl!==platformURL || source.auth==='none'||!/^[a-zA-Z0-9_.:/-]{1,128}$/.test(source.model)) throw new Error('Invalid OpenCoT endpoint, authentication or model.')
    if (source.auth==='account') {
      if (typeof config.accountId!=='string'||!/^[A-Za-z0-9_-]{1,128}$/.test(config.accountId)) throw new Error('Sign in to OpenCoT ID first.')
      source.accountId=config.accountId
      parts.push(config.accountId)
      if (config.desktop) {
        source.desktop=true
        parts.push('desktop-dev')
      }
    }
  }
  if (config.slot!==undefined) {
    if (!/^[a-f0-9]{32}$/.test(config.slot)||source.auth!=='stored') throw new Error('Invalid credential slot.')
    source.slot=config.slot
    parts.push(config.slot)
  }
  const hash=createHash('sha256').update(JSON.stringify(parts)).digest('hex').slice(0,24)
  return {...source,providerId:'agent-'+hash}
}

export function allSources(config) {
  const entries=[config,...(config.catalog||[])].map(validateSource)
  if (entries.length>24 || entries.length!==new Set(entries.map(s=>s.name)).size) throw new Error('Duplicate or too many model profiles.')
  return entries
}

export function fallbackSource(config) {
  if (!config.fallback) return
  if (config.desktop) throw new Error('桌面 DEV 账号模型不能自动转发到备用模型。')
  const backup=allSources(config).slice(1).find(s=>s.name===config.fallback)
  if (!backup || sourceKind(config)==='byok' || sourceKind(backup)!=='byok' || backup.auth==='env') {
    throw new Error('备用模型需使用已保存的 BYOK 密钥或本地免密模型，主模型需使用平台账号或独立 Token。')
  }
  return backup
}

export const routeId=config=>config.fallback?config.providerId+'+'+fallbackSource(config).providerId:config.providerId

export function validate(config) {
  const tg=config?.telegram
  if (tg && (!/^[a-f0-9]{32}$/.test(tg.id) || ![tg.botId,tg.ownerId,tg.since,tg.ttl].every(
    n=>Number.isSafeInteger(n)&&n>0) || tg.ttl<5 || tg.ttl>300)) throw new Error('Invalid Telegram binding.')
  if (config?.product!=='opencot-agent') throw new Error('Not an opencot-agent profile.')
  if (typeof config.workspace!=='string'||!isAbsolute(config.workspace)) throw new Error('Invalid workspace path.')
  if (config.version!==1) throw new Error('Invalid profile version or model.')
  const [active,...catalog]=allSources(config)
  const result={...config,...active,catalog}
  fallbackSource(result)
  return result
}

async function checkWorkspace(home, workspace) {
  const root = await realpath(workspace)
  const canonical = await realpath(home)
  workspaceBoundary(canonical,root)
  const path = relative(root, canonical)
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

export async function configureTelegram(home, action, flags) {
  await load(home)
  const unlock = await lockHome(home)
  try {
    const config = await load(home)
    delete config.providerId
    if (action === 'bind') {
      if (config.telegram) throw new Error('Already bound. Stop and unbind before changing owner.')
      const owner = flags.owner
      const bot = flags.bot || process.env.OPENCOT_AGENT_TELEGRAM_TOKEN?.split(':')[0]
      const ttl = flags['approval-ttl'] || '300'
      if (![owner, bot, ttl].every(s => /^[1-9][0-9]*$/.test(s) && Number.isSafeInteger(Number(s))) ||
        Number(ttl) < 5 || Number(ttl) > 300) {
        throw new Error('Provide numeric --owner and --bot IDs and an approval TTL of 5–300 seconds.')
      }
      config.telegram = { ownerId: Number(owner), botId: Number(bot), ttl: Number(ttl),
        id: randomBytes(16).toString('hex'), since: Math.floor(Date.now() / 1000) }
    } else if (action === 'unbind') {
      delete config.telegram
    } else throw new Error('Expected bind or unbind.')
    const persist=()=>save(join(home,'config.json'),config)
    if(config.telegram)await claimBot(home,config.telegram.botId,persist)
    else await persist()
    return { state: config.telegram ? 'bound' : 'unbound', owner: config.telegram?.ownerId,
      bot: config.telegram?.botId, approvalTtl: config.telegram?.ttl }
  } finally { unlock() }
}

export function revision(config) {
  return createHash('sha256').update(JSON.stringify([routeId(config), config.workspace, config.telegram])).digest('hex')
}

export async function initialize(home, flags, storeKey, expected) {
  await mkdir(home, { recursive: true, mode: 0o700 })
  const checkHome = async () => {
    const contents = await readdir(home)
    const existing = contents.includes('config.json')
    if (existing && !flags.force) throw new Error('Already initialized. Stop the service and use init --force to replace settings.')
    if (existing || contents.includes('.initializing.json')) {
      const name = existing ? 'config.json' : '.initializing.json'
      const current = JSON.parse(await readFile(join(home, name), 'utf8'))
      if (current.product !== 'opencot-agent') throw new Error('Not an opencot-agent profile.')
    } else if (contents.some(f => !bootstrapEntry(home,f))) {
      throw new Error('Select a dedicated, empty --home directory.')
    }
    return existing
  }
  await checkHome()
  const unlock = await lockHome(home)
  try {
    const existing = await checkHome()
    if (expected !== undefined && expected !== (existing ? revision(await load(home)) : null)) {
      throw new Error('Configuration changed. Refresh before saving.')
    }
    if (existing && JSON.parse(await readFile(join(home, 'config.json'), 'utf8')).telegram) {
      throw new Error('Unbind Telegram before replacing the workspace or provider.')
    }
    const previous=existing?await load(home):null
    const url = flags['base-url'] || 'http://127.0.0.1:11434/v1'
    const local = ['localhost', '127.0.0.1', '[::1]'].includes(new URL(url).hostname)
    const auth = flags['key-stdin'] ? 'stored' : (flags.auth || (local ? 'none' : 'env'))
    const config = validate({
      product: 'opencot-agent', version: 1, baseUrl: url, model: flags.model || 'qwen2.5:7b', auth,
      ...(flags.source??{name:previous?.name}),catalog:previous?.catalog||[],
      workspace: resolve(flags.workspace || previous?.workspace || firstFolder(home)),
    })
    workspaceBoundary(home,config.workspace)
    await mkdir(config.workspace, { recursive: true, mode: 0o700 })
    config.workspace = await checkWorkspace(home, config.workspace)
    const marker = join(home, '.initializing.json')
    if (config.auth === 'stored') {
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
