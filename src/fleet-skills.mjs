// SPDX-License-Identifier: MIT
import {randomUUID} from 'node:crypto'
import {fileType} from './fleet-files.mjs'
import {ensure,workspacePath} from './work-files.mjs'
import {digest} from './plugin-store.mjs'
import {goalTools,selectTool} from './goal-tools.mjs'

export const clean=(s,max)=>typeof s==='string'&&s.trim().length>0&&s.length<=max&&!/[\x00-\x08\x0b\x0c\x0e-\x1f\u202a-\u202e\u2066-\u2069]/u.test(s)
export const validId=id=>typeof id==='string'&&/^[a-z][a-z0-9_-]{1,39}$/.test(id)
export const uid=()=>randomUUID()
export const sha=o=>digest(JSON.stringify(o))
export const keyOf=s=>s.id+'@'+s.hash
const required=(v,msg='请检查技能的名称、步骤和参数。')=>ensure(v,msg)
const fields=(obj,names)=>required(obj&&typeof obj==='object'&&!Array.isArray(obj)&&Object.keys(obj).every(k=>names.includes(k)))
const motions=new Set(['focus','expand','collapse','scroll','read','create','command','browser','search','click','drag','type',
  'paste','hotkey','key','set_text','select','press','invoke'])
export function recipe(value){
  fields(value,['id','name','kind','goal','app','lane','steps','url','limit','format'])
  const {id,name,kind,goal,app,lane,steps=[],url,limit,format}=value
  required(validId(id)&&clean(name,64)&&clean(goal,1800)&&(!format||format==='opencot.desktop/1'))
  required(['window','browser','report','transfer'].includes(kind)&&Array.isArray(steps)&&steps.length<=16)
  const out={format:'opencot.desktop/1',id,name,kind,goal,steps:steps.map(s=>{
    fields(s,['kind','note','pattern'])
    required(motions.has(s.kind)&&clean(s.note,180)&&(!s.pattern||/^[0-9a-f]{64}$/.test(s.pattern)))
    return {kind:s.kind,note:s.note,...(s.pattern?{pattern:s.pattern}:{})}
  })}
  if(kind==='window'){
    required(clean(app,160)&&['visual','semantic'].includes(lane)&&Number.isInteger(limit)&&limit>=2&&limit<=24)
    required(goal.split(/\r?\n/).filter(s=>s.trim()).length<=8)
    Object.assign(out,{app,lane,limit})
  }else{
    required(!app&&!lane&&!steps.length&&limit==null)
    if(kind==='browser')out.url=selectTool({name:'browser',input:url},{tools:[{name:'browser'}]}).input
  }
  if(kind!=='browser')required(url==null)
  return out
}

