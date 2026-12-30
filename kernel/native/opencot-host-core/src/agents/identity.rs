// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Permanent identities live outside the rebuildable file index.
//! An alias is unique within its workspace, including retired generations.
use anyhow::{anyhow, bail, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::Path;

// Reject alternate casing on case-insensitive disks and redirected persona
// directories. One file must not be registered under two aliases.
pub fn check_directory(root: &Path, alias: Option<&str>) -> Result<()> {
    let base = super::agents_dir(root);
    if !base.try_exists()? && !base.is_symlink() {
        return Ok(());
    }
    let canonical = root.canonicalize()?;
    let expected = super::agents_dir(&canonical);
    if base.canonicalize()? != expected {
        bail!("agent directory cannot be redirected");
    }
    if let Some(id) = alias {
        let dir = base.join(id);
        if dir.try_exists()? && dir.canonicalize()? != expected.join(id) {
            bail!("invalid or redirected agent alias");
        }
        if super::document_path(root, id).is_symlink()
            || super::agent_memory_dir(root, id).is_symlink()
        {
            bail!("agent files cannot be redirected");
        }
    }
    Ok(())
}

pub fn retired(conn: &Connection, workspace: &str, id: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_identities WHERE workspace_id=? AND agent_id=? AND retired_at IS NOT NULL)",
        params![workspace,id],|r|r.get(0)
    )?)
}

pub fn reserved(conn: &Connection, workspace: &str, id: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_identities WHERE workspace_id=? AND agent_id=?)",
        params![workspace, id],
        |r| r.get(0),
    )?)
}

pub fn register(conn: &Connection, workspace: &str, id: &str) -> Result<String> {
    if !reserved(conn, workspace, id)? {
        conn.execute(
            "INSERT INTO agent_identities(uid,workspace_id,agent_id) VALUES (?1,?2,?3)
             ON CONFLICT(workspace_id,agent_id) DO NOTHING",
            params![uuid::Uuid::new_v4().to_string(), workspace, id],
        )?;
    }
    conn.query_row(
        "SELECT uid FROM agent_identities WHERE workspace_id=? AND agent_id=? AND retired_at IS NULL",
        params![workspace, id], |r| r.get(0),
    ).optional()?.ok_or_else(|| anyhow!("agent {id} has been retired"))
}

pub fn retire(conn: &Connection, workspace: &str, id: &str) -> Result<()> {
    conn.execute("UPDATE agent_identities SET retired_at=? WHERE workspace_id=? AND agent_id=? AND retired_at IS NULL",
        params![crate::now_ms(), workspace, id])?;
    Ok(())
}

// Run during registration, under the workspace lock. Only backfill legacy
// sessions whose persona matches and whose pin postdates the indexed agent.
// An older generation can have identical text. Ambiguous history stays readable.
pub fn migrate(conn: &Connection, workspace: &str, root: &Path) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT agent_id FROM agent_identities WHERE workspace_id=?1 AND retired_at IS NULL
         UNION SELECT id FROM agents WHERE workspace_id=?1
         UNION SELECT c.agent_id FROM agent_session_compositions c
            JOIN logical_sessions s ON s.id=c.session_id
            WHERE s.workspace_id=?1 AND c.agent_id IS NOT NULL AND c.agent_uid IS NULL",
    )?;
    let aliases = stmt
        .query_map([workspace], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in aliases {
        if super::store::checked_id(&id).is_err() {
            continue;
        }
        check_directory(root, Some(&id))?;
        if reserved(conn, workspace, &id)? {
            if !super::document_path(root, &id).try_exists()? {
                retire(conn, workspace, &id)?;
            }
            continue;
        }
        let uid = register(conn, workspace, &id)?;
        if !super::document_path(root, &id).try_exists()? {
            retire(conn, workspace, &id)?;
            continue;
        }
        let hash = super::read_hash(root, &id);
        if !hash.is_empty() {
            conn.execute(
                "UPDATE agent_session_compositions SET agent_uid=?1
                WHERE agent_uid IS NULL AND agent_id=?2 AND agent_content_hash=?3 AND kind='pinned'
                AND session_id IN (SELECT id FROM logical_sessions WHERE workspace_id=?4)
                AND COALESCE(captured_at,created_at) >=
                    (SELECT created_at FROM agents WHERE workspace_id=?4 AND id=?2)",
                params![uid, id, hash, workspace],
            )?;
        }
    }
    Ok(())
}

