// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use super::env::AuthEnvironment;
use super::store::CredentialStore;
use super::types::{AuthPolicy, AuthResolution, Credential};
use crate::error::LlmError;
use std::time::{SystemTime, UNIX_EPOCH};

pub async fn resolve_provider_auth(
    provider: &str,
    policy: &AuthPolicy,
    store: &dyn CredentialStore,
    environment: &AuthEnvironment,
) -> Result<Option<AuthResolution>, LlmError> {
    let stored = store.read(provider).await?;
    match policy {
        AuthPolicy::ApiKey { env_var } => match stored {
            Some(Credential::ApiKey { key, .. }) => {
                Ok(Some(AuthResolution::from_api_key(key, "stored")))
            }
            Some(Credential::OAuth { .. }) => Ok(None),
            None => Ok(environment
                .get(env_var)
                .filter(|value| !value.is_empty())
                .map(|key| AuthResolution::from_api_key(key, env_var))),
        },
        AuthPolicy::OAuth => match stored {
            Some(Credential::OAuth {
                access, expires, ..
            }) => {
                if expires <= unix_seconds() {
                    return Err(LlmError::Authentication("credential expired".to_string()));
                }
                Ok(Some(AuthResolution::from_api_key(access, "OAuth")))
            }
            Some(Credential::ApiKey { .. }) | None => Ok(None),
        },
    }
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
