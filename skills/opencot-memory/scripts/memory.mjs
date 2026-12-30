// SPDX-License-Identifier: MIT
import {existsSync} from 'node:fs'
import {join,resolve,isAbsolute} from 'node:path'
import {fileURLToPath} from 'node:url'
import {spawnSync} from 'node:child_process'

const args=process.argv.slice(2)
const [action,...tokens]=args
const change=['sync','review-now','review-on','review-off'].includes(action)
const options=[]
const values=[]
for(let i=0;i<tokens.length;i++){
  const arg=tokens[i]
  if(arg==='--instance'&&tokens[i+1]&&!tokens[i+1].startsWith('-'))options.push(arg,tokens[++i])
  else if(arg==='--confirm'&&change)options.push(arg)
  else if(/^[a-zA-Z0-9_][a-zA-Z0-9_-]{0,63}$/.test(arg))values.push(arg)
  else throw Error('Invalid argument.')
}
const counts={status:0,resume:1,source:2,sync:0,review:1,'review-now':0,'review-on':0,'review-off':0}
if(!Object.hasOwn(counts,action)||values.length!==counts[action]||change&&!options.includes('--confirm'))
  throw Error('Use status, resume SESSION, review SESSION, source SESSION REF, or one of sync, review-on, review-off, review-now with --confirm. Optional --instance NAME.')
const candidates=[
  process.env.OPENCOT_AGENT_CLI,
  fileURLToPath(new URL('../../../src/cli.mjs',import.meta.url)),
  process.env.LOCALAPPDATA&&join(process.env.LOCALAPPDATA,'Programs','OpenCoT Agent','app','src','cli.mjs'),
]
const cli=candidates.find(p=>p&&isAbsolute(p)&&existsSync(p))
const command=cli?[process.execPath,resolve(cli)]:['opencot-agent']
const child=spawnSync(command[0],[...command.slice(1),'library','skill-'+action,...values,...options,'--json'],
  {windowsHide:true,stdio:['ignore','inherit','inherit'],timeout:90000})
if(child.error)throw Error('Cannot run opencot-agent. Set OPENCOT_AGENT_CLI to the absolute path of the installed src/cli.mjs.')
process.exitCode=child.status??1
