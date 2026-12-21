// SPDX-License-Identifier: MIT
// Private entry point for the Windows service host. No secrets in argv or stderr.
import { createInterface } from 'node:readline'
import { basename } from 'node:path'
import { supervise } from './maintenance.mjs'
import { deploymentName } from './windows.mjs'

process.umask(0o077)
const control = createInterface({ input: process.stdin, crlfDelay: Infinity })
const lines = control[Symbol.asyncIterator]()
const event = text => process.stdout.write(text + '\n')
const controller = new AbortController()
let timer
try {
  const read = async () => Buffer.from((await lines.next()).value, 'base64').toString('utf8')
  const home = await read()
  const credentials = JSON.parse(await read())
  const name = deploymentName(home)
  if (process.platform !== 'win32' || basename(process.cwd()) !== name) throw new Error('Invalid service deployment.')
  lines.next().then(() => controller.abort(), () => controller.abort())
  await supervise(home, () => {
    timer = setInterval(() => event('heartbeat'), 5000)
  }, {
    credentials, signal: controller.signal, event,
    info: { name, hostPid: process.ppid },
    listening: pipe => event('ready ' + basename(pipe)),
  })
} catch {
  event('worker-start-error')
  process.exitCode = 1
} finally {
  clearInterval(timer)
  control.close()
  process.stdin.destroy()
}
