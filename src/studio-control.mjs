// SPDX-License-Identifier: MIT
import {randomUUID} from 'node:crypto'
import {goalProblem} from './goals.mjs'
import {ensure} from './work-files.mjs'

const remedies={
  model:['模型配置不可用','检查登录和原模型配置。若已更换模型，请新建目标。'],
  budget:['本轮调用次数已用完','检查已有成果，确认是否需要补充次数。'],
  format:['计划或复核格式不符合要求','检查所选模型能否返回结构化结果。也可换模型新建目标。'],
  request:['模型请求没有取得有效结果','检查账号、网络和模型服务。检查已有进度后再决定是否继续。'],
  memory:['引用的记忆发生变化','请重新选择并确认材料，新建目标。'],
  tool:['工具请求不符合本次授权','请核对工具范围和参数后重新规划。'],
  team:['分工格式或人数超出限制','检查调用上限，或取消动态分工后新建目标。'],
  skill:['技能版本或启用状态已变更','核对技能版本，重新选择已启用的技能。'],
  uncertain:['工具执行结果不明','先检查文件或外部系统的实际状态，避免重复操作。'],
  source:['缺少可靠的文件依据','核对文件引文、表头、片段范围和去重编号。'],
  sum:['原始明细重算未通过','核对总数和原始行，检查是否遗漏或重复。'],
  literal:['遗漏主人指定内容','对照必含原文检查缺失部分。'],
  expected:['总数与主人要求不符','核对原始要求与成品中的数值。'],
  planned:['总数与计划不符','核对原始依据，必要时修订目标。'],
  unsupported:['暂不能重算总数','请指定文件求和列并核对数据。'],
  evidence:['缺少成品引文','需要逐条引用成品中的原文，请人工核对。'],
  receipt:['工具回执不完整','在本机检查原始回执，避免重复执行。'],
  effect:['外部结果未经证实','核对平台回执，请勿自动重试。'],
  needs_review:['仍未通过复核','查看最后一次复核意见，补充缺少的依据再新建目标。'],
  interrupted:['运行在完成前中断','已保存的步骤可复用。核对最后一次调用后再继续。'],
  unknown:['上次请求的结果尚未确认','该请求可能已计费。请先核对已有结果，继续时只补跑未完成的部分。']
}

export function diagnosis(row,changed){
  if(!['interrupted','uncertain','needs_review'].includes(row.state))return
  const r=row.request
  const remaining=row.kind==='goal'?r.limit-r.calls.length:undefined
  const incomplete=r.calls?.some(c=>c.status==='started')
  const detail=row.state==='needs_review'&&r.acceptance?.reason
  const code=detail&&Object.hasOwn(remedies,detail)?detail:row.reason===changed?'skill':goalProblem(row.reason)||(incomplete?'unknown':row.state)
  const [title,tip]=remedies[code]
  const locked=remaining===0&&row.outputs.includes(null)&&(r.follow||r.limit>=15)
  const step=row.outputs.indexOf(null)
  return {code,title,action:locked?'已达到约定的调用上限，请检查已有结果后新建目标。':tip,
    remaining,step:step===-1?null:step+1,unknown:!!incomplete,
    retryable:row.state==='interrupted'&&!locked&&!['memory','skill'].includes(code)}
}

const labels={queued:'排队中',running:'运行中',completed:'已完成',needs_review:'需人工复核',cancelled:'已取消',cancelling:'取消中',
  interrupted:'已中断',approval:'等待工具审批',tool_running:'正在执行工具',receipt:'等待确认回执',uncertain:'请核对工具执行结果'}
const short=id=>id.slice(0,8)
const trackNames={active:'跟进中',paused:'已暂停',ended:'已结束',done:'已停止'}
const command={暂停跟进:'hold',恢复跟进:'unhold',结束跟进:'end',继续目标:'resume',取消目标:'cancel'}
const idPattern='([0-9a-f]{8}(?:-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})?)'
const manage=new RegExp('^(查看目标|诊断目标|查看任务|诊断任务|继续目标|取消目标|暂停跟进|恢复跟进|结束跟进)\\s*#?'+idPattern+'$','iu')

function resolve(studio,id,track){
  const source=track?'SELECT root AS id FROM goal_follow':'SELECT id FROM studio_runs'
  const found=studio.db.prepare(source+' WHERE profile=? AND substr('+(track?'root':'id')+',1,?)=? LIMIT 2').all(studio.profile,id.length,id.toLowerCase())
  ensure(found.length===1,'编号不存在或不唯一，请核对完整编号。')
  return found[0].id
}
export function describe(row){
  const d=row.diagnosis
  const lines=[short(row.id)+' · '+row.title+' · '+labels[row.state]+' · '+row.done+'/'+row.total]
  if(d)lines.push(d.title+(d.step?' · 第 '+d.step+' 步':''),d.action)
  if(row.calls)lines.push('模型调用 '+row.calls.length+'/'+row.limit+' 次')
  if(row.acceptance)lines.push(({checked:'指定条件通过',reviewed:'仅通过模型复核',pending:'待人工核对',failed:'验收未通过'})[row.acceptance.state])
  if(row.usage)lines.push('已取得 '+row.usage.reported+' 次用量 · '+(row.usage.estimatedUSD==null?'费用未知':'估算 $'+row.usage.estimatedUSD))
  if(row.state==='approval'||row.state==='receipt')lines.push('请在本机控制台核对操作和回执。')
  return lines.join('\n')
}

