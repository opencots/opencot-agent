// SPDX-License-Identifier: MIT
// Display-only receipt. Never forward tool arguments, output or host paths.
const tools=new Map(Object.entries({
  work_text:'读取项目',work_plan:'任务计划',work_create:'新建文件',work_replace:'修改文件',
  work_check:'检查文件',work_command:'运行命令',work_browser:'浏览器',work_search:'搜索'
}))
const states=new Map(Object.entries({
  verified:'已验证',failed:'失败',denied:'已拒绝',running:'进行中',completed:'完成',
  planned:'已规划',cancelled:'取消',approved:'已批准',pending:'等待确认',written:'已写入'
}))
export function toolEvidence(events,project=false){
  if(!Array.isArray(events))return []
  return events.slice(0,24).map(event=>{
    const {tool,status,source}=event||{}
    const name=tool==='work_text'&&!project?'文本工具':tools.get(tool)||'工具'
    const result=states.get(status)||'见任务回执'
    const file=project&&tool==='work_text'&&status==='completed'&&typeof source==='string'&&
      source.length<=512&&/^[\p{L}\p{N}_@ +./\\-]+$/u.test(source)&&
      !/^[\\/]/.test(source)&&!source.split(/[\\/]/).some(s=>s.startsWith('.')||!s)
    return file?{name,result,path:source}:{name,result}
  })
}
