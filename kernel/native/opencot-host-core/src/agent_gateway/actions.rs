// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::{anyhow, Result};
use opencot_protocol::{
    commands::{ActionResult, SessionAction, SessionActionRequest},
    OperationId, RunId,
};
use serde_json::{json, Value};

use super::{authorization, errors, operations::PendingOperationStore, AgentGateway};

impl AgentGateway {
    pub async fn dispatch_action(&self, input: SessionActionRequest) -> Result<ActionResult> {
        self.dispatch_terminal_action(input, &Value::Null).await
    }

    pub(crate) async fn dispatch_terminal_action(
        &self,
        input: SessionActionRequest,
        terminal: &Value,
    ) -> Result<ActionResult> {
        input
            .validate()
            .map_err(|error| anyhow!(error.to_string()))?;
        if matches!(
            input.action,
            SessionAction::AnswerApproval { .. } | SessionAction::AnswerQuestion { .. }
        ) {
            authorization::session(
                &self.runtime,
                &input.session_id,
                input.workspace_id.as_deref(),
            )?;
            return answer_pending(self, &input, terminal);
        }
        // `action_lock` serializes the synchronous setup (authorization +
        // pending-operation begin). It MUST be dropped before any `.await` to
        // avoid `clippy::await_holding_lock`; per-action handlers below hold
        // their own scoped state locks and don't need this cross-action gate.
        let (operation, inserted) = {
            let _guard = self
                .action_lock
                .lock()
                .map_err(|_| anyhow!("action lock poisoned"))?;
            authorization::session(
                &self.runtime,
                &input.session_id,
                input.workspace_id.as_deref(),
            )?;
            let request_json = serde_json::to_value(&input)?;
            let state_handle = self.runtime.state();
            let mut state = state_handle
                .lock()
                .map_err(|_| anyhow!("host state poisoned"))?;
            let run_id = match &input.action {
                SessionAction::SendMessage { .. } => {
                    Some(format!("run-action-{}", input.operation_id))
                }
                SessionAction::CancelRun { run_id, .. } | SessionAction::ResumeRun { run_id } => {
                    Some(run_id.as_str().to_owned())
                }
                _ => None,
            };
            match PendingOperationStore::begin(
                &mut state.runtime,
                input.operation_id.as_str(),
                input.session_id.as_str(),
                run_id.as_deref(),
                "action",
                &request_json,
            ) {
                Ok(value) => value,
                Err(error) if error.to_string().contains("DUPLICATE_OPERATION") => {
                    return Err(errors::duplicate_operation(input.operation_id.as_str()))
                }
                Err(error) => return Err(error),
            }
        };
        if !inserted {
            return action_result(&operation);
        }

        let result = match &input.action {
            SessionAction::SendMessage {
                text,
                provider_id,
                model_id,
                injected_context,
                mcp,
                skills,
            } => {
                let run_id = RunId::new(
                    operation
                        .run_id
                        .clone()
                        .ok_or_else(|| anyhow!("action run missing"))?,
                );
                // Forward the renderer-supplied providerId into the run's
                // metadata so the LLM factory can resolve the registry entry
                // before falling back to env defaults. Without this, the agent
                // would always pick the env-default `openai`/`gpt-4o-mini`
                // even when the user has a different provider configured.
                //
                // `workspaceId` travels the same way and is **not** optional
                // bookkeeping: `run.workspace_id` is what every tool scopes
                // itself against, and a run without one fails its first tool
                // call with "has no workspace scope". The request already
                // carries the workspace (it is used for authorization above),
                // so dropping it here was the only reason an agent session
                // could not run a terminal command.
                let mut metadata = serde_json::Map::new();
                if let Some(value) = provider_id
                    .as_ref()
                    .filter(|value| !value.trim().is_empty())
                {
                    metadata.insert("providerId".to_owned(), json!(value));
                }
                if let Some(workspace) = input
                    .workspace_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    metadata.insert("workspaceId".to_owned(), json!(workspace));
                }
                // Context a plugin recalled before the turn. Carried in the run
                // metadata so the prompt composer can append it as its own
                // section — prepending it to `text` instead would put recalled
                // memory into the user's own message.
                if let Some(context) = injected_context
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    metadata.insert("injectedContext".to_owned(), json!(context));
                }
                // The MCP connector selection the user made in the composer.
                //
                // It has to land in the run metadata because that is the only
                // thing the tool port reads when it builds the model's tool
                // list: a run whose metadata says nothing gets **no** connector
                // tools (`run_mcp_policy` treats `None` as a closed door). An
                // empty selection is dropped rather than written, so "the user
                // picked nothing" and "the user was never asked" stay the same
                // state instead of two that behave differently.
                if let Some(policy) = mcp {
                    let normalized = policy
                        .normalized()
                        .map_err(|error| anyhow!("invalid mcp selection: {error}"))?;
                    if !normalized.is_empty() {
                        metadata.insert(
                            opencot_protocol::commands::McpRunPolicy::METADATA_KEY.to_owned(),
                            serde_json::to_value(&normalized)?,
                        );
                    }
                }
                /*
                 * The skill selection the user made in the composer.
                 *
                 * Unlike the connector policy this one is written even when it
                 * selects nothing: `selected` + no ids is the user having
                 * unticked everything, and that has to be distinguishable from
                 * "no opinion" — the latter lets the agent's pinned list apply,
                 * and quietly honouring it after the user cleared the list would
                 * make the picker's checkboxes lie.
                 */
                if let Some(policy) = skills {
                    let normalized = policy
                        .normalized()
                        .map_err(|error| anyhow!("invalid skill selection: {error}"))?;
                    metadata.insert(
                        opencot_protocol::commands::SkillRunPolicy::METADATA_KEY.to_owned(),
                        serde_json::to_value(&normalized)?,
                    );
                }
                let metadata = if metadata.is_empty() {
                    None
                } else {
                    Some(serde_json::Value::Object(metadata))
                };
                let record = self
                    .runtime
                    .start_run_with_id(
                        opencot_protocol::commands::RunStart {
                            session_id: input.session_id.clone(),
                            lane_id: None,
                            prompt: text.clone(),
                            model: model_id.clone(),
                            metadata,
                        },
                        run_id.clone(),
                    )
                    .await?;
                resolve_action(
                    &self.runtime,
                    &input.operation_id,
                    json!({"accepted":true,"runId":record.id}),
                    "accepted",
                )?
            }
            SessionAction::CancelRun { run_id, reason: _ } => {
                authorization::run(
                    &self.runtime,
                    &input.session_id,
                    run_id,
                    input.workspace_id.as_deref(),
                )?;
                let accepted = self.runtime.cancel_run(run_id)?;
                resolve_action(
                    &self.runtime,
                    &input.operation_id,
                    json!({"accepted":accepted,"runId":run_id}),
                    "accepted",
                )?
            }
            SessionAction::ResumeRun { run_id } => {
                let record = authorization::run(
                    &self.runtime,
                    &input.session_id,
                    run_id,
                    input.workspace_id.as_deref(),
                )?;
                self.runtime
                    .resume_run(opencot_protocol::commands::RunResume {
                        run_id: run_id.clone(),
                    })
                    .await?;
                resolve_action(
                    &self.runtime,
                    &input.operation_id,
                    json!({"accepted":true,"runId":record.id}),
                    "accepted",
                )?
            }
            SessionAction::AnswerApproval { .. } | SessionAction::AnswerQuestion { .. } => {
                unreachable!("handled before recording a new action")
            }
        };
        Ok(result)
    }

    pub(crate) async fn approval_answer(
        &self,
        terminal: &Value,
        session_id: opencot_protocol::SessionId,
        workspace_id: Option<String>,
        answer: opencot_protocol::ApprovalAnswer,
    ) -> Result<ActionResult> {
        self.dispatch_terminal_action(
            SessionActionRequest {
                session_id,
                workspace_id,
                operation_id: OperationId::new(format!("answer-{}", answer.operation_id)),
                action: SessionAction::AnswerApproval {
                    operation_id: answer.operation_id,
                    approved: answer.approved,
                    reason: answer.reason,
                },
            },
            terminal,
        )
        .await
    }

    pub async fn question_answer(
        &self,
        session_id: opencot_protocol::SessionId,
        workspace_id: Option<String>,
        answer: opencot_protocol::QuestionAnswer,
    ) -> Result<ActionResult> {
        self.dispatch_action(SessionActionRequest {
            session_id,
            workspace_id,
            operation_id: OperationId::new(format!("answer-{}", answer.operation_id)),
            action: SessionAction::AnswerQuestion {
                operation_id: answer.operation_id,
                answer: answer.answer,
            },
        })
        .await
    }
}

