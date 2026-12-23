// SPDX-License-Identifier: MIT
import {DatabaseSync} from 'node:sqlite'
import {join} from 'node:path'

// The channel DB supplies the run/session pair. Never accept either from HTTP,
// and never return raw event payloads, tool arguments, outputs or review data.
export function channelEvents(host,rows,binding){
  let db,events,unavailable=false
  try{
    for(const row of rows){
      const {run,session,dispatch}=row
      row.events=[]
      if(dispatch?.startsWith('approval-')||dispatch?.startsWith('owner-alert-')){
        const tasks=host.tasks
        const review=tasks.db.prepare(`SELECT id,tool,session,run FROM owner_review WHERE scope=? AND
          ((dispatch=? AND json_extract(route,'$.binding')=?) OR 'owner-alert-'||id=?)`)
          .get(tasks.profile,dispatch,binding,dispatch)
        if(review){
          const work=tasks.db.prepare('SELECT events FROM work_log WHERE profile=? AND id=? AND session=?').get(tasks.profile,review.run,review.session)
          const step=work&&JSON.parse(work.events).find(e=>e.approval===review.id)
          if(step)row.events.push({type:'tool',tool:review.tool,state:step.status,at:step.at})
          for(const item of tasks.db.prepare('SELECT at,kind,via FROM owner_events WHERE scope=? AND id=? ORDER BY seq').all(tasks.profile,review.id))
            row.events.push({type:'approval',tool:review.tool,state:item.kind,at:item.at,via:item.via})
        }
      }
      if(!run||!session||!row.started||unavailable)continue
      try{
        if(!events){
          db=new DatabaseSync(join(host.home,'runtime.sqlite'),{readOnly:true})
          db.exec('PRAGMA trusted_schema=OFF; PRAGMA query_only=ON')
          events=db.prepare(`SELECT trim(event_type,'"') type,occurred_at at,
            json_extract(payload_json,'$.invocationId') invocation,
            json_extract(payload_json,'$.toolName') name,
            json_extract(payload_json,'$.isError') failed,
            json_extract(payload_json,'$.request.toolInvocation') requested,
            json_extract(payload_json,'$.decision.type') decision
            FROM agent_events WHERE run_id=? AND session_id=? AND trim(event_type,'"') IN
            ('tool.requested','tool.started','tool.completed','approval.requested','approval.answered')
            ORDER BY session_seq`)
        }
        const tools=new Map()
        for(const e of events.iterate(run,session)){
          if(e.type.startsWith('tool.')){
            if(e.name)tools.set(e.invocation,String(e.name).slice(0,100))
            const state=e.failed?'failed':e.type.split('.')[1]
            row.events.push({type:'tool',tool:tools.get(e.invocation),state,at:e.at})
          }else{
            const state=e.type==='approval.requested'?'pending':({grant:'approved',deny:'denied'})[e.decision]||'answered'
            row.events.push({type:'approval',tool:tools.get(e.requested),state,at:e.at})
          }
        }
      }catch{unavailable=true}
    }
    return unavailable
  }finally{db?.close()}
}
