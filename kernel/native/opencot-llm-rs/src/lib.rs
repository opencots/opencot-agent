// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.
//! # `opencot-llm-rs`
//!
//! Rust compatibility foundation for OpenCoT LLM providers: streaming,
//! authentication, the model registry, usage accounting, images and tool
//! calling.
//!
//! ## License
//!
//! This crate is licensed under the **GNU Lesser General Public License v3.0
//! or later** (`LGPL-3.0-or-later`). The license text is in the `LICENSE` file
//! at the repository root.
//!
//! ## Upstream attribution (required notice)
//!
//! This crate is a Rust port of [`@earendil-works/pi-ai`] v0.85.1, part of the
//! [pi] project. The ported portions include the provider/model catalogue, the
//! streaming event model, and the provider-facing request/response shapes.
//!
//! [`@earendil-works/pi-ai`]: https://github.com/earendil-works/pi
//! [pi]: https://github.com/earendil-works/pi
//!
//! The upstream project is used under the following terms, which are retained
//! here as required by the MIT License:
//!
//! > MIT License
//! >
//! > Copyright (c) 2025 Mario Zechner
//! >
//! > Permission is hereby granted, free of charge, to any person obtaining a copy
//! > of this software and associated documentation files (the "Software"), to deal
//! > in the Software without restriction, including without limitation the rights
//! > to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
//! > copies of the Software, and to permit persons to whom the Software is
//! > furnished to do so, subject to the following conditions:
//! >
//! > The above copyright notice and this permission notice shall be included in all
//! > copies or substantial portions of the Software.
//! >
//! > THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
//! > IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! > FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//! > AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
//! > LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! > OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
//! > SOFTWARE.
//!
//! The full attribution list for this repository is in the `NOTICE` file at the
//! repository root.

pub mod api;
pub mod atomic_registry;
pub mod auth;
pub mod compat;
pub mod compat_gates;
pub mod decision;
pub mod error;
pub mod images;
pub mod images_models;
pub mod memo;
pub mod models;
pub mod models_store;
pub mod providers;
pub mod replay;
pub mod session_resources;
pub mod tools;
pub mod types;
pub mod utils;

pub mod transport {
    pub use crate::api::transport::*;
}

pub use utils::stream;