/// Claim and receipt share a transaction. Losing decisions never get an
/// accepted receipt. Reconnecting the winning terminal may read its receipt.
fn answer_pending(
    gateway: &AgentGateway,
    input: &SessionActionRequest,
    terminal: &Value,
) -> Result<ActionResult> {
    let (target_id, approved, answer) = match &input.action {
        SessionAction::AnswerApproval {
            operation_id,
            approved,
            ..
        } => (operation_id, *approved, None),
        SessionAction::AnswerQuestion {
            operation_id,
            answer,
        } => (operation_id, true, Some(answer.clone())),
        _ => return Err(errors::permission_denied("not an answer")),
    };
    let (operation, outer) = {
        let state_handle = gateway.runtime.state();
        let mut state = state_handle
            .lock()
            .map_err(|_| anyhow!("host state poisoned"))?;
        if answer.is_none() {
            crate::runtime::approval::authorize(&state, terminal, target_id.as_str())?;
        }
        let tx = state
            .runtime
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let request_json = serde_json::to_value(input)?;
        let id = input.operation_id.as_str();
        if let Some(existing) = PendingOperationStore::get(&tx, id)? {
            if existing.kind != "action" || existing.request_json != request_json {
                return Err(errors::duplicate_operation(id));
            }
            return action_result(&existing);
        }
        let operation = PendingOperationStore::get(&tx, target_id.as_str())?
            .ok_or_else(|| errors::operation_not_pending(target_id.as_str()))?;
        let kind = if answer.is_none() {
            "approval"
        } else {
            "question"
        };
        if operation.kind != kind || operation.session_id != input.session_id.as_str() {
            return Err(errors::permission_denied("wrong operation kind or session"));
        }
        let now = crate::now_ms();
        if tx.execute(
            "UPDATE agent_pending_operations SET status='claimed',updated_at=?2
             WHERE operation_id=?1 AND status='pending'
             AND EXISTS (SELECT 1 FROM runs r JOIN logical_sessions s ON s.id=r.session_id
                WHERE r.id=agent_pending_operations.run_id AND r.session_id=agent_pending_operations.session_id
                AND r.workspace_id IS s.workspace_id AND r.status IN ('running','waiting_approval','waiting_question'))",
            rusqlite::params![target_id.as_str(),now],
        )? != 1 {
            return Err(errors::operation_not_pending(target_id.as_str()));
        }
        let receipt = json!({"accepted":true,"operationId":target_id});
        tx.execute(
            "INSERT INTO agent_pending_operations
               (operation_id,session_id,kind,status,request_json,result_json,created_at,updated_at,resolved_at)
             VALUES (?1,?2,'action','accepted',?3,?4,?5,?5,?5)",
            rusqlite::params![id, input.session_id.as_str(), request_json.to_string(), receipt.to_string(), now],
        )?;
        tx.commit()?;
        (
            operation,
            ActionResult {
                operation_id: input.operation_id.clone(),
                status: "accepted".into(),
                run_id: None,
                result: Some(receipt),
            },
        )
    };
    {
        let runtime = gateway.runtime.clone();
        tokio::spawn(async move {
            if operation.kind != "approval" {
                if let Some(answer) = answer {
                    let _ = runtime.answer_question(&operation, answer).await;
                }
                return;
            }
            /*
             * 拒绝必须和批准走同一条收尾路径。
             *
             * `answer_approval` 失败时会把记录 `restore_pending`（退回 pending）——
             * 对批准来说那是"还能重试"，对拒绝就成了死锁：记录永远 pending，界面永远
             * 显示待批准，而那个 run 也不会再被谁推动。实测到的现象正是这样：拒绝之后
             * 卡片不消失、后续无论再点批准还是拒绝都石沉大海（`answer-…` 动作一直
             * pending，`agent_pending_operations` 里那条一直是 pending）。
             *
             * 所以这里**不再忽略结果**：失败就把记录落定、把还停在 `waiting_approval`
             * 的 run 取消。成功时不动 —— 宿主里的 `finish_pending_operation` 已经把它
             * 记成 `denied` 并让 run 正常往下走。
             */
            if let Err(error) = runtime.answer_approval(&operation, approved).await {
                let settled = json!({
                    "approved": approved,
                    "settledBy": "answer_pending",
                    "error": error.to_string(),
                });
                settle_failed_answer(&runtime, &operation, settled);
                cancel_if_waiting_approval(&runtime, &operation, approved);
            }
        });
    }
    Ok(outer)
}

