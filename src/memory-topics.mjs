// SPDX-License-Identifier: MIT
// Offline concept matching. No additional model, embeddings or network access.
import {createHash} from 'node:crypto'

const concepts=[
  '数据库 资料库 database databases db sql sqlite mysql postgresql',
  '迁移 搬迁 转移 migrate migration moving',
  '升级 更新 upgrade update', '版本 版号 version',
  '上线 发布 发版 上架 部署 投产 release rollout deploy deployment',
  '回退 回滚 撤回 rollback revert', '联调 对接 集成 integrate integration',
  '验收 验证 核验 测试 检测 test testing acceptance',
  '封面 主图 首图 cover thumbnail', '颜色 色调 配色 色彩 蓝色 绿色 黄色 红色 灰色 白色 黑色 紫色 橙色 粉色 color colour palette',
  '网页 页面 网站 站点 page website site',
  '模型 大模型 llm model', '登录 登陆 认证 login signin auth',
  '账号 帐号 账户 account', '额度 预算 费用 成本 花费 cost budget billing',
  '客户 顾客 client customer', '订单 订购 order purchase',
  '文档 说明书 手册 说明文档 docs documentation manual',
  '日报 周报 月报 汇报 报告 report reporting',
  '日历 日程 安排 行程 calendar schedule',
  '记忆 记住 偏好 memory preference', '通知 推送 提醒 alert reminder notification',
  '故障 异常 报错 问题 错误 bug error failure incident',
  '审批 批准 确认 approval approve', '性能 耗时 延迟 performance latency',
  '备份 快照 backup snapshot', '恢复 还原 restore recovery',
  '飞书 feishu lark', '微信 wechat', '钉钉 dingtalk', '电报 telegram'
].map(line=>line.split(' '))
const normalize=s=>s.normalize('NFKC').toLowerCase().trim().replace(/(\p{Script=Han})\s+(?=\p{Script=Han})/gu,'$1')
const boilerplate=/(?:接着|继续|接下来|帮我|跟进|上次|昨天|刚才|之前|前面|我们|进展|进度|情况|项目|决策|任务|工作|一下|怎么|什么|现在|那个|这个|完成|请问|关于|看看|继续做|事情|目前|如何|还有|最新|更新一下|(?:\b(?:continue|resume|please|last time|previous|task|the|on|of|our|project|and|what|is|it|again)\b))/giu
const declaration=/^(?:项目进度|项目|project|决策|已决定|我们决定|决定|decision|纠正|更正|修正|correction|思考方式|思维模式|pattern|偏好|工作偏好|preference|状态|state|当前任务)\s*[:：]\s*/iu
const title=s=>s.trim().replace(/^- +/,'').replace(declaration,'').trim()
export const topicId=(kind,key)=>createHash('sha256').update(kind+'\n'+key).digest('hex').slice(0,24)

// Give priority to a user-provided "subject: value". Keep the full phrase
// when no stable property can be identified, to avoid merging unrelated notes.
export function subjectOf(kind,note,subject){
  const explicit=subject&&normalize(subject)!==normalize(note)
  if(explicit)return normalize(subject)
  const text=normalize(title(note))
  if(!['project','decision','correction','pattern','state','preference'].includes(kind))return normalize(note)
  const pair=text.match(/^(.{2,60}?)\s*[:=|]\s*.+/u)
  if(pair)return pair[1].trim()
  const assignment=text.match(/^(.{2,60}?)(?:采用|改成|改为|改用|换成|使用|选用|设为|调整为|定为|切换到|\s+(?:uses?|use|switch to|change to)\s+)(.+)$/u)
  if(assignment){
    const target=assignment[2].match(/(封面|主图|主题|字体|背景|图标|配色|色调|颜色|模型|接口|平台|协议|框架|引擎|数据库|服务器|域名|端口|版本号)$/u)
    let prop=assignment[1].trim()
    if(target&&!prop.endsWith(target[1]))prop+=' '+target[1]
    return normalize(prop)
  }
  return text
}

const wordSet=s=>new Set(s.match(/[a-z0-9][a-z0-9._-]*/gu)||[])
export function features(text) {
  const norm=normalize(title(text)).replace(boilerplate,' ').slice(0,1500)
  const words=wordSet(norm)
  const terms=new Set([...words].filter(w=>w.length>=2))
  for(const m of norm.matchAll(/(?=([\p{Script=Han}]{2}))/gu))terms.add(m[1])
  const meanings=new Set()
  for(const [i,aliases] of concepts.entries()){
    if(aliases.some(term=>/^[a-z]/.test(term)?words.has(term):norm.includes(term)))meanings.add(i)
  }
  return {terms,meanings}
}
export function relevance(query,text,subject=''){
  const item=features(text+' '+subject)
  let literal=0,meaning=0
  for(const t of query.terms)if(item.terms.has(t))literal+=t.length>3?3:1
  for(const t of query.meanings)if(item.meanings.has(t))meaning++
  if(query.meanings.size>=2&&meaning===1&&literal<=2)return 0
  return literal+2*meaning
}
export function queryInfo(prompt){
  const data=features(prompt)
  return {...data,follow:/(继续|上次|刚才|接着|进展|昨天|resume|continue|last time)/iu.test(prompt),
    bare:!data.terms.size&&!data.meanings.size}
}
export function projectTitle(text,subject){
  return (subject||title(text)).replace(/\s+/g,' ').slice(0,80)
}
