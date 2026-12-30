// SPDX-License-Identifier: MIT
import { createHash, randomBytes } from 'node:crypto'
import { desktopDial } from './executor-channel.mjs'
import { createServer, createConnection } from 'node:net'
import { join } from 'node:path'
import { lstat, readFile, realpath, unlink } from 'node:fs/promises'
import { setTimeout as wait } from 'node:timers/promises'
import { once } from 'node:events'
import { lockHome, save } from './profile.mjs'
import { reserve } from './instance-lease.mjs'

function endpoint(home, token) {
  return process.platform === 'win32'
    ? '\\\\.\\pipe\\opencot-agent-' + createHash('sha256').update(token).digest('hex')
    : join(home, 'agent.sock')
}

const address = home => join(home, 'control.json')
const protocol = 2
const wrongInstance = 'Agent instance changed. Reconnect to the original profile.'
const mismatch = 'Incompatible Agent IPC protocol. Upgrade the client or the Agent runtime.'
const uuid = s => s === null || typeof s === 'string' && /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i.test(s)
const windows = process.platform === 'win32'
// The Windows service runs under a virtual account. The SCM host grants only
// the installing user's SID and that service access to the local named pipe.
// Do not substitute the service account name for the interactive owner.
const principal = windows ? 'windows-acl' : 'uid:' + process.getuid()

async function canonical(home) {
  const path = await realpath(home)
  return windows ? path.toLowerCase() : path
}

function validate(hello, path, expected) {
  if (hello?.protocol !== protocol) throw Object.assign(Error(mismatch), {code:'IPC_PROTOCOL'})
  if (hello.home !== path || hello.principal !== principal ||
      !uuid(hello.instance) || !uuid(hello.agentUid) ||
      expected && (expected.instance !== hello.instance || expected.agentUid !== hello.agentUid)) {
    throw Object.assign(Error(wrongInstance), {code:'IPC_INSTANCE'})
  }
}

async function control(home) {
  const file = address(home)
  const info = await lstat(file)
  if (!info.isFile() || info.nlink !== 1 || info.size > 4096 ||
      !windows && (info.uid !== process.getuid() || info.mode & 0o077)) throw Error('Invalid control file.')
  const {token, handshake} = JSON.parse(await readFile(file,'utf8'))
  if (typeof token !== 'string' || !/^[a-f0-9]{64}$/.test(token)) throw Error('Invalid control file.')
  if (handshake !== undefined) validate(handshake, await canonical(home))
  return {token, handshake}
}

// One bounded request per local connection. Only a visitor-watch may
// stay open for subsequent fixed, content-free notifications. Never forward a
// client-supplied method or identifier to the underlying privileged kernel.
function receive(socket, max, onPacket) {
  let line = ''
  socket.setEncoding('utf8')
  const next = chunk => {
    line += chunk
    if (line.length > max) return socket.destroy(new Error('Oversized local frame.'))
    const end = line.indexOf('\n')
    if (end < 0) return
    socket.off('data', next)
    let packet
    try { packet = JSON.parse(line.slice(0, end)) } catch { return socket.destroy(new Error('Invalid local frame.')) }
    onPacket(packet)
  }
  socket.on('data', next)
}

export async function listen(home, handle, onListening, executor=false, identity={}) {
  const handshake = {protocol, home:await canonical(home), principal,
    instance:identity.instance ?? null, agentUid:identity.agentUid ?? null}
  validate(handshake, handshake.home)
  const token = randomBytes(32).toString('hex')
  const path = endpoint(home, token)
  if (process.platform !== 'win32') {
    if (Buffer.byteLength(path) > 100) throw new Error('Use a shorter --home directory for the Unix socket.')
    // The caller holds the profile lock, so this can only be a stale socket.
    await unlink(path).catch(e => { if (e.code !== 'ENOENT') throw e })
  }
  const clients = new Set()
  const server = createServer(socket => {
    clients.add(socket)
    socket.on('error', () => socket.destroy())
    socket.once('close', () => clients.delete(socket))
    socket.setTimeout(10_000, () => socket.destroy())
    receive(socket, 15 * 1024 * 1024, async packet => {
      if (packet?.token !== token) return socket.destroy()
      const max=packet.method==='chat'&&packet.attachment?15*1024*1024:
        packet.method==='node'||packet.method==='desktop'?7*1024*1024:512*1024
      if(JSON.stringify(packet).length>max)return socket.destroy()
      socket.setTimeout(0)
      let result
      try {
        // Legacy launchers and executors have only the rotated token. New
        // clients bind their one request to the profile they discovered.
        // A supplied but incompatible handshake is never silently ignored.
        if (packet.handshake !== undefined) validate(packet.handshake, handshake.home, handshake)
        delete packet.handshake
        delete packet.token
        const data=await handle(packet)
        if(packet.method==='support'&&packet.action==='visitor-watch'&&typeof data==='function'){
          if(socket.destroyed)return
          const close=()=>socket.destroy()
          const stop=data(event=>{
            if(socket.destroyed)return
            if(!['ready','changed','alive'].includes(event)||!socket.write(event+'\n'))close()
          },close)
          if(socket.destroyed)stop()
          else socket.once('close',stop)
          return
        }
        result = { ok: true, data }
      }
      catch (e) { result = { ok: false, error: e.message } }
      if (!socket.destroyed) socket.end(JSON.stringify(result) + '\n')
    })
  })
  server.listen(path)
  await once(server, 'listening')
  let closeDesktop
  const close = async () => {
    closeDesktop?.()
    try {
      if ((await control(home)).token === token) await unlink(address(home))
    } catch { /* A successor may already have replaced the control file. */ }
    for (const socket of clients) socket.destroy()
    await new Promise(resolve => server.close(resolve))
  }
  try {
    await save(address(home), { token, handshake })
    onListening?.(path)
    if(executor&&process.platform==='win32'&&process.env.LOCALAPPDATA)closeDesktop=desktopDial(home,token,handle)
  }
  catch (e) { await close(); throw e }
  return close
}

