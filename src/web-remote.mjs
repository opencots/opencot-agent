// SPDX-License-Identifier: MIT
import { createHash, randomBytes, X509Certificate } from 'node:crypto'
import { isIP } from 'node:net'
import { readFile, realpath } from 'node:fs/promises'
import { isAbsolute, relative, sep } from 'node:path'
import { revision } from './profile.mjs'

export async function remoteOptions(flags, config) {
  const { listen, hostname, cert, key } = flags
  if (!flags.remote) {
    if (listen || hostname || cert || key) throw new Error('Network settings require --remote.')
    return null
  }
  if (!config) throw new Error('Initialize this profile locally before enabling remote access.')
  if (!isIP(listen) || listen.includes('%') || !cert || !key) {
    throw new Error('Use --remote --listen IP --cert CHAIN.pem --key KEY.pem with a specific IP address.')
  }
  const host = (hostname ?? listen).toLowerCase()
  if (!isIP(host) && (host.length>253 || host.split('.').some(x=>!/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(x)))) {
    throw new Error('Use a DNS name or IP address without a port for --hostname.')
  }
  const authority = value => new URL('https://'+(isIP(value)===6 ? '['+value+']' : value)).hostname
  if (['0.0.0.0','[::]','[::ffff:0:0]'].includes(authority(listen)) || (!isIP(host) && authority(host)!==host)) {
    throw new Error('Specify a single interface IP and a canonical host name.')
  }
  const keyPath = await realpath(key)
  const rel = relative(config.workspace,keyPath)
  if (!isAbsolute(rel) && rel !== '..' && !rel.startsWith('..'+sep)) {
    throw new Error('Keep the TLS private key outside the model workspace.')
  }
  const chain = await readFile(cert)
  const leaf = new X509Certificate(chain)
  const matches = isIP(host) ? leaf.checkIP(host) : leaf.checkHost(host,{subject:'never'})
  if (!matches || Date.parse(leaf.validFrom)>Date.now() || Date.parse(leaf.validTo)<=Date.now()) {
    throw new Error('Certificate is expired, not yet valid or does not cover the console hostname.')
  }
  return { host:authority(host), scope:revision(config),
    tls:{ cert:chain, key:await readFile(keyPath), minVersion:'TLSv1.2', handshakeTimeout:10000 } }
}

const hash = value => createHash('sha256').update(value).digest('hex')
const timeout = 8*3600000

// The browser only receives an opaque, host-only HTTP cookie. Sessions are
// process-local. Check the persisted grant on every request, including reads.
export class RemoteSessions {
  constructor(store, port) {
    this.store = store
    this.cookie = '__Host-oca-'+port
    this.sessions = new Map()
    this.attempts = new Map()
  }

  rate(peer) {
    const now=Date.now()
    for (const [key,entry] of this.attempts) if (entry.until<=now) this.attempts.delete(key)
    const entry=this.attempts.get(peer)
    if (entry) return ++entry.count<=6
    if (this.attempts.size>=2048) return false
    this.attempts.set(peer,{ count:1,until:now+60000 })
    return true
  }

  login(credential, peer, res) {
    const principal = this.store.authenticate(credential)
    if (!principal) return null
    this.attempts.delete(peer)
    const value=randomBytes(32).toString('hex')
    const now=Date.now()
    for (const [id,session] of this.sessions) if (session.expires<=now) this.sessions.delete(id)
    const previous=[...this.sessions].filter(([,s])=>s.actor===principal.actor)
    if (previous.length>=8) this.sessions.delete(previous[0][0])
    if (this.sessions.size>=512) this.sessions.delete(this.sessions.keys().next().value)
    principal.expires=Math.min(now+timeout,principal.expires)
    this.sessions.set(hash(value),principal)
    this.setCookie(res,value,Math.floor((principal.expires-now)/1000))
    return principal
  }

  setCookie(res,value,seconds) {
    res.setHeader('Set-Cookie',this.cookie+'='+value+'; Path=/; Max-Age='+seconds+'; HttpOnly; Secure; SameSite=Strict')
  }

  lookup(req,logout=false) {
    const cookies=(req.headers.cookie??'').split(';').map(s=>s.trim()).filter(s=>s.startsWith(this.cookie+'='))
    if (cookies.length!==1) return null
    const id=hash(cookies[0].slice(this.cookie.length+1))
    const session=this.sessions.get(id)
    if (!session) return null
    if (logout) this.sessions.delete(id)
    if (session.expires<=Date.now() || !this.store.active(session)) {
      this.sessions.delete(id)
      return null
    }
    return session
  }
}

// Summary fields only. Task names can default to the prompt or the watch
// path, so even an operator gets the ID rather than an inferred name.
export function restrictOverview(data, role) {
  if (role==='owner') return data
  const {version,zone,instance,now,samples,tasks} = data
  const {state,version:runtime,since} = instance
  const summary = ({id,state,schedule,zone,next,nextLocal,last}) =>
    ({id,name:'#'+id,state,schedule,zone,next,nextLocal,last,notify:'off'})
  const health = sample => {
    const {at,status,reasons,pingMs,restarts,uptimeSec,workerRss,freeBytes,chats,tasks,nextTask,telegram} = sample
    const {incoming,outgoing,approvals,review} = telegram ?? {}
    return {at,status,reasons,pingMs,restarts,uptimeSec,workerRss,freeBytes,chats,tasks,nextTask,
      telegram:telegram && {incoming,outgoing,approvals,review}}
  }
  return { version,zone,instance:{state,version:runtime,since},now:health(now),samples:samples.map(health),
    tasks:tasks.map(summary), config:{bound:!!now.telegram} }
}
