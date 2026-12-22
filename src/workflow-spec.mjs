// SPDX-License-Identifier: MIT
import {ensure} from './work-files.mjs'
import {digestPattern} from './workflow-proof.mjs'

const fail='请检查步骤类型、参数和依赖编号。'
const allowed=(v,keys)=>v&&typeof v==='object'&&!Array.isArray(v)&&Object.keys(v).every(k=>keys.split(' ').includes(k))
const plain=(v,n=100)=>typeof v==='string'&&v.trim()&&v.length<=n&&!/[\x00-\x1f\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]/u.test(v)
const pattern=(re,v)=>typeof v==='string'&&re.test(v)
const key=v=>pattern(/^[a-z][a-z0-9_-]{0,31}$/,v)
const list=(xs,valid)=>Array.isArray(xs)&&xs.length<=24&&xs.every(x=>valid(x))&&new Set(xs).size===xs.length
const hex=x=>pattern(digestPattern,x)
const fields={
  runtime:'engine input expected parents',
  file:'path sha256 fields contains',sum:'column key equals expected',write:'path',
  browser:'args login',notify:'channel',command:'command artifact',checkpoint:'task',release:'repo tag commit assets'
}
function validate(s,parents){
  const {op}=s
  ensure(Object.hasOwn(fields,op)&&allowed(s,'id op after '+fields[op]),fail)
  switch(op){
    case 'runtime':
      ensure(pattern(/^[a-z][a-z0-9-]{1,39}$/,s.engine)&&plain(s.input,4000)&&plain(s.expected,2000)&&
        (!('parents' in s)||typeof s.parents==='boolean')&&(!s.parents||parents.length>0&&parents.length<=3),fail)
      break
    case 'file':
      ensure(plain(s.path,240)&&(s.sha256===undefined||hex(s.sha256))&&
        (!('fields' in s)||list(s.fields,plain)&&s.fields.length)&&(!('contains' in s)||plain(s.contains,500)),fail)
      break
    case 'sum':
      ensure(plain(s.column)&&(!('key' in s)||plain(s.key))&&(!('equals' in s)||allowed(s.equals,'column value')&&
        plain(s.equals.column)&&plain(s.equals.value))&&(!('expected' in s)||pattern(/^-?\d{1,24}\.\d{2}$/,s.expected))&&
        parents.length>0&&parents.length<=6&&parents.every(p=>p.op==='file'||p.op==='browser'&&p.args.steps.some(a=>a.action==='download')),fail)
      break
    case 'write':
      ensure(plain(s.path,240)&&/\.json$/i.test(s.path)&&parents.length===1&&parents[0].op==='sum',fail)
      break
    case 'checkpoint':ensure(pattern(/^[0-9a-f-]{12,36}$/,s.task),fail);break
    case 'command':ensure(plain(s.command,40)&&(!('artifact' in s)||plain(s.artifact,240)),fail);break
    case 'release':
      ensure(pattern(/^[a-z0-9][a-z0-9_.-]{0,49}\/[a-z0-9][a-z0-9_.-]{0,99}$/i,s.repo)&&
        pattern(/^[a-z0-9][a-z0-9_.-]{0,99}$/i,s.tag)&&pattern(/^[0-9a-f]{40}$/,s.commit)&&
        Array.isArray(s.assets)&&s.assets.length>0&&s.assets.length<=40&&s.assets.every(x=>allowed(x,'name sha256')&&plain(x.name,180)&&hex(x.sha256))&&
        new Set(s.assets.map(a=>a.name)).size===s.assets.length,fail)
      break
    case 'browser':{
      const a=s.args
      ensure(allowed(a,'url steps allowPost')&&plain(a.url,1200)&&/^https:\/\//.test(a.url)&&
        (!('allowPost' in a)||typeof a.allowPost==='boolean')&&Array.isArray(a.steps)&&a.steps.length&&a.steps.length<=16&&
        a.steps.every(t=>plain(t?.action,20))&&!/bearer\s|sk-[\w-]{16,}|password|authorization|api[_-]?key|access[_-]?token|[\u202a-\u202e\u2066-\u2069]/iu.test(JSON.stringify(a)),fail)
      if('login' in s){
        ensure(s.login===true&&!a.allowPost&&!/[?#]/.test(a.url)&&a.steps.every(t=>['open','switch','verify','wait'].includes(t.action)),
          '独立登录仅支持同源只读页面核对。')
      }
      ensure(a.steps.some(t=>['verify','download'].includes(t.action)||t.receipt),'网页需要指定页面断言、提交回执或下载。')
      break
    }
    case 'notify':ensure(key(s.channel)&&parents.length,fail);break
  }
}
export function compile(spec){
  ensure(allowed(spec,'title steps limit')&&plain(spec.title,140)&&Array.isArray(spec.steps)&&spec.steps.length&&spec.steps.length<=24&&JSON.stringify(spec).length<=24000,fail)
  const {title,steps,limit=steps.length+3}=structuredClone(spec)
  ensure(Number.isInteger(limit)&&limit>=steps.length&&limit<=48,'执行预算需覆盖步骤数，最多 48 次。')
  const map=new Map()
  for(const s of steps){
    ensure(key(s?.id)&&!map.has(s.id),fail)
    if(s.after===undefined)s.after=[]
    ensure(list(s.after,key),fail)
    map.set(s.id,s)
  }
  const pending=new Set(),done=new Set()
  function visit(s){
    ensure(s&&!pending.has(s),'依赖不存在或形成了环。')
    if(done.has(s))return
    pending.add(s)
    const parents=s.after.map(k=>map.get(k))
    parents.forEach(visit)
    validate(s,parents)
    pending.delete(s);done.add(s)
  }
  steps.forEach(visit)
  return {title,steps,limit}
}

export const plannerText='只返回一个工作流 JSON 对象 {"title":"标题","steps":[{"id":"a","op":"file","path":"data.csv"},{"id":"b","op":"sum","column":"金额","key":"编号","after":["a"]},{"id":"c","op":"write","path":"report.json","after":["b"]}]}。'+
  '最多 24 步，id 用小写英文，after 指定全部直接依赖。file 用于工作区现有文本，sum 可依赖多个 file 或下载，key 可省略，write 仅新建 JSON 汇总。'+
  '也可使用 {"id":"read","op":"browser","args":{"url":"https://example.org","steps":[{"action":"download","value":"/a.csv"}]}}。同源 HTTPS，支持 open/switch、fill、click、verify，必须含 verify(selector,value) 或 download。'+
  '独立文本步骤 {"id":"check","op":"runtime","engine":"native","input":"将 abc 转大写","expected":"ABC"} 必须由用户指定引擎和完整预期文本。parents 默认 false，不发送前一步凭据。'+
  'notify 仅在末尾通知已绑定主人，channel 需明确提供。不要猜测网址、凭据或命令。不能表达时返回 {}。不得执行工具。用户需求如下\n'
