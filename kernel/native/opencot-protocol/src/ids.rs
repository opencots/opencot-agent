// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

macro_rules! string_id {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn is_blank(&self) -> bool {
                self.0.trim().is_empty()
            }

            pub fn into_inner(self) -> String {
                self.0
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self::new(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self::new(value)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = std::convert::Infallible;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Ok(Self::new(value))
            }
        }
    };
}

string_id!(SessionId);
string_id!(ConversationId);
string_id!(MessageId);
string_id!(ResponseId);
string_id!(LaneId);
string_id!(RunId);
string_id!(TurnId);
string_id!(OperationId);
string_id!(ToolInvocationId);
string_id!(EventId);
string_id!(PluginId);
string_id!(WorkspaceId);
string_id!(ResourceId);
string_id!(DocumentId);
string_id!(EditorId);
string_id!(SurfaceId);
string_id!(PresentationId);
string_id!(WindowId);
string_id!(ExtensionId);
string_id!(ExtensionInstanceId);
string_id!(BindingId);
string_id!(ContextId);
string_id!(SeamId);

// P0 v2 additions — typed IDs for intents, endpoints, working sets,
// editing sessions and hooks. Tool name intentionally stays as plain
// `String` for parity with the existing tool broker registry.
string_id!(IntentId);
string_id!(EndpointId);
string_id!(WorkingSetId);
string_id!(EditingSessionId);
string_id!(HookId);
string_id!(InvocationId);

// Agent / expert / crew / A2A surface.
//
// Every one of these is a *distinct* type on purpose. `SessionId` and
// `RemoteSessionId` in particular must never be interchangeable: a remote
// session lives in the remote agent's id space and is persisted separately, so
// mixing the two is a compile error rather than a runtime bug.
string_id!(ExpertId);
string_id!(ExpertVersionId);
string_id!(AgentId);
string_id!(CrewId);
string_id!(CrewRunId);
string_id!(CrewStepId);
string_id!(A2AEndpointId);
string_id!(RemoteSessionId);

// Skill packages. `SkillId` and `ExpertId` are deliberately distinct types: a
// skill id and an expert id live in different namespaces and are persisted in
// different tables, so passing one where the other belongs should not compile.
string_id!(SkillId);
string_id!(SkillVersionId);

impl ExpertVersionId {
    /// A version string that means "whatever is newest" — never pinnable.
    ///
    /// Mirrors the TS `isFloatingVersion` guard in `session-contract.ts`:
    /// keeping a floating ref in a snapshot would turn "this session used
    /// version X" into "this session follows the newest version", which is
    /// exactly the drift a snapshot exists to prevent.
    pub fn is_floating(&self) -> bool {
        matches!(
            self.as_str().trim().to_ascii_lowercase().as_str(),
            "latest" | "newest" | "head" | "*"
        )
    }

    /// A pin must name a concrete version.
    pub fn is_valid_pin(&self) -> bool {
        !self.is_blank() && !self.is_floating()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PluginGeneration(u64);

impl PluginGeneration {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn value(self) -> u64 {
        self.0
    }
}

impl fmt::Display for PluginGeneration {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}
