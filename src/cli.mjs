#!/usr/bin/env node
import { availableHome, instanceCommand, resolveInstance } from './instances.mjs'
import {negotiate,checkReceipt} from './project-contracts.mjs'
import { parseArgs } from 'node:util'
import { createInterface } from 'node:readline/promises'
import { randomUUID } from 'node:crypto'
import { access, constants } from 'node:fs/promises'
import { binary, configureTelegram, directory, initialize, load, version } from './profile.mjs'
import { Core } from './core.mjs'
import { request, status } from './ipc.mjs'
import { driveLocalReview } from './local-review.mjs'
import { start, stopAndWait } from './service.mjs'
import { supervise } from './maintenance.mjs'
import { operations } from './operations.mjs'
import { manage, registration } from './windows.mjs'

const help = 'opencot-agent ' + version + '\n' + [
  '  instance list | instance resolve NAME',
  '  instance create|start|stop|archive|restore NAME --confirm',
  '  --instance NAME           Run another command for a named profile under --home',
  '  init [--model NAME] [--base-url URL] [--workspace DIR] [--force]',
  '       [--auth env|none | --key-stdin (Windows)]',
  '  start [--foreground]      Start the background service',
  '  account login|status|logout [--service]  OpenCoT ID (Windows)',
  '  account bind | account revoke DEVICE',
  '  models list | models use NAME [--service] | models remove NAME',
  '  models desktop --confirm    List models for the signed-in desktop DEV account (Windows user only)',
  '  models add NAME --kind desktop --model ID --confirm [--workspace DIR]',
  '  models use NAME --confirm   Explicitly switch an existing profile to its pinned desktop account',
  '  models add NAME --kind account|token|byok --model ID [--base-url URL]',
  '       [--key-stdin | --auth env|none] [--workspace DIR]',
  '  models fallback NAME --confirm [--service] | models fallback off [--service]',
  '    --service supplies service credentials from OPENCOT_AGENT_API_KEY and OPENCOT_AGENT_FALLBACK_API_KEY.',
  '  balance [NAME | --account [--service]] [--before ID]  Models and usage',
  '  web [--port PORT]         Local web console. Keep this terminal open',
  '  web --remote --listen IP --cert CHAIN.pem --key KEY.pem [--hostname DNS] [--port 8443]',
  '      [--allow-fleet]       Accept paired nodes and owner-only fleet reviews on remote HTTPS',
  '      [--allow-workspace]   Allow owner devices to chat and access local notes',
  '  web grant --name DEVICE [--role viewer|operator|owner] [--days 30]',
  '  web devices | web revoke ID | web audit [--limit 60] [--before SEQ]',
  '  status                    Show live instance state',
  '  doctor [--probe]          Test kernel connectivity. --probe calls the model',
  '  health [history|watch]    Health, recent samples or continuous monitoring',
  '  update check|status|enable|disable|apply|rollback',
  '  backup create|list|verify ID [--dir DIR]',
  '  backup restore ID --confirm [--dir DIR] | backup recover --confirm',
  '  backup enable|disable|status   Automatic daily snapshots, keep seven',
  '  chat [--session NAME] [TEXT]   Interactive, one-shot or stdin',
  '  stop                      Stop this instance gracefully',
  '  service install|uninstall|status|preflight|logs     Windows x64, per profile',
  '  service start|stop|restart|enable|disable|refresh',
  '    install starts at boot. disable switches to manual startup.',
  '    On install/refresh supply required model and bot credentials via environment.',
  '  plugin refresh|search|list|install|configure|enable|disable|update|rollback|uninstall|probe|queue|retry|tool|inject|attachment ID [TEXT]',
  '  project list | project show ID | project create --confirm (JSON stdin)',
  '  board list | board show|discover|history|flows|project-terminals SESSION',
  '  board evidence SESSION [ROUND]',
  '  board adopt-plan|discard-plan|reorder-plan|answer|joint-bind|joint-run|joint-repair|joint-measurement|joint-patch|archive SESSION --confirm',
  '  board project-draft|project-forget-draft|project-watch SESSION --confirm',
  '  board route-preview|route-probe|route-require|project-revoke|project-rebind SESSION --confirm',
  '  board team|bind|unbind|plan|add|run|review|accept|return|cancel|close SESSION --confirm',
  '  board lead-run|lead-accept|lead-cancel SESSION --confirm',
  '  board batch|ack-job|link-change|project-attach|project-detach|project-link|project-unlink|project-policy|project-tariff|project-prepare|project-execute SESSION --confirm',
  '  board worktree-prepare|worktree-execute|worktree-review|worktree-discard SESSION --confirm',
  '    JSON stdin includes revision from board show. Each expert uses one call, batch requires two.',
  '  project source|decide|accept|dismiss|withdraw ID --confirm (JSON stdin)',
  '  project note|link|grant|revoke|schedule|resume ID --confirm (JSON stdin) | project pause|wake|archive ID --confirm',
  '  runtime list | runtime register|unlock ID --confirm (JSON stdin) | runtime disable|enable|remove|evaluate ID --confirm',
  '  runtime pause GOAL --confirm | runtime route GOAL (JSON stdin) | runtime switch GOAL TICKET --confirm',
  '  runtime dialog ID (JSON stdin) | runtime turn ID TICKET --confirm',
  '  runtime review ID (JSON stdin) | runtime run ID TICKET --confirm | runtime scores',
  '  runtime preview-project ENGINE (stdin JSON: session, expertUid, file, requestId)',
  '  runtime preview-change ENGINE (stdin JSON: session, expertUid, file, instruction, requestId)',
  '  runtime run-change REQUEST_ID TICKET --confirm | runtime change-status REQUEST_ID',
  '  runtime change-policy SESSION --confirm (stdin JSON: optional Docker engine, required, retain)',
  '  runtime change-points SESSION | runtime suspend-change REQUEST_ID --confirm | runtime restore-change REQUEST_ID --confirm',
  '  runtime preview-undo REQUEST_ID | runtime undo-change REQUEST_ID TICKET --confirm',
  '  Approve the exact proposed diff in the owner desktop or phone chat before any file is written.',
  '  runtime ack-review REQUEST_ID --confirm (acknowledge the delivered result only)',
  '  For a Codex review using your local login, register auth=codex-login, model=default and keep run-project open until handoff.',
  '  runtime run-project REQUEST_ID TICKET --confirm | runtime review-status REQUEST_ID',
  '  runtime stop-review REQUEST_ID --confirm | runtime review-policy on|off --confirm',
  '  mcp list | mcp register ID --confirm (trusted local .mjs entry, sha256, tools via JSON stdin)',
  '  mcp enable|disable|remove ID --confirm | mcp review ID TOOL (JSON arguments via stdin)',
  '  mcp call ID TICKET --confirm',
  '  plugin client-review|client-health ID | plugin client-import ID (JSON stdin)',
  '  plugin client-install|client-configure|client-start|client-launch ID --confirm (JSON stdin)',
  '  plugin client-stop|client-remove|client-rollback|client-demo ID --confirm (JSON stdin)',
  '  plugin external-bind|external-unbind ID --confirm | plugin external-queue ID | plugin external-retry ID SEQ --confirm',
  '  plugin catalog | plugin review [github:owner/repository@ref] | plugin external-list | plugin external-updates',
  '  plugin external-batch-review | plugin external-batch-apply TICKET --confirm',
  '  plugin external-install|external-send ID --confirm (JSON stdin) | plugin external-run ID TEXT --confirm',
  '  plugin external-enable|external-disable|external-rollback|external-uninstall ID --confirm',
  '  studio learning | studio workflow ID | studio offer --confirm (JSON stdin)',
  '  studio trial|adoptTrial|routine|feedback ID --confirm (JSON stdin) | studio ignoreFlow|stopRoutine ID --confirm',
  '  studio list|auto|pause|reflect|install|enable|disable|rollback|remove|run|save|team [ID] [INPUT]',
  '  studio enqueue run ID INPUT | studio enqueue team|save (JSON stdin)',
  '  studio goal "text goal" | studio goal (JSON stdin) | studio models',
  '  studio files [DIR] | studio preview (JSON stdin) | studio submit TICKET',
  '  studio write RUN_ID RELATIVE_PATH --confirm',
  '  fleet list|show|group|history|export|result|attachment [ID]',
  '  fleet models|learn|material|frame [ID] (JSON stdin when applicable)',
  '  fleet save|import|enable|disable|rollback|run|schedule|retry|decide|write [ID] --confirm (JSON stdin)',
  '  fleet grant|join --confirm (JSON stdin) | fleet revoke|leave|unschedule|pause|cancel [ID] --confirm',
  '  computer bridge --confirm  Link a logged-in Windows user session to the local Agent',
  '  computer executor status|start|enable|disable [--confirm]  Manage Windows login worker',
  '  computer executor-enable|executor-disable --confirm  Change this Agent only',
  '  computer list|windows|show|view|stop [RUN_ID]',
  '  computer launch|virtual|disconnect --confirm   Native controller or private Linux desktop',
  '  computer install|launch-noca|bridge-noca|remove --confirm   Optional NOCA compatibility',
  '  computer preview|connect|open|focus|start|resume|approve|accept|share|cancel|replan [RUN_ID] --confirm (JSON stdin)',
  '  studio tracks | studio follow RUN_ID --confirm (JSON stdin)',
  '  studio hold|unhold|end ROOT_ID REVISION --confirm',
  '  studio diagnose|improve RUN_ID | studio compare RUN_ID --confirm (JSON stdin)',
  '  studio adopt RUN_ID TICKET --confirm',
  '  studio inbox | studio snooze|dismiss ID SOURCE REVISION | studio mute RUN_ID',
  '  studio approve|share RUN_ID TICKET --confirm | studio lesson RUN_ID TEXT',
  '  studio show|draft|cancel RUN_ID | studio resume RUN_ID [EXTRA_CALLS]',
  '  plan add "step one" "step two" | plan list|show|resume|cancel [ID]',
  '  chat --execute "goal"     One local execution turn with owner review',
  '  work inbox|inspect|status|approve|deny|cancel|forward|defer|resume|dismiss [ID] [CHANNEL_OR_CHALLENGE] [--session NAME]',
  '  fact list|private|shared|forget [ID]',
  '  thread status|compact|rotate [--session NAME] | thread policy COMPACT_CHARS ROTATE_TURNS',
  '  telegram bind --owner ID [--bot ID] [--approval-ttl SECONDS]',
  '  telegram unbind           Revoke this binding while stopped',
  '  telegram queue            Show channel health and pending deliveries',
  '  telegram retry ID         Resend a failed or uncertain delivery',
  '  task add [PROMPT] [--name NAME] [--cron EXPR | --at ISO | --every 30m]',
  '       [--tz Asia/Shanghai] [--missed once|skip] [--notify off|always|changes]',
  '       [--channel ID] [--quiet 22:00-07:00] [--limit 20] [--watch FILE | --message TEXT]',
  '  task list | task show|history|run|pause|resume|cancel ID',
  '  dispatch list | dispatch show|result ID | dispatch cancel|retry|resume|revoke ID --confirm',
  '  tool-skill list | tool-skill show ID | tool-skill enable|disable --confirm',
  '  tool-skill test ID REV observed|strict --confirm | tool-skill adopt|rollback|forget ID REV --confirm',
  '  tool-skill preview ID REV --confirm (JSON stdin) | tool-skill start ID REV TICKET --confirm',
  '  flow list | flow show ID | flow plan|create --confirm (JSON stdin)',
  '  flow approve|authorize|revise ID REVISION --confirm (JSON stdin) | flow pause|resume|cancel ID REVISION --confirm',
  '  dispatch post|share --confirm (JSON stdin)',
  '  library list|show|history|logs [ID] | library search|recall WORDS | library version ID REV',
  '  library skill-status | library skill-resume SESSION | library skill-source SESSION REF | library skill-sync --confirm',
  '  library skill-review SESSION | library skill-review-on|skill-review-off|skill-review-now --confirm',
  '  library edit|fragment|rollback|policy [ID] --confirm (JSON stdin) | library sync|backfill|night --confirm',
  '  memory add|search|forget|restore TEXT_OR_ID [--telegram]',
  '  memory list|preview|maintain|history|archives [--telegram]',
  '  memory schedule HH:mm [--tz ZONE] [--telegram]',
  '  Set OPENCOT_AGENT_TELEGRAM_TOKEN before starting a bound service.',
  '  --home DIR                Default OPENCOT_AGENT_HOME or ~/.opencot-agent',
  '  --json                    Machine-readable output',
  '  --version                 Print version',
  '',
  'OpenAI-compatible Chat Completions. Local default http://127.0.0.1:11434/v1',
  'Set OPENCOT_AGENT_API_KEY at start for --auth env. Never put a key in a URL.',
].join('\n')

