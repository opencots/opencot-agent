// SPDX-License-Identifier: MIT
import {fork} from 'node:child_process'
import {clock,dailyAfter} from './time.mjs'

const earlier=(day,n)=>new Date(Date.parse(day+'T00:00:00Z')-n*86400000).toISOString().slice(0,10)
export class NightlyMemory{
  constructor(owner){
    this.owner=owner
    this.next=0
    this.closed=false
    owner.db.exec('CREATE TABLE IF NOT EXISTS memory_nights(scope TEXT,day TEXT,note TEXT,at INTEGER,PRIMARY KEY(scope,day))')
  }
  // The supervisor and project review scheduler share this busy signal.
  get running(){return !!this.child}
  status(){
    return {next:this.next,problem:this.problem,busy:this.running,last:this.owner.get('SELECT max(at) at FROM memory_nights WHERE scope=?')?.at}
  }
  close(){this.closed=true;this.child?.kill()}
  async run(now=Date.now(),manual=false){
    const memory=this.owner.tasks.conversationMemory
    if(this.closed||this.running||memory?.syncing||memory?.review?.running||(!manual&&this.next>now))return
    const mem=this.owner,zone=mem.tasks.memory.timer(mem.scope).zone
    const cal=clock(zone),wall=cal.display(now),today=wall.slice(0,10)
    const until=manual?today:earlier(today,wall.slice(11,16)>='02:00'?1:2)
    const dayNext=dailyAfter(now,'02:00',zone)
    this.next=now+300000
    try{
      const dates=mem.all('SELECT DISTINCT o.day FROM memory_observations o LEFT JOIN memory_nights n USING(scope,day) WHERE o.scope=? AND o.day<=? AND (n.day IS NULL OR ?) ORDER BY o.day LIMIT 90',until,Number(manual))
      if(!dates.length){this.next=dayNext;return {days:0}}
      const frontier=mem.get('SELECT max(rowid) seq FROM memory_observations WHERE scope=?')?.seq??0
      const agenda=new Map(dates.map(({day})=>[day,{day,tags:{},changes:0}]))
      for(const r of mem.all('SELECT day,j.value tag,count(*) n FROM memory_observations,json_each(topics) j WHERE scope=? AND day BETWEEN ? AND ? GROUP BY day,j.value',dates[0].day,dates.at(-1).day)){
        if(agenda.has(r.day))agenda.get(r.day).tags[r.tag]=r.n
      }
      for(const r of mem.all('SELECT at FROM memory_changes WHERE scope=? ORDER BY seq DESC LIMIT 10000')){
        const day=cal.display(r.at).slice(0,10)
        if(agenda.has(day))agenda.get(day).changes++
      }
      const child=this.child=fork(new URL('./memory-night.mjs',import.meta.url),[],{
        stdio:['ignore','ignore','ignore','ipc'],execArgv:[],windowsHide:true,env:process.platform==='win32'?{SystemRoot:process.env.SystemRoot}:{}
      })
      const result=await new Promise((resolve,reject)=>{
        const timer=setTimeout(()=>{child.kill();reject(Error('deadline'))},30000)
        child.once('message',r=>{clearTimeout(timer);resolve(r)})
        child.once('error',err=>{clearTimeout(timer);reject(err)})
        child.once('exit',()=>{clearTimeout(timer);reject(Error('interrupted'))})
        child.send({days:[...agenda.values()]})
      })
      if(this.closed||!mem.tasks.current?.())return
      if(!Array.isArray(result)||result.length!==dates.length)throw Error('incomplete')
      mem.atomic(()=>{
        mem.patterns(until)
        const changed=new Set(mem.all('SELECT DISTINCT day FROM memory_observations WHERE scope=? AND rowid>?',frontier).map(r=>r.day))
        for(const {day,note} of result){
          if(!agenda.has(day)||typeof note!=='string'||note.length>1000)throw Error('unexpected round')
          if(changed.has(day))continue
          mem.db.prepare('INSERT OR REPLACE INTO memory_nights VALUES(?,?,?,?)').run(mem.scope,day,note,now)
        }
      })
      mem.lib.safeSync(now)
      const pending=mem.get('SELECT 1 FROM memory_observations o LEFT JOIN memory_nights n USING(scope,day) WHERE scope=? AND o.day<=? AND n.day IS NULL LIMIT 1',until)
      this.next=pending?now+60000:dayNext
      this.problem=null
      return {days:result.length}
    }catch{
      this.problem='本次本机整理未完成，五分钟后重试。'
      if(manual)throw Error(this.problem)
    }finally{this.child=null}
  }
}
