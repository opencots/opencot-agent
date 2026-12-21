// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use std::collections::BTreeMap;

#[derive(Debug, Clone, Default)]
pub struct AuthEnvironment {
    values: BTreeMap<String, String>,
    use_process_environment: bool,
}

impl AuthEnvironment {
    pub fn from_pairs<I, K, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        Self {
            values: pairs
                .into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
            use_process_environment: false,
        }
    }

    pub fn from_process() -> Self {
        Self {
            values: BTreeMap::new(),
            use_process_environment: true,
        }
    }

    pub fn get(&self, name: &str) -> Option<String> {
        self.values.get(name).cloned().or_else(|| {
            self.use_process_environment
                .then(|| std::env::var(name).ok())
                .flatten()
        })
    }
}
