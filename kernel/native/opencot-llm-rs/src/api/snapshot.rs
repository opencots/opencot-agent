// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

//! Request-time snapshot.
//!
//! Every [`crate::Provider::stream`] call enters a request through a
//! [`RequestSnapshot`] that captures everything an executor needs to
//! drive the stream end-to-end. The snapshot is built once, in the
//! provider's stream method, and passed by value to the executor's
//! spawned task. From that point on, the executor never re-reads the
//! provider's mutable state: any change to configuration, models, or
//! secrets that arrives mid-request affects only the next request.
//!
//! Why this matters: agent runtimes frequently mutate provider state in
//! response to settings changes (key rotations, model swaps, route
//! disables). Without a snapshot, an in-flight request that started
//! with key A might write its final results under key B if the
//! resolver runs again at the end. Snapshotting at the entry is the
//! only point where we know we are still in a coherent state.

use crate::types::{LlmRequest, Model};
use serde::Serialize;
use std::collections::BTreeMap;

/// Immutable view of one streaming request.
///
/// Constructed by `Provider::stream` from `(model, request, options)`,
/// passed to the executor by value, and consumed inside the spawned
/// task. Cloning is cheap: every field is `Clone` and `BTreeMap` is
/// reference-counted.
#[derive(Debug, Clone)]
pub struct RequestSnapshot {
    /// The model descriptor in effect at request entry.
    pub model: Model,
    /// The full request payload.
    pub request: LlmRequest,
    /// The API key for this request only. Stays out of the executor's
    /// logs / error messages.
    pub api_key: Option<String>,
    /// Extra caller-supplied headers, lowercase-normalised.
    pub extra_headers: BTreeMap<String, String>,
    /// Total wall-clock budget for the request. None = no limit.
    pub timeout: Option<std::time::Duration>,
    /// Idle budget per chunk / event. None = no idle watchdog.
    pub idle_timeout: Option<std::time::Duration>,
}

/// Identifies a snapshot by its underlying objects. Useful for tests
/// that need to confirm two snapshots agree on the same model identity
/// even when their `LlmRequest` payloads differ.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct RequestIdentity {
    pub provider: String,
    pub api: String,
    pub model_id: String,
}

impl RequestSnapshot {
    /// Build a snapshot from the per-request inputs. The provider
    /// (`crate::providers::Provider::stream`) is the only place that
    /// knows how to combine `(model, request, options)` into this
    /// shape; executors consume it as-is.
    pub fn new(
        model: Model,
        request: LlmRequest,
        api_key: Option<String>,
        extra_headers: BTreeMap<String, String>,
        timeout: Option<std::time::Duration>,
        idle_timeout: Option<std::time::Duration>,
    ) -> Self {
        Self {
            model,
            request,
            api_key,
            extra_headers,
            timeout,
            idle_timeout,
        }
    }

    /// The stable identity of this request — `(provider, api, model_id)`
    /// — for memoization tests and audit logs.
    pub fn identity(&self) -> RequestIdentity {
        RequestIdentity {
            provider: self.model.provider.clone(),
            api: self.model.api.clone(),
            model_id: self.model.id.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{InputCapability, LlmRequest, Message, ModelCost, UserMessage, UserRole, PromptContent};

    fn fake_model() -> Model {
        Model {
            id: "x".to_string(),
            name: "X".to_string(),
            api: "openai-completions".to_string(),
            provider: "openai".to_string(),
            base_url: String::new(),
            reasoning: false,
            thinking_level_map: None,
            input: vec![InputCapability::Text],
            cost: ModelCost::default(),
            context_window: 8192,
            max_tokens: 1024,
            sampling_params: None,
            headers: None,
            compat: None,
        }
    }

    fn fake_request() -> LlmRequest {
        LlmRequest {
            model: fake_model(),
            messages: vec![Message::User(UserMessage {
                role: UserRole::User,
                content: PromptContent::Text("hi".to_string()),
                timestamp: 1,
            })],
            tools: None,
            options: Default::default(),
        }
    }

    #[test]
    fn identity_is_just_provider_api_model_id() {
        let snap = RequestSnapshot::new(
            fake_model(),
            fake_request(),
            None,
            BTreeMap::new(),
            None,
            None,
        );
        assert_eq!(
            snap.identity(),
            RequestIdentity {
                provider: "openai".into(),
                api: "openai-completions".into(),
                model_id: "x".into(),
            }
        );
    }

    #[test]
    fn snapshot_is_immutable_after_construction() {
        // Construct, then mutate the source — the snapshot keeps its own
        // copies. This is the property that makes the snapshot safe
        // across a config change.
        let mut model = fake_model();
        let snap = RequestSnapshot::new(
            model.clone(),
            fake_request(),
            Some("k".into()),
            BTreeMap::new(),
            None,
            None,
        );
        model.id = "y".into();
        assert_eq!(snap.model.id, "x");
    }
}