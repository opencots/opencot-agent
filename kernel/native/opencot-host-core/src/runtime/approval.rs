// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Only the process supervising the private stdio pipe registers an interactive
//! terminal. A lease is a short-lived capability, never part of a prompt,
//! request log, event stream, or restored database.
use crate::{agent_gateway::errors, HostState};
use anyhow::{ensure, Result};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use uuid::Uuid;

const TTL: Duration = Duration::from_secs(45);
const LIMIT: usize = 64;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Registration {
    terminal_id: String,
    workspace_id: Option<String>,
    session_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Renewal {
    terminal_id: String,
    lease_id: Uuid,
}

struct Lease {
    id: Uuid,
    expires: Instant,
    workspace: Option<String>,
    session: Option<String>,
}

impl Lease {
    fn covers(&self, workspace: &str, session: &str, now: Instant) -> bool {
        self.expires > now
            && self.workspace.as_deref().is_none_or(|w| w == workspace)
            && self.session.as_deref().is_none_or(|s| s == session)
    }
}

#[derive(Default)]
pub struct ApprovalLeases {
    terminals: HashMap<String, Lease>,
}

fn denied() -> anyhow::Error {
    errors::permission_denied("approval terminal unavailable or outside scope")
}

impl ApprovalLeases {
    pub fn route(&mut self, method: &str, params: &Value) -> Result<Value> {
        self.update(method, params, Instant::now())
    }

    fn update(&mut self, method: &str, params: &Value, now: Instant) -> Result<Value> {
        self.terminals.retain(|_, lease| lease.expires > now);
        let id = match method {
            "approval.attach" => {
                let request: Registration =
                    serde_json::from_value(params.clone()).map_err(|_| denied())?;
                for id in [
                    Some(&request.terminal_id),
                    request.workspace_id.as_ref(),
                    request.session_id.as_ref(),
                ]
                .into_iter()
                .flatten()
                {
                    ensure!(
                        !id.is_empty()
                            && id.trim() == id
                            && id.len() <= 512
                            && !id.chars().any(char::is_control),
                        denied()
                    );
                }
                ensure!(
                    request.session_id.is_none() || request.workspace_id.is_some(),
                    denied()
                );
                ensure!(
                    self.terminals.len() < LIMIT
                        || self.terminals.contains_key(&request.terminal_id),
                    denied()
                );
                let id = Uuid::new_v4();
                self.terminals.insert(
                    request.terminal_id,
                    Lease {
                        id,
                        expires: now + TTL,
                        workspace: request.workspace_id,
                        session: request.session_id,
                    },
                );
                id
            }
            "approval.heartbeat" | "approval.detach" => {
                let request: Renewal =
                    serde_json::from_value(params.clone()).map_err(|_| denied())?;
                let lease = self
                    .terminals
                    .get_mut(&request.terminal_id)
                    .filter(|l| l.id == request.lease_id)
                    .ok_or_else(denied)?;
                if method == "approval.detach" {
                    self.terminals.remove(&request.terminal_id);
                    return Ok(json!({"attached":false}));
                }
                lease.expires = now + TTL;
                lease.id
            }
            _ => return Err(denied()),
        };
        Ok(json!({"attached":true,"leaseId":id,"ttlMs":TTL.as_millis()}))
    }

    pub(crate) fn available(&self, workspace: &str, session: &str) -> bool {
        let now = Instant::now();
        self.terminals
            .values()
            .any(|l| l.covers(workspace, session, now))
    }

    fn authorize(&self, params: &Value, workspace: &str, session: &str) -> Result<()> {
        let terminal = params["terminalId"].as_str().ok_or_else(denied)?;
        let id = params["leaseId"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or_else(denied)?;
        let lease = self
            .terminals
            .get(terminal)
            .filter(|l| l.id == id)
            .ok_or_else(denied)?;
        ensure!(lease.covers(workspace, session, Instant::now()), denied());
        Ok(())
    }
}

/// Resolve scope from the original operation and run, never from the answer.
pub(crate) fn authorize(state: &HostState, params: &Value, target: &str) -> Result<()> {
    let (workspace, session): (String, String) = state
        .runtime
        .query_row(
            "SELECT COALESCE(s.workspace_id,''), s.id
         FROM agent_pending_operations o JOIN runs r ON r.id=o.run_id
         JOIN logical_sessions s ON s.id=r.session_id
         WHERE o.operation_id=?1 AND o.kind='approval' AND o.session_id=s.id
           AND r.workspace_id IS s.workspace_id",
            [target],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(denied)?;
    state
        .approval_leases
        .authorize(params, &workspace, &session)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_cannot_assert_roles_or_expand_scope_on_renewal() {
        let mut a = ApprovalLeases::default();
        for request in [
            json!({}),
            json!({"terminalId":"a","role":"owner"}),
            json!({"terminalId":"b","sessionId":"unscoped"}),
            json!({"terminalId":"  "}),
        ] {
            assert!(a.route("approval.attach", &request).is_err());
        }
        let registration = json!({"terminalId":"a","workspaceId":"w","sessionId":"s"});
        let first = a.route("approval.attach", &registration).unwrap();
        let id = first["leaseId"].clone();
        let mut proof = json!({"terminalId":"a","leaseId":id});
        assert!(a.available("w", "s"));
        assert!(!a.available("w", "other"));
        assert!(!a.available("other", "s"));
        assert!(a.authorize(&proof, "other", "s").is_err());
        assert!(a.authorize(&proof, "w", "s").is_ok());
        proof["workspaceId"] = json!("other");
        assert!(a.route("approval.heartbeat", &proof).is_err());
        proof.as_object_mut().unwrap().remove("workspaceId");
        let second = a.route("approval.attach", &registration).unwrap();
        assert_ne!(second["leaseId"], id);
        assert!(a.route("approval.detach", &proof).is_err());
        assert!(a.authorize(&proof, "w", "s").is_err());
        proof["leaseId"] = second["leaseId"].clone();
        a.route("approval.detach", &proof).unwrap();
        assert!(!a.available("w", "s"));
    }

    #[test]
    fn only_live_terminals_can_extend_their_own_deadline() {
        let mut a = ApprovalLeases::default();
        let t = Instant::now();
        let first = a
            .update("approval.attach", &json!({"terminalId":"a"}), t)
            .unwrap();
        let other = a
            .update("approval.attach", &json!({"terminalId":"b"}), t)
            .unwrap();
        let proof = json!({"terminalId":"a","leaseId":first["leaseId"]});
        assert!(a
            .update(
                "approval.heartbeat",
                &json!({"terminalId":"a","leaseId":other["leaseId"]}),
                t
            )
            .is_err());
        assert_eq!(
            a.update("approval.heartbeat", &proof, t + TTL / 2).unwrap(),
            first
        );
        let later = t + TTL;
        assert!(a
            .update(
                "approval.heartbeat",
                &json!({"terminalId":"b","leaseId":other["leaseId"]}),
                later
            )
            .is_err());
        assert!(a.terminals.contains_key("a"));
        assert!(!a.terminals.contains_key("b"));
        assert!(a
            .update("approval.heartbeat", &proof, later + TTL / 2)
            .is_err());
        assert!(a.terminals.is_empty());
    }
}
