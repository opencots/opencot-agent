// SPDX-License-Identifier: MIT
const example={title:'核对两份明细',steps:[
  {id:'a',op:'file',path:'sales-a.csv'},
  {id:'b',op:'file',path:'sales-b.csv'},
  {id:'total',op:'sum',after:['a','b'],key:'编号',column:'金额'},
  {id:'report',op:'write',after:['total'],path:'summary.json'}
]}
const kinds={runtime:'引擎文本核对',file:'检查文件',sum:'去重与汇总',write:'新建报告',browser:'浏览器',release:'核对发布',command:'预设命令',notify:'通知主人',checkpoint:'关联任务'}
const pretty=x=>JSON.stringify(x,null,2)
export function flowPanel({call,b,row,pre,form,esc,open,label,finish,confirmAction,dateTime}){
  let current
  const invoke=(op,id,data={})=>call('flow-'+op,id,{confirm:op!=='show',...data})
  const edit=(kind,spec)=>open(kind==='revise'?'修订未完成步骤':'核对工作流',form('flow-'+kind,
    '<p>先核对文件、网站、命令和依赖关系。提交后即可读取所列工作区文件。引擎调用、联网、写入和通知需另行逐项批准。请勿填写密码和密钥。</p>'+
    '<label>流程定义（JSON）<textarea name="spec" rows="13" required maxlength="24000" spellcheck="false">'+esc(pretty(spec))+'</textarea></label>',
    kind==='revise'?'保存并继续':'核对并启动'))
  async function click(action,id){
    if(action==='create')return open('新建工作流',form('flow-plan',
      '<p>用自然语言描述任务，模型只生成草稿。生成时会向默认模型发送下方文字，可能产生费用。</p>'+
      '<label>任务描述<textarea name="prompt" rows="4" maxlength="3000" placeholder="汇总 sales-a.csv 和 sales-b.csv，按编号去重，合计金额，新建 summary.json" required></textarea></label>',
      '生成草稿')+b('flow-example','直接编辑 JSON 示例'))
    if(action==='example')return edit('create',example)
    if(action==='show'){
      current=await invoke('show',id)
      const r=current,canEdit=['interrupted','failed','paused'].includes(r.state)
      const lines=r.steps.map(n=>row(n.id+' · '+kinds[n.op],[
        label(n.state),n.after.length?'依赖 '+n.after.join('、'):'无依赖',n.attempts?'已执行 '+n.attempts+' 次':'',n.issue
      ].filter(Boolean).join(' · '))+
        (n.evidence?pre(pretty(n.evidence)):'')+
        (n.trace?'<details><summary>执行凭据</summary>'+pre(pretty(n.trace))+'</details>':'')+
        (n.ticket?pre(pretty(n.review))+(n.review.login?'请使用本机 flow authorize 核对网址并一次授权。':row('批准仅限本步骤','有效至 '+dateTime(n.expires),b('flow-approve','批准 '+n.id,n.id,true))):'')
      ).join('')
      return open('工作流详情',row(r.title,label(r.state)+' · 已用 '+r.used+' / '+r.limit+' 次',b('flow-show','刷新详情',id))+
        (r.reason?pre(r.reason):'')+lines+'<details><summary>查看完整参数和依赖</summary>'+pre(pretty(r.spec))+'</details>'+
        '<div class="dialog-actions">'+(canEdit?b('flow-revise','修订',id)+b('flow-resume','继续',id,true):'')+
        (['queued','approval'].includes(r.state)?b('flow-pause','暂停',id):'')+
        (!['running','completed','cancelled'].includes(r.state)?b('flow-cancel','取消工作流',id):'')+'</div>')
    }
    if(action==='revise')return edit('revise',current.spec)
    const r=current
    const step=r.steps.find(x=>x.id===id)
    const note={approve:'仅执行刚才核对的步骤 '+id+'。已产生的外部操作不能撤回。',cancel:'停止未执行的步骤。已经发生的操作不会撤销。',resume:'重新核对来源，继续未完成的步骤。',pause:'暂停流程并使旧批准失效。'}
    return confirmAction('确认工作流操作',note[action],async()=>{
      await invoke(action,r.id,{revision:r.updated,step:id,ticket:step?.ticket})
      await finish('操作已记录，请查看工作流详情')
    },action==='cancel'||action==='approve')
  }
  async function submit(kind,d){
    if(kind==='plan')return edit('create',await invoke('plan',undefined,{prompt:d.prompt}))
    let spec
    try{spec=JSON.parse(d.spec)}catch{throw Error('请检查 JSON 格式。')}
    const prior=kind==='revise'?current:null
    await invoke(kind,prior?.id,{revision:prior?.updated,spec})
    await finish('工作流已提交')
  }
  return {click,submit}
}