const taskFlags = ['channel','name', 'cron', 'at', 'every', 'tz', 'missed', 'notify', 'quiet', 'limit', 'watch', 'message']
const strings = ['home','instance', 'model', 'base-url', 'workspace', 'auth', 'session', 'owner', 'bot', 'approval-ttl', 'dir',
  'port', 'listen','cert','key','hostname','role','days','before','kind', ...taskFlags]
const switches = ['execute', 'help', 'version', 'json', 'force', 'key-stdin', 'foreground', 'probe', 'telegram', 'confirm', 'remote', 'desktop', 'allow-workspace','allow-fleet']
const options = Object.fromEntries([...strings, ...switches,'service','account'].map(k => [k, {
  type: strings.includes(k) ? 'string' : 'boolean',
}]))
const allowed = {
  instance:['confirm'],
  board:['confirm'],
  account:['service'],balance:['before','account','service'],models:['kind','model','base-url','workspace','auth','key-stdin','confirm','service'],
  init: ['model', 'base-url', 'workspace', 'auth', 'force', 'key-stdin'],
  start: ['foreground'], status: [], doctor: ['probe'], stop: [], chat: ['session','execute'],
  project:['confirm'],runtime:['confirm'],mcp:['confirm'], 'tool-skill':['confirm'], flow:['confirm'], dispatch:['confirm'], library:['confirm'], fleet:['confirm'], plugin: ['confirm'], plan: [], fact: [], thread: ['session'], work:['session'], computer:['confirm'], studio:['confirm'],
  telegram: ['owner', 'bot', 'approval-ttl'],
  task: taskFlags, memory: ['tz', 'telegram'], service: [],
  health: [], update: [], backup: ['confirm', 'dir'],
  web: ['port','remote','listen','cert','key','hostname','role','days','before','limit','name','desktop','allow-workspace','allow-fleet'],
}

