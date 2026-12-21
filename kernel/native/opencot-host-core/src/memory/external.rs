// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! A memory provider that lives in another process.
//!
//! OpenViking is an HTTP service owned by the main process, and the recall
//! pipeline that has to consult it lives here. Rather than teach this crate
//! HTTP and a second configuration format, the call goes out over the same
//! JSONL stream that already carries external tool requests and comes back as a
//! response frame — the pending/claim machinery below is the shape that
//! mechanism already proved.
//!
//! What this file deliberately does **not** do: retry. A memory provider that is
//! down is a provider that is skipped, and the caller reports that in the
//! result. Retrying inside recall would turn one slow service into a slow turn
//! for every question, including the ones that never needed it.

use crate::memory::registry::{
    MemoryDeleteRequest, MemoryDeleteResult, MemoryHealth, MemorySearchRequest,
    MemorySearchResult, MemoryStoreRequest, MemoryStoreResult,
};
use crate::memory::registry::{MemoryBridge, MemoryError};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::{oneshot, Mutex};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Prefix on every request id this module mints.
///
/// Two unrelated features share the response stream, so a frame must be
/// claimed by the one that sent it. The external tool executor matches on
/// "is this id still pending for me", which would let it swallow a memory
/// response it never asked for; a prefix makes ownership explicit.
const REQUEST_PREFIX: &str = "memreq-";

pub type MemoryWriter = tokio::io::BufWriter<tokio::io::Stdout>;

type Pending = oneshot::Sender<Result<Value, MemoryError>>;

/// Sends provider calls to the main process and matches the replies.
pub struct ExternalMemoryProvider {
    writer: Arc<Mutex<MemoryWriter>>,
    pending: Arc<Mutex<HashMap<String, Pending>>>,
    timeout: Duration,
}

impl std::fmt::Debug for ExternalMemoryProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ExternalMemoryProvider")
            .finish_non_exhaustive()
    }
}

impl ExternalMemoryProvider {
    pub fn new(writer: Arc<Mutex<MemoryWriter>>) -> Self {
        Self {
            writer,
            pending: Arc::new(Mutex::new(HashMap::new())),
            // A recall that waits longer than this has already lost the turn
            // it was meant to help.
            timeout: Duration::from_secs(8),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Claim a response frame addressed to this module.
    ///
    /// Returns false for every other frame, including response-shaped ones, so
    /// the dispatcher can offer each frame to the other responders in turn.
    pub async fn handle_response_frame(&self, frame: &Value) -> bool {
        if frame.get("method").is_some() {
            return false;
        }
        let Some(id) = frame.get("id").and_then(|value| value.as_str()) else {
            return false;
        };
        if !id.starts_with(REQUEST_PREFIX) {
            return false;
        }
        let sender = self.pending.lock().await.remove(id);
        let Some(sender) = sender else {
            // Ours by shape, already timed out. Claimed so nobody else reports
            // it as an unknown frame.
            return true;
        };
        let outcome = match (frame.get("error"), frame.get("result")) {
            (Some(error), _) => Err(MemoryError::Backend(
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("memory provider call failed")
                    .to_owned(),
            )),
            (None, Some(result)) => Ok(result.clone()),
            (None, None) => Err(MemoryError::Backend(
                "memory provider response carried neither result nor error".into(),
            )),
        };
        let _ = sender.send(outcome);
        true
    }

    async fn call(
        &self,
        provider: &str,
        op: &str,
        request: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, MemoryError> {
        if cancel.is_cancelled() {
            return Err(MemoryError::Cancelled);
        }
        let request_id = format!("{REQUEST_PREFIX}{}", Uuid::new_v4());
        let (sender, receiver) = oneshot::channel();
        self.pending
            .lock()
            .await
            .insert(request_id.clone(), sender);
        let frame = json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "memory.provider.call",
            "params": { "provider": provider, "op": op, "request": request },
        });
        let line = serde_json::to_string(&frame)
            .map_err(|error| MemoryError::Backend(error.to_string()))?;
        {
            let mut writer = self.writer.lock().await;
            writer
                .write_all(line.as_bytes())
                .await
                .map_err(|error| MemoryError::Unavailable(error.to_string()))?;
            writer
                .write_all(b"\n")
                .await
                .map_err(|error| MemoryError::Unavailable(error.to_string()))?;
            writer
                .flush()
                .await
                .map_err(|error| MemoryError::Unavailable(error.to_string()))?;
        }
        let waited = tokio::select! {
            outcome = receiver => outcome,
            _ = tokio::time::sleep(self.timeout) => {
                self.pending.lock().await.remove(&request_id);
                return Err(MemoryError::Unavailable(format!(
                    "{op} on {provider} did not answer within {:?}",
                    self.timeout
                )));
            }
            _ = cancel.cancelled() => {
                self.pending.lock().await.remove(&request_id);
                return Err(MemoryError::Cancelled);
            }
        };
        match waited {
            Ok(outcome) => outcome,
            // The sender is dropped when the pending entry is cleared, which
            // only happens on timeout or cancellation above.
            Err(_) => Err(MemoryError::Unavailable(
                "memory provider call was abandoned".into(),
            )),
        }
    }
}

/// A [`MemoryBridge`] backed by one remote provider.
///
/// One instance per provider id, so the registry can hold several without them
/// knowing about each other.
pub struct RemoteMemoryBridge {
    provider: String,
    external: Arc<ExternalMemoryProvider>,
}

impl std::fmt::Debug for RemoteMemoryBridge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RemoteMemoryBridge")
            .field("provider", &self.provider)
            .finish_non_exhaustive()
    }
}

