// SPDX-License-Identifier: MIT
// Private helper for the Windows notification icon. No TCP control API.
import { existsSync } from 'node:fs'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { directory, fallbackSource, load, version } from '../src/profile.mjs'
import { registration } from '../src/windows.mjs'
import { status } from '../src/ipc.mjs'
import { compare, latest } from '../src/release.mjs'

const home = directory()
const [action] = process.argv.slice(2)
if(action==='first-folder'){
  const {chooseFirstFolder}=await import('../src/folders.mjs')
  chooseFirstFolder(home,process.env.OPENCOT_INITIAL_FOLDER)
}else if (action === 'inspect') {
  const scm = await registration(home)
  const configured = existsSync(join(home, 'config.json'))
  const config = configured ? await load(home).catch(() => null) : null
  const agent = await status(home)
  console.log(JSON.stringify({
    configured, valid: !!config, installed: scm.installed, service: scm.state,
    state: agent.state, pid: agent.pid || 0, version: agent.version || version,
    key: ['stored','env'].includes(config?.auth), telegram: !!config?.telegram,
    fallback: !!config && fallbackSource(config)?.auth === 'stored',
    account: config?.auth === 'account'
  }))
} else if (action === 'check') {
  const release = await latest()
  console.log(JSON.stringify({ latest: release.version, available: compare(release.version,version)>0 }))
} else if (action === 'console' && !process.stdin.isTTY) {
  const { openConsole } = await import('../src/web.mjs')
  const app = await openConsole(home)
  const pipe = createInterface({input:process.stdin})
  pipe.on('line', cmd => {
    if (cmd === 'open') console.log(app.renew())
    else if (cmd === 'login') console.log(app.renew(undefined,true))
    else if(cmd.startsWith('page-')){
      try{console.log(app.renew(undefined,false,cmd.slice(5)))}
      catch{console.log('invalid')}
    }
    else if(cmd.startsWith('chat ')&&cmd.length<=150000){
      try{console.log(app.renew(JSON.parse(Buffer.from(cmd.slice(5),'base64').toString('utf8'))))}
      catch{console.log('invalid')}
    }else pipe.close()
  })
  pipe.once('close', () => { app.close(); process.stdin.destroy() })
  process.stdout.once('error', () => pipe.close())
} else throw new Error('Expected a launcher action.')
