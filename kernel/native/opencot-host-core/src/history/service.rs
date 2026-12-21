// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use serde_json::Value;

use crate::HostState;

pub(crate) fn route(
    state: &mut HostState,
    method: &str,
    params: &Value,
) -> Option<Result<Value, Value>> {
    match method {
        "history.index" => Some(crate::index_history(state, params)),
        "history.rebuild" => Some(crate::rebuild_history(state, params)),
        "history.search" => Some(crate::search_history(state, params)),
        "history.delete" => Some(crate::delete_history(state, params)),
        "history.embedding.upsert" => Some(crate::upsert_history_embedding(state, params)),
        "history.embedding.search" => Some(crate::search_history_embedding(state, params)),
        "history.stats" => Some(crate::history_stats(state, params)),
        "history.cleanup.preview" => Some(crate::cleanup_preview(state, params, "history")),
        "history.cleanup.apply" => Some(crate::cleanup_apply(state, params, "history")),
        _ => None,
    }
}
