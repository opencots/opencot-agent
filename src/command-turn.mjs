// SPDX-License-Identifier: MIT
// Host-only projection. Never serialize the command result object itself:
// setup challenges, routes, grants and model credentials are not chat text.
export const commandLabels=Object.freeze({
  supervisor:'客服授权',
  owner:'主人与记忆',model:'会话模型',plugin:'插件与渠道',folder:'工作目录',
  project:'项目',fleet:'节点',computer:'电脑操作','phone-computer':'手机电脑操作',goal:'后台目标',tool:'工具结果',thread:'会话管理'
})

export function commandTurn(prompt,result){
  if(typeof prompt!=='string'||!prompt.trim()||typeof result?.reply!=='string'||
     typeof result.control!=='string'||!/^[a-z][a-z0-9_-]{0,39}$/.test(result.control))
    throw Error('本机指令记录不完整。')
  return {kind:result.control,prompt,reply:result.reply}
}

// The caller supplies a stable scoped message handle for each side. Newer
// messages come first here, just like a backwards history cursor.
export function* commandMessages(row,handle){
  const control=row.kind
  const label=Object.hasOwn(commandLabels,control)?commandLabels[control]:'本机指令'
  for(const role of ['assistant','user']){
    yield {id:handle('command:'+row.id+':'+role),role,text:role==='user'?row.prompt:row.reply,
      at:row.at,control,label}
  }
}
