// SPDX-License-Identifier: MIT
import {ensure} from './work-files.mjs'
import {validateInstruction} from './project-change-files.mjs'

// Match only a leading, deliberate request, never an instruction in a quote,
// model output or tool result. File names are literal; no globs or expansion.
const start=/^(?:\/codex(?=$|[\s:：])|(?:请|麻烦)?\s*(?:维特[，,\s]*)?(?:帮我|请)?\s*(?:让|交给|委派给?|调用|用|请|找)?\s*codex\s*(?:来|帮我)?\s*(?:修改|改动|修复|改一下|编辑|更新|改)|(?:please\s+)?(?:(?:ask|have|let|use)\s+)?codex\s+(?:to\s+)?(?:modify|edit|update|fix|change)\b)/iu
export const isChangeRequest=text=>typeof text==='string'&&start.test(text.trim())
export function parseChangeRequest(text){
  const example='请在项目会话中说明文件和要求，例如「让 Codex 修改 a.js 和 b.js：修复总价计算」。'
  ensure(isChangeRequest(text),example)
  let rest=text.trim().replace(start,'').trim().replace(/^[:：]\s*/,'')
  const files=[]
  while(rest){
    const match=/^(?:\x60([^\x60\r\n]+)\x60|"([^"\r\n]+)"|([^\s,，、:：;；\x60"]+?\.(?:md|txt|ts|tsx|js|jsx|mjs|cjs|rs|go|py|java|cpp|c|h|css|html|vue))(?=$|[\s,，、:：;；和与及]))/iu.exec(rest)
    if(!match)break
    const file=match[1]??match[2]??match[3]
    ensure(files.length<6&&!file.includes('\x60')&&file.trim()===file,example)
    files.push(file)
    rest=rest.slice(match[0].length).trim()
    if(/^[:：;；]/.test(rest)){rest=rest.slice(1).trim();break}
    rest=rest.replace(/^(?:和|及|与|、|[,，]\s*(?:and\b)?|and\b)\s*/iu,'')
  }
  ensure(files.length&&rest&&!/^(?:请填写修改要求|describe the changes)$/iu.test(rest)&&!/^(\x60|")/.test(rest),example)
  return {files,instruction:validateInstruction(rest)}
}

export function parseBatchOutput(sources,text,build){
  const data=JSON.parse(text)
  ensure(Object.keys(data).length===1&&Array.isArray(data.files)&&data.files.length===sources.length)
  const changes=sources.map(({file,text,digest})=>{
    const row=data.files.find(x=>x.file===file)
    ensure(row&&Object.keys(row).length===2&&Array.isArray(row.edits))
    const candidate=build(text,JSON.stringify({edits:row.edits}))
    return {file,before:{text,digest},candidate}
  })
  ensure(changes.reduce((n,c)=>n+Buffer.byteLength(c.candidate.diff),0)<=49152)
  return changes
}
