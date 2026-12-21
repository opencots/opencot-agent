// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::errors::{ProtocolError, ProtocolResult};
use serde::{de::Error, Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Capability {
    SessionList,
    SessionSnapshot,
    RunStart,
    RunCancel,
    RunResume,
    EventReplay,
    EventSubscribe,
    ToolApproval,
    QuestionAnswer,
    ResourceRead,
    ResourceWrite,
    ToolExecute,
    NetworkEgress,
    Custom(String),
}

impl Capability {
    pub fn new(value: impl Into<String>) -> Self {
        let value = value.into();
        match value.as_str() {
            "session.list" => Self::SessionList,
            "session.snapshot" => Self::SessionSnapshot,
            "run.start" => Self::RunStart,
            "run.cancel" => Self::RunCancel,
            "run.resume" => Self::RunResume,
            "event.replay" => Self::EventReplay,
            "event.subscribe" => Self::EventSubscribe,
            "tool.approval" => Self::ToolApproval,
            "question.answer" => Self::QuestionAnswer,
            "resource.read" => Self::ResourceRead,
            "resource.write" => Self::ResourceWrite,
            "tool.execute" => Self::ToolExecute,
            "network.egress" => Self::NetworkEgress,
            _ => Self::Custom(value),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::SessionList => "session.list",
            Self::SessionSnapshot => "session.snapshot",
            Self::RunStart => "run.start",
            Self::RunCancel => "run.cancel",
            Self::RunResume => "run.resume",
            Self::EventReplay => "event.replay",
            Self::EventSubscribe => "event.subscribe",
            Self::ToolApproval => "tool.approval",
            Self::QuestionAnswer => "question.answer",
            Self::ResourceRead => "resource.read",
            Self::ResourceWrite => "resource.write",
            Self::ToolExecute => "tool.execute",
            Self::NetworkEgress => "network.egress",
            Self::Custom(value) => value,
        }
    }

    pub fn validate(&self) -> ProtocolResult<()> {
        if self.as_str().trim().is_empty() {
            return Err(ProtocolError::invalid_request(
                "capability must not be blank",
            ));
        }
        Ok(())
    }
}

impl Serialize for Capability {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Capability {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        let capability = Self::new(value);
        capability.validate().map_err(D::Error::custom)?;
        Ok(capability)
    }
}

impl From<String> for Capability {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for Capability {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl AsRef<str> for Capability {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

pub type AgentCapability = Capability;

pub fn validate_capabilities(capabilities: &[String]) -> ProtocolResult<()> {
    for capability in capabilities {
        Capability::new(capability.clone()).validate()?;
    }
    Ok(())
}

#[cfg(test)]
mod l1_tool_capability_tests {
    use super::*;

    #[test]
    fn execute_and_network_are_named_wire_capabilities() {
        for (wire, expected) in [
            ("tool.execute", Capability::ToolExecute),
            ("network.egress", Capability::NetworkEgress),
        ] {
            assert_eq!(Capability::new(wire), expected);
            assert_eq!(expected.as_str(), wire);
            let json = serde_json::to_string(&expected).unwrap();
            assert_eq!(serde_json::from_str::<Capability>(&json).unwrap(), expected);
        }
    }
}
