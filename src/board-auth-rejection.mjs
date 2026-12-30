// SPDX-License-Identifier: MIT
import {DatabaseSync} from 'node:sqlite'
import {join} from 'node:path'

// This literal is exclusive to AccountPort::stream, before LlmRsPort is
// constructed. Provider errors carry the separate LLM_FAILURE prefix.
const rejection='agent error: 无法验证 OpenCoT 账号，请检查连接并重新登录。'
const order=['run.accepted','run.started','run.failed']

// A failed event alone cannot prove there was no inference. The native
// runner can silently retry an empty completion *before* assistant.completed.
// Its generation counter is incremented for every opened stream, including
// that empty case. Require the FINAL checkpoint linked to the exact failure.
// Missing evidence, different kernels or unreadable databases fail closed.
export function rejectedBeforeStream(home,account,model,run,session,record,page){
  if(!home||!account||!model||record?.status!=='failed'||record.id!==run||record.sessionId!==session||
     !record.laneId||page?.has_more!==false||page.events?.length!==3)return false
  const events=page.events
  if(!events.every((e,i)=>e.runId===run&&e.sessionId===session&&e.laneId===record.laneId&&e.eventId&&
    !e.operationId&&e.type===order[i]&&Number.isSafeInteger(e.sessionSeq)&&e.sessionSeq>0&&
    (!i||e.sessionSeq>events[i-1].sessionSeq)&&JSON.stringify(e.payload)===JSON.stringify(i===2?{error:rejection}:{})))return false
  const last=events[2]
  if(last.eventId!==record.checkpointEventId||last.sessionSeq!==page.next_cursor)return false
  let db
  try{
    db=new DatabaseSync(join(home,'runtime.sqlite'),{readOnly:true})
    db.exec('PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; BEGIN')
    const row=db.prepare(`SELECT 1 FROM runs r JOIN run_checkpoints c ON c.run_id=r.id
      WHERE r.id=? AND r.session_id=? AND r.lane_id=? AND r.status='failed'
      AND json_extract(r.request_metadata_json,'$.providerId')=? AND json_extract(r.request_metadata_json,'$.model')=?
      AND r.checkpoint_event_id=c.last_event_id AND c.last_event_id=? AND c.last_session_seq=?
      AND json_extract(c.state_json,'$.runId')=r.id AND json_extract(c.state_json,'$.status')='failed'
      AND json_extract(c.state_json,'$.lastEventId')=c.last_event_id
      AND json_type(c.state_json,'$.generation')='integer' AND json_extract(c.state_json,'$.generation')=0
      AND json_extract(c.state_json,'$.compaction') IS NULL AND json_extract(c.state_json,'$.contextMessages') IS NULL
      AND json_extract(c.state_json,'$.responseId') IS NULL AND json_extract(c.state_json,'$.partialResponse') IS NULL
      AND json_extract(c.state_json,'$.pendingToolCalls')='[]'
      AND COALESCE(json_extract(c.state_json,'$.completedToolCalls'),'[]')='[]'
      AND json_array_length(c.state_json,'$.messages')>0
      AND NOT EXISTS (SELECT 1 FROM json_each(c.state_json,'$.messages') m
        WHERE coalesce(json_extract(m.value,'$.role'),'') NOT IN ('user','system'))
      AND (SELECT COUNT(*) FROM agent_events WHERE run_id=r.id)=3`)
      .get(run,session,record.laneId,'opencot-account-'+account,model,last.eventId,last.sessionSeq)
    if(!row)return false
    const exact=db.prepare(`SELECT 1 FROM agent_events WHERE run_id=? AND session_id=? AND lane_id=?
      AND operation_id IS NULL AND event_id=? AND session_seq=? AND event_type=? AND payload_json=?`)
    return events.every(e=>!!exact.get(run,session,record.laneId,e.eventId,e.sessionSeq,JSON.stringify(e.type),JSON.stringify(e.payload)))
  }catch{return false}
  finally{db?.close()}
}