/// 把一条答复过的记录落到**终态**。
///
/// `resolve` 只认 `claimed`，而失败路径已经把记录退回 `pending`，两种都要能落定 ——
/// 否则界面读到的仍然是"待批准"，而那个 run 再也不会前进。
fn settle_failed_answer(
    runtime: &std::sync::Arc<crate::runtime::host::HostRuntime>,
    operation: &super::operations::PendingOperation,
    result: Value,
) {
    let state_handle = runtime.state();
    let Ok(mut state) = state_handle.lock() else {
        return;
    };
    let status = PendingOperationStore::get(&state.runtime, &operation.operation_id)
        .ok()
        .flatten()
        .map(|current| current.status);
    match status.as_deref() {
        Some("claimed") => {
            let _ = PendingOperationStore::resolve(
                &mut state.runtime,
                &operation.operation_id,
                "denied",
                &result,
            );
        }
        Some("pending") => {
            let _ = PendingOperationStore::mark_cancelled(
                &mut state.runtime,
                &operation.operation_id,
                &result,
            );
        }
        // 已经是终态：别人先一步落定了，这里什么都不用做。
        _ => {}
    }
}

/// 答复失败后，如果这一轮还停在 `waiting_approval`，把它取消掉。
///
/// 取消是这里唯一能"收尾"的动作：没有任何东西会再来推动这一轮。只在拒绝时做 ——
/// 批准失败是"可以重试"的信号，不该把用户的运行直接掐掉。
fn cancel_if_waiting_approval(
    runtime: &std::sync::Arc<crate::runtime::host::HostRuntime>,
    operation: &super::operations::PendingOperation,
    approved: bool,
) {
    if approved {
        return;
    }
    let Some(run_id) = operation.run_id.as_deref() else {
        return;
    };
    let run_id = RunId::new(run_id);
    let waiting = runtime
        .status(&run_id)
        .map(|record| {
            matches!(
                record.status,
                crate::run::transitions::RunStatus::WaitingApproval
            )
        })
        .unwrap_or(false);
    if waiting {
        let _ = runtime.cancel_run(&run_id);
    }
}

fn resolve_action(
    runtime: &std::sync::Arc<crate::runtime::host::HostRuntime>,
    operation_id: &OperationId,
    result: Value,
    status: &str,
) -> Result<ActionResult> {
    let state_handle = runtime.state();
    let mut state = state_handle
        .lock()
        .map_err(|_| anyhow!("host state poisoned"))?;
    let record =
        PendingOperationStore::resolve(&mut state.runtime, operation_id.as_str(), status, &result)?;
    action_result(&record)
}

fn action_result(
    operation: &crate::agent_gateway::operations::PendingOperation,
) -> Result<ActionResult> {
    Ok(ActionResult {
        operation_id: OperationId::new(operation.operation_id.clone()),
        status: operation.status.clone(),
        run_id: operation.run_id.clone().map(RunId::new),
        result: operation.result_json.clone(),
    })
}
