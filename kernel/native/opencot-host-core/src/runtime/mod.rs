// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
// Modified 2026-12-21 by OpenCoT Agent contributors for local work runs.
// Modified 2026-12-21 by OpenCoT Agent contributors for Telegram owner routing.
// Modified 2026-12-21 by OpenCoT Agent contributors for standalone scheduled turns.

pub mod approval;
pub(crate) mod authority;
pub mod cancellation;
pub mod host;
pub mod intent_admin;
pub mod intent_bootstrap;
pub mod intent_edit;
pub mod l1_router;
pub mod lifecycle;
pub(crate) mod prompt_context;
mod scheduled;
pub mod stdio;
pub mod subscriptions;
mod telegram;
mod work;

pub use host::{ConversationSendMessageResult, EventSubscription, HostRuntime};
