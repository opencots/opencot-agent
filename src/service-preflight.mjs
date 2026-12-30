// SPDX-License-Identifier: MIT
// Never include the control file, profile path, job text or credentials in this report.
const count=n=>n===true?1:Number.isSafeInteger(n)&&n>=0?n:0
export function handoff(state){
  const {scheduler,transfer,telegram,plugins=[]}=state
  const accepted={
    active:count(state.active),requests:count(transfer?.inFlight),scheduled:count(scheduler?.active),
    dispatch:count(transfer?.admitted)+count(scheduler?.dispatch?.waiting),
    channel:plugins.reduce((n,p)=>n+Math.max(0,count(p.pending)-count(p.review)),0),
    telegram:count(telegram?.incoming)+count(telegram?.outgoing)+count(telegram?.waiting),
    tools:plugins.reduce((n,p)=>n+count(p.diagnostics?.inFlight),0),
  }
  const reason=state.state!=='ready'?'not-ready':transfer?.protocol!==1?'upgrade-required':
    transfer.maintenance?'maintenance':Object.values(accepted).some(Boolean)?'accepted-work':null
  return {accepted,reason}
}

export function inspectService(name,registered,current,lock='held'){
  const ready=current.state==='ready'
  const down=current.state==='stopped'&&lock==='free'
  const writer=down?'none':!ready?'unknown':current.service?.name?'service':'user'
  const {accepted,reason:blocked}=handoff(current)
  const reason=registered.name&&registered.name!==name?'wrong-registration':
    lock==='recovery'?'restore-pending':down?registered.installed&&registered.state!=='stopped'?'service-transition':null:
    !ready?'writer-unconfirmed':writer==='user'?'active-user-instance':
    !registered.installed||registered.state!=='running'||current.service.name!==name?'wrong-service':blocked
  return {instance:name,writer,pid:ready?current.pid:null,since:ready?current.since:null,version:current.version,accepted,
    canSwitch:!reason,reason,recovery:{instance:name,original:writer,version:current.version,
      state:lock==='recovery'?'restore-pending':current.transfer?.maintenance?'maintenance':down||ready?'available':'unknown'},
    systemService:{installed:!!registered.installed,state:registered.state??'absent',
      headless:ready&&writer==='service',channels:ready?current.plugins?.filter(p=>p.diagnostics?.residency==='channel').length??0:0},
    userExecutor:current.transfer?.executor??{supported:null,enabled:null,connected:null}}
}

// SCM serializes OS changes. The agent independently rechecks the observed PID
// and start time while it closes admission, before the service stop is issued.
export async function guardedRestart(plan,prepare,restart){
  if(!plan.canSwitch||!plan.systemService.installed)
    throw Error('服务暂不可切换 · '+plan.instance+' · '+(plan.reason??'not-installed'))
  if(plan.writer==='service')await prepare()
  try{
    const next=await restart()
    if(next.agent?.state!=='ready'||next.agent.service?.name!==plan.instance||
        (plan.writer==='service'&&next.agent.pid===plan.pid&&next.agent.since===plan.since))
      throw Error('新服务尚未就绪。')
    return {...next,preflight:plan}
  }catch(e){
    throw Error('服务切换失败 · 原实例 '+plan.instance+' · '+(plan.version??'未知版本')+
      '。请用原配置执行 service preflight 和 service logs。'+e.message)
  }
}