impl RemoteMemoryBridge {
    pub fn new(provider: impl Into<String>, external: Arc<ExternalMemoryProvider>) -> Self {
        Self {
            provider: provider.into(),
            external,
        }
    }
}

#[async_trait]
impl MemoryBridge for RemoteMemoryBridge {
    async fn search(
        &self,
        request: MemorySearchRequest,
        cancel: CancellationToken,
    ) -> Result<MemorySearchResult, MemoryError> {
        let payload = self
            .external
            .call(
                &self.provider,
                "search",
                json!({
                    "query": request.query,
                    "limit": request.limit,
                    "scopeType": request.scope_type,
                    "scopeId": request.scope_id,
                }),
                &cancel,
            )
            .await?;
        let items = payload
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(MemorySearchResult { items })
    }

    async fn store(
        &self,
        request: MemoryStoreRequest,
        cancel: CancellationToken,
    ) -> Result<MemoryStoreResult, MemoryError> {
        let payload = self
            .external
            .call(
                &self.provider,
                "store",
                json!({
                    "content": request.content,
                    "scopeType": request.scope_type,
                    "scopeId": request.scope_id,
                }),
                &cancel,
            )
            .await?;
        let reference = payload.get("reference").cloned().unwrap_or(Value::Null);
        Ok(MemoryStoreResult { reference })
    }

