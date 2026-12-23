// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

pub mod discovery;
pub mod openai_compatible;
pub mod openai_responses;
pub mod protocols;
pub mod snapshot;
pub mod transport;
mod stream_utf8;
pub mod anthropic;
pub mod anthropic_messages;
pub mod anthropic_messages_full;
pub mod bedrock_converse;
pub mod google_vertex;
pub mod idle_watchdog;
pub mod mistral_conversations;
pub mod thinking;