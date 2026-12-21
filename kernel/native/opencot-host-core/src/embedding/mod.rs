// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//! Vector embedding storage abstraction.
//!
//! Two backends ship today:
//!
//! - [`sqlite_linear::SqliteLinearStore`] — default. Stores BLOB vectors next to
//!   the metadata table they belong to (history_embeddings / memory_embeddings)
//!   and computes cosine similarity in Rust. Behavior is byte-identical to the
//!   pre-refactor SQL path. Best when the corpus fits comfortably in SQLite's
//!   pages and the OS file cache.
//! - [`linear_in_memory::LinearInMemoryStore`] — keeps vectors hot in RAM and
//!   computes cosine similarity in parallel with rayon. Joins the joinable
//!   metadata (scope_type, scope_id, user_text, ...) from SQLite at upsert
//!   time, so scope filtering works without a second pass. Useful when the
//!   OS would otherwise thrash on the BLOB reads or when the corpus size
//!   crosses the ~5k-vector knee.
//!
//! Selection happens once at startup in
//! [`crate::config::EmbeddingBackend::from_config_or_default`] and the chosen
//! backend is stored on [`crate::HostState`] as
//! `Arc<dyn EmbeddingStore>`.

pub mod linear_in_memory;
pub mod sqlite_linear;
pub mod store;

pub use store::{EmbeddingStore, ResourceKind, ScoredHit, StoredEmbedding};