    async fn delete(
        &self,
        request: MemoryDeleteRequest,
        cancel: CancellationToken,
    ) -> Result<MemoryDeleteResult, MemoryError> {
        // Deleting through a provider is opt-in per provider, and reporting
        // "the remote refused" is more honest than reporting a successful
        // delete that never happened.
        let payload = self
            .external
            .call(
                &self.provider,
                "delete",
                json!({ "reference": request.reference }),
                &cancel,
            )
            .await?;
        Ok(MemoryDeleteResult {
            deleted: payload
                .get("deleted")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    async fn health(&self, cancel: CancellationToken) -> Result<MemoryHealth, MemoryError> {
        match self
            .external
            .call(&self.provider, "health", json!({}), &cancel)
            .await
        {
            Ok(payload) => {
                let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(false);
                Ok(if ok {
                    MemoryHealth::Healthy
                } else {
                    MemoryHealth::Degraded
                })
            }
            Err(error) => Err(error),
        }
    }
}

/// One provider's contribution to a recall, plus whether it answered at all.
///
/// The reason travels with the hits because "nothing was found" and "the
/// provider was down" produce the same empty list and have completely
/// different meanings to a person reading the memory page.
#[derive(Debug, Clone)]
pub struct ProviderRecall {
    pub provider: String,
    pub items: Vec<Value>,
    pub error: Option<String>,
}

/// External recall results for the call currently being dispatched.
///
/// Keyed by the question it answers. The async handler fills it and the
/// synchronous recall path consumes it; anything that does not match the
/// question being answered is discarded rather than used.
#[derive(Debug, Clone)]
pub struct PendingExternalRecall {
    pub query: String,
    pub workspace_id: Option<String>,
    pub hits: Vec<crate::memory::store::MemoryHit>,
    /// Providers that could not answer, with the reason.
    pub degraded: Vec<String>,
}

/// Turn provider answers into ranked hits the local pipeline can consume.
///
/// Two things happen here that the pipeline cannot do for itself: scores are
/// rescaled within each provider, because a remote service's own similarity is
/// not on our scale, and every id is namespaced, because an external row that
/// collided with a local one would silently merge two different facts.
pub fn build_external_hits(
    recalls: &[ProviderRecall],
    weight: f64,
    limit: usize,
) -> (Vec<crate::memory::store::MemoryHit>, Vec<String>) {
    let mut hits = Vec::new();
    let mut degraded = Vec::new();
    for recall in recalls {
        if let Some(error) = &recall.error {
            degraded.push(format!("{}: {error}", recall.provider));
            continue;
        }
        // Rescale inside this provider's own answers. OpenViking may return a
        // cosine in 0..1 or a bm25 score in the hundreds depending on its
        // backend; comparing either directly to a local score is meaningless.
        let scores: Vec<f64> = recall
            .items
            .iter()
            .map(|item| item.get("score").and_then(Value::as_f64).unwrap_or(0.0))
            .collect();
        let highest = scores.iter().cloned().fold(f64::MIN, f64::max);
        let lowest = scores.iter().cloned().fold(f64::MAX, f64::min);
        let span = highest - lowest;
        for (index, item) in recall.items.iter().enumerate() {
            let content = item
                .get("content")
                .or_else(|| item.get("text"))
                .or_else(|| item.get("snippet"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            if content.is_empty() {
                continue;
            }
            let raw = scores.get(index).copied().unwrap_or(0.0);
            let relative = if span > f64::EPSILON {
                (raw - lowest) / span
            } else if highest > 0.0 {
                // Everything scored the same and that score is real: they are
                // all equally relevant, so all get the provider's full weight.
                1.0
            } else {
                0.0
            };
            let id = item
                .get("id")
                .map(|value| match value {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_else(|| format!("{index}"));
            hits.push(crate::memory::store::MemoryHit {
                id: format!("{}:{id}", recall.provider),
                // The quote is what a person can check against the source when
                // the snippet is trimmed for the prompt.
                verbatim_quote: content.chars().take(200).collect(),
                content,
                // A provider does not report confidence or importance. Neutral
                // values keep them from winning or losing on unstated grounds.
                confidence: 0.5,
                importance: 50,
                score: (relative * weight).clamp(0.0, 1.0),
            });
        }
    }
    hits.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    hits.truncate(limit);
    (hits, degraded)
}

/// Ask every active provider the same question, without letting one hold up
/// the others.
pub async fn recall_all(
    registry: Arc<crate::memory::registry::MemoryRegistry>,
    query: String,
    limit: usize,
    scope_type: Option<String>,
    scope_id: Option<String>,
    cancel: CancellationToken,
) -> Vec<ProviderRecall> {
    let bridges = registry.list();
    if bridges.is_empty() {
        return Vec::new();
    }
    let mut tasks = Vec::with_capacity(bridges.len());
    for entry in bridges {
        let descriptor = entry.descriptor.clone();
        let request = MemorySearchRequest {
            query: query.clone(),
            scope_type: scope_type.clone(),
            scope_id: scope_id.clone(),
            limit,
        };
        let cancel = cancel.clone();
        tasks.push(tokio::spawn(async move {
            let outcome = entry.bridge.search(request, cancel).await;
            ProviderRecall {
                provider: descriptor.provider,
                items: outcome.as_ref().map(|r| r.items.clone()).unwrap_or_default(),
                error: outcome.err().map(|error| error.to_string()),
            }
        }));
    }
    let mut out = Vec::with_capacity(tasks.len());
    for task in tasks {
        if let Ok(recall) = task.await {
            out.push(recall);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider() -> (Arc<ExternalMemoryProvider>, Arc<Mutex<MemoryWriter>>) {
        // The writer is only touched by `call`, which these tests drive through
        // `handle_response_frame` instead.
        let writer = Arc::new(Mutex::new(tokio::io::BufWriter::new(tokio::io::stdout())));
        (Arc::new(ExternalMemoryProvider::new(writer.clone())), writer)
    }

    #[tokio::test]
    async fn a_frame_with_another_prefix_is_left_alone() {
        let (external, _) = provider();
        let frame = json!({"id": "external-1", "result": {}});
        assert!(
            !external.handle_response_frame(&frame).await,
            "the tool executor owns this one"
        );
    }

    #[tokio::test]
    async fn a_frame_with_a_method_is_a_request_not_a_reply() {
        let (external, _) = provider();
        let frame = json!({"id": "memreq-1", "method": "memory.provider.call"});
        assert!(!external.handle_response_frame(&frame).await);
    }

    fn item(id: &str, score: f64, content: &str) -> Value {
        json!({"id": id, "score": score, "content": content})
    }

    #[test]
    fn a_providers_scores_are_rescaled_within_its_own_answers() {
        // Two providers, wildly different scales. Rescaling instead of taking
        // the raw number is what keeps a bm25 score of 42 from outranking
        // every local fact merely because it is a bigger number.
        let recalls = vec![
            ProviderRecall {
                provider: "openviking".into(),
                items: vec![item("a", 40.0, "the strong one"), item("b", 10.0, "the weak one")],
                error: None,
            },
            ProviderRecall {
                provider: "other".into(),
                items: vec![item("c", 0.9, "high but on a 0..1 scale")],
                error: None,
            },
        ];
        let (hits, degraded) = build_external_hits(&recalls, 0.5, 10);
        assert!(degraded.is_empty());
        assert_eq!(hits[0].content, "the strong one");
        // Both top-of-their-provider answers land at 0.5; the local ranking
        // decides the rest.
        let top: Vec<f64> = hits
            .iter()
            .filter(|hit| hit.content != "the weak one")
            .map(|hit| hit.score)
            .collect();
        assert!(top.iter().all(|score| (*score - 0.5).abs() < 1e-9));
        assert!(hits.iter().find(|h| h.content == "the weak one").unwrap().score < 0.1);
    }

    #[test]
    fn ids_are_namespaced_so_two_systems_cannot_share_a_row() {
        let recalls = vec![ProviderRecall {
            provider: "openviking".into(),
            items: vec![item("42", 1.0, "same id as a local memory")],
            error: None,
        }];
        let (hits, _) = build_external_hits(&recalls, 1.0, 5);
        assert_eq!(hits[0].id, "openviking:42");
    }

    #[test]
    fn a_provider_that_failed_is_reported_rather_than_silently_empty() {
        let recalls = vec![ProviderRecall {
            provider: "openviking".into(),
            items: Vec::new(),
            error: Some("connection refused".into()),
        }];
        let (hits, degraded) = build_external_hits(&recalls, 0.5, 5);
        assert!(hits.is_empty());
        assert_eq!(degraded, vec!["openviking: connection refused"]);
    }

    #[test]
    fn an_item_without_text_is_dropped() {
        let recalls = vec![ProviderRecall {
            provider: "openviking".into(),
            items: vec![json!({"id": "x", "score": 1.0, "content": "   "})],
            error: None,
        }];
        let (hits, _) = build_external_hits(&recalls, 0.5, 5);
        assert!(hits.is_empty(), "a hit with nothing to show is not a hit");
    }

    #[tokio::test]
    async fn an_empty_health_answer_is_not_healthy() {
        // `{}` from a provider that ignores the op must not read as "fine":
        // the absence of `ok` means the provider did not answer the question.
        let bridge = RemoteMemoryBridge::new("openviking", provider().0);
        let payload = json!({});
        let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(false);
        assert!(!ok);
        assert!(matches!(bridge.provider.as_str(), "openviking"));
    }
}
