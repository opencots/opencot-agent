// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::error::ToolError;
use crate::invocation::{InvocationScope, ToolInvocation};
use opencot_protocol::tools::ToolConfirmRequest;
use opencot_protocol::{OperationId, PluginGeneration, PluginId, RunId, ToolInvocationId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::policy::CrewExpertVersion;

const DEFAULT_APPROVAL_TTL_MS: i64 = 5 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Pending,
    Approved,
    Denied,
    Expired,
}

/// Which crew step an approval belongs to.
///
/// Attached to the **persisted** record rather than kept beside it, so an
/// approval is answerable after a restart: the durable pending operation already
/// round-trips [`ApprovalRecord`], and the correlation travels with it. The
/// fields are exactly the ones a human needs to answer "who is asking, for
/// which run, with which expert" — and `tool_name` is repeated here so the
/// correlation is self-checking against the record it hangs off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewApprovalContext {
    pub crew_id: String,
    /// The crew run id, as a string: it is the same key the broker's policy
    /// registry uses, so an approval can never point at a run the policy does
    /// not know.
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    pub member_id: String,
    /// `agent` | `expert` | `a2a`.
    pub member_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expert: Option<CrewExpertVersion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    pub tool_name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRecord {
    pub operation_id: OperationId,
    pub run_id: Option<RunId>,
    pub invocation_id: ToolInvocationId,
    pub tool_name: String,
    pub plugin_id: Option<PluginId>,
    pub plugin_generation: Option<PluginGeneration>,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    pub decision: ApprovalDecision,
    pub request: ToolInvocation,
    /// Present when the invocation belonged to a registered crew run. Absent for
    /// an ordinary agent run, which has no crew to correlate to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew: Option<CrewApprovalContext>,
}

impl ApprovalRecord {
    pub fn to_confirm_request(&self) -> Result<ToolConfirmRequest, ToolError> {
        validate_record(self).map_err(ToolError::InvalidArguments)?;
        if self
            .request
            .scope
            .as_ref()
            .is_some_and(|scope| scope != &InvocationScope::native())
        {
            return Err(ToolError::InvalidArguments(
                "approval scope has no protocol equivalent".into(),
            ));
        }
        // The operation ID is retained by the confirmation envelope.
        // Only the implicit native scope can be represented by ToolRequest.
        let mut request = self.request.clone();
        request.operation_id = None;
        request.scope = None;
        let confirmation = ToolConfirmRequest {
            operation_id: self.operation_id.clone(),
            invocation_id: self.invocation_id.clone(),
            request: request.to_request()?,
            reason: format!("Approve tool {}", self.tool_name),
            expires_at_ms: self.expires_at_ms,
        };
        confirmation
            .validate()
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
        Ok(confirmation)
    }

    pub fn event_payload(&self) -> Value {
        let mut payload = json!({
            "operationId": self.operation_id,
            "runId": self.run_id,
            "invocationId": self.invocation_id,
            "toolName": self.tool_name,
            "pluginId": self.plugin_id,
            "pluginGeneration": self.plugin_generation,
            "createdAt": self.created_at_ms,
            "expiresAt": self.expires_at_ms,
            "decision": self.decision,
        });
        if let Some(crew) = &self.crew {
            // Correlated in the emitted event too, so a UI that never sees the
            // durable record still knows which step is waiting.
            payload["crew"] = serde_json::to_value(crew).unwrap_or(Value::Null);
        }
        payload
    }

    fn is_pending(&self) -> bool {
        self.decision == ApprovalDecision::Pending
    }
}

pub(crate) enum ApprovalClaim {
    Execute(Box<ToolInvocation>),
    Decided,
}

#[derive(Clone, Default)]
pub struct Approval {
    records: Arc<Mutex<HashMap<OperationId, ApprovalRecord>>>,
}
impl Approval {
    pub fn insert(&self, id: OperationId, request: ToolInvocation) {
        let now = now_ms();
        let _ = self.insert_with_metadata(
            id,
            request,
            None,
            None,
            now,
            now.saturating_add(DEFAULT_APPROVAL_TTL_MS),
        );
    }

    pub fn insert_with_metadata(
        &self,
        id: OperationId,
        mut request: ToolInvocation,
        plugin_id: Option<PluginId>,
        plugin_generation: Option<PluginGeneration>,
        created_at_ms: i64,
        expires_at_ms: i64,
    ) -> Result<ApprovalRecord, String> {
        request.operation_id = Some(id.clone());
        // Correlation is *looked up*, never supplied: the host registered this
        // run's policies when the run was created, so an approval inherits the
        // step that is actually in flight and cannot be attributed to a step
        // the run never reached.
        let crew = request
            .run_id
            .as_ref()
            .and_then(|run_id| crate::policy::crew_run_policy(run_id.as_str()))
            .and_then(|binding| binding.approval_context(&request.tool_name));
        let record = ApprovalRecord {
            operation_id: id.clone(),
            run_id: request.run_id.clone(),
            invocation_id: request.invocation_id.clone(),
            tool_name: request.tool_name.clone(),
            plugin_id,
            plugin_generation,
            created_at_ms,
            expires_at_ms,
            decision: ApprovalDecision::Pending,
            request,
            crew,
        };
        let mut records = self.records.lock().unwrap();
        if let Some(existing) = records.get(&id) {
            if existing.request != record.request
                || existing.plugin_id != record.plugin_id
                || existing.plugin_generation != record.plugin_generation
                || existing.crew != record.crew
            {
                return Err(format!(
                    "approval operation id reused with different request: {id}"
                ));
            }
            return Ok(existing.clone());
        }
        records.insert(id, record.clone());
        Ok(record)
    }

