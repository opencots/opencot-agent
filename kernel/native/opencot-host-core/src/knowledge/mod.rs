// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Built-in knowledge base: sources, chunked SQLite FTS index, SAG2 retrieval.

pub mod chunk;
pub mod extract;
pub mod indexer;
pub mod ocr;
pub mod sag2;
pub mod service;
pub mod store;
pub mod text;
pub mod tool;
pub mod version;