// Hints are inert. Window handles, clipboard, action arguments and permissions
// never become portable skill data. Only successful actions inform a draft.
export function motionPattern(action,frame){
  if(frame.lane!=='semantic'||!['focus','collapse','expand'].includes(action?.action))return
  const item=frame.controls.find(c=>c.ref===action.target?.ref)
  if(!item?.name||frame.controls.filter(c=>c.role===item.role&&c.name===item.name).length!==1)return
  return sha([action.action,item.role,item.name])
}
export function learn(pc,runId,id,name){
  const r=pc.read(runId)
  required(r.state==='completed'&&!r.autoAccepted&&r.checks?.length===r.requirements.length,'仅可从主人已验收的电脑任务学习。')
  const steps=[]
  let note=''
  for(const e of r.events){
    if(e.plan)note=e.plan
    if(e.what==='动作已派发，尚未验收'||e.what==='已取得工具回执'){
      steps.push({kind:e.kind,note:(note||e.kind).slice(0,180),...(e.pattern?{pattern:e.pattern}:{})})
    }
  }
  return recipe({id,name,kind:'window',app:r.target.app,lane:r.lane,goal:r.requirements.join('\n').slice(0,1800),
    steps:steps.slice(0,16),limit:r.limit})
}
export function recommendations(pc){
  const rows=pc.db.prepare("SELECT body FROM computer_runs WHERE profile=? AND state='completed' AND json_extract(body,'$.autoAccepted') IS NOT 1 ORDER BY updated DESC LIMIT 80").all(pc.profile)
  const habits=new Map()
  for(const row of rows){
    const r=JSON.parse(row.body)
    const key=sha([r.target.app,r.lane,r.requirements])
    if(!habits.has(key))habits.set(key,{id:r.id,app:r.target.app,lane:r.lane,goal:r.requirements[0].slice(0,90),count:0,model:r.model})
    habits.get(key).count++
  }
  return [...habits.values()].sort((a,b)=>b.count-a.count).slice(0,8)
}
export function saveVersion(previous,spec,origin){
  spec=recipe(spec)
  const hash=sha(spec)
  const history=previous?.history||[]
  required(!history.some(h=>h.hash===hash),'已有相同内容，请直接切换到对应版本。')
  required(history.length<40,'版本过多，请另存为新技能。')
  const row={spec,hash,origin,version:history.length+1,created:Date.now()}
  return {id:spec.id,history:[...history,row],hash,enabled:false}
}
export function current(skill){
  const row=skill?.history.find(r=>r.hash===skill.hash)
  required(row&&sha(recipe(row.spec))===row.hash,'技能版本不存在或已变化。')
  return row
}
export function allowSkill(studio,skill,options){
  const {spec,hash}=current(skill)
  required(hash===options.hash,'请重新核对技能版本。')
  const m=options.model
  const local=options.local!==false
  const grant={local,peer:local&&options.peer===true,schedule:options.schedule===true,channel:options.channel||'',
    target:options.target||'local',returnText:options.returnText===true,moreInput:options.moreInput===true}
  if(grant.channel){
    const dest=studio.plugins.destination(grant.channel)
    required(dest?.session&&dest.binding===studio.plugins.binding(grant.channel),'请先完成渠道主人绑定并私聊一次。')
    grant.binding=dest.binding
    grant.session=dest.session
  }
  if(local&&(spec.kind==='window'||spec.kind==='report')){
    required(clean(m?.model,200)&&clean(m?.providerId,200),'请指定接收模型。')
    grant.model={model:m.model,providerId:m.providerId}
  }
  if(local&&spec.kind==='browser'){
    const tool=goalTools(studio,false).find(t=>t.name==='browser')
    required(tool,'请先启用浏览器插件。')
    grant.browser=tool
  }
  if(local&&spec.kind==='window'){
    required(clean(options.title,160),'请填写获准窗口的完整标题。')
    if(spec.app==='opencot-pad'){
      required(options.virtual===true&&options.title==='OpenCoT Pad'&&!options.resultFile&&!options.attachments,
        '请单独授权专用虚拟桌面。窗口标题须为 OpenCoT Pad，不开放文件。')
      grant.virtual=true
    }else required(!options.virtual,'专用桌面仅支持 OpenCoT Pad。')
    grant.title=options.title
    grant.auto=options.auto===true
    grant.navigation=options.navigation===true
    grant.finish=options.finish===true
    grant.screens=options.screens===true&&spec.lane==='visual'
  }
  if(!local&&spec.kind==='window')grant.screens=options.screens===true&&spec.lane==='visual'
  if(local&&options.file){
    required(['transfer','report'].includes(spec.kind)&&clean(options.file,200),'请核对工作区文件。')
    grant.file=options.file
  }
  grant.attachments=options.attachments===true
  if(local&&grant.attachments&&options.resultFile){
    required(clean(options.resultFile,200)&&['window','transfer'].includes(spec.kind))
    workspacePath(studio.tasks.config.workspace,options.resultFile)
    fileType(options.resultFile.split(/[\\/]/).at(-1))
    grant.resultFile=options.resultFile
  }
  if(local&&spec.kind==='transfer')required(grant.file||grant.resultFile||grant.moreInput,'请提供工作区文件或允许接收文本。')
  return {...skill,enabled:true,grant,revision:uid()}
}
