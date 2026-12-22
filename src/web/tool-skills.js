// SPDX-License-Identifier: MIT
const pretty=x=>JSON.stringify(x,null,2)
const cases={normal:'正常完成',missing:'阻止缺失或无效的输入',modified:'阻止来源字节变化',
  mismatch:'阻止汇总金额不符',permissions:'拒绝错误审批', 'weaker-check':'约束减弱'}
const warnings={
  enable:'从现在起，仅统计新建且独立验收通过的本机工作流。累计三次同结构流程后，在临时目录用模拟输入测试，不发送消息或运行真实命令。',
  disable:'关闭工具学习并清除未采用的候选。已采用的技能和原工作流保留。',
  adopt:'请核对验收条件与试跑结果。采用后可手动填写新参数，每次使用仍需逐步授权。',
  rollback:'切换到上一版。请先核对两个版本的检查要求。已提交的独立任务不受影响。',
  forget:'清除该技能的候选、已采用版本和统计。不会删除原工作流或撤销既有操作。'
}
export function toolsPanel({call,b,row,section,open,form,esc,pre,confirmAction,finish,dateTime}){
  let status,current
  const button=(op,title,id,primary=false)=>b('ts-'+op,title,id,primary)
  const send=(op,id,o={})=>call('tool-skill-'+op,id,{...o,confirm:!['list','show'].includes(op)})
  async function load(){status=await send('list').catch(()=>null)}
  function page(){
    if(!status)return ''
    const {enabled,items,problem}=status
    return section('工具技能 · '+(enabled?'学习中':'未学习'),(problem?pre(problem):'')+
      items.map(x=>row(x.name,[x.active?'已采用 v'+x.active:'已观察 '+x.observed+' / 3 次',
        x.testing?'试跑中':x.tested?'有对照结果':'',x.canImprove?'可加强验收':''].filter(Boolean).join(' · '),
        button('show','技能详情',x.id))).join(''),
      enabled?'同结构的独立工作流成功三次后自动试跑。':'可在本机提炼工作流结构，每次使用都重新指定参数。',
      enabled?button('disable','关闭工具学习'):button('enable','开启工具学习'))
  }
  function trial(v){
    if(!v.trial)return ''
    const {comparison,mode,at,suggestion}=v.trial
    const prior=v.active?'当前版':'原始检查'
    const {candidate,baseline,regressions,passed}=comparison
    const rate=r=>r.passed+'/'+r.total
    return row((mode==='strict'?'加强检查':'原始检查')+' · '+dateTime(at),
      (baseline?prior+' '+rate(baseline)+' · ':'')+'候选 '+rate(candidate)+' · '+
      (passed?(v.trial.unchanged?'与当前版一致':'必测通过'):'禁止采用'))+
      candidate.results.map((c,i)=>row(cases[c.kind],
        (baseline?prior+(baseline.results[i].passed?'通过':'未通过')+' · ':'')+
        '候选'+(c.passed?'通过':c.required?'未通过':'未覆盖该项附加检查'))).join('')+
      (suggestion?pre('自动对照发现加强检查可通过 '+rate(suggestion)+' 项，新增覆盖'+suggestion.added.map(k=>cases[k]).join('、')+'。可选择对照加强检查。'):'')+
      (regressions.length?pre('退化项 · '+regressions.map(k=>cases[k]).join('、')):'')
  }
  function detail(v){
    current=v
    const id=v.id,active=!!v.active
    open('工具技能',row(v.name,(active?'生效版本 v'+v.active:'已观察 '+v.observed+' 次')+' · 最多 '+v.limit+' 步次')+
      pre(v.permissions.map((name,i)=>(i+1)+' · '+name).join('\n'))+
      (active||v.observed===3?
        '<p>同题试跑使用临时文件和模拟网页、命令及投递回执。不会读取原材料或联系外部服务。</p>'+
        trial(v)+'<details><summary>查看候选示例与检查条件</summary>'+pre(pretty(v.sample))+'</details>'+
        (v.testing?'自动试跑中':button('test','重测原始检查',id)+button('strict','对照加强检查',id))+
        (v.canAdopt?button('adopt','采用候选',id,true):''):'')+
      (active?'<details><summary>当前版本模板</summary>'+pre(pretty(v.template))+'</details>'+
        '<p>最近一百次复用，按验收通过、失败和待核对次数计算通过率。</p>'+
        v.stats.map(x=>row('v'+x.version+' · '+(x.rate==null?'暂无验收结果':(x.rate*100).toFixed(1)+'% 通过'),
          '通过 '+x.passed+' · 失败 '+x.failed+' · 待核对 '+x.review+' · 未结束 '+x.open+' · 已取消 '+x.cancelled+' · 已改编 '+x.changed)).join('')+
        (v.rollbackSuggested?pre('当前版验收通过率低于上一版，请检查后考虑回退。'):'')+
        button('preview','填写新参数',id,true)+(v.previous?button('rollback','切换回 v'+v.previous,id):''):'')+
      button('forget','移除技能',id))
  }
  async function click(op,id){
    if(op==='show')return detail(await send('show',id))
    if(op==='test'||op==='strict'){
      return detail(await send('test',id,{revision:current.revision,mode:op==='strict'?'strict':'observed'}))
    }
    if(op==='preview')return open('填写新参数',form('ts-preview',
      '<p>替换全部示例值。不能增大预算、改变依赖或减少验收条件。请勿填写凭据。</p>'+
      '<label>工作流参数（JSON）<textarea name="spec" rows="13" spellcheck="false" maxlength="24000" required>'+
      esc(pretty(current.template))+'</textarea></label>','核对参数'))
    const revision=current?.revision
    if(warnings[op])return confirmAction('确认工具技能操作',warnings[op],async()=>{
      await send(op,id,{revision})
      await finish('工具技能已更新')
    },['forget','disable','rollback'].includes(op))
  }
  async function submit(d){
    let spec
    try{spec=JSON.parse(d.spec)}catch{throw Error('请检查 JSON 格式。')}
    const {id,revision}=current
    const result=await send('preview',id,{revision,spec})
    confirmAction('核对 v'+result.version+' 运行参数','启动后读取所列工作区文件，其余敏感步骤分别授权。有效至 '+dateTime(result.expires),async()=>{
      await send('start',id,{revision,ticket:result.ticket})
      await finish('已创建工作流，请逐步检查执行结果')
    })
    // The shared confirmation dialog escapes prose. Show the exact server
    // preview separately to preserve all whitespace and line breaks.
    const actions=document.querySelector('dialog .dialog-actions')
    if(!actions)throw Error('请重新核对预览。')
    actions.insertAdjacentHTML('beforebegin',pre(pretty(result.plan)))
  }
  return {load,page,click,submit}
}
