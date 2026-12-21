// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectKind {
    AssistantDelta,
    ToolInvocation,
}
