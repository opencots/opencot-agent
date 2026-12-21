// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

pub mod args;
pub mod client;
pub mod output;

pub use client::{ClientError, HostClient, RpcConnection};
