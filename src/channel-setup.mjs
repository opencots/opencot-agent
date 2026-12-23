// SPDX-License-Identifier: MIT
// Shipped with the host. Remote manifests cannot add verbs, permissions or fields.
const owner=(label)=>({key:'owner',label:'本人 '+label})
const secret=(key,label)=>({key,label,secret:true})
export const guides={
  'adapter-telegram':{aliases:['telegram','电报','telegram私聊','adapter-telegram'],mode:'form',help:'请使用没有 Webhook 的独立机器人。仅限主人文字私聊，不提供内置机器人的远程审批。',fields:[secret('botToken','Bot Token'),owner('数字 ID')]},
  wechat:{aliases:['个人微信','微信','wechat','weixin','微信个人号'],mode:'qr',help:'本人用微信扫码。只接收绑定主人的私聊，支持文字收发。'},
  wecom:{aliases:['企业微信','企微','wecom','微信企业版'],mode:'form',help:'在企业微信智能机器人中开启长连接。仅限本人私聊。',fields:[{key:'botId',label:'Bot ID'},secret('secret','Secret'),owner('User ID')]},
  feishu:{aliases:['飞书','feishu','飞书机器人'],mode:'form',help:'在飞书开放平台启用机器人和长连接，订阅 im.message.receive_v1。仅限本人私聊。',fields:[{key:'appId',label:'App ID'},secret('appSecret','App Secret'),owner('Open ID')]},
  dingtalk:{aliases:['钉钉','钉钉机器人','dingtalk'],mode:'form',help:'在钉钉开放平台启用企业内部机器人和 Stream 模式。仅限本人私聊。',fields:[{key:'clientId',label:'Client ID'},secret('clientSecret','Client Secret'),owner('Staff ID 或 senderId')]},
  loopback:{aliases:['本地回环','回环','loopback'],mode:'demo',help:'使用本地演示身份，不向外部平台投递。'},
  browser:{aliases:['浏览器','浏览器阅读','browser'],mode:'tool',help:'读取公开网页。交互操作仍须单独授权。'},
  search:{aliases:['联网搜索','网络搜索','搜索','search'],mode:'tool',help:'通过 GitHub 和 Wikipedia 查询公开信息。'},
  tools:{aliases:['文本工具','文本处理','tools'],mode:'tool',help:'在本机统计字数、处理 JSON 或计算 SHA-256。'},
  computer:{aliases:['电脑操作','电脑控制','noca','computer'],mode:'tool',help:'可选 NOCA 适配器。仍需单独配置控制器及操作授权。'}
}

const normalize=s=>s.normalize('NFKC').toLowerCase().replace(/[\s，,。.!！?？~～]/gu,'')
const byName=new Map(Object.entries(guides).flatMap(([id,g])=>g.aliases.map(s=>[normalize(s),id])))
const names=[...byName.keys()].sort((a,b)=>b.length-a.length).join('|')
const verb='重新绑定|重新配置|更换|换绑|重绑|重新登录|重新扫码|重新连接|重连|检查一下|检查|检测|诊断|查看|更新|升级|安装并连接|安装并启用|安装|装上|装|添加|开通|启用|启动|打开|连接|连上|连|接入|接上|配置|设置|绑定|绑定到|登录|关联|对接|install|enable|connect|setup|check|update'
const fillers='(?:一下子?|上|一?个|到|我的|这个|一下我的|本人|下|上我的|了|的|名为|用|我)?'
const type='(?:(?:的)?(?:机器人|消息|聊天)?(?:plugin|适配器|插件|通道|渠道|平台|工具|能力|账号|帐号|服务|通知|功能))?'
const prefix='^(?:请问|麻烦你|麻烦|请|能否|能不能|能|可不可以|可以|想|我要|我想要|我想|我需要|现在|你|帮我|给我|为我|帮忙|直接|先|自动|一下|把|将|please|我的){0,8}'
const ending='(?:到这里|到当前实例|到智能体|吧|吗|呢|好吗|谢谢|一下|可以吗|行吗|起来|上){0,3}$'
const command=new RegExp(prefix+'('+verb+')'+fillers+'(?:我的|一个|个)?('+names+')'+type+ending,'u')
const reverse=new RegExp(prefix+'('+names+')'+type+'(?:给我|帮我|的)?('+verb+'|状态|是否正常|连上了吗|为什么收不到消息|怎么收不到消息|无法连接|连不上)'+ending,'u')
export function setupIntent(input){
  if(typeof input!=='string'||input.length>128||/[\r\n]/.test(input))return
  const s=normalize(input)
  if(/^(?:查看|列出|检查|看看|帮我看看|帮我检查)?(?:有哪些|哪些|所有|可用|已安装的)?插件(?:更新|可以更新|需要升级|有更新|能升级|状态|健康状态|有没有更新)$/.test(s))return {action:'inventory'}
  const a=command.exec(s),b=!a&&reverse.exec(s)
  if(!a&&!b)return
  const [,v,name]=a||[null,b[2],b[1]]
  const id=byName.get(name)
  if(/^(检查|诊断|查看|检测|check|状态|是否|为什么|怎么|无法|连不上|连上了吗)/.test(v))return {id,action:'check'}
  if(/^(更新|升级|update)$/.test(v))return {id,action:'update'}
  if(/^(重|更换|换绑)/.test(v)&&!['重新连接','重连'].includes(v))return {id,action:'rebind'}
  if(/^(?:打开|启动|启用|enable)$/.test(v)&&!/(插件|渠道|工具|通道|服务|功能|能力)/.test(s)&&!['enable'].includes(v))return
  return {id,action:'connect'}
}
