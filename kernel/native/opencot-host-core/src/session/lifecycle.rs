// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Independent conversation copies and the host-side recycle bin. No action
//! here schedules a run, imports approvals, or replays transcript events.
use super::store;
use crate::HostState;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use uuid::Uuid;

type Reply = Result<Value, Value>;

fn db(e: impl std::fmt::Display) -> Value {
    json!({"code":-32001,"message":e.to_string()})
}
fn missing() -> Value {
    json!({"code":-32004,"message":"Session unavailable in this workspace"})
}
fn invalid(message: &str) -> Value {
    json!({"code":-32602,"message":message})
}
fn text<'a>(p: &'a Value, key: &str) -> Result<&'a str, Value> {
    p[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid(key))
}

pub(crate) fn retired(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_recycle WHERE session_id=?)",
        [id],
        |r| r.get(0),
    )
}

fn idle(conn: &Connection, id: &str) -> Result<(), Value> {
    let active:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM runs WHERE session_id=?1 AND status IN
        ('accepted','running','waiting_tool','waiting_question','waiting_approval'))
        OR EXISTS(SELECT 1 FROM turns t WHERE t.session_id=?1 AND t.status='running'
        AND NOT EXISTS (SELECT 1 FROM runs r WHERE r.session_id=?1 AND 'turn:'||r.id=t.id)
        AND t.id=(SELECT head_turn_id FROM session_branches WHERE session_id=?1 AND head_turn_id=t.id LIMIT 1)
        AND NOT EXISTS (SELECT 1 FROM session_messages m WHERE m.turn_id=t.id AND m.role='assistant'))",
        [id],|r|r.get(0)).map_err(db)?;
    if active {
        return Err(invalid("Session busy"));
    }
    Ok(())
}

// Agent-captured turns use the run's terminal state. Imported, local and
// already-split turns use the independent turn state.
pub(crate) fn boundaries(
    conn: &Connection,
    id: &str,
    transcript: &[store::Message],
) -> rusqlite::Result<HashMap<String, (bool, Option<String>)>> {
    // In-place compaction changes only the model window. A split still copies
    // the complete original prefix and the work facts at that exact boundary.
    // Multi-segment rotations retain their existing separate lifecycle.
    let blocked:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM context_checkpoints WHERE session_id=?1 OR next_session_id=?1)
        OR EXISTS(SELECT 1 FROM logical_sessions WHERE id=?1 AND (status='archived' OR kind!='root' OR owner_task_id IS NOT NULL))",
        [id],|r|r.get(0))?;
    let mut q=conn.prepare("SELECT t.id, COALESCE(r.status,t.status), o.source_turn
        FROM turns t LEFT JOIN runs r ON r.id=substr(t.id,6) AND t.id LIKE 'turn:%' AND r.session_id=t.session_id
        LEFT JOIN session_copy_turns o ON o.turn_id=t.id WHERE t.session_id=?1")?;
    let turns = q
        .query_map([id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?),
            ))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    let mut out = HashMap::new();
    let mut saw_request = false;
    let mut last = None;
    for (i, m) in transcript.iter().enumerate() {
        if last != Some(&m.turn_id) {
            saw_request = false;
            last = Some(&m.turn_id);
        }
        saw_request |= m.role == "user";
        let Some((status, origin)) = turns.get(&m.turn_id) else {
            continue;
        };
        let ok = !blocked
            && saw_request
            && m.role == "assistant"
            && status == "completed"
            && transcript
                .get(i + 1)
                .is_none_or(|next| next.turn_id != m.turn_id)
            && !m
                .parts
                .iter()
                .any(|p| p.kind == "tool" || p.kind == "toolCall" || p.kind == "toolInvocation")
            && serde_json::from_str::<Value>(&m.content_json)
                .ok()
                .is_some_and(|c| c["text"].as_str().is_some_and(|s| !s.trim().is_empty()));
        out.insert(m.id.clone(), (ok, origin.clone()));
    }
    Ok(out)
}

