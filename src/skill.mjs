// SPDX-License-Identifier: MIT
// A skill is data. The host never imports or runs package-supplied code.
export function skill(value){
  const text=(s,max)=>typeof s==='string'&&!!s.trim()&&s.length<=max&&!s.includes('\0')
  if(!value||!Object.keys(value).every(k=>['id','name','description','version','steps','example'].includes(k))||
    !text(value.id,40)||!/^[a-z][a-z0-9-]+$/.test(value.id)||
    !text(value.name,48)||!text(value.description,240)||!text(value.example,500)||
    !Array.isArray(value.steps)||value.steps.length<1||value.steps.length>5||
    value.steps.some(s=>!text(s,1200))||!value.steps[0].includes('{{input}}')||
    !/^\d{1,4}\.\d{1,4}\.\d{1,4}$/.test(value.version??'1.0.0'))throw Error('Invalid opencot.skill/1 manifest')
  return {id:value.id,name:value.name,description:value.description,version:value.version??'1.0.0',
    steps:[...value.steps],example:value.example}
}
export function expand(step,input,previous=''){
  return step.replace(/\{\{(input|previous)\}\}/g,(_,k)=>k==='input'?input:previous)
}
