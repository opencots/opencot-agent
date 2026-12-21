// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use opencot_protocol::RunId;
use std::collections::HashMap;
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub struct CancellationRegistry {
    tokens: Mutex<HashMap<RunId, CancellationToken>>,
}

impl CancellationRegistry {
    pub fn insert(&self, run_id: RunId, token: CancellationToken) {
        self.tokens
            .lock()
            .expect("cancellation registry poisoned")
            .insert(run_id, token);
    }

    pub fn cancel(&self, run_id: &RunId) -> bool {
        let token = self
            .tokens
            .lock()
            .expect("cancellation registry poisoned")
            .get(run_id)
            .cloned();
        if let Some(token) = token {
            token.cancel();
            true
        } else {
            false
        }
    }

    pub fn remove(&self, run_id: &RunId) {
        self.tokens
            .lock()
            .expect("cancellation registry poisoned")
            .remove(run_id);
    }
}
