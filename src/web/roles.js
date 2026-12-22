// SPDX-License-Identifier: MIT
const stages=[['planner','规划'],['executor','执行'],['assessor','验收']]
export function rolePicker(esc,choices,selected){
  const options=choices.map((s,i)=>'<option value="'+i+'" '+(s.name===selected?'selected':'')+'>'+esc(s.name+' · '+s.model)+'</option>').join('')
  return '<div class="role-picker goal-assist"><label class="pc-check"><input type="checkbox" name="useRoles">分别指定规划、执行和验收模型</label>'+
    '<div class="role-fields">'+stages.map(([k,v])=>'<label>'+v+'模型<select name="role_'+k+'">'+options+'</select></label>').join('')+
    '<p class="warning">三个角色都可能收到本次授权的材料、观察和回执。共用调用上限，不启用备用模型。可以为多个角色选择同一模型。</p></div></div>'
}
export function roleChoices(data,choices){
  const roles={}
  for(const [k] of stages){
    if(data.useRoles==='on'){
      const {providerId,name,model}=choices[Number(data['role_'+k])]
      roles[k]={providerId,name,model}
    }
    delete data['role_'+k]
  }
  const enabled=data.useRoles==='on'
  delete data.useRoles
  return enabled?roles:undefined
}
export function roleSummary(esc,execution){
  const cfg=execution?.routes
  if(!cfg)return ''
  return '<div class="goal-summary role-summary"><strong>本次模型分工</strong>'+
    stages.map(([k,v])=>'<p>'+v+' · '+esc(cfg[k].name+' / '+cfg[k].model)+(execution.usage?' · '+esc(execution.usage[k]||0)+' 次':'')+'</p>').join('')+
    (execution.budget?'<small>总预算 '+esc(execution.budget.limit)+' 次 · 剩余 '+esc(execution.budget.remaining)+' 次</small>':'')+
    (execution.checks?.length?'<h4>验收记录</h4>'+execution.checks.map(c=>'<p>'+esc(c.pass?'通过':'需核对')+' · '+esc(c.requirement)+' '+esc(c.note||'')+'</p>').join(''):'')+'</div>'
}
