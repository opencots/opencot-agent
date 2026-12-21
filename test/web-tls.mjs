// SPDX-License-Identifier: MIT
import { execFileSync } from 'node:child_process'
import { writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { pathToFileURL } from 'node:url'

const cli = process.env.TEST_AGENT_CLI
export const { openConsole } = await import(new URL('./web.mjs',
  cli ? pathToFileURL(cli) : new URL('../src/cli.mjs',import.meta.url)))

export function certificate(t, home) {
  // Generated per test. No private key in the repository or trust store.
  const cert = join(dirname(home),'loopback.crt')
  const key = join(dirname(home),'loopback.key')
  const config = join(dirname(home),'loopback.cnf')
  writeFileSync(config,'[req]\ndistinguished_name=dn\n[dn]\nCN=localhost\n')
  try {
    execFileSync(process.env.OPENCOT_TEST_OPENSSL || 'openssl', [
      'req','-config',config,'-x509','-newkey','rsa:2048','-nodes','-days','1','-subj','/CN=localhost',
      '-addext','subjectAltName=IP:127.0.0.1,DNS:localhost','-keyout',key,'-out',cert,
    ], { windowsHide:true, stdio:'pipe' })
  } catch(e) {
    if (e.code!=='ENOENT' || process.env.OPENCOT_TEST_OPENSSL) throw e
    t.skip('OpenSSL is required for the isolated HTTPS fixture.')
    return
  }
  return { remote:true, listen:'127.0.0.1', cert, key }
}
