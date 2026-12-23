import { createHash, randomBytes } from 'node:crypto'
import { createServer, createConnection } from 'node:net'
import { join } from 'node:path'
import { readFile, unlink } from 'node:fs/promises'
import { setTimeout as wait } from 'node:timers/promises'
import { once } from 'node:events'
import { save } from './profile.mjs'

function endpoint(home, token) {
  return process.platform === 'win32'
    ? '\\\\.\\pipe\\opencot-agent-' + createHash('sha256').update(token).digest('hex')
    : join(home, 'agent.sock')
}

const address = home => join(home, 'control.json')

// One bounded request and one reply per local connection. Never forward a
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

export async function listen(home, handle, onListening) {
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
      try { result = { ok: true, data: await handle(packet) } }
      catch (e) { result = { ok: false, error: e.message } }
      if (!socket.destroyed) socket.end(JSON.stringify(result) + '\n')
    })
  })
  server.listen(path)
  await once(server, 'listening')
  const close = async () => {
    await unlink(address(home)).catch(() => {})
    for (const socket of clients) socket.destroy()
    await new Promise(resolve => server.close(resolve))
  }
  try {
    await save(address(home), { token })
    onListening?.(path)
  }
  catch (e) { await close(); throw e }
  return close
}

export async function request(home, method, values = {}) {
  // Windows can briefly lock the control file while an instance is stopping.
  let token
  for(let attempt=0;;attempt++){
    try{token=JSON.parse(await readFile(address(home),'utf8')).token;break}
    catch(e){
      if(process.platform!=='win32'||attempt>=4||!['EPERM','EBUSY'].includes(e.code))throw e
      await wait(30*(attempt+1))
    }
  }
  if (!/^[a-f0-9]{64}$/.test(token)) throw new Error('Invalid control file.')
  return new Promise((resolve, reject) => {
    const socket = createConnection(endpoint(home, token))
    socket.once('error', reject)
    socket.once('close', () => reject(new Error('Service disconnected.')))
    socket.setTimeout(['runtime','fleet','computer','mcp','studio','chat','plugin','thread', 'update', 'backup','account','wallet'].includes(method) ? 390_000 :
      method==='conversation' && values.action==='history'?75000:10000,
      () => socket.destroy(new Error('Local request timed out.')))
    socket.once('connect', () => socket.write(JSON.stringify({ ...values, method, token }) + '\n'))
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
