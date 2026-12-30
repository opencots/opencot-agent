// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Agents: a directory per agent inside the workspace, and a row that indexes it.
//!
//! [`store`] owns the files, the index and the `agent.*` RPC surface. [`pinned`]
//! turns a session's composition snapshot into the model and prompt metadata its
//! next run actually uses — recording a pin and obeying it are two different
//! things, and only the second one makes it an identity.
//!
//! A permanent uid identifies the agent. Its workspace and local directory
//! alias are the compatibility lookup for older clients.

pub mod identity;
pub mod pinned;
pub mod store;

pub use store::{
    agent_dir, agent_memory_dir, agents_dir, create, delete, document_path, get, list,
    persona_section, pinned_agent_id, read_body, read_hash, read_intent_mount,
    read_knowledge_source_ids, read_tool_policy, remove_dir, route, slug_id, update, AGENTS_DIR,
    DOCUMENT, MEMORY_DIR, PERSONA_BUDGET,
};
