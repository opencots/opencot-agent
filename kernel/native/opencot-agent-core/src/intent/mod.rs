// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Intent subsystem — turns user requests into rendered prompts that
//! [`crate::ports::LlmPort`] can consume.
//!
//! Two pluggable mount points mirror the on-disk layout under
//! `~/.opencot/{intents,skills}/`:
//!
//! | Mount       | Loader                   | Use case                |
//! |-------------|--------------------------|-------------------------|
//! | filesystem  | `FileSystemIntent`       | user / prebuilt intents |
//! | skill_bridge| `SkillBridgeIntent`      | slash commands          |
//!
//! Every concrete intent implements [`IntentExpert`]; the registry keeps
//! them addressable by stable string id (`IntentRegistry::resolve`).
//!
//! An expert is **not** a mount point here. It is a layer — a persona and a
//! tool surface that sits on top of whichever intent the run picked — applied
//! at prompt time by [`expert::layer_persona`]. There is no expert intent
//! wrapper, so nothing in this module has to know what an expert is.
//!
//! ## Two registries
//!
//! - [`IntentRegistry`] (here, in agent-core) is the **execution**
//!   registry — it stores the trait objects the agent loop dispatches.
//! - `RegistryService` (host-core) is the wire-facing projection; it
//!   holds [`opencot_protocol::IntentDescriptor`] values only, not
//!   handlers. The agent-core registry is the single source of truth
//!   for `&dyn IntentExpert`.

pub mod bootstrap;
pub mod builtin;
pub mod dispatcher;
pub mod expert;
pub mod filesystem;
pub mod memory_recall;
pub mod policy_projection;
pub mod registry;
pub mod render;
pub mod scanner;
pub mod schema;
pub mod skill_bridge;
pub mod slash;
pub mod unresolved;
pub mod watch;

pub use bootstrap::{BootstrapReport, IntentBootstrap, IntentChange};
pub use dispatcher::{DispatchContext, DispatchError, IntentDispatcher, IntentHandlerKind};
pub use expert::{
    build_descriptor, layer_persona, IntentContext, IntentError, IntentExample, IntentExpert,
    IntentPermissions, IntentPolicy, IntentRequest, IntentResult, IntentTurnResult, LoopKind,
};
pub use filesystem::{discover_user_intents, FileSystemIntent};
pub use memory_recall::{MemoryRecallIntent, MemoryRecallNote, MEMORY_RECALL_ID};
pub use policy_projection::{intent_permissions_to_capabilities, intersect_capabilities};
pub use registry::{IntentContributionRecord, IntentRegistry};
pub use render::{render_template, render_template_owned};
pub use scanner::{IntentRoots, IntentScanner, IntentScope, ScannedContribution};
pub use schema::{
    normalize_intent_dir, CanonicalIntentBlock, CanonicalMetaJson, CanonicalToolPermissions,
    CanonicalToolsBlock, IntentMetaJson, IntentToolsJson, LegacyMetaJson, LegacyToolsJson,
    NormalizedIntentPackage,
};
pub use skill_bridge::{SkillBridgeIntent, SkillBridgeSpec, SkillMode};
pub use slash::{resolve_slash_token, ResolvedIntent};
pub use unresolved::UnresolvedPluginIntent;
pub use watch::IntentWatcher;
