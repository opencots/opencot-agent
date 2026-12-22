// SPDX-License-Identifier: MIT
// Untrusted output. Clients only offer ordinary reply text, never actions.
export const questionHint='When a clarification with choices is necessary, end with a fenced opencot-question JSON block on separate lines: {"question":"…","choices":["…","…"]}. Use 2 to 6 plain short options. Never use this for permissions or authorization.'
export function question(text){
  if(typeof text!=='string')return
  const match=/(?:^|\n)```opencot-question\r?\n([^\n]{1,1500})\r?\n```\s*$/u.exec(text)
  if(!match)return
  try{
    const obj=JSON.parse(match[1])
    const plain=(s,max)=>typeof s==='string'&&s.trim()===s&&s.length&&s.length<=max&&!/[\p{C}]/u.test(s)
    if(!plain(obj.question,240)||!Array.isArray(obj.choices)||Object.keys(obj).length!==2||
      obj.choices.length<2||obj.choices.length>6||new Set(obj.choices).size!==obj.choices.length||
      !obj.choices.every(s=>plain(s,80)))return
    return {title:obj.question,choices:obj.choices,body:text.slice(0,match.index).trimEnd()}
  }catch{return}
}
