// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Host-side bootstrap helper.
//!
//! Thin glue around [`opencot_agent_core::intent`] that:
//! 1. Builds a fresh [`IntentRegistry`] (the agent-core execution
//!    registry).
//! 2. Runs [`IntentBootstrap::load_all`] against the supplied roots
//!    and plugin descriptors.
//! 3. Projects every descriptor onto the supplied
//!    [`RegistryService`] (host-core L1 projection).
//!
//! `IntentRegistry` (agent-core) is the **single source of truth** for
//! `Arc<dyn IntentExpert>`. `RegistryService` is a pure projection —
//! it stores descriptors only, never handlers. See
//! [`opencot_agent_core::intent::registry`] for the contract.

use std::sync::Arc;

use opencot_agent_core::intent::{builtin, IntentBootstrap, IntentRegistry, IntentRoots};
use opencot_protocol::IntentDescriptor;

use crate::l1::registry::RegistryService;

/// Build a new execution registry, register every contribution from
/// `roots` and `plugin_descriptors`, and project the resulting
/// descriptors onto `registry_service`.
///
/// Returns the populated [`IntentRegistry`] so the caller can wire it
/// into the agent loop / dispatcher.
pub async fn build_intent_registry(
    roots: IntentRoots,
    plugin_descriptors: Vec<IntentDescriptor>,
    registry_service: Arc<RegistryService>,
) -> anyhow::Result<Arc<IntentRegistry>> {
    let registry = Arc::new(IntentRegistry::new());

    // 0. Register the built-in catalog first. Builtins own the
    //    highest precedence slot — when filesystem roots or plugin
    //    descriptors contribute an intent with the same id, the
    //    bootstrap pipeline will skip them in favour of the builtin.
    //    `BuiltinIntent` carries source = Builtin and generation = 0
    //    via the registry's default registration path.
    for expert in builtin::all() {
        registry.register(expert)?;
    }

    // 1. Bootstrap. Failures here are surfaced to the caller — the
    //    host can't dispatch anything if load_all blows up before any
    //    intent is registered.
    let _report = IntentBootstrap::load_all(&roots, &registry, plugin_descriptors).await?;

    // 2. Project. The descriptor projection is pure data; it does not
    //    touch handlers. We clear any pre-existing intent entries so
    //    the L1 snapshot matches the registry exactly.
    registry_service.clear_intents();
    for descriptor in registry.descriptors() {
        registry_service.upsert_intent(descriptor)?;
    }

    Ok(registry)
}

/// Re-project every descriptor from `registry` onto
/// `registry_service`. Used by the hot-reload watcher after each
/// `BootstrapReport` tick so the L1 snapshot stays in lockstep with
/// the execution registry.
pub fn project_descriptors(
    registry_service: Arc<RegistryService>,
    registry: &IntentRegistry,
) -> anyhow::Result<()> {
    registry_service.clear_intents();
    for descriptor in registry.descriptors() {
        registry_service.upsert_intent(descriptor)?;
    }
    Ok(())
}
