// SPDX-License-Identifier: MIT
// This process receives counts and a fixed topic vocabulary, never raw
// messages, tokens, owner contacts, storage handles or model credentials.
process.once('message',({days})=>{
  const result=[]
  for(const {day,tags,changes} of days){
    const ordered=Object.entries(tags).sort((a,b)=>b[1]-a[1]||a[0].localeCompare(b[0]))
    const topics=ordered.slice(0,5).map(([tag,count])=>tag+'（'+count+'）')
    const note=[topics.length?'主要话题：'+topics.join('、'):'没有新的话题标签。',
      changes?'记忆变化 '+changes+' 次，详情见变更记录。':'暂无新增或修订记录。'].join('\n')
    result.push({day,note})
  }
  process.send(result,()=>process.disconnect())
})
