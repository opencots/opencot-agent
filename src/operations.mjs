// SPDX-License-Identifier: MIT
import { setTimeout as wait } from 'node:timers/promises'
import { health, history } from './health.mjs'
import { request, status } from './ipc.mjs'
import { listBackups, offlineBackup, verifyBackup } from './backup.mjs'

export async function operations(home, cmd, args, flags) {
  const [action, id] = args
  const print = result => console.log(JSON.stringify(result, null, flags.json ? 0 : 2))
  const invalid = () => { throw new Error('Invalid ' + cmd + ' arguments. See --help.') }
  if (cmd === 'health') {
    if (args.length > 1 || (action && !['history', 'watch'].includes(action))) invalid()
    if (action === 'history') return print({ samples: await history(home) })
    for (;;) {
      const value = await health(home)
      print(value)
      if (!action) {
        process.exitCode = { healthy: 0, degraded: 1, down: 2 }[value.status]
        return
      }
      await wait(30000)
    }
  }
  if (cmd === 'backup') {
    const replace = ['restore', 'recover'].includes(action)
    if (replace && !flags.confirm) throw new Error('Stop the agent and pass --confirm to replace data.')
    if (!!flags.confirm !== replace || args.length !== (['verify', 'restore'].includes(action) ? 2 : 1)) invalid()
    if (flags.dir && !['list', 'verify', 'create', 'restore'].includes(action)) invalid()
    if (action === 'list') return print({ backups: await listBackups(home, flags.dir) })
    if (action === 'verify') return print({ verified: (await verifyBackup(home, id, flags.dir)).id })
    if (replace || (action === 'create' && (flags.dir || (await status(home)).state === 'stopped'))) {
      return print(await offlineBackup(home, action, id, flags.dir))
    }
    if (!['create', 'status', 'enable', 'disable'].includes(action)) invalid()
  } else if (args.length !== 1 || !['status', 'check', 'apply', 'rollback', 'enable', 'disable'].includes(action)) invalid()

  if ((await status(home)).state !== 'ready') throw new Error('Start the agent first.')
  const result = await request(home, cmd, { action })
  if (!result.switching) return print(result)
  const deadline = Date.now() + 120000
  while (Date.now() < deadline) {
    await wait(400)
    const live = await request(home, 'update', { action: 'status' }).catch(() => null)
    if (!live) continue
    if (live.current === result.switching) return print(live)
    if (live.failed) throw new Error('Upgrade failed. Previous runtime retained. See update status.')
  }
  throw new Error('Switch not confirmed. Check update status and health.')
}
