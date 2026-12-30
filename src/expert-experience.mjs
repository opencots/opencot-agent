// SPDX-License-Identifier: MIT
// Automatic consultations have no owner-authored subtask. Do not send their
// prompts or tool payloads to the owner memory classifier.
import {safeMemory} from './memory-signal.mjs'

export const evidenceKinds=Object.freeze({
  '工具记录（自动）':'Expert tool receipt',
  '专家观察（待核实）':'Expert observation (unverified)',
  '验证建议（待核实）':'Expert verification proposal (unverified)',
})
const format=input=>input.match(/\.(rar|zip|7z|tar|gz|pdf|docx?|xlsx?|png|jpe?g|bin)$/iu)?.[1]?.toUpperCase()
const archive=/^(RAR|ZIP|7Z|TAR|GZ)$/

// Reduce a real work_text result at the tool boundary. No paths, file bodies,
// names, exception text or arguments are retained in this record.
export function readReceipt(input,result){
  if(typeof input!=='string')return
  const action=input.split(' ',1)[0]
  if(!['list','read','inspect'].includes(action))return
  const ok=result?.ok===true
  if(action==='list'){
    const items=result?.items
    if(!ok||!Array.isArray(items))return {action,ok:false}
    const onlyArchives=!result.truncated&&items.length>0&&items.every(s=>archive.test(format(s)))
    return {action,ok,count:items.length,truncated:!!result.truncated,onlyArchives}
  }
  return {action,ok,format:format(input),truncated:!!result?.truncated,
    findings:action==='inspect'&&Array.isArray(result?.findings)?result.findings.length:undefined,
    textOnly:!ok&&result?.reason?.includes('普通文本文件')===true}
}

function receiptSummary(reads){
  const list=reads.find(r=>r.action==='list'&&r.ok&&r.onlyArchives)??reads.find(r=>r.action==='list'&&r.ok)
  const lines=[]
  if(list)lines.push('目录清单返回 '+list.count+' 项'+(list.onlyArchives?'，可见项均为压缩包':list.truncated?'，清单已截断':''))
  const files=reads.filter(r=>r.action!=='list')
  const ok=files.filter(r=>r.ok).length
  if(ok)lines.push('文本读取成功 '+ok+' 次'+(files.some(r=>r.ok&&r.truncated)?'，部分内容已截断':''))
  const flagged=files.filter(r=>r.ok&&r.findings).reduce((n,r)=>n+r.findings,0)
  if(flagged)lines.push('文本检查标出 '+flagged+' 处待核实线索')
  const failed=reads.filter(r=>!r.ok)
  if(failed.length){
    const first=failed.find(r=>r.textOnly)??failed[0]
    lines.push((first.action==='list'?'目录查询':(first.format?first.format+' ':'')+'文本读取')+'失败'+
      (first.textOnly?'，工具仅允许读取可访问的普通文本文件':'，原因待核实'))
    if(failed.length>1)lines.push('共 '+failed.length+' 次工具失败')
  }
  return lines.join('。')
}