    pub fn take(&self, id: &OperationId) -> Option<ToolInvocation> {
        self.records
            .lock()
            .unwrap()
            .remove(id)
            .map(|record| record.request)
    }

    pub fn get(&self, id: &OperationId) -> Option<ApprovalRecord> {
        self.records.lock().unwrap().get(id).cloned()
    }

    pub fn snapshot(&self) -> Vec<ApprovalRecord> {
        self.records.lock().unwrap().values().cloned().collect()
    }

    pub fn restore(&self, records: impl IntoIterator<Item = ApprovalRecord>) -> Result<(), String> {
        let records = records.into_iter().collect::<Vec<_>>();
        for record in &records {
            validate_record(record)?;
        }
        let mut stored = self.records.lock().unwrap();
        for record in records {
            if let Some(existing) = stored.get(&record.operation_id) {
                if existing.request != record.request || existing.crew != record.crew {
                    return Err(format!(
                        "approval operation id reused with different request: {}",
                        record.operation_id
                    ));
                }
            }
            stored.insert(record.operation_id.clone(), record);
        }
        Ok(())
    }

    pub fn decide(&self, id: &OperationId, decision: ApprovalDecision) -> Option<ApprovalRecord> {
        let mut stored = self.records.lock().unwrap();
        let record = stored.get_mut(id)?;
        if record.is_pending() {
            record.decision = decision;
        }
        Some(record.clone())
    }

    pub(crate) fn claim(
        &self,
        id: &OperationId,
        approved: bool,
        now_ms: i64,
    ) -> Result<ApprovalClaim, String> {
        let mut stored = self.records.lock().unwrap();
        let record = stored
            .get_mut(id)
            .ok_or_else(|| format!("approval operation not found: {id}"))?;
        if !record.is_pending() {
            return Ok(ApprovalClaim::Decided);
        }
        if !approved {
            record.decision = ApprovalDecision::Denied;
            return Ok(ApprovalClaim::Decided);
        }
        if record.expires_at_ms <= now_ms {
            record.decision = ApprovalDecision::Expired;
            return Ok(ApprovalClaim::Decided);
        }
        record.decision = ApprovalDecision::Approved;
        Ok(ApprovalClaim::Execute(Box::new(record.request.clone())))
    }

    pub(crate) fn deny_plugin_generation(
        &self,
        plugin_id: &PluginId,
        generation: PluginGeneration,
    ) {
        let mut stored = self.records.lock().unwrap();
        for record in stored.values_mut() {
            if record.is_pending()
                && record.plugin_id.as_ref() == Some(plugin_id)
                && record.plugin_generation == Some(generation)
            {
                record.decision = ApprovalDecision::Denied;
            }
        }
    }

    pub(crate) fn deny_tool(&self, tool_name: &str) {
        let mut stored = self.records.lock().unwrap();
        for record in stored.values_mut() {
            if record.is_pending() && record.tool_name == tool_name {
                record.decision = ApprovalDecision::Denied;
            }
        }
    }

    pub fn expire(&self, now_ms: i64) -> Vec<ApprovalRecord> {
        let mut stored = self.records.lock().unwrap();
        let mut expired = Vec::new();
        for record in stored.values_mut() {
            if record.is_pending() && record.expires_at_ms <= now_ms {
                record.decision = ApprovalDecision::Expired;
                expired.push(record.clone());
            }
        }
        expired
    }
}

fn validate_record(record: &ApprovalRecord) -> Result<(), String> {
    if record.operation_id
        != record
            .request
            .operation_id
            .clone()
            .unwrap_or_else(|| OperationId::new(""))
    {
        return Err(format!(
            "approval request operation id mismatch: {}",
            record.operation_id
        ));
    }
    if record.run_id != record.request.run_id
        || record.invocation_id != record.request.invocation_id
        || record.tool_name != record.request.tool_name
    {
        return Err(format!(
            "approval metadata does not match request: {}",
            record.operation_id
        ));
    }
    if let Some(crew) = &record.crew {
        if crew.tool_name != record.tool_name {
            return Err(format!(
                "approval crew correlation names another tool: {}",
                record.operation_id
            ));
        }
        if let Some(run_id) = &record.run_id {
            if crew.run_id != run_id.as_str() {
                return Err(format!(
                    "approval crew correlation names another run: {}",
                    record.operation_id
                ));
            }
        }
        if crew.crew_id.trim().is_empty()
            || crew.run_id.trim().is_empty()
            || crew.member_id.trim().is_empty()
            || crew.member_kind.trim().is_empty()
        {
            return Err(format!(
                "approval crew correlation is incomplete: {}",
                record.operation_id
            ));
        }
    }
    if record.expires_at_ms < record.created_at_ms {
        return Err(format!(
            "approval expiry precedes creation: {}",
            record.operation_id
        ));
    }
    if record.plugin_generation != record.request.plugin_generation {
        return Err(format!(
            "approval generation does not match request: {}",
            record.operation_id
        ));
    }
    Ok(())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
