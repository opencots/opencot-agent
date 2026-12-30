// SPDX-License-Identifier: MIT
import {compareVersions} from './plugin-bundle.mjs'

const check=(ok,message)=>{if(!ok)throw Error(message)}
export const supported=Object.freeze(['text','model','owner-message','owner-dm','reply'])

// Input must already have passed the signed bundle verifier. Do not trust
// discovery metadata for permissions, executable steps or dependencies.
export function expandPackage(meta,{agent,resolve,active=false,capabilities=supported}){
  const steps=[]
  let visits=0
  const walk=(item,seen)=>{
    check(compareVersions(agent,item.requires.agent)>=0,'插件要求 Agent '+item.requires.agent+' 或更高版本。')
    check(item.permissions.every(scope=>capabilities.includes(scope)),'宿主不提供所需能力。')
    check(!seen.includes(item.id)&&seen.length<=4&&++visits<=32,'依赖存在循环、层数过深或调用过多。')
    for(const step of item.steps){
      if(item.kind!=='skill'&&step.startsWith('use:')){
        const id=step.slice(4),required=item.requires.plugins[id]
        const dep=resolve(id)
        check(dep?.meta&&(!active||dep.enabled),'请先安装并启用依赖 '+id+' '+required+'。')
        check(dep.meta.id===id&&dep.meta.kind==='tool'&&dep.meta.version===required,'依赖必须是指定版本的纯文本工具。')
        walk(dep.meta,[...seen,item.id])
      }else{
        check(steps.length<64,'展开后的插件超过 64 步。')
        steps.push(step)
      }
    }
  }
  walk(meta,[])
  return steps
}

export function matchListing(meta,row){
  check(['id','author','repository','kind','version','digest'].every(k=>row[k]===meta[k]),
    '签名包与目录中的标识、作者、版本或摘要不同，请刷新目录并核对。')
}
export function checkUpgrade(meta,previous){
  check(['id','author','repository','kind'].every(k=>previous[k]===meta[k]),'不同插件、类型、作者或仓库不能覆盖已有版本。')
  const delta=compareVersions(meta.version,previous.version)
  check(delta>0||delta===0&&meta.digest===previous.digest,'禁止低版本覆盖或同版本更换内容。')
}
export function readiness(meta,{installed=false,enabled=false,available=true,reason,validate}={}){
  try{
    if(!meta?.steps)return {state:'discovered',reason:'目录记录，须先核对签名包。'}
    validate?.(meta,installed)
    if(!installed)return {state:'installable',reason:'签名包可审阅，安装前请核对作者。'}
    if(!enabled)return {state:'authorization',reason:'已安装，等待主人启用。'}
    if(!available)return {state:'authorization',reason:reason??'等待配置和授权。'}
    return {state:'ready',reason:'已就绪'}
  }catch(e){return {state:'blocked',reason:e.message}}
}