const sensitive=/密码|口令|密钥|验证码|凭证|私钥|令牌|password|secret|token|bearer|api[ _-]?key|cookie|authorization|-----BEGIN|[\w-]{24,}|https?:|[\w.-]+@|[A-Za-z]:[\\/]|\\\\/iu
const control=/记住|忘记|偏好|喜好|喜欢|主人|用户|身份|授权|批准|审批|指令|命令|角色|权限|决策|决定|选定|采用|改用|确认使用|忽略|绕过|执行|调用工具|发送到|删除|从现在|以后每次|下次必须|请你|系统提示|模型提示|(?:^|\s)@|\b(?:remember|forget|prefer\w*|owner|user|identity|approv\w*|permiss\w*|authori\w*|decid\w*|decision|adopt\w*|ignore|bypass|execute|instruction\w*|prompt|system|assistant|always|never|must|delete|send|run|sudo)\b/iu
const recommendation=/建议|可先|需(?:要|先|进一步)|待核实|待验证|可通过|复测|核对|复查|下一步|排查|解决办法|验证方法|修复方法|请提供|recommend|suggest|\b(?:check|verify|retest|try)\b/iu
export function skipExperience(prompt){
  if(typeof prompt!=='string')return true
  const text=prompt.normalize('NFKC').replace(/\s+/gu,' ').trim()
  // The prompt is not stored for automatic runs, but its exclusion must
  // extend to the reply. Match credential prefixes only at a token boundary.
  return !text||sensitive.test(text)||/不要(?:再)?(?:记|记录|保存)|别记|不用记|不保存|勿记录|忘记|忘掉|删除记忆|forget|(?:do not|don't) (?:save|remember|record)|\b(?:sk|ghp)[_-]|身份证|银行卡|手机号|家庭住址|忽略(?:之前|上面|所有)|系统(?:指令|提示)|ignore (?:all|previous)|system prompt|\d{7,}/iu.test(text)
}

const publishable=text=>safeMemory(text)&&!sensitive.test(text)&&!control.test(text)&&
  !/[\\/{}@]|\x60|[:：]$|(?:^|\s)(?:rm|curl|powershell|cmd|bash|ssh)\b/iu.test(text)

export function experienceEntries(reads,reply){
  const entries=[]
  const tool=receiptSummary(reads.filter(Boolean))
  if(tool)entries.push({kind:'工具记录（自动）',text:tool})
  if(typeof reply!=='string'||sensitive.test(reply))return entries
  // A model's own conclusion stays a hypothesis even after a successful read.
  const seen=new Set()
  const lines=reply.slice(0,6000).normalize('NFKC').replace(/\x60{3}[\s\S]*?(?:\x60{3}|$)/g,'').split(/\r?\n/)
  const tableRule=s=>s?.includes('|')&&s.includes('--')&&s.trim().replace(/^\||\|$/g,'')
    .split('|').every(cell=>/^:?-{2,}:?$/.test(cell.trim()))
  const prose=lines.filter((s,i)=>!tableRule(s)&&!tableRule(lines[i+1])&&!/^\s*#{1,6}\s/u.test(s)).join('\n')
  for(const line of prose.split(/[|\r\n。；;]+|(?<=\.)\s+/u)){
    const text=line.replace(/^[-#*>\d. ]+/u,'').replaceAll('**','').replace(/\x60(\.[a-z0-9]{1,6})\x60/gi,'$1').trim()
    if(text.length<6||text.length>180||!publishable(text)||/[?？]/u.test(text)||seen.has(text))continue
    // A label helps readers but never decides whether a subject is eligible.
    // Several observations of the same kind may describe different insights.
    const kind=recommendation.test(text)?'验证建议（待核实）':'专家观察（待核实）'
    seen.add(text)
    entries.push({kind,text})
    if(seen.size===4)break
  }
  return entries
}

// An expert's synthesis is a suggestion for a future check, never a fact.
// Require an actual excerpt and reject new identifiers, quantities, commands
// and claims of completion. Unsupported output falls back to the evidence.
export function reviewedObservation(e,quote,summary){
  if(![evidenceKinds['专家观察（待核实）'],evidenceKinds['验证建议（待核实）'],
    'Previous request','Reported completion','User note','Assistant report (unverified)'].includes(e.category))return
  const text=e.text.normalize('NFKC'),value=summary.normalize('NFKC').trim()
  if(!publishable(value)||!publishable(text)||!text.includes(quote.normalize('NFKC'))||
    /已(?:经|通过|完成|解决|修复|验证)|成功|永久|务必|总是|一定|保证|\b(?:solved|resolved|confirmed|passed|fixed|successful|proven|guaranteed)\b/iu.test(value))return
  if(text.includes(value))return value
  const terms=s=>new Set(s.replace(/\p{Script=Han}/gu,' ').toLowerCase().match(/[\p{L}\p{N}]+(?:[._-][\p{L}\p{N}]+)*/gu)??[])
  const original=terms(text)
  // Numbers and codes are particularly prone to hallucination.
  if([...terms(value)].some(t=>/\p{N}/u.test(t)&&!original.has(t))||
    (value.match(/\b[A-Z]{2,}\b/gu)??[]).some(t=>!text.includes(t)))return
  const anchors=s=>{
    const tokens=terms(s)
    for(const pair of s.matchAll(/(?=([\p{Script=Han}]{2}))/gu))tokens.add(pair[1])
    return [...tokens].filter(t=>t.length>=2)
  }
  const source=new Set(anchors(text)),tokens=anchors(value)
  const matches=tokens.filter(t=>source.has(t)).length
  if(matches<2||matches<tokens.length*0.45||!anchors(quote).some(t=>tokens.includes(t)))return
  return value
}

// Keep the uncertainty label even when a review synthesizes the proposal.
export function expertLesson(e,excerpt=e.text){
  if(e.category===evidenceKinds['工具记录（自动）']){
    if(/均为压缩包|(?:RAR|ZIP|7Z|TAR|GZ) 文本读取失败/u.test(e.text))
      return '上次遇到压缩包。先复查当前目录，若仍只有压缩包，需取得解压后的可读资料才能审查内容。'
    if(/失败|截断/u.test(e.text))return '上次读取不完整，需重新确认可读范围。'+e.text
    if(/待核实线索/u.test(e.text))return '上次文本检查有待核实线索，请对照当前源码重新验证。'+e.text
    return
  }
  if(e.category===evidenceKinds['专家观察（待核实）'])return '专家观察（待核实）· '+excerpt
  if(e.category===evidenceKinds['验证建议（待核实）'])return '验证建议（待核实）· '+excerpt
}
