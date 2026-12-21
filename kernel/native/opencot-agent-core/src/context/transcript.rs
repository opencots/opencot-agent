// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use super::messages::AgentMessage;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    messages: Vec<AgentMessage>,
}

impl Transcript {
    pub fn new(messages: Vec<AgentMessage>) -> Self {
        Self { messages }
    }
    pub fn messages(&self) -> &[AgentMessage] {
        &self.messages
    }
    pub fn push(&mut self, message: AgentMessage) {
        self.messages.push(message);
    }
    pub fn into_messages(self) -> Vec<AgentMessage> {
        self.messages
    }
}
