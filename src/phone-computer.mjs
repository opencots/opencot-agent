// SPDX-License-Identifier: MIT
// This is a narrow adapter to the existing broker. The phone can neither
// enumerate windows nor supply handles, actions, model IDs or native tickets.
import {randomUUID,randomInt} from 'node:crypto'
import {ensure} from './work-files.mjs'

const unavailable='当前没有手机电脑授权。请在电脑的 Agents → 电脑操作中选择窗口并授权手机。'
const stale='这一步已失效。请发送「/电脑 状态」核对当前任务，切勿重复执行。'
const statusHelp='发送「/电脑 状态」查看进度，或「/电脑 停止」接管。'
const clean=s=>String(s??'').replace(/[\u0000-\u0008\u000b-\u001f\u007f\u202a-\u202e\u2066-\u2069]/gu,'')
const quoted=s=>JSON.stringify(clean(s))
const approval={approval:['批准','approve'],receipt:['分享','share'],review:['验收','accept']}
export function computerInstruction(prompt){
  const m=/^(?:\/(?:电脑|computer)(?=$|[\s:：])|(?:电脑任务|操作电脑)(?=[：:]))[\s:：]*([\s\S]*)$/iu.exec(prompt.trim())
  return m?.[1].trim()
}

export class PhoneComputer {
  constructor(pc,uid){this.pc=pc;this.uid=uid}
  current(){
    const g=this.active,pc=this.pc
    if(g&&(g.expires<=Date.now()||g.sequence!==pc.sequence||!pc.executorConnected||
        (g.run&&!g.busy&&pc.current?.id!==g.run)||
        g.worker!==pc.runtime.nativeWorker||g.connection!==pc.runtime.connection)){
      this.revoke()
      return
    }
    return g
  }
  view(){
    const g=this.current()
    if(!g)return
    const {id,target:{app,title},lane,model,expires,device}=g
    return {id,target:{app,title},lane,model,expires,claimed:!!device}
  }
  grant({ticket,model,providerId,minutes,confirm}){
    const pc=this.pc,p=pc.preview
    ensure(this.uid&&!this.current()&&!pc.current&&!pc.active&&pc.executorConnected&&confirm===true&&
      [15,60,240].includes(minutes)&&typeof ticket==='string'&&p&&!p.granted&&p.frame.id===ticket&&p.worker===pc.runtime.nativeWorker&&
      p.connection===pc.runtime.connection&&Date.now()-p.frame.time<120000&&
      p.models.some(m=>m.model===model&&m.providerId===providerId&&(p.frame.lane!=='visual'||m.vision)),
      '请重新预览窗口，核对模型和授权时长。')
    const {target,lane}=p.frame
    this.active={id:randomUUID(),target:structuredClone(target),lane,model,providerId,worker:p.worker,
      sequence:pc.sequence,connection:p.connection,expires:Date.now()+minutes*60000}
    this.expiry=setTimeout(()=>this.revoke(),minutes*60000).unref()
    pc.releasePreview()
  }
  revoke(){
    const g=this.active
    this.active=null
    clearTimeout(this.expiry)
    if(g?.run&&this.pc.current?.id===g.run)this.pc.stop()
  }
  describe(g){
    const pc=this.pc
    if(!g.run)return '已授权 '+quoted(g.target.app)+'。发送「/电脑 任务内容」开始，操作前会逐步请你确认。'
    const r=pc.read(g.run)
    if(r.state==='completed')return '电脑任务已验收。'
    if(r.state==='uncertain')return '动作结果不确定。请在电脑上核实，不会自动重试。'
    if(r.state==='paused'||r.state==='exhausted'||r.state==='cancelled')
      return '任务已暂停或结束，请在电脑上核对记录。不会自动重试。'
    if(this.current()!==g||pc.current?.id!==g.run)return '已断开或接管，请在电脑上核对结果。'
    const p=pc.pending
    if(!p||!approval[r.state])return '电脑任务处理中。'+statusHelp
    if(g.ticket!==p.ticket){
      g.ticket=p.ticket
      g.codes??=new Set()
      do{g.code=String(randomInt(100000,1000000))}while(g.codes.has(g.code))
      g.codes.add(g.code)
    }
    const [verb]=approval[r.state]
    const line='请在两分钟内发送「/电脑 '+verb+' '+g.code+'」确认，取消请发「/电脑 停止」。'
    if(r.state==='review')return '模型提交的结果\n'+clean(r.answer)+'\n'+line
    if(r.state==='receipt')return '已获得窗口的新观察。是否发给 '+quoted(g.model)+' 继续处理？\n'+line
    const a=p.prepared?.action
    if(!a||p.prepared.clipboard||a.keys?.join('+')==='ctrl+c')return '操作不在授权范围内，请停止任务。'
    const node=p.frame?.controls?.find(n=>n.ref===a.target?.ref)
    const title='目标应用 '+quoted(g.target.app)+(node?'，控件 '+quoted(node.name||node.role):'')
    return title+'\n待执行操作 '+clean(JSON.stringify(a))+'\n'+line
  }
  async command(core,device,session,instruction){
    const g=this.current(),pc=this.pc
    if(!g||core.assistant?.agentUid!==this.uid||!/^[a-f0-9]{16}$/.test(device))return unavailable
    if(g.device&&(g.device!==device||g.session!==session))return '此授权已绑定其他设备或会话，请回原会话继续。'
    if(/^(?:停止|取消|stop)$/i.test(instruction)){
      this.revoke()
      return '已撤销手机授权。已发出的动作请在电脑核对结果。'
    }
    if(g.busy)return '请稍候。'+statusHelp
    g.busy=true
    try{
      if(!instruction||/^(?:状态|进度|status)$/i.test(instruction))return this.describe(g)
      const confirm=/^(批准|分享|验收)\s+([0-9]{6})$/.exec(instruction)
      if(confirm){
        const step=approval[pc.current?.state],p=pc.pending
        if(!g.run||pc.current?.id!==g.run||!p||!step||step[0]!==confirm[1]||g.code!==confirm[2]||
          p.ticket!==g.ticket||p.expires<=Date.now())return stale
        if(step[1]==='approve'&&(!p.prepared?.action||p.prepared.clipboard||p.prepared.action.keys?.join('+')==='ctrl+c'))return stale
        g.code=g.ticket=undefined
        await pc.command(core,step[1],g.run,{ticket:p.ticket,confirm:true})
      }else{
        if(/^(批准|分享|验收|确认|同意|approve|accept|share)\b/iu.test(instruction)||/^(批准|分享|验收|确认|同意)/.test(instruction))return stale
        if(g.run)return '此授权已有一个任务。\n'+this.describe(g)
        if(instruction.length>2600||instruction.split(/\r?\n/).length>8)return '请将任务缩短到 8 行、2600 字以内。'
        if(pc.current||pc.active||pc.preview)return '电脑正在使用中，请稍后重试。'
        g.device=device
        g.session=session
        const preview=await pc.refreshGrantedPreview(g.target,g.lane,g.worker)
        try{
          if(this.current()!==g)return unavailable
          // begin() installs the job synchronously, so a revoke cannot miss
          // the new run between its creation and linking it to this grant.
          g.run=pc.begin(core,null,{goal:instruction,model:g.model,providerId:g.providerId,ticket:preview.id,limit:8,confirm:true}).id
        }finally{if(pc.preview?.frame.id===preview.id)pc.releasePreview()}
      }
      if(pc.job){
        let timer
        try{await Promise.race([pc.finished,new Promise(resolve=>{timer=setTimeout(resolve,45000)})])}
        finally{clearTimeout(timer)}
      }
      return this.describe(g)
    }catch{
      if(this.active===g)this.revoke()
      return '任务未能确认，授权已结束。请在电脑核对窗口、模型和执行记录，避免重复操作。'
    }finally{g.busy=false}
  }
}
