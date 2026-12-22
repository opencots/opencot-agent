// SPDX-License-Identifier: MIT
import {randomUUID} from 'node:crypto'
import {accepted} from './goal-acceptance.mjs'
import {skill} from './skill.mjs'
import {ensure} from './work-files.mjs'

const clean=s=>typeof s==='string'&&s.trim().length>=2&&s.length<=240&&
  !/密码|密钥|验证码|口令|password|secret|bearer|token|api.?key|https?:|[a-z0-9_-]{28,}|\d{7,}|[\w.-]+@|[{}\x00-\x1f\u202a-\u202e\u2066-\u2069]/iu.test(s)
const key=spec=>JSON.stringify(spec)

export function canImprove(studio,row){
  const {reference,lesson}=row.request
  if(row.kind!=='goal'||row.state!=='completed'||!accepted(row.request,row.outputs.at(-2))||!reference||!clean(lesson))return false
  const old=studio.row(reference.id)
  return old?.source==='local'&&!!old.enabled&&key(skill(JSON.parse(old.manifest)))===key(reference)&&!reference.steps.at(-1).includes(lesson.trim())
}

export function improvement(studio,row,advice=row.request.lesson){
  ensure(canImprove(studio,row),'需要通过复核的目标、可用的复核经验和原版本的本地启用技能。')
  ensure(clean(advice),'请使用 2 至 240 字的单行复核经验，避免敏感信息或模板符号。')
  const base=row.request.reference
  const steps=[...base.steps],lesson=advice.trim()
  ensure(!steps.at(-1).includes(lesson),'技能已经包含这条经验。')
  const version=base.version.split('.').map(Number)
  ensure(version[2]<9999,'补丁号已到上限，请手动编辑技能版本。')
  version[2]++
  steps[steps.length-1]+='\n提交前核对以下要求，若材料不足请说明，不要虚构。\n'+lesson
  ensure(steps.at(-1).length<=1200,'改进后的步骤过长，请手动精简。')
  const spec=skill({...base,steps,version:version.join('.')})
  return {base,spec,lesson,calls:steps.length+1}
}

// Earlier steps are identical, so compare the two final prompts on the exact
// same intermediate text. The proposed revision remains inert until adopted.
export function compare(runs,row,options){
  const {base,spec,lesson,calls}=improvement(runs.studio,row,options.lesson)
  const input=typeof options.input==='string'&&options.input.trim()
  ensure(options.confirm===true&&input&&input.length<=500&&input!==row.request.input.trim()&&input!==base.example.trim()&&
    !input.includes('\0'),'请提供新的独立样例，核对步骤和模型调用次数后确认。')
  runs.capacity()
  const request={base,spec,input,lesson,source:row.id,ticket:randomUUID()}
  runs.check('compare',request)
  return runs.insert('compare','技能对照 · '+base.name+' · v'+spec.version,request,calls)
}
export function comparison(row){
  const {base,spec,source,adopted,ticket}=row.request
  return {source,name:base.name,oldVersion:base.version,newVersion:spec.version,original:base.steps.at(-1),
    proposed:spec.steps.at(-1),adopted:!!adopted,
    ticket:row.state==='completed'&&!adopted?ticket:undefined}
}

export function adopt(runs,row,options){
  const {request:r}=row
  ensure(row.kind==='compare'&&row.state==='completed'&&!r.adopted&&r.ticket&&options.ticket===r.ticket&&options.confirm===true,
    '请核对已完成的对照结果，再确认采用新版本。')
  runs.check('compare',r)
  runs.db.exec('BEGIN IMMEDIATE')
  try{
    const result=runs.studio.save(r.spec,'local')
    r.adopted=Date.now()
    delete r.ticket
    runs.db.prepare('UPDATE studio_runs SET request=? WHERE profile=? AND id=?').run(key(r),runs.profile,row.id)
    runs.db.exec('COMMIT')
    return result
  }catch(e){runs.db.exec('ROLLBACK');throw e}
}