// A UID can select an alias only in the supplied workspace. If both are
// supplied, they must designate exactly the same active record.
pub fn resolve(
    conn: &Connection,
    workspace: &str,
    uid: &Value,
    alias: Option<&str>,
) -> Result<String, Value> {
    let invalid = || json!({"code":-32602,"message":"agentUid does not match an active agent in this workspace"});
    let id: String = conn.query_row(
        "SELECT agent_id FROM agent_identities WHERE workspace_id=? AND uid=? AND retired_at IS NULL",
        params![workspace,uid.as_str().ok_or_else(invalid)?], |r| r.get(0)
    ).map_err(|_| invalid())?;
    if alias.is_some_and(|a| a != id) {
        return Err(invalid());
    }
    Ok(id)
}

pub fn require_active(conn: &Connection, session: &str) -> Result<()> {
    let row = conn
        .query_row(
            "SELECT s.workspace_id, w.root_path, c.agent_id, a.uid
         FROM logical_sessions s JOIN workspaces w ON w.id=s.workspace_id
         LEFT JOIN agent_session_compositions c ON c.session_id=s.id
         LEFT JOIN agent_identities a ON a.uid=c.agent_uid AND a.workspace_id=s.workspace_id
            AND a.agent_id=c.agent_id AND a.retired_at IS NULL
         WHERE s.id=?",
            [session],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()?;
    if let Some((workspace, root, id, uid)) = row {
        let root = Path::new(&root);
        crate::resource::check_registration(conn, &workspace, root)
            .map_err(|e| anyhow!("{}", e["message"]))?;
        if let Some(id) = id {
            check_directory(root, Some(&id))?;
            if uid.is_none() || !super::document_path(root, &id).is_file() {
                bail!("智能体已退役或旧会话归属无法确认，该会话仅可查看。");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dispatch, HostState};
    use std::fs;

    fn call(host: &mut HostState, method: &str, params: Value) -> Value {
        let r = dispatch(
            host,
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
        )
        .unwrap();
        assert!(r.get("error").is_none(), "{method}: {r}");
        r["result"].clone()
    }

    #[test]
    fn ownership_is_durable_and_foreign_opens_are_non_destructive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("project");
        fs::create_dir(&path).unwrap();
        let db = dir.path().join("one.sqlite");
        let mut first = HostState::open(&db).unwrap();
        let open = json!({"workspaceId":"agent","rootPath":path});
        call(&mut first, "workspace.open", open.clone());
        let metadata = path.join(".opencot/workspace.json");
        let bytes = fs::read(&metadata).unwrap();
        drop(first);
        let mut second = HostState::open(dir.path().join("two.sqlite")).unwrap();
        let other = dispatch(
            &mut second,
            json!({"jsonrpc":"2.0","id":2,"method":"workspace.open","params":open}),
        )
        .unwrap();
        assert!(other.get("error").is_some(), "{other}");
        assert_eq!(fs::read(&metadata).unwrap(), bytes);
        assert_eq!(
            call(&mut second, "workspace.list", json!({}))["workspaces"],
            json!([])
        );
        let mut first = HostState::open(&db).unwrap();
        assert_eq!(
            call(&mut first, "workspace.open", json!({"rootPath":path}))["workspace"]["id"],
            "agent"
        );
    }

    #[test]
    fn matching_aliases_have_distinct_uids_and_tool_pins_and_cannot_be_reused() {
        let dir = tempfile::tempdir().unwrap();
        let mut host = HostState::open(dir.path().join("host.sqlite")).unwrap();
        let mut uids = vec![];
        for w in ["one", "two"] {
            let root = dir.path().join(w);
            let role = root.join(".opencot/agents/agent.reviewer");
            fs::create_dir_all(&role).unwrap();
            fs::write(
                role.join("AGENT.md"),
                format!("---\nname: Reviewer\nmodel: test\ntools: {w}\n---\nreview"),
            )
            .unwrap();
            call(
                &mut host,
                "workspace.open",
                json!({"workspaceId":w,"rootPath":root}),
            );
            let uid = call(&mut host, "agent.list", json!({"workspaceId":w}))["agents"][0]
                ["agentUid"]
                .clone();
            assert_eq!(
                uuid::Uuid::parse_str(uid.as_str().unwrap())
                    .unwrap()
                    .get_version_num(),
                4
            );
            let pin = call(
                &mut host,
                "session.create",
                json!({"sessionId":w,"runtime":"opencot","workspaceId":w,"agentUid":uid}),
            );
            assert_eq!(pin["session"]["agentUid"], uid);
            let c = crate::session::composition::load(&host.runtime, w).unwrap();
            assert_eq!(c.snapshot.agent_uid.as_deref(), uid.as_str());
            assert_eq!(c.tool_policy.unwrap().allow.unwrap(), vec![w.to_owned()]);
            uids.push(uid);
        }
        assert_ne!(uids[0], uids[1]);
        assert!(resolve(&host.runtime, "one", &uids[1], None).is_err());
        call(
            &mut host,
            "agent.delete",
            json!({"workspaceId":"one","agentUid":uids[0]}),
        );
        let replacement = call(
            &mut host,
            "agent.create",
            json!({"workspaceId":"one","name":"Reviewer","modelId":"test"}),
        );
        assert_ne!(replacement["agent"]["agentUid"], uids[0]);
        assert_ne!(replacement["agent"]["id"], "agent.reviewer");
        assert!(require_active(&host.runtime, "one").is_err());
        require_active(&host.runtime, "two").unwrap();
        let old = call(
            &mut host,
            "agentSession.composition.get",
            json!({"sessionId":"one"}),
        );
        assert_eq!(old["composition"]["agentUid"], uids[0]);
    }

    #[test]
    fn upgrade_backfills_only_proven_pins_independently_of_the_rebuildable_index() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("host.sqlite");
        let root = dir.path().join("repo");
        fs::create_dir(&root).unwrap();
        let mut host = HostState::open(&db).unwrap();
        let open = json!({"workspaceId":"w","rootPath":root});
        call(&mut host, "workspace.open", open.clone());
        let role = call(
            &mut host,
            "agent.create",
            json!({"workspaceId":"w","name":"Reviewer","modelId":"test"}),
        );
        for sid in ["same", "unknown", "prior-generation"] {
            call(
                &mut host,
                "session.create",
                json!({"sessionId":sid,"runtime":"opencot","workspaceId":"w","agentId":role["agent"]["id"]}),
            );
        }
        // Simulate an installation immediately before the additive migration.
        host.runtime.execute_batch("DROP TABLE agent_identities; DROP TABLE workspace_claims;
            ALTER TABLE agent_session_compositions DROP COLUMN agent_uid;
            UPDATE agent_session_compositions SET agent_content_hash='different' WHERE session_id='unknown';
            UPDATE agent_session_compositions SET captured_at=1 WHERE session_id='prior-generation';
            UPDATE schema_migrations SET version=26 WHERE version=27;").unwrap();
        fs::write(
            root.join(".opencot/workspace.json"),
            r#"{"id":"w","color":"red"}"#,
        )
        .unwrap();
        drop(host);
        let mut host = HostState::open(&db).unwrap();
        call(&mut host, "workspace.open", open.clone());
        let uid = call(&mut host, "agent.list", json!({"workspaceId":"w"}))["agents"][0]
            ["agentUid"]
            .clone();
        assert!(uid.is_string());
        assert_eq!(
            call(
                &mut host,
                "session.get",
                json!({"workspaceId":"w","sessionId":"same"})
            )["session"]["agentUid"],
            uid
        );
        require_active(&host.runtime, "same").unwrap();
        assert!(require_active(&host.runtime, "unknown").is_err());
        assert!(require_active(&host.runtime, "prior-generation").is_err());
        host.runtime.execute("DELETE FROM agents", []).unwrap();
        drop(host);
        let mut host = HostState::open(&db).unwrap();
        call(&mut host, "workspace.open", open);
        assert_eq!(
            call(&mut host, "agent.list", json!({"workspaceId":"w"}))["agents"][0]["agentUid"],
            uid
        );
    }
}