fn split(state: &mut HostState, p: &Value, id: &str, workspace: &str) -> Reply {
    let at = text(p, "atMessageId")?;
    let request = text(p, "requestId")?;
    let chosen = p["newSessionId"].as_str();
    if request.len() > 180
        || chosen.is_some_and(|s| {
            s.is_empty()
                || s.len() > 128
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
    {
        return Err(invalid("Invalid request or session id"));
    }
    let title = p["title"].as_str().unwrap_or("").trim();
    let now = crate::now_ms();
    let tx = state
        .runtime
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(db)?;
    let prior: Option<(String, String, String, String)> = tx
        .query_row(
            "SELECT target,source,through_message,workspace FROM session_copies WHERE request_id=?",
            [request],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(db)?;
    if let Some((target, original, boundary, owner)) = prior {
        if original != id
            || owner != workspace
            || at != boundary
            || chosen.is_some_and(|x| x != target)
            || retired(&tx, &target).map_err(db)?
            || !tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM logical_sessions WHERE id=? AND workspace_id=?)",
                    params![target, workspace],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(db)?
        {
            return Err(invalid("Conflicting or retired branch"));
        }
        return Ok(json!({"sessionId":target,"sourceSessionId":id}));
    }
    let target = chosen
        .map(str::to_owned)
        .unwrap_or_else(|| format!("session-{}", Uuid::new_v4()));
    if retired(&tx, &target).map_err(db)? {
        return Err(invalid("Target session retired"));
    }
    idle(&tx, id)?;
    let transcript = store::list_branch_transcript(&tx, id).map_err(db)?;
    let boundaries = boundaries(&tx, id, &transcript).map_err(db)?;
    if !boundaries.get(at).is_some_and(|b| b.0) {
        return Err(invalid("Choose a complete reply in the current transcript"));
    }
    let cut = transcript
        .iter()
        .position(|m| m.id == at)
        .ok_or_else(missing)?
        + 1;
    let inserted=tx.execute("INSERT INTO logical_sessions(id,workspace_id,runtime,project_path,title,status,created_at,updated_at,settings_json)
        SELECT ?1,workspace_id,runtime,project_path,COALESCE(NULLIF(?2,''),title),'idle',?3,?3,
        CASE WHEN json_valid(settings_json) THEN json_remove(settings_json,'$.allowedTools','$.permissionMode','$.approvals','$.permissions') ELSE '{}' END
        FROM logical_sessions WHERE id=?4 AND workspace_id=?5 AND kind='root' AND owner_task_id IS NULL AND status!='archived'",
        params![target,title,now,id,workspace]).map_err(db)?;
    if inserted != 1 {
        return Err(missing());
    }
    tx.execute("INSERT INTO session_copies (request_id,target,source,through_message,workspace) VALUES(?,?,?,?,?)",
        params![request,target,id,at,workspace]).map_err(db)?;
    tx.execute("INSERT INTO agent_session_compositions(session_id,agent_id,agent_uid,agent_content_hash,model_id,permission_level,skill_ids_json,skill_mode,captured_at,kind,composition_locked,created_at,updated_at,intent_card_json,tool_policy_json,expert_json)
        SELECT ?1,agent_id,agent_uid,agent_content_hash,model_id,permission_level,skill_ids_json,skill_mode,captured_at,kind,1,?2,?2,intent_card_json,tool_policy_json,expert_json FROM agent_session_compositions WHERE session_id=?3",
        params![target,now,id]).map_err(db)?;
    store::ensure_default_branch(&tx, &target, now).map_err(db)?;
    let mut last = None;
    let mut parent: Option<String> = None;
    for m in &transcript[..cut] {
        if last != Some(&m.turn_id) {
            let turn = format!("copy-{}", Uuid::new_v4());
            store::insert_turn(&tx, &target, &turn, parent.as_deref(), m.created_at).map_err(db)?;
            let origin = boundaries
                .get(&m.id)
                .and_then(|b| b.1.as_ref())
                .unwrap_or(&m.turn_id);
            tx.execute(
                "INSERT INTO session_copy_turns(turn_id,source_turn) VALUES(?,?)",
                params![turn, origin],
            )
            .map_err(db)?;
            store::complete_turn(&tx, &turn, now).map_err(db)?;
            parent = Some(turn);
            last = Some(&m.turn_id);
        }
        let key = format!("copy-{}", Uuid::new_v4());
        store::upsert_message(
            &tx,
            &key,
            &target,
            parent.as_deref().unwrap(),
            &m.role,
            &m.content_json,
            m.created_at,
        )
        .map_err(db)?;
        store::replace_parts(&tx, &key, &m.parts).map_err(db)?;
    }
    super::active_work::fork_at(&tx, id, &target, at, now).map_err(db)?;
    let path = crate::knowledge::store::db_path(&state.runtime_path);
    if path.is_file() {
        let knowledge = crate::knowledge::store::open(&path).map_err(db)?;
        knowledge.execute("INSERT INTO knowledge_session_refs(session_id,source_id,mode,created_at)
            SELECT ?1,r.source_id,r.mode,?2 FROM knowledge_session_refs r JOIN knowledge_sources s ON s.id=r.source_id
            WHERE r.session_id=?3 AND s.enabled=1 ON CONFLICT(session_id,source_id) DO UPDATE SET mode=excluded.mode",
            params![target,now,id]).map_err(db)?;
        if let Err(e) = tx.commit() {
            let _ = crate::knowledge::store::delete_session_refs(&knowledge, &target);
            return Err(db(e));
        }
    } else {
        tx.commit().map_err(db)?
    }
    Ok(json!({"sessionId":target,"sourceSessionId":id,"messages":cut}))
}

pub(crate) fn change(state: &mut HostState, method: &str, p: &Value) -> Reply {
    let id = text(p, "sessionId")?;
    let workspace = text(p, "workspaceId")?;
    if method == "session.split" {
        crate::assert_session_access(state, id, Some(workspace))?;
        return split(state, p, id, workspace);
    }
    if matches!(
        id,
        "agent-main" | "agent-pet" | "agent-system" | "main" | "pet" | "system" | "." | ".."
    ) {
        return Err(invalid("Reserved session"));
    }
    let prior: Option<(String, String, bool)> = state
        .runtime
        .query_row(
            "SELECT workspace,previous,purged FROM session_recycle WHERE session_id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(db)?;
    if prior.as_ref().is_some_and(|row| row.0 != workspace) {
        return Err(missing());
    }
    if prior.as_ref().is_some_and(|row| row.2) {
        return if method == "session.purge" && p["confirm"] == true {
            Ok(json!({"sessionId":id,"purged":true}))
        } else {
            Err(missing())
        };
    }
    if prior.is_none() {
        crate::assert_session_access(state, id, Some(workspace))?;
    }
    idle(&state.runtime, id)?;
    let permitted:bool=state.runtime.query_row("SELECT EXISTS(SELECT 1 FROM logical_sessions
        WHERE id=? AND kind='root' AND owner_task_id IS NULL AND status NOT IN ('running','waiting_approval'))",[id],|r|r.get(0)).map_err(db)?;
    if !permitted {
        return Err(invalid("Protected or busy session"));
    }
    let now = crate::now_ms();
    if method == "session.purge" {
        if p["confirm"] != true || prior.is_none() {
            return Err(invalid("Explicit confirmation and trash required"));
        }
        // delete_session does the cascade, tombstone, reference and rollout cleanup.
        return crate::remove_session(state, &json!({"sessionId":id}), Some(workspace));
    }
    let tx = state.runtime.transaction().map_err(db)?;
    let trash = method == "session.trash";
    if trash && prior.is_none() {
        tx.execute(
            "INSERT INTO session_recycle(session_id,workspace,previous,deleted_at)
            SELECT id,workspace_id,status,?1 FROM logical_sessions WHERE id=?2 AND workspace_id=?3",
            params![now, id, workspace],
        )
        .map_err(db)?;
        // Older clients only see workspace-bound rows. Detach the row without
        // disturbing its composition, messages, original id or project.
        tx.execute("UPDATE logical_sessions SET workspace_id=NULL,status='archived',is_pinned=0,updated_at=? WHERE id=?",params![now,id]).map_err(db)?;
        tx.execute(
            "UPDATE history_chunks SET status='recycled' WHERE session_id=? AND status='active'",
            [id],
        )
        .map_err(db)?;
    } else if let (false, Some((_, previous, _))) = (trash, prior) {
        tx.execute(
            "UPDATE logical_sessions SET workspace_id=?,status=?,updated_at=? WHERE id=?",
            params![workspace, previous, now, id],
        )
        .map_err(db)?;
        tx.execute("DELETE FROM session_recycle WHERE session_id=?", [id])
            .map_err(db)?;
        tx.execute(
            "UPDATE history_chunks SET status='active' WHERE session_id=? AND status='recycled'",
            [id],
        )
        .map_err(db)?;
    }
    tx.commit().map_err(db)?;
    Ok(json!({"sessionId":id,"deleted":trash,"restored":!trash}))
}

pub(crate) fn purge_records(tx: &Connection, id: &str, workspace: &str) -> rusqlite::Result<()> {
    tx.execute("INSERT INTO session_recycle(session_id,workspace,previous,deleted_at,purged) VALUES(?,?,'',?,1)
        ON CONFLICT(session_id) DO UPDATE SET purged=1,previous=''",params![id,workspace,crate::now_ms()])?;
    for sql in [
        "DELETE FROM history_chunks_fts WHERE session_id=?",
        "DELETE FROM agent_session_compositions WHERE session_id=?",
        "DELETE FROM session_context_folds WHERE session_id=?",
        "DELETE FROM context_checkpoints WHERE session_id=?",
        "DELETE FROM session_copy_turns WHERE turn_id IN (SELECT id FROM turns WHERE session_id=?)",
        "DELETE FROM runtime_ingest_events WHERE session_id=?",
        "DELETE FROM run_checkpoints WHERE run_id IN (SELECT id FROM runs WHERE session_id=?)",
        "DELETE FROM agent_events WHERE session_id=?",
        "DELETE FROM runs WHERE session_id=?",
    ] {
        tx.execute(sql, [id])?;
    }
    Ok(())
}

// Protect service boundaries with a real on-disk host. The tests do not
// require an account, provider or network.
#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, HostState) {
        let tmp = tempfile::tempdir().unwrap();
        let s = HostState::open(tmp.path().join("host.sqlite")).unwrap();
        let c = &s.runtime;
        c.execute_batch("INSERT INTO workspaces(id,name,root_path,created_at,updated_at) VALUES('w','w','w',1,1);
        INSERT INTO logical_sessions(id,workspace_id,runtime,settings_json,created_at,updated_at) VALUES('source','w','opencot','{\"permissionMode\":\"allow\",\"allowedTools\":[\"file.write\"],\"modelId\":\"test\"}',1,1);
        INSERT INTO agent_session_compositions(session_id,agent_id,agent_uid,model_id,created_at,updated_at)
            VALUES('source','reviewer','uid','model',1,1);").unwrap();
        for n in 0..3 {
            let turn = format!("t{n}");
            let parent = (n > 0).then(|| format!("t{}", n - 1));
            store::insert_turn(c, "source", &turn, parent.as_deref(), n).unwrap();
            for (suffix, role) in [("u", "user"), ("a", "assistant"), ("b", "assistant")] {
                store::upsert_message(
                    c,
                    &format!("{turn}{suffix}"),
                    "source",
                    &turn,
                    role,
                    r#"{"text":"message"}"#,
                    n,
                )
                .unwrap();
            }
            store::complete_turn(c, &turn, n).unwrap();
        }
        (tmp, s)
    }
    fn args() -> Value {
        json!({"sessionId":"source","workspaceId":"w","requestId":"one","atMessageId":"t1b","title":"Test"})
    }

    #[test]
    fn exact_independent_copy_has_identity_no_grants_and_no_side_effects() {
        let (_tmp, mut s) = fixture();
        let mut p = args();
        for bad in ["t0u", "t1a", "no-such-message"] {
            p["atMessageId"] = json!(bad);
            assert!(change(&mut s, "session.split", &p).is_err());
        }
        let id = change(&mut s, "session.split", &args()).unwrap()["sessionId"].clone();
        assert_eq!(
            change(&mut s, "session.split", &args()).unwrap()["sessionId"],
            id
        );
        let target = json!({"sessionId":id,"workspaceId":"w"});
        let copy = crate::get_session(&mut s, &target).unwrap();
        assert_eq!(copy["messages"].as_array().unwrap().len(), 6);
        assert_eq!(copy["messages"][5]["sourceTurnId"], "t1");
        assert_eq!(copy["messages"][5]["branchable"], true);
        assert_eq!(copy["session"]["agentUid"], "uid");
        assert!(copy["session"]["settings"]["allowedTools"].is_null());
        assert!(copy["session"]["settings"]["permissionMode"].is_null());
        assert_eq!(copy["session"]["settings"]["modelId"], "test");
        assert_eq!(
            s.runtime
                .query_row("SELECT COUNT(*) FROM runs", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            store::durable_message_count(&s.runtime, "source").unwrap(),
            9
        );
        assert!(change(&mut s, "session.purge", &target).is_err());
    }
    #[test]
    fn recycle_authority_survives_restart_and_purge_blocks_late_writes() {
        let (tmp, mut s) = fixture();
        let mut p = args();
        p["workspaceId"] = json!("other");
        assert!(change(&mut s, "session.trash", &p).is_err());
        change(&mut s, "session.trash", &args()).unwrap();
        drop(s);
        let mut s = HostState::open(tmp.path().join("host.sqlite")).unwrap();
        assert!(crate::list_sessions(&mut s, &args()).unwrap()["sessions"]
            .as_array()
            .unwrap()
            .is_empty());
        let all = crate::list_sessions(&mut s, &json!({"workspaceId":"w","includeDeleted":true}))
            .unwrap();
        assert_eq!(all["sessions"][0]["deleted"], true);
        assert_eq!(all["sessions"][0]["workspaceId"], "w");
        assert!(change(&mut s, "session.restore", &p).is_err());
        change(&mut s, "session.restore", &args()).unwrap();
        assert_eq!(
            crate::get_session(&mut s, &args()).unwrap()["messages"]
                .as_array()
                .unwrap()
                .len(),
            9
        );
        change(&mut s, "session.trash", &args()).unwrap();
        assert!(change(&mut s, "session.purge", &args()).is_err());
        let confirmed = json!({"workspaceId":"w","sessionId":"source","confirm":true});
        for _ in 0..2 {
            change(&mut s, "session.purge", &confirmed).unwrap();
        }
        assert!(change(&mut s, "session.restore", &args()).is_err());
        assert_eq!(
            store::durable_message_count(&s.runtime, "source").unwrap(),
            0
        );
        let late = crate::dispatch(
            &mut s,
            json!({"id":1,"jsonrpc":"2.0","method":"session.create",
            "params":{"workspaceId":"w","sessionId":"source","runtime":"opencot"}}),
        )
        .unwrap();
        assert!(!late["error"].is_null());
    }
    #[test]
    fn approvals_block_split_and_trash() {
        let (_dir, mut s) = fixture();
        s.runtime
            .execute_batch(
                "INSERT INTO runs(id,session_id,lane_id,status,prompt,created_at,updated_at)
        VALUES('some-run','source','main','waiting_approval','test',1,1)",
            )
            .unwrap();
        assert!(change(&mut s, "session.split", &args()).is_err());
        assert!(change(&mut s, "session.trash", &args()).is_err());
    }
}