export async function request(home, method, values = {}, expectedToken) {
  // Windows can briefly lock the control file while an instance is stopping.
  let record
  for(let attempt=0;;attempt++){
    try{record=await control(home);break}
    catch(e){
      if(process.platform!=='win32'||attempt>=4||!['EPERM','EBUSY'].includes(e.code))throw e
      await wait(30*(attempt+1))
    }
  }
  const {token,handshake}=record
  if (expectedToken!==undefined && token!==expectedToken) throw new Error('Controller changed.')
  // On a rollback the old service publishes no handshake. Check its status
  // through the same token before sending it a command with side effects.
  if (handshake===undefined && method!=='status') {
    const current = await exchange(home,'status',{},record)
    await checkHome(home,current)
  }
  const data = await exchange(home,method,values,record)
  if (method==='status' && handshake===undefined) await checkHome(home,data)
  return data
}

async function checkHome(home, current) {
  if(typeof current?.home!=='string' || await canonical(home)!==await canonical(current.home).catch(()=>null))
    throw Object.assign(Error(wrongInstance),{code:'IPC_INSTANCE'})
}

function exchange(home, method, values, {token,handshake}) {
  return new Promise((resolve, reject) => {
    const socket = createConnection(endpoint(home, token))
    socket.once('error', reject)
    socket.once('close', () => reject(Object.assign(new Error('Service disconnected.'),{code:'ECONNRESET'})))
    socket.setTimeout(['runtime','fleet','computer','mcp','studio','chat','plugin','thread', 'update', 'backup','account','wallet'].includes(method) ? 390_000 :
      (method==='conversation'&&values.action==='history'||method==='library'&&values.action==='skill-review-now'||
        method==='workbench'&&values.action==='board'&&
          (String(values.options?.op).startsWith('worktree-')||['project-prepare','route-probe'].includes(values.options?.op)))?75000:10000,
      () => socket.destroy(new Error('Local request timed out.')))
    socket.once('connect', () => socket.write(JSON.stringify({ ...values, method, token, handshake }) + '\n'))
    receive(socket, 8 * 1024 * 1024, packet => {
      socket.destroy()
      if (packet?.ok) resolve(packet.data)
      else reject(new Error(packet?.error || 'Invalid reply.'))
    })
  })
}

export async function status(home) {
  try { return await request(home, 'status') }
  catch (e) {
    if (['ENOENT', 'ECONNREFUSED'].includes(e.code)) return { state: 'stopped', home }
    throw e
  }
}

// Serialize the gap between discovery and a ready supervisor across CLI,
// desktop and SCM callers. The supervisor still holds its SQLite writer lock
// for its whole lifetime, including the window where an upgrade has no pipe.
export async function joinOrStart(home, launch) {
  const path = await canonical(home).catch(e => {
    if (e.code === 'ENOENT') throw Error('No profile here. Run opencot-agent init first.')
    throw e
  })
  const deadline = Date.now()+60_000
  const starting = 'Another client is starting this instance.'
  // During handoff Windows can connect just as the previous pipe closes.
  // Retry only the read-only probe. A disconnected mutation is ambiguous.
  const probe=()=>status(home).catch(e=>{
    if(e.message==='Service is starting.'||['EPIPE','ECONNRESET'].includes(e.code))return {state:'starting'}
    throw e
  })
  for (;;) {
    const current = await probe()
    if (current && !['stopped','starting','updating'].includes(current.state)) return current
    if (current?.state === 'stopped') {
      let release
      try {
        release = reserve(['start',path], starting)
      } catch (error) {
        if (error.message !== starting) throw error
      }
      if (release) {
        try {
          // Probe the existing OS-backed lock. With no endpoint during a
          // handoff we must wait for the owner, not fork a second daemon.
          const unlock = await lockHome(home)
          unlock()
          const observed = await probe()
          if (observed.state === 'stopped') return await launch()
          if (!['starting','updating'].includes(observed.state)) return observed
        } catch (error) {
          if (error.code !== 'INSTANCE_BUSY' && error.message !== 'Service is starting.') throw error
        } finally { release() }
      }
    }
    if (Date.now() >= deadline) throw Error('Instance busy. The existing supervisor did not become ready.')
    await wait(90)
  }
}