async function input(limit) {
  let result = ''
  process.stdin.setEncoding('utf8')
  for await (const text of process.stdin) {
    result += text
    if (result.length > limit) throw new Error('Input too long.')
  }
  return result.trim()
}

async function main() {
  process.umask(0o077)
  const { values: flags, positionals: [cmd, ...args] } = parseArgs({ options, allowPositionals: true })
  if (flags.version) return console.log(version)
  if (flags.help || !cmd || cmd === 'help') return console.log(help)
  if (!Object.hasOwn(allowed, cmd)) throw new Error('Unknown command. See opencot-agent --help.')
  if (args.length && !['instance','board','project','runtime','mcp','tool-skill','flow','dispatch','library','fleet','computer','studio','work','plugin','plan','thread','fact','account','models','balance','chat', 'telegram', 'task', 'memory', 'service', 'health', 'update', 'backup', 'web'].includes(cmd)) throw new Error('Unexpected arguments.')
  for (const k of Object.keys(flags)) {
    if (!(k==='instance'&&cmd!=='instance')&&!['home', 'json', ...allowed[cmd]].includes(k)) throw new Error('Unexpected option --' + k)
    if (strings.includes(k) && !flags[k].trim()) throw new Error('Empty option --' + k)
  }

  const root = directory(flags.home)
  if(cmd==='instance')return console.log(JSON.stringify(await instanceCommand(root,args,flags.confirm),null,flags.json?0:2))
  const home = flags.instance ? resolveInstance(root,flags.instance).home : root
  availableHome(home)
  delete flags.instance
  if (['account','models','balance'].includes(cmd)) {
    const {modelCLI}=await import('./models.mjs')
    return console.log(JSON.stringify(await modelCLI(home,cmd,args,flags,input),null,flags.json?0:2))
  }
  if (cmd === 'web') {
    if (args.length) {
      const { accessCommand } = await import('./web-access.mjs')
      const result = await accessCommand(home, args, flags)
      if (result.credential && !flags.json) console.log('设备凭据仅显示一次。请妥善保管，勿放入 URL 或日志。')
      return console.log(JSON.stringify(result, null, flags.json ? 0 : 2))
    }
    if (['name','role','days','before','limit'].some(k=>flags[k]!=null)) throw new Error('Expected a web subcommand.')
    const { openConsole } = await import('./web.mjs')
    if (flags['allow-fleet']&&!flags.remote) throw new Error('--allow-fleet requires --remote.')
    if (flags['allow-workspace'] && !flags.remote) throw new Error('--allow-workspace requires --remote.')
    if (flags.desktop && (flags.remote || flags.port || !flags.json || process.stdin.isTTY)) {
      throw new Error('Desktop mode requires a local pipe and --json.')
    }
    const app = await openConsole(home, flags.port, flags)
    if (flags.desktop) {
      // The desktop owns this loopback listener only. EOF also covers a crash.
      process.stdin.once('end', app.close).once('error', app.close).resume()
      process.stdout.once('error', app.close)
    }
    console.log(flags.json ? JSON.stringify({ url: app.url, pid: process.pid }) :
      flags.remote ? 'OpenCoT Agent · 远程控制台\n\n  ' + app.url +
      '\n\n请使用在本机签发的设备凭据登录。按 Ctrl+C 关闭远程访问。' :
      'OpenCoT Agent · 本机管理控制台\n\n  ' + app.url +
      '\n\n请在 10 分钟内打开此一次性链接。请勿转发。按 Ctrl+C 关闭控制台，智能体独立运行。')
    process.once('SIGINT', app.close)
    process.once('SIGTERM', app.close)
    return
  }
  if (['health', 'update', 'backup'].includes(cmd)) return operations(home, cmd, args, flags)
  const print = data => console.log(flags.json ? JSON.stringify(data) :
    (data.reply ?? Object.entries(data).filter(([, v]) => v != null)
      .map(([k, v]) => k + '  ' + (typeof v === 'object' ? JSON.stringify(v) : v)).join('\n')))
  if (cmd === 'service') {
    if (args.length !== 1) throw new Error('Expected one service action. See --help.')
    const result = await manage(home, args[0])
    if (args[0] === 'logs' && !flags.json) return console.log(result.events.join('\n'))
    return print(result)
  }
  if (cmd === 'task' || cmd === 'memory') {
    const [action, ...rest] = args
    const values = Object.fromEntries(allowed[cmd].filter(k => flags[k] != null).map(k => [k, flags[k]]))
    if (!action || (cmd === 'task' && action !== 'add' && Object.keys(values).length) ||
        (cmd === 'memory' && values.tz && action !== 'schedule')) throw new Error('Invalid options. See --help.')
    if (['list', 'preview', 'maintain', 'archives'].includes(action) || (cmd === 'memory' && action === 'history')) {
      if (rest.length) throw new Error('Unexpected arguments.')
    }
    if ((await status(home)).state !== 'ready') throw new Error('Start the service first.')
    const result = await request(home, cmd, { action, text: rest.join(' '), options: values })
    return console.log(JSON.stringify(result, null, flags.json ? 0 : 2))
  }
  if(cmd==='board'){
    const [op='list',session,third,rest]=args
    const extra=op==='evidence'?rest:third
    const read=['list','show','discover','history','flows','project-terminals','evidence'].includes(op)
    if(extra!==undefined||(op==='list')!==(session===undefined)||Boolean(flags.confirm)===read||
      !read&&!['team','bind','unbind','plan','add','run','review','accept','return','cancel','close','batch','ack-job','link-change',
        'lead-run','lead-accept','lead-cancel',
        'project-draft','project-forget-draft','project-watch','route-preview','route-probe','route-require',
        'adopt-plan','discard-plan','reorder-plan','answer','joint-bind','joint-run','joint-repair','joint-measurement','joint-patch','archive',
        'worktree-prepare','worktree-execute','worktree-review','worktree-discard',
        'project-attach','project-detach','project-link','project-unlink','project-revoke','project-rebind','project-policy','project-tariff','project-prepare','project-execute'].includes(op))
      throw Error('请核对看板命令与确认选项。')
    if(!read&&process.stdin.isTTY)throw Error('请从标准输入提供含 revision 的 JSON。')
    const data=read?(op==='evidence'?{id:third}:{}):JSON.parse(await input(12000))
    const call=(action,options)=>request(home,'workbench',{action,options})
    const {instance,contracts}=await call('catalog',{})
    const schema=negotiate({...data,op},contracts)
    const base={instance,workspaceId:'agent',folder:'base'}
    const {sessions}=await call('list',base)
    const projects=sessions.filter(s=>s.projectId&&!s.historyOnly&&!s.cotLabel)
    if(op==='list')return console.log(JSON.stringify(projects.map(({name,title,projectName})=>({session:name,title,projectName})),null,flags.json?0:2))
    const row=projects.find(s=>s.name===session)
    if(!row)throw Error('请先用 board list 选择有效的本机项目会话。')
    const result=checkReceipt({...data,op},await call('board',{...data,...schema,...base,op,session,projectId:row.projectId,confirm:!read}))
    return console.log(JSON.stringify(result,null,flags.json?0:2))
  }
  if(cmd==='project'||cmd==='runtime'){
    const [op='list',id,ticket,...extra]=args
    const project=cmd==='project'
    const ops=project?['list','show','create','note','link','grant','revoke','schedule','resume','source','decide','accept','dismiss','withdraw','pause','wake','archive']:
      ['list','register','enable','disable','remove','unlock','review','run','evaluate','scores','pause','route','switch','dialog','turn']
    if(!project)ops.push('preview-project','run-project','review-status','stop-review','review-policy','ack-review','preview-change','run-change','change-status')
    if(!project)ops.push('change-policy','change-points','suspend-change','restore-change','preview-undo','undo-change')
    const read=['list','show','review','scores','route','dialog','preview-project','review-status','preview-change','change-status','change-points','preview-undo'].includes(op)
    if(extra.length||!ops.includes(op)||Boolean(flags.confirm)===read||Boolean(ticket)!==['run','run-project','run-change','switch','turn','undo-change'].includes(op)||
      Boolean(id)===['list','create','scores'].includes(op))throw Error('请核对命令、编号和确认选项。')
    const json=['preview-project','preview-change','change-policy','register','unlock','review','route','dialog','create','note','link','grant','revoke','schedule','resume','source','decide','accept','dismiss','withdraw'].includes(op)
    if(json&&process.stdin.isTTY)throw Error('请通过标准输入传入 JSON。')
    const data=json?JSON.parse(await input(32000)):{}
    const options={...data,op,ticket,confirm:!!flags.confirm}
    if(op==='run-project'||op==='run-change')options.interactive=true
    let result=await request(home,project?'dispatch':'runtime',{action:project?'project':op,id,options})
    if(options.interactive&&result.lease)result=await driveLocalReview(home,id,result.lease,request,undefined,op==='run-change'?'change-status':'review-status')
    return console.log(JSON.stringify(result,null,flags.json?0:2))
  }
  if(cmd==='tool-skill'){
    const [op='list',id,revision,extra]=args
    const count={list:1,show:2,enable:1,disable:1,test:4,adopt:3,rollback:3,forget:3,preview:3,start:4}
    if(!Object.hasOwn(count,op)||Math.max(1,args.length)!==count[op]||Boolean(flags.confirm)===['list','show'].includes(op)||
        op==='preview'&&process.stdin.isTTY)throw Error('请检查工具技能操作、编号、版本和确认选项。')
    const options={revision,confirm:!!flags.confirm}
    if(op==='test')options.mode=extra
    if(op==='start')options.ticket=extra
    if(op==='preview'){
      try{options.spec=JSON.parse(await input(32000))}catch{throw Error('请提供完整工作流 JSON。')}
    }
    const result=await request(home,'dispatch',{action:'tool-skill-'+op,id,options})
    return console.log(JSON.stringify(result,null,flags.json?0:2))
  }
  if(cmd==='flow'){
    const [op='list',id,rev,...more]=args
    const read=['list','show'].includes(op)
    const json=['create','revise','approve','authorize','plan'].includes(op)
    if(more.length||!['list','show','create','plan','approve','authorize','pause','resume','cancel','revise'].includes(op)||
      Boolean(flags.confirm)===read||Boolean(id)===['list','plan','create'].includes(op)||
      (id&&!read?!Number.isSafeInteger(Number(rev)):!!rev)||json&&process.stdin.isTTY)throw Error('请核对工作流命令、版本、JSON 输入和确认选项。')
    let data={}
    if(json)try{data=JSON.parse(await input(32000))}catch{throw Error('请核对工作流 JSON 输入。')}
    const options={...(op==='plan'||op==='approve'||op==='authorize'?data:{spec:data}),confirm:!!flags.confirm,revision:Number(rev)}
    const result=await request(home,'dispatch',{action:op==='list'?op:'flow-'+op,id,options})
    return console.log(JSON.stringify(op==='list'?result.work.items.filter(x=>x.kind==='workflow'):result,null,flags.json?0:2))
  }
  if(cmd==='dispatch'){
    const [action='list',id]=args
    const json=['post','share'].includes(action)
    if(args.length>(json||action==='list'?1:2))throw Error('请核对调度命令。')
    const options=json?JSON.parse(await input(64000)):{}
    options.confirm=flags.confirm===true
    return console.log(JSON.stringify(await request(home,cmd,{action,id,options}),null,flags.json?0:2))
  }
  if(cmd==='library'){
    const [action='list',id,rev]=args
    const inputRequired=['edit','fragment','rollback','policy'].includes(action)
    const options=inputRequired?JSON.parse(await input(64000)):['search','recall'].includes(action)?{query:args.slice(1).join(' ')}:
      action==='version'?{version:Number(rev)}:action==='skill-source'?{ref:rev}:{}
    options.confirm=flags.confirm===true
    return console.log(JSON.stringify(await request(home,cmd,{action,id,options}),null,flags.json?0:2))
  }
  if(cmd==='fleet'){
    const [action='list',id,...extra]=args
    if(extra.length)throw Error('请核对任务、技能或节点编号。')
    const body=['learn','material','frame','save','import','enable','disable','rollback','run','schedule','retry','decide','write','grant','join'].includes(action)
    const options=body?JSON.parse(await input(64000)):{}
    options.confirm=flags.confirm===true
    const result=await request(home,cmd,{action,id,options})
    return console.log(JSON.stringify(result,null,flags.json?0:2))
  }
  if(cmd==='mcp'){
    const [action='list',id,key,...extra]=args
    const write=['register','enable','disable','call','remove'].includes(action)
    if(extra.length||(!write&&!['list','review'].includes(action))||Boolean(flags.confirm)!==write||
      (action==='list')===Boolean(id)||['review','call'].includes(action)!==Boolean(key))throw Error('请核对 MCP 操作、参数及确认选项。')
    const source=['register','review'].includes(action)
    if(source&&process.stdin.isTTY)throw Error('请通过标准输入提供 JSON。')
    const data=source?JSON.parse(await input(24000)):{}
    const options=action==='review'?{tool:key,args:data}:action==='register'?{...data,confirm:true}:{ticket:key,confirm:write}
    return console.log(JSON.stringify(await request(home,cmd,{action,id,options}),null,flags.json?0:2))
  }
  if(cmd==='computer'){
    const [action='list',id,...extra]=args
    if(action==='executor'){
      if(extra.length||!['status','start','enable','disable'].includes(id)||(id!=='status'&&flags.confirm!==true))
        throw Error('请使用 status 或通过 --confirm 确认执行器操作。')
      const {manageExecutor}=await import('./user-executor.mjs')
      return console.log(JSON.stringify(await manageExecutor(home,id),null,flags.json?0:2))
    }
    if(['bridge','bridge-noca'].includes(action)){
      if(id||flags.confirm!==true)throw Error('本机桌面桥接需要 --confirm。')
      return (await import('./computer-bridge.mjs')).bridge(home,action==='bridge-noca')
    }
    if(extra.length)throw Error('请核对任务编号。')
    const options=['preview','connect','open','focus','start','resume','approve','accept','share','replan'].includes(action)?
      JSON.parse(await input(32000)):{}
    options.confirm=flags.confirm===true
    const result=await request(home,cmd,{action,id,options})
    return console.log(JSON.stringify(result,null,flags.json?0:2))
  }
  if(cmd==='studio'&&['learning','workflow','offer','ignoreFlow','trial','adoptTrial','routine','stopRoutine','feedback'].includes(args[0])){
    const [action,id,...extra]=args
    const read=['learning','workflow'].includes(action)
    if(extra.length||Boolean(id)===['learning','offer'].includes(action)||Boolean(flags.confirm)===read)
      throw Error('请核对技能建议命令编号和 --confirm。')
    const options=read||['ignoreFlow','stopRoutine'].includes(action)?{}:JSON.parse(await input(64000))
    options.confirm=!!flags.confirm
    return console.log(JSON.stringify(await request(home,cmd,{action,id,options}),null,flags.json?0:2))
  }
  if(cmd==='plugin'&&args[0]?.startsWith('client-')){
    const [action,id,...extra]=args
    const read=['client-review','client-health','client-import'].includes(action)
    const json=!read||action==='client-import'
    if(!id||extra.length||Boolean(flags.confirm)===read||json&&process.stdin.isTTY)throw Error('请核对客户端命令、--confirm 和标准输入。')
    let options={}
    if(json)try{options=JSON.parse(await input(16384))}catch{throw Error('请检查标准输入 JSON。')}
    if(!options||typeof options!=='object'||Array.isArray(options))throw Error('客户端输入格式错误。')
    options.confirm=!!flags.confirm
    return console.log(JSON.stringify(await request(home,cmd,{action:'external-'+action,id,options}),null,flags.json?0:2))
  }
  if(cmd==='plugin'&&['external-bind','external-unbind','external-retry','external-queue'].includes(args[0])){
    const [action,id,seq,...extra]=args
    if(!id||extra.length||Boolean(flags.confirm)===(action==='external-queue')||Boolean(seq)!==(action==='external-retry'))throw Error('请核对独立渠道命令和 --confirm。')
    if(action==='external-bind'&&process.stdin.isTTY)throw Error('请从标准输入提供主人和私聊编号，妥善保管返回的一次性凭据。')
    const options=action==='external-bind'?JSON.parse(await input(4096)):{}
    if(seq){if(!/^[1-9][0-9]{0,14}$/.test(seq))throw Error('无效消息序号。');options.seq=Number(seq)}
    options.confirm=!!flags.confirm
    return console.log(JSON.stringify(await request(home,cmd,{action,id,options}),null,flags.json?0:2))
  }
  if(cmd==='plugin'&&(args[0]?.startsWith('external-')||['catalog','review'].includes(args[0]))){
    const [verb,id,...tail]=args
    const action=verb.startsWith('external-')?verb:'external-'+verb
    const read=['external-catalog','external-review','external-list','external-updates','external-batch-review'].includes(action)
    if(Boolean(flags.confirm)===read||(!read&&!id)||(read&&id&&action!=='external-review')||(tail.length&&action!=='external-run'))
      throw Error('请核对插件命令和 --confirm。')
    let options={}
    if(action==='external-review'){
      if(!id&&process.stdin.isTTY)throw Error('提供插件来源或从标准输入传入签名包。')
      options=id?{ref:id}:{bundle:JSON.parse(await input(280000))}
    }else if(['external-install','external-send'].includes(action))options=JSON.parse(await input(32768))
    else if(action==='external-run')options={text:tail.join(' ')}
    options.confirm=!!flags.confirm
    return console.log(JSON.stringify(await request(home,cmd,{action,id:read?undefined:id,options}),null,flags.json?0:2))
  }
  if(cmd==='plugin'&&flags.confirm)throw Error('该指令不接受 --confirm。')
  if(cmd==='studio'){
    const queued=args[0]==='enqueue'
    const [action,id,...tail]=queued?args.slice(1):args
    const guarded=['follow','hold','unhold','end','compare','adopt'].includes(action)
    if(guarded&&(!flags.confirm||!id))throw Error('请先核对任务详情，提供完整编号和 --confirm。')
    if(flags.confirm&&!guarded&&!['write','approve','share'].includes(action))throw Error('此操作不支持 --confirm。')
    if((action==='goal'||action==='preview')&&!queued){
      if(action==='preview'&&id)throw Error('请通过标准输入提供目标和文件选择。')
      if(!id&&process.stdin.isTTY)throw Error('请提供目标，或通过标准输入传入 JSON。')
      const options=id?{input:[id,...tail].join(' ')}:JSON.parse(await input(32000))
      return console.log(JSON.stringify(await request(home,cmd,{action,options}),null,flags.json?0:2))
    }
    if(queued&&!['run','team','save'].includes(action))throw Error('请指定 run、team 或 save。')
    let options={input:tail.join(' ')}
    if(['team','save'].includes(action)){
      if(process.stdin.isTTY)throw Error('请通过标准输入传入 JSON。')
      options=JSON.parse(await input(32000))
    }
    if(action==='install'){
      const row=(await request(home,cmd,{action:'list'})).skills.find(x=>x.id===id)
      if(!row)throw Error('未知技能。')
      const {name,description,version,steps,example}=row
      options={version,review:JSON.stringify({id,name,description,version,steps,example})}
    }
    if(['follow','compare'].includes(action)){
      if(process.stdin.isTTY||tail.length)throw Error('请通过标准输入提供 JSON。')
      options={...JSON.parse(await input(10000)),confirm:true}
    }
    if(['hold','unhold','end'].includes(action))options={revision:Number(tail[0]),confirm:true}
    if(action==='adopt')options={ticket:tail[0],confirm:true}
    if(action==='lesson')options={text:tail.join(' ')}
    if(['snooze','dismiss'].includes(action))options={source:tail[0],revision:tail[1]}
    if(['approve','share'].includes(action)){
      if(tail.length!==1||!flags.confirm)throw Error('请先通过 studio show 核对工具、参数或回执，再提供对应的 ticket 和 --confirm。')
      options={ticket:tail[0]}
    }
    if(action==='files')options={dir:id}
    if(action==='submit')options={ticket:id}
    if(action==='write'){
      if(tail.length!==1||!flags.confirm)throw Error('请核对成果，使用 studio write 运行编号 相对路径 --confirm。')
      options={path:tail[0],confirm:true}
    }
    if(action==='resume'&&tail.length)options.extra=Number(tail[0])
    if(queued)options=action==='save'?{kind:action,spec:options}:{...options,kind:action}
    return console.log(JSON.stringify(await request(home,cmd,{action:queued?'enqueue':action,id,options}),null,flags.json?0:2))
  }
  if(['plugin','plan','thread','fact','work'].includes(cmd)){
    const [action,id,...tail]=args
    let options={}
    if(cmd==='plugin'){
      if(action==='configure'){
        if(process.stdin.isTTY)throw Error('请通过标准输入提供 JSON，避免密钥进入命令历史。')
        try{options=JSON.parse(await input(32768))}catch{throw Error('请输入有效配置 JSON。')}
      }else options={text:tail.join(' ')}
    }
    if(cmd==='work'&&['resume','dismiss'].includes(action))options.challenge=tail[0]
    if(cmd==='work'&&action==='forward')options.channel=tail[0]
    if(cmd==='plan'&&action==='add')options.steps=args.slice(1)
    if(cmd==='thread'&&action==='policy')options={compact:Number(id),rotate:Number(tail[0])}
    const result=await request(home,cmd,{action,id,session:flags.session||'main',options})
    return console.log(JSON.stringify(result,null,flags.json?0:2))
  }
  if (cmd === 'telegram') {
    const [action, id] = args
    if (action !== 'bind' && allowed.telegram.some(k => flags[k])) throw new Error('Binding options require telegram bind.')
    if (args.length === 1 && ['bind', 'unbind'].includes(action)) return print(await configureTelegram(home, action, flags))
    if (args.length !== (action === 'retry' ? 2 : 1) || !['retry', 'queue'].includes(action)) {
      throw new Error('Expected telegram bind, unbind, queue, or retry ID. See --help.')
    }
    const current = await status(home)
    if (!current.telegram) throw new Error('Start a bound service first.')
    if (action === 'queue') return print(current.telegram)
    return print(await request(home, 'telegram.retry', { id: Number(id) }))
  }
  if (cmd === 'status') return print(await status(home))
  if (cmd === 'stop') {
    if ((await registration(home)).installed) return print(await manage(home, 'stop'))
    const current = await status(home)
    if (current.state === 'stopped') return print(current)
    return print(await stopAndWait(home))
  }
  if (cmd === 'init') {
    if ((flags.auth && flags['key-stdin']) || (flags.auth && !['env', 'none'].includes(flags.auth))) {
      throw new Error('Choose --auth env, --auth none, or --key-stdin.')
    }
    const profile = await initialize(home, flags, async config => {
      if (process.stdin.isTTY) throw new Error('Pipe a key to stdin. Interactive input would display it.')
      const key = await input(16384)
      if (!key || /[\r\n]/.test(key)) throw new Error('Expected one API key.')
      const core = new Core(home, config)
      try { await core.bootstrap(key) } finally { await core.close() }
    })
    return print({ state: 'initialized', home, ...profile })
  }

  if (cmd === 'start') {
    if ((await registration(home)).installed) {
      if (flags.foreground) throw new Error('Uninstall the Windows service before starting in foreground mode.')
      return print((await manage(home, 'start')).agent)
    }
    if (flags.foreground) return supervise(home, print)
    return print(await start(home))
  }
  const running = await status(home)
  if (cmd === 'doctor') {
    await load(home)
    await access(binary, constants.X_OK).catch(() => { throw new Error('Missing runtime. Run npm run build or reinstall.') })
    if (running.state !== 'ready') throw new Error('Service ' + running.state + '. Run opencot-agent start.')
    const checks = await request(home, 'doctor')
    if (flags.probe) {
      const turn = await request(home, 'chat', { session: 'probe-' + randomUUID(), prompt: 'Reply with PONG.' })
      checks.probe = 'answered'
      checks.runId = turn.runId
    }
    return print(checks)
  }
  if (running.state !== 'ready') throw new Error('Service ' + running.state + '. Run opencot-agent start.')
  const session = flags.session || 'main'
  const send = async prompt => {
    if(flags.execute&&!flags.json)console.error('如需审批，请在本机控制台打开对应会话，或从另一个终端执行 work status --session '+session)
    const result=await request(home,'chat',{session,prompt,execute:flags.execute})
    if(!flags.json&&result.execution)console.error(JSON.stringify(result.execution,null,2))
    print(result)
  }
  if(flags.execute&&!args.length&&process.stdin.isTTY)throw Error('请指定这一次的执行目标。')
  if (args.length) return send(args.join(' '))
  if (!process.stdin.isTTY) return send(await input(100000))
  if (flags.json) throw new Error('Supply a prompt or pipe text for --json.')
  const rl = createInterface({ input: process.stdin, output: process.stdout })
  console.log('OpenCoT Agent · ' + session + ' · /exit to disconnect')
  try {
    for (;;) {
      const line = (await rl.question('> ')).trim()
      if (line === '/exit' || line === '/quit') break
      if (line) await send(line)
    }
  } finally { rl.close() }
}

main().catch(e => {
  const message = e.code === 'ERR_INVALID_URL' ? 'Invalid --base-url.' : e.message
  console.error(process.argv.includes('--json') ? JSON.stringify({ error: message }) : 'opencot-agent: ' + message)
  process.exitCode = 1
})
