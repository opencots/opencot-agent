// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Read under the HostState lock, as part of a transcript snapshot or on its own.
//! No prompt, tool arguments/result, user identity, or raw provider metadata.
use super::errors;
use anyhow::{anyhow, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::sync::OnceLock;
use uuid::Uuid;

static EPOCH: OnceLock<Uuid> = OnceLock::new();

pub(crate) fn read_scoped(conn: &Connection, params: &Value) -> Result<Value> {
    let required = |key: &str| {
        params
            .get(key)
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| anyhow!("{key} is required"))
    };
    let session = required("sessionId")?;
    let workspace = required("workspaceId")?;
    let owner = conn
        .query_row(
            "SELECT workspace_id FROM logical_sessions WHERE id=?1",
            [session],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .ok_or_else(|| errors::session_not_found(session))?;
    if owner.as_deref() != Some(workspace) || session.starts_with("agent-private:") {
        return Err(errors::permission_denied(
            "session is not available in this workspace",
        ));
    }
    projection(conn, session)
}

pub(super) fn projection(conn: &Connection, session: &str) -> Result<Value> {
    let cursor: i64 = conn.query_row(
        "SELECT COALESCE(MAX(session_seq),0) FROM agent_events WHERE session_id=?1",
        [session],
        |row| row.get(0),
    )?;
    let mut runs = Vec::new();
    let mut tools = Vec::new();
    let mut pending = 0_i64;
    let mut waiting = None;
    let mut run_query = conn.prepare(
        "SELECT r.id, r.status, r.updated_at,
          (SELECT COUNT(*) FROM agent_pending_operations o
           WHERE o.session_id=r.session_id AND o.run_id=r.id
           AND o.status IN ('pending','claimed') AND o.kind IN ('approval','question')),
          EXISTS(SELECT 1 FROM agent_pending_operations o
           WHERE o.session_id=r.session_id AND o.run_id=r.id
           AND o.status IN ('pending','claimed') AND o.kind='approval')
         FROM runs r WHERE r.session_id=?1
           AND r.status IN ('accepted','queued','running','waiting_tool','waiting_question','waiting_approval')
         ORDER BY r.created_at,r.id")?;
    // A completed call cancels only the matching invocation, even with parallel tools.
    let mut phases = conn.prepare(
        r#"WITH stream AS (
            SELECT session_seq, event_type,
              CASE WHEN json_valid(payload_json) THEN json_extract(payload_json,'$.invocationId') END AS invocation
            FROM agent_events WHERE session_id=?1 AND run_id=?2
             AND event_type IN ('"tool.requested"','"tool.started"','"tool.progress"','"tool.completed"')
        ), latest AS (
            SELECT session_seq,event_type,
             ROW_NUMBER() OVER(PARTITION BY invocation ORDER BY session_seq DESC) AS pos FROM stream
        )
        SELECT session_seq,event_type FROM latest
        WHERE pos=1 AND event_type!='"tool.completed"' ORDER BY session_seq"#)?;
    let mut rows = run_query.query([session])?;
    while let Some(row) = rows.next()? {
        let run: String = row.get(0)?;
        let status: String = row.get(1)?;
        let count = row.get::<_, i64>(3)?;
        if status == "waiting_approval" || row.get::<_, bool>(4)? {
            waiting = Some("approval");
        } else if waiting.is_none() && (status == "waiting_question" || count > 0) {
            waiting = Some("owner");
        }
        pending += count;
        runs.push(json!({"runId":run, "status":status, "updatedAt":row.get::<_, i64>(2)?}));
        let mut events = phases.query(params![session, run])?;
        while let Some(event) = events.next()? {
            let kind: String = event.get(1)?;
            tools.push(
                json!({"runId":run,"phase":kind.trim_matches('"').trim_start_matches("tool."),
                              "sessionSeq":event.get::<_, i64>(0)?}),
            );
        }
    }
    let mut children = conn.prepare(
        "SELECT id,child_session_id,status,updated_at FROM tasks WHERE parent_session_id=?1
         AND cancel_requested=0 AND (status IN ('planned','queued') OR
            (status='running' AND (lease_until IS NULL OR lease_until>?2)))
         ORDER BY updated_at,id",
    )?;
    let tasks = children
        .query_map(params![session, crate::now_ms()], |row| {
            Ok(json!({
                "taskId": row.get::<_, String>(0)?, "childSessionId": row.get::<_, String>(1)?,
                "status": row.get::<_, String>(2)?, "revision": row.get::<_, i64>(3)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let running = tasks.iter().filter(|t| t["status"] == "running").count();
    let (work_revision, work) =
        crate::session::active_work::recovery_work(conn, session, &runs, waiting)?;
    let status = if pending > 0 || waiting.is_some() {
        "waiting"
    } else if !runs.is_empty() || !tasks.is_empty() {
        "active"
    } else {
        "idle"
    };
    Ok(json!({
        "available":true,"status":status,"cursor":cursor,"epoch":EPOCH.get_or_init(Uuid::new_v4).to_string(),
        "activeRuns":runs,"tasks":tasks,"tools":tools,"pendingCount":pending,"workRevision":work_revision,"work":work,
        "background":{"queued":tasks.len()-running,"running":running},"budget":latest_budget(conn,session)?,
        "compaction":latest_compaction(conn,session)?
    }))
}

/// Durable folds only. A transient in-run trim, rejected summary or an older
/// zero-filled mark must never be reported as saved context or provider usage.
fn latest_compaction(conn: &Connection, session: &str) -> Result<Value> {
    let row = conn
        .query_row(
            "SELECT tokens_before,tokens_after,created_at FROM session_context_folds
             WHERE session_id=?1 ORDER BY created_at DESC,id DESC LIMIT 1",
            [session],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)),
        )
        .optional()?;
    let Some((before, after, at)) = row else {
        return Ok(Value::Null);
    };
    if !(0 < after && after < before && at > 0) {
        return Ok(Value::Null);
    }
    let saved = before - after;
    Ok(json!({
        "status":"saved","at":at,"tokensBefore":before,"tokensAfter":after,
        "savedTokens":saved,"savedPercent":(saved as f64 * 1000.0 / before as f64).round() / 10.0
    }))
}

// Only project known numeric metrics and closed enums, including from imported event logs.
fn latest_budget(conn: &Connection, session: &str) -> Result<Value> {
    let raw = conn.query_row(
        r#"SELECT CASE WHEN json_valid(payload_json) AND json_type(payload_json,'$.budget')='object'
        THEN json_extract(payload_json,'$.budget') END FROM agent_events
        WHERE session_id=?1 AND event_type='"assistant.completed"' ORDER BY session_seq DESC LIMIT 1"#,
        [session], |row| row.get::<_,Option<String>>(0)).optional()?.flatten();
    let Some(data) = raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()) else {
        return Ok(Value::Null);
    };
    let mut out = json!({});
    for key in [
        "estimatedInput",
        "baselineInput",
        "actualInput",
        "cacheRead",
        "cacheWrite",
        "outputReserve",
        "limit",
        "samples",
        "minSamples",
        "p95Error",
        "calibratedP95Error",
        "overLimitRate",
        "calibratedInput",
        "systemTokens",
        "toolTokens",
        "historyTokens",
        "attachmentTokens",
        "memoryBytes",
        "knowledgeBytes",
    ] {
        if data[key].is_number() || data[key].is_null() {
            out[key] = data[key].clone();
        }
    }
    for key in ["calibrationReady", "sampleAccepted", "persisted"] {
        if data[key].is_boolean() {
            out[key] = data[key].clone();
        }
    }
    for (key, values) in [
        ("mode", &["off", "observe", "on"][..]),
        ("policy", &["auto", "observe", "on"][..]),
        ("calibrationStatus", &["warming", "unstable", "no_gain", "ready", "unavailable"][..]),
        ("rejectionReason", &["missing_usage", "invalid_usage", "outlier", "no_group", "storage_unavailable"][..]),
        ("inputType", &["text", "tools", "image", "attachment"][..]),
    ] {
        if data[key].as_str().is_some_and(|s| values.contains(&s)) {
            out[key] = data[key].clone();
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_snapshot_is_private_stable_and_only_reports_inflight_work() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(r#"
          CREATE TABLE logical_sessions(id,workspace_id,current_branch_id);
          INSERT INTO logical_sessions VALUES ('s','w','main'),('agent-private:g','w','main');
          CREATE TABLE runs(id,session_id,status,updated_at,created_at);
          CREATE TABLE tasks(id,parent_session_id,child_session_id,status,cancel_requested,lease_until,updated_at);
          CREATE TABLE agent_events(session_id,session_seq,run_id,event_type,payload_json);
          CREATE TABLE session_context_folds(id INTEGER PRIMARY KEY,session_id,tokens_before,tokens_after,created_at,summary);
          CREATE TABLE agent_pending_operations(session_id,run_id,kind,status);
        "#)?;
        let req = json!({"workspaceId":"w","sessionId":"s"});
        let empty = read_scoped(&conn, &req)?;
        assert_eq!(empty["status"], "idle");
        assert!(empty["compaction"].is_null());
        conn.execute_batch(
            "INSERT INTO session_context_folds VALUES
              (1,'s',12,5,100,'SECRET'),(2,'s',300,200,100,'SECRET'),(3,'x',30,1,200,'SECRET');",
        )?;
        assert_eq!(read_scoped(&conn, &req)?["compaction"], json!({
            "status":"saved","at":100,"tokensBefore":300,"tokensAfter":200,
            "savedTokens":100,"savedPercent":33.3
        }));
        for (s, w) in [
            ("s", "bad"),
            ("agent-private:g", "w"),
            ("missing", "w"),
            ("s", ""),
        ] {
            assert!(read_scoped(&conn, &json!({"workspaceId":w,"sessionId":s})).is_err());
        }
        conn.execute_batch(r#"
          INSERT INTO runs VALUES ('a','s','running',1,1), ('b','s','failed',2,2), ('x','other','running',3,3);
          INSERT INTO agent_pending_operations VALUES ('s','b','approval','pending');
          INSERT INTO tasks VALUES ('c','s','sub','running',0,NULL,12),
              ('d','s','dead','running',0,0,14), ('e','s','over','completed',0,NULL,16);
          INSERT INTO agent_events VALUES
              ('s',1,'a','"tool.requested"','{"invocationId":"a","arguments":"SECRET"}'),
              ('s',2,'a','"tool.started"','{"invocationId":"a"}'),
              ('s',3,'a','"tool.started"','{"invocationId":"b"}'),
              ('s',4,'a','"tool.completed"','{"invocationId":"b"}'),
              ('s',5,'b','"tool.started"','{"invocationId":"c"}'),
              ('s',6,'a','"assistant.completed"','{"budget":{"mode":"SECRET","estimatedInput":7,"actualInput":"SECRET"}}'),
              ('other',33,'x','"tool.started"','{"invocationId":"c"}');
          CREATE TABLE session_branches(session_id,branch_id,head_turn_id,base_turn_id);
          INSERT INTO session_branches VALUES ('s','main','turn:a',NULL);
          CREATE TABLE session_active_work(session_id,branch_id,turn_id,revision,updated_at,work_json,run_id);
          INSERT INTO session_active_work VALUES ('s','main','turn:a',42,3,'{}','a'),
            ('s','main','turn:b',64,9,'{}','b'),('s','other','turn:c',66,8,'{}','c');
        "#)?;
        let data = read_scoped(&conn, &req)?;
        assert!(!data.to_string().contains("SECRET"));
        assert_eq!(data["status"], "active");
        assert_eq!(data["workRevision"], 42);
        assert_eq!(data["work"], Value::Null);
        assert_eq!(data["cursor"], 6);
        assert_eq!(
            data["tools"],
            json!([{"runId":"a","sessionSeq":2,"phase":"started"}])
        );
        assert_eq!(
            data["tasks"],
            json!([{"taskId":"c","childSessionId":"sub","status":"running","revision":12}])
        );
        assert_eq!(data["budget"]["estimatedInput"], 7);
        for _ in 0..100 {
            assert_eq!(read_scoped(&conn, &req)?, data);
        }
        conn.execute_batch(
            "INSERT INTO agent_pending_operations VALUES ('s','a','approval','pending');",
        )?;
        assert_eq!(read_scoped(&conn, &req)?["status"], "waiting");
        conn.execute_batch(
            "UPDATE runs SET status='completed'; UPDATE tasks SET status='completed';",
        )?;
        let idle = read_scoped(&conn, &req)?;
        assert_eq!(idle["status"], "idle");
        assert_eq!(idle["pendingCount"], 0);
        for key in ["tools", "tasks", "activeRuns"] {
            assert_eq!(idle[key], json!([]));
        }
        Ok(())
    }
}