// This parser runs only on typed local owner turns. No model response, tool
// output, quoted command or remote event is ever dispatched here.
export function localControl(studio){
  const pending=new Map()
  return (prompt,session)=>{
    const text=prompt.trim().replace(/[。？！!?]+$/u,'').replace(/^(?:请帮我|帮我|请问|请)\s*/u,'')
    const handoff=/^(?:查看|检查)?(?:工作交接|任务交接|交接记录|交接)(?:\s*#?([a-f0-9-]{8,36}))?$/iu.exec(text)
    if(handoff&&studio.tasks?.supervision){
      const journal=studio.tasks.supervision
      const describeJob=r=>short(r.id)+' · '+r.title+' · '+(labels[r.state]||r.state)+' · '+r.done+'/'+r.total
      if(!handoff[1]){
        const {items,attention}=journal.command('list')
        if(!items.length)return '当前没有任务交接记录。'
        return ['待核对 '+attention+' 项',...items.slice(0,10).map(describeJob),'发送「查看交接 编号」核对进展。'].join('\n')
      }
      const row=journal.command('show',handoff[1])
      return [describeJob(row),row.id,row.reason,row.next,
        row.budget!==null?'剩余模型调用 '+row.budget+' 次':'',
        ...row.steps.map((s,i)=>(i+1)+'. '+s.name+' · '+(labels[s.state]||s.state))].filter(Boolean).join('\n').slice(0,4000)
    }
    if(/^(?:我(?:现在)?有哪些(?:后台)?(?:任务|目标)|查看(?:所有|我的)?(?:后台)?(?:任务|目标)|(?:任务|目标)列表|最近的目标)$/.test(text)){
      const goals=text.includes('目标')
      return studio.runs.list(goals).slice(0,10).map(r=>short(r.id)+' · '+r.title+' · '+labels[r.state]).join('\n')||
        (goals?'当前没有自主目标。':'当前没有后台任务。')
    }
    if(/^(?:查看跟进计划|我的跟进计划|有哪些跟进计划|跟进列表)$/.test(text)){
      return studio.follows.list().slice(0,12).map(f=>short(f.root)+' · '+f.direction.slice(0,50)+' · '+trackNames[f.state]+' · 已安排 '+f.issued+'/'+f.rounds+' 轮'+
        (f.due?' · 下次 '+new Date(f.due).toLocaleString('zh-CN'):f.current==='interrupted'?' · 本轮已中断，请诊断目标 '+short(f.latest):'')+(f.reason?' · '+f.reason:'')).join('\n')||'当前没有跟进计划。'
    }
    if(/^(?:我有哪些待办|有什么待办|查看待办|待办列表|有什么需要我处理的|查看提醒)$/.test(text)){
      const todo=!/提醒|处理/.test(text)
      return studio.focus.list().filter(r=>!todo||r.source==='todo').slice(0,10).map(r=>
        short(r.id)+' · '+(r.source==='todo'?'待办':r.source==='schedule'?'定时任务异常':labels[r.state])+' · '+r.title).join('\n')||'当前没有待处理的提醒。'
    }
    const confirmation=/^确认操作\s+([0-9a-f]{8})$/i.exec(text)
    if(confirmation){
      const p=pending.get(session)
      ensure(p&&p.expires>Date.now()&&p.code===confirmation[1].toLowerCase(),'确认码不匹配或已过期，请重新发起。')
      pending.delete(session)
      if(p.track){
        const track=studio.follows.change(p.id,p.action,{revision:p.revision,confirm:true})
        return short(p.id)+' · '+trackNames[track.state]
      }
      const row=studio.runs.show(p.id)
      ensure(row.updated===p.updated&&row.state===p.state,'目标状态已变化，请重新核对。')
      const result=studio.runs.command(p.action,p.id,{})
      return short(p.id)+' · '+labels[result.state]
    }
    const match=manage.exec(text)
    if(!match)return
    const [,label,key]=match,track=label.endsWith('跟进'),action=command[label]
    const id=resolve(studio,key,track)
    const row=track?studio.follows.get(id):studio.runs.show(id)
    if(!action)return describe(row)+(label.startsWith('查看')&&row.answer?'\n'+row.answer:'')
    if(track)ensure((action==='hold'&&row.state==='active')||(action==='unhold'&&row.state==='paused')||
      (action==='end'&&['active','paused'].includes(row.state)),'当前计划状态不允许该操作。')
    else{
      ensure(row.kind==='goal','该指令仅用于自主目标。')
      if(action==='resume')ensure(row.diagnosis?.retryable&&row.calls.length<row.limit,'请先查看诊断和预算，必要时在本机控制台调整。')
      else ensure(['queued','running','interrupted','approval','receipt'].includes(row.state),'目标已结束或工具正在执行。')
    }
    const code=short(randomUUID())
    if(pending.size>=32)pending.delete(pending.keys().next().value)
    pending.set(session,{code,id,action,track,revision:row.revision,updated:row.updated,state:row.state,expires:Date.now()+120000})
    const warning=action==='resume'||action==='unhold'?'后续模型调用可能产生费用。':
      track?'已安排的本轮不会取消。':'取消后无法继续，已发出的请求仍可能计费。'
    return label+' · '+short(id)+' · '+(track?row.direction:row.title)+'\n'+warning+'\n两分钟内在本会话回复 确认操作 '+code
  }
}
