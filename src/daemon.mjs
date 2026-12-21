import { supervise } from './maintenance.mjs'

process.umask(0o077)
try {
  await supervise(process.argv[2], ready => process.send({ ready }))
} catch (e) {
  if (process.connected) process.send({ error: e.message })
  process.exitCode = 1
}
