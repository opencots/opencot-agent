// SPDX-License-Identifier: MIT
// Deterministic intent only. The host authorizes the source, validates paths
// and selects from its own directory registry. No model output is accepted.
const unquote=s=>s.trim().replace(/^["“‘'`]|["”’'`]$/gu,'').trim()
const here=/^(?:这个|该|当前|本|当前的|这个目录|当前目录|这个项目|当前项目)?$/u

export function folderIntent(input){
  if(typeof input!=='string'||input.length>1600||/[\r\n\0]/.test(input))return
  const text=input.trim().replace(/[。！？!?]+$/u,'').trim()
    .replace(/^(?:麻烦|请)?(?:你)?(?:帮我|给我|为我)?\s*/u,'')
  const approval=text.match(/^(确认|取消)工作目录\s+([a-f0-9]{12})$/u)
  if(approval)return {action:approval[1]==='确认'?'accept':'dismiss',key:approval[2]}
  const query=text.replace(/\s+/gu,'')
  if(/^(?:看看|看一下|看下|查看|查询|列出|显示|列一下|告诉我|列出一下)?(?:你|我|我们)?(?:现在|当前|已经|目前)?(?:都)?(?:的)?(?:已添加的|绑定的)?(?:有哪些|有什么|有几个|所有|全部)?(?:工作目录|工作区目录|工作区|项目目录)(?:列表|有哪些|在哪|是哪个|是什么|有几个|有哪些目录|路径|清单|目录列表)?$/u.test(query)
    ||/^(?:现在|当前|这个会话|本会话)(?:用的|绑定的|使用的)?(?:是)?(?:哪个|哪个工作|什么工作)目录$/u.test(query))return {action:'list'}
  if(/^(?:取消|解除|清除|重置)(?:(?:当前|本|这个)会话的?)?(?:工作区目录|工作目录|工作区|目录|项目)?绑定$|^(?:跟随|恢复|切回|切换到|使用)(?:实例)?默认(?:目录|工作目录|工作区|设置)?$/u.test(query))
    return {action:'reset'}
  if(/^(?:切回|切换到|使用|切到)基础(?:目录|工作目录|工作区)$/u.test(query))return {action:'base'}

  const suffix=/(?:\s*[，,]\s*(?:并且|并|然后|同时|再)?|\s*(?:并且|并|然后|同时|再|后))\s*(?:立即|直接)?(?:使用|启用|切换过来|切换过去|切过去|切换到该目录|设为当前工作目录)(?:它|该目录|这个目录)?$/u
  const body=text.replace(suffix,'').trim()
  const add=body.match(/^(?:把|将)\s*(.+?)\s*(?:加入|添加|加)(?:到|为)?(?:你的|我的|当前|本次)?(?:工作区目录|工作目录|工作区|项目目录|进去|进来)$/u)
  const reverse=body.match(/^(.+?)\s+把(?:它|这个|这个目录)\s*(?:加入|添加|加)(?:到)?(?:你的|我的)?(?:工作区目录|工作目录|工作区|进去)$/u)
  const cmd=body.match(/^(新建|创建|添加|加入)(?:一个)?(?:工作区目录|工作目录|工作区|项目目录)\s*[:：]?\s*(.+)$/u)
  if(add||reverse||cmd)return {
    action:!cmd||['添加','加入'].includes(cmd[1])?'add':'create',
    path:unquote(add?.[1]||reverse?.[1]||cmd[2]),use:body!==text
  }
  const change=text.match(/^(?:将|把)?(?:(?:这个|当前|本)会话(?:的)?)?(?:切换到|切到|切回|使用|绑定工作目录到|绑定到?|切换(?:工作目录|工作区|项目)(?:到|为)?|(?:工作目录|工作区)(?:切换到|改为|设为|绑定到))\s*[:：]?\s*(.+)$/u)
  if(change){
    const target=change[1].trim()
    const path=/^(?:[a-z]:[\\/]|\/)/i.test(unquote(target))
    const suffix=target.match(/^(.+?)\s*(?:这个|的)?(?:项目|工作区目录|工作目录|工作区)$/u)
    const name=unquote(path?target:suffix?.[1]||target.replace(/^(?:项目|工作区目录|工作目录|工作区)(?:\s+|[:：]\s*)/u,''))
    if(name&&!here.test(name))return {action:'switch',name,explicit:name!==unquote(target)||/工作目录|工作区|绑定|切换项目/u.test(text)}
  }
  // Avoid consuming the project tracker and memory queries.
  if(/^(?:查看|看看|看下)项目(?:进度|交接|列表)/u.test(text))return
  const read=text.match(/^(?:分析|了解|介绍|梳理|看看|看一看|看下|查看|解读)(?:一下|下)?\s*(.+)$/u)
  const title=read?.[1]?.split(/[，,。；;]/,1)[0].trim()||text
  const subject=title.replace(/^(?:当前工作目录|工作目录|工作区)\s+/u,'').replace(/(?:主要)?(?:是做什么的|是干什么的|是干啥的|是干嘛的|做什么的|是做什么用的|有什么功能|做了什么)$/u,'').trim()
  if(!read&&subject===text)return
  const match=subject.match(/^(?:(.+?)\s*(?:这个|的)?项目|项目(?:\s+|[:：]\s*)(.+?))(?:的?(?:结构|用途|架构|代码|目录|功能|内容|概况|进度))?$/u)
  const path=/^(?:[a-z]:[\\/]|\/)/i.test(unquote(subject))
  const name=unquote(path?subject:match?.[1]||match?.[2]||subject)
  if(here.test(name)||name==='项目'||name.length>1024)return
  return {action:'inspect',name,explicit:!!match}
}
