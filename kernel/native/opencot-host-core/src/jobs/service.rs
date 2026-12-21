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
        "retrieval.observe" => Some(crate::observe_retrieval(state, params)),
        "retrieval.stats" => Some(crate::retrieval_stats_summary(state, params)),
        "embedding.job.enqueue" => Some(crate::enqueue_embedding_job(state, params)),
        "embedding.job.list" => Some(crate::list_embedding_jobs(state, params)),
        "embedding.job.claim" => Some(crate::claim_embedding_job(state, params)),
        "embedding.job.complete" => Some(crate::complete_embedding_job(state, params)),
        _ => None,
    }
}
