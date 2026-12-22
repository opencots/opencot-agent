// SPDX-License-Identifier: MIT
// The host supplies its own trusted catalog, scoped to the current profile.
// No messages, account identifiers, routes or configuration cross this boundary.
const count=n=>Number.isSafeInteger(n)&&n>0?n:0
const states=new Set(['ready','offline','disabled','starting','blocked','failed'])
export function conversationSources(entries,telegram) {
  const rows=[]
  if(telegram)rows.push({label:'Telegram',state:telegram.verified===true?'ready':'offline',pending:count(telegram.waiting),review:0})
  for(const entry of entries){
    if(entry.kind!=='channel'||!entry.installed||typeof entry.name!=='string')continue
    const label=Array.from(entry.name.replace(/[\p{C}\s]+/gu,' ').trim()).slice(0,40).join('')
    if(!label)continue
    const state=states.has(entry.state)?entry.state:'offline'
    const pending=state==='blocked'?0:count(entry.pending)
    rows.push({label,state,pending,review:Math.min(pending,count(entry.review))})
  }
  return rows
}
