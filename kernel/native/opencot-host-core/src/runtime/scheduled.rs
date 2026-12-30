// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT Agent contributors

//! Private stdio methods for the standalone supervisor. It computes local
//! wall-clock time with ICU, then uses the kernel's existing cron grammar.
//! Each dispatch owns a separate session and a stable, unguessable run key.

use super::HostRuntime;
use crate::run::repository::RunStore;
use crate::scheduler::cron::CronExpr;
use anyhow::{anyhow, ensure, Result};
use opencot_protocol::{
    commands::RunStart,
    ids::{RunId, SessionId},
};
use serde_json::{json, Value};

static START: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) async fn route(runtime: &HostRuntime, method: &str, params: Value) -> Result<Value> {
    if method == "schedule.next" {
        let spec = params["cron"]
            .as_str()
            .ok_or_else(|| anyhow!("missing cron"))?;
        let after = params["after"]
            .as_i64()
            .ok_or_else(|| anyhow!("missing wall clock"))?;
        ensure!(
            spec.len() <= 160 && after.abs_diff(0) < 8_000_000_000_000_000,
            "invalid schedule"
        );
        let next = CronExpr::parse(spec)?
            .next_run(after)
            .ok_or_else(|| anyhow!("unreachable schedule"))?;
        return Ok(json!({"next":next}));
    }

    let grant = super::authority::admit(method, &params)?;
    let key = params["key"]
        .as_str()
        .ok_or_else(|| anyhow!("missing dispatch key"))?;
    ensure!(
        key.len() == 32 && key.bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid key"
    );
    let session = SessionId::new(format!("task-{key}"));
    let run = RunId::new(format!("scheduled-{key}"));
    let _guard = START.lock().await;
    let existing = {
        let state = runtime.state();
        let state = state
            .lock()
            .map_err(|_| anyhow!("host state unavailable"))?;
        RunStore::get(&state.runtime, &run)?
    };
    if let Some(record) = existing {
        ensure!(record.session_id == session, "wrong session");
        return Ok(serde_json::to_value(record)?);
    }
    let input = RunStart {
        session_id: session,
        lane_id: None,
        prompt: params["prompt"]
            .as_str()
            .ok_or_else(|| anyhow!("missing prompt"))?
            .to_owned(),
        model: Some(
            params["model"]
                .as_str()
                .ok_or_else(|| anyhow!("missing model"))?
                .to_owned(),
        ),
        metadata: Some(json!({
            "workspaceId":"agent", "providerId":params["providerId"],
            "injectedContext": params["injectedContext"]
        })),
    };
    Ok(serde_json::to_value(
        runtime.start_scoped_run(input, run, grant).await?,
    )?)
}
