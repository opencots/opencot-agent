// SPDX-License-Identifier: MIT
// Only bundled stateless tools with a reviewed digest can sleep. Channel
// listeners, interactive desktop controllers and unknown releases stay eager.
export function canSleep(meta,known){
  return ['tools','search','browser'].includes(meta.id)&&known?.kind==='tool'&&meta.kind==='tool'&&
    !known.subscriptions&&!meta.subscriptions&&
    known.id===meta.id&&meta.sha256===known.sha256&&meta.worker===known.worker
}

export class ToolWorker {
  constructor(start,idle=90000){
    this.start=start
    this.idle=idle
    this.pending=0
    this.closed=false
    this.wakes=0
    this.lastWake=null
    this.coldStartMs=null
  }
  // Synchronous preparation checks eligibility, not process liveness. Probes
  // and updates use ready.promise and must actually boot the worker.
  get state(){return this.closed?'stopping':this.live?.state??'ready'}
  get sleeping(){return !this.closed&&!this.live}
  get diagnostics(){
    return {residency:this.pending?'busy':this.sleeping?'sleeping':'idle-timeout',
      lastWake:this.lastWake,coldStartMs:this.coldStartMs,inFlight:this.pending,wakes:this.wakes}
  }
  get ready(){return {promise:this.use(w=>w.ready.promise,'probe').catch(()=>false)}}
  async use(run,reason='request'){
    if(this.closed)throw Error('插件已停用。')
    clearTimeout(this.timer)
    this.pending++
    try{
      if(this.stopping)await this.stopping
      if(this.closed)throw Error('插件已停用。')
      if(!this.live){
        const start=performance.now()
        const w=this.live=this.start(child=>{if(this.live===child)this.live=null})
        this.wakes++
        this.lastWake=reason
        this.coldStartMs=null
        w.ready.promise.then(ok=>{
          if(ok&&this.live===w)this.coldStartMs=Math.round(performance.now()-start)
        },()=>{})
      }
      return await run(this.live)
    }finally{
      if(!--this.pending&&!this.closed&&this.live){
        this.timer=setTimeout(()=>{
          if(this.pending||this.closed)return
          const w=this.live
          this.live=null
          this.stopping=w?.stop()
        },this.idle)
        this.timer.unref()
      }
    }
  }
  request(type,value){return this.use(w=>w.request(type,value))}
  async stop(){
    this.closed=true
    clearTimeout(this.timer)
    await Promise.all([this.stopping,this.live?.stop()])
  }
}
