// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

mod effects;
mod reconcile;

use anyhow::{anyhow, Result};
use serde::Serialize;

use crate::{run::effects::EffectLedger, storage::migrations, HostState};

pub use effects::{
    complete_intent_invoke_effect, compose_idempotency_key, fail_intent_invoke_effect,
    record_intent_invoke_effect,
};
pub use reconcile::{
    count_recoverable_bindings, reconcile_orphan_runs, reconcile_pending_intent_invoke,
    validate_context_snapshots,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryStatus {
    Pending,
    Running,
    Ready,
    Failed,
    ManualIntervention,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryReport {
    pub status: RecoveryStatus,
    pub phases: Vec<String>,
    pub reconciled_effects: usize,
    pub interrupted_runs: usize,
    pub recoverable_bindings: usize,
    pub context_snapshots: usize,
}

pub struct RecoveryCoordinator;

impl RecoveryCoordinator {
    pub fn recover(state: &mut HostState) -> Result<RecoveryReport> {
        let mut phases = Vec::with_capacity(7);

        phases.push("migrations".to_owned());
        if migrations::current_schema_version(&state.runtime)? < migrations::RUNTIME_SCHEMA_VERSION
            || migrations::current_memory_schema_version(&state.memory)?
                < migrations::MEMORY_SCHEMA_VERSION
        {
            return Err(anyhow!("runtime schema is older than the recovery contract"));
        }

        phases.push("snapshot_load".to_owned());
        let context_snapshots = reconcile::validate_context_snapshots(&state.runtime)?;

        phases.push("pending_effect_reconciliation".to_owned());
        let reconciled_effects = EffectLedger::reconcile_pending(&mut state.runtime)?.len();

        phases.push("run_event_replay".to_owned());
        let interrupted_runs = reconcile::reconcile_orphan_runs(&mut state.runtime)?;

        phases.push("extension_binding_reconciliation".to_owned());
        let recoverable_bindings = reconcile::count_recoverable_bindings(&mut state.runtime)?;

        phases.push("invariant_checks".to_owned());
        let foreign_key_violations: i64 = state
            .runtime
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })?;
        if foreign_key_violations > 0 {
            return Err(anyhow!(
                "runtime foreign-key invariant failed: {foreign_key_violations} violations"
            ));
        }

        phases.push("subscriptions_ready".to_owned());
        Ok(RecoveryReport {
            status: RecoveryStatus::Ready,
            phases,
            reconciled_effects,
            interrupted_runs,
            recoverable_bindings,
            context_snapshots,
        })
    }
}
