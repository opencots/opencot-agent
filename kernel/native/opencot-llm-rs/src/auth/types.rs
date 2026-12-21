// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use serde::ser::{SerializeMap, Serializer};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthPolicy {
    ApiKey { env_var: String },
    OAuth,
}

impl AuthPolicy {
    pub fn api_key(env_var: impl Into<String>) -> Self {
        Self::ApiKey {
            env_var: env_var.into(),
        }
    }

    pub fn oauth() -> Self {
        Self::OAuth
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum Credential {
    ApiKey {
        key: String,
        env: BTreeMap<String, String>,
    },
    OAuth {
        access: String,
        refresh: String,
        expires: u64,
    },
}

impl Credential {
    pub fn api_key(key: impl Into<String>) -> Self {
        Self::ApiKey {
            key: key.into(),
            env: BTreeMap::new(),
        }
    }

    pub fn oauth(access: impl Into<String>, refresh: impl Into<String>, expires: u64) -> Self {
        Self::OAuth {
            access: access.into(),
            refresh: refresh.into(),
            expires,
        }
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ApiKey { env, .. } => formatter
                .debug_struct("Credential::ApiKey")
                .field("has_key", &true)
                .field("env_keys", &env.keys().collect::<Vec<_>>())
                .finish(),
            Self::OAuth { expires, .. } => formatter
                .debug_struct("Credential::OAuth")
                .field("has_access_token", &true)
                .field("has_refresh_token", &true)
                .field("expires", expires)
                .finish(),
        }
    }
}

impl Serialize for Credential {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut map = serializer.serialize_map(None)?;
        match self {
            Self::ApiKey { env, .. } => {
                map.serialize_entry("type", "api_key")?;
                map.serialize_entry("hasKey", &true)?;
                map.serialize_entry("envKeys", &env.keys().collect::<Vec<_>>())?;
            }
            Self::OAuth { expires, .. } => {
                map.serialize_entry("type", "oauth")?;
                map.serialize_entry("hasAccessToken", &true)?;
                map.serialize_entry("hasRefreshToken", &true)?;
                map.serialize_entry("expires", expires)?;
            }
        }
        map.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthResolution {
    pub api_key: Option<String>,
    pub source: Option<String>,
    pub env: BTreeMap<String, String>,
}

impl AuthResolution {
    pub fn from_api_key(api_key: String, source: impl Into<String>) -> Self {
        Self {
            api_key: Some(api_key),
            source: Some(source.into()),
            env: BTreeMap::new(),
        }
    }
}
