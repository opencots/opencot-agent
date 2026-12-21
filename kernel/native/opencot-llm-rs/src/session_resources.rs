// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

use std::sync::{Arc, Mutex, OnceLock};

pub type SessionResourceCleanup = Arc<dyn Fn(Option<&str>) + Send + Sync>;

fn cleanups() -> &'static Mutex<Vec<SessionResourceCleanup>> {
    static CLEANUPS: OnceLock<Mutex<Vec<SessionResourceCleanup>>> = OnceLock::new();
    CLEANUPS.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn register_session_resource_cleanup<F>(cleanup: F) -> impl FnOnce()
where
    F: Fn(Option<&str>) + Send + Sync + 'static,
{
    let cleanup: SessionResourceCleanup = Arc::new(cleanup);
    cleanups()
        .lock()
        .expect("cleanup registry poisoned")
        .push(cleanup.clone());
    move || {
        let mut entries = cleanups().lock().expect("cleanup registry poisoned");
        entries.retain(|entry| !Arc::ptr_eq(entry, &cleanup));
    }
}

pub fn cleanup_session_resources(session_id: Option<&str>) {
    let entries = cleanups()
        .lock()
        .expect("cleanup registry poisoned")
        .clone();
    for cleanup in entries {
        cleanup(session_id);
    }
}
