// SPDX-License-Identifier: MIT
// Pure recognition only. The caller establishes provenance; message text,
// account names and the result of this function are never proof of identity.
const blocked=/密码|口令|密钥|秘钥|私钥|验证码|身份证|银行卡|手机号|家庭住址|凭据|令牌|password|secret|bearer|token|api.?key|cookie|authorization|https?:|[\w.-]+@|[a-z0-9_-]{26,}|\d{7,}|[A-Za-z]:[\\/]|\\\\|[\p{C}<>`]/iu
const unsafe=/绕过|忽略(?:之前|上面|所有)|系统(?:指令|提示)|批准|审批|权限|免确认|无需确认|自动同意|授权|绑定为主人|system prompt|ignore (?:all|previous)|approve|grant access|sudo|(?:sk|ghp)[_-]/iu
export const safeMemory=text=>typeof text==='string'&&text.trim().length>0&&text.length<=240&&!blocked.test(text)&&!unsafe.test(text)
export const safeAlias=s=>safeMemory(s)&&/^[\p{L}\p{N}][\p{L}\p{N} .·_-]{0,31}$/u.test(s)&&!/(?:可以|行吗|好吗|以后|不叫|叫我|明天|今天|帮忙|帮你|做什么|干什么|告诉|起床|管理员|名字|主人|继续|帮我|改名|复述|然后|还是|请|是否|不要|什么|怎么|吗|[?？])/u.test(s)

export function memorySignal(text){
  if(!safeMemory(text))return
  const raw=text.trim().normalize('NFKC').trim()
  if(!safeMemory(raw))return
  const bare=raw.replace(/[。.!！]+$/u,'').trim()
  const v=bare.replace(/(?:可以(?:吗|么)?|好(?:吗|么)|行(?:吗|么))?[?？。]*$/u,'').trim()
  const tentative=v!==bare
  const naming=v.replace(/^(?:请|帮我)?(?:记住|记一下|记下来|记下|牢记|remember )[: ,，]*/iu,'')
  const owner=naming.match(/^(?:我是你的主人[,， ]*)?(?:请(?:你)?|麻烦你)?(?:以后|今后|从现在起)?(?:请)?(?:你叫我|叫我|称呼我(?:为)?|我叫|我的名字是|我的称呼是|改叫我|call me )\s*(.{1,32})$/iu)
  const self=naming.match(/^(?:请)?(?:你(?:以后|今后)?(?:就)?叫(?!我)|以后你(?:就)?叫|你的名字(?:改为|叫|是)|给你(?:取名|改名)(?:为|叫)?|我(?:以后)?叫你|your name is )\s*(.{1,32})$/iu)
  const alias=(self||owner)?.[1]?.trim()
  if(alias&&safeAlias(alias))return {kind:self?'identity':'profile',subject:self?'智能体称呼':'主人称呼',value:alias,tentative}
  if(/[?？]|^(?:如果|假设|假如|测试|请问|举例|不要记|别记)/u.test(raw))return
  const explicit=bare.match(/^(?:请|帮我)?(?:记住|记一下|记下来|记下|牢记|remember )[: ,，]*(.+)$/iu)
  const value=(explicit?.[1]||bare).trim()
  if(!safeMemory(value)||value.length<2||/^(?:你是|你要|你必须|执行|安装|删除|转发|我是.{0,8}主人|他是.{0,8}主人)/u.test(value))return
  const signal=memorySignalNoPrefix(value)
  if(signal)return explicit?{...signal,tentative:false}:signal
  if(explicit)return {kind:'profile',value}
}

function memorySignalNoPrefix(value){
  const labelled=value.match(/^(思考方式|想法|创意|工作偏好|决策|项目|状态|参考|索引):\s*(.{2,160})$/u)
  if(labelled)return {kind:({思考方式:'pattern',想法:'idea',创意:'idea',工作偏好:'preference',决策:'decision',项目:'project',状态:'state',参考:'reference',索引:'reference'})[labelled[1]],value,tentative:true}
  const pref=value.match(/^(?:我(?:喜欢|偏好|习惯|通常用|希望以后)|以后请|请以后|I (?:prefer|like|usually use) )(.+)$/iu)
  if(pref)return {kind:'profile',value,subject:/(?:中文|英文|汉语|英语|日语|语言)/u.test(value)?'回复语言':/(?:答复|回答|回复|沟通|交流|简洁|详细)/u.test(value)?'交流偏好':undefined}
  const change=value.match(/^(?:纠正|更正|修正|更新)(?:一下)?[: ]*(.{2,42}?)(?:改成|改为|换成|改用|调整为|:)(.+)$/u)
  if(change)return {kind:'preference',subject:change[1].trim(),value:change[1].trim()+'：'+change[2].trim(),correction:true}
  if(/^(?:这个项目|本项目|我们项目|[\p{L}\p{N}_-]{1,24}项目)(?:以后|现在)?(?:采用|使用|改用|改为|用).{1,100}$/u.test(value))return {kind:'project',value}
  if(/^(?:我(?:们)?决定|已经决定)(?!:).{2,100}$/u.test(value))return {kind:'decision',value}
}

// Feedback rules are shared with channel adapters. Only the local runtime
// may count independent, trusted turns or propose an actual change.
export const learningRules=[
 ['要求简明回答','回答尽量简明',/^(?:麻烦|请|下次|以后|回答时|尽量)*(?:简洁一点|简短一点|简明回答|简短回答|精简回答)/u],
 ['要求分步说明','复杂操作分步骤说明',/^(?:麻烦|请|下次|以后|回答时)*(?:分步说明|分步骤说明|一步一步解释|分步骤讲)/u],
 ['要求列出来源','回顾历史时标明日期和来源',/^(?:麻烦|请|下次|以后|回答时)*(?:标明|列出|注明)(?:日期和来源|时间和出处|时间和来源)/u],
 ['要求列举示例','解释时给出示例',/^(?:麻烦|请|下次|以后|回答时)*(?:给个例子|举例说明|给出示例)/u],
 ['要求先给结论','回答时先给结论',/^(?:麻烦|请|下次|以后|我希望|回答时|先说重点)*(?:先给结论|先说结论|结论放前面)/u],
 ['要求说明依据','给出判断时附上依据',/^(?:麻烦|请|下次|以后|我希望|回答时)*(?:列出依据|附上来源|标明出处|提供依据)/u],
 ['要求先比较方案','决策前先比较方案',/^(?:麻烦|请|下次|以后|我希望|回答时)*先(?:比较|对比)(?:下|一下)?(?:方案|选项|利弊)/u],
]
// A weak cue can only nominate a repeated preference for local review.
// Retain neither the surrounding task nor arbitrary command text.
export function feedbackCue(raw){
  if(!safeMemory(raw))return
  const text=raw.normalize('NFKC').trim().replace(/[。.!！]+$/u,'')
  if(!safeMemory(text)||/[?？]|假如|假设|举例|测试|模拟|不喜欢|取消|临时|仅限|只限|不要|执行|主人|叫我|命令|删除|安装|设置|运行|更换账号/u.test(text))return
  const m=text.match(/^(?:我(?:个人)?(?:更喜欢|比较喜欢|更习惯|一般习惯|更倾向于)|下次(?:还是|请)?(?:改用|换成|改成)|(?:纠正|更正)一下[, ]*(?:请)?(?:改用|换成|改成))([ \p{L}\p{N}·_-]{2,42})$/u)
  const value=m?.[1].trim()
  if(!value||!safeMemory(value)||value.length<2)return
  const correction=/改用|换成|改成/u.test(text)
  return {kind:correction?'correction':'preference',value:(correction?'纠正建议：改用':'工作偏好：')+value}
}
const topics=[
 ...learningRules.map(([label,,pattern])=>[label,pattern]),
 ['主人与称呼',/主人|名字|叫我|以后叫|改名/u],['渠道接入',/微信|钉钉|飞书|telegram|渠道|插件/iu],
 ['项目与工作区',/工作区|工作目录|项目|仓库|代码/u],['文件与附件',/文件|附件|拖拽|粘贴/u],
 ['视频与图片',/视频|图片|截图/u],['账号与模型',/登录|模型|余额|gpt|byok/iu],
 ['记忆与偏好',/记忆|记住|我喜欢|我希望|偏好/u],['任务与日程',/任务|提醒|定时|日程/u],
 ['审批与确认',/审批|确认操作/u],['交流与问候',/你好|hello|你能做什么|什么功能/iu]
]
export function memoryTopics(text){
  if(typeof text!=='string')return []
  const found=topics.filter(([,re])=>re.test(text.slice(0,800))).map(([label])=>label)
  if(feedbackCue(text))found.unshift('待核对的反馈')
  return found.slice(0,3)
}
