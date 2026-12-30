// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Agent Host facade over the existing session, run and event runtime.

pub mod actions;
pub mod authorization;
pub mod capabilities;
pub mod connection;
pub mod errors;
pub mod operations;
pub mod plugin_scope;
pub mod session;
pub(crate) mod recovery;
pub mod snapshot;
pub mod subscription;

use anyhow::Result;
use opencot_protocol::{
    capabilities::Capability,
    commands::{EventReplay, EventSubscribe},
    initialize::{AgentInitialize, AgentInitializeResult},
    snapshots::SessionSnapshot,
    SessionId,
};
use std::sync::Mutex;
use uuid::Uuid;

use crate::runtime::host::{EventSubscription, HostRuntime};

pub struct AgentGateway {
    runtime: std::sync::Arc<HostRuntime>,
    server_instance_id: String,
    supported: Vec<Capability>,
    connections: Mutex<connection::ConnectionRegistry>,
    pub(crate) action_lock: Mutex<()>,
}

impl AgentGateway {
    pub fn new(runtime: std::sync::Arc<HostRuntime>) -> Self {
        Self {
            runtime,
            server_instance_id: format!("host-{}", Uuid::new_v4()),
            supported: capabilities::supported(),
            connections: Mutex::new(connection::ConnectionRegistry::default()),
            action_lock: Mutex::new(()),
        }
    }

    pub fn supported_capabilities(&self) -> &[Capability] {
        &self.supported
    }

    pub fn initialize(&self, input: AgentInitialize) -> Result<AgentInitializeResult> {
        let supported: Vec<String> = self
            .supported
            .iter()
            .map(|value| value.as_str().to_owned())
            .collect();
        errors::validate_initialize(&input)?;
        self.connections
            .lock()
            .map_err(|_| anyhow::anyhow!("connection registry poisoned"))?
            .upsert(input.client_id, input.client_type, input.workspace_id);
        Ok(AgentInitializeResult {
            protocol_version: input.protocol_version,
            server_instance_id: self.server_instance_id.clone(),
            capabilities: supported,
        })
    }

    pub fn snapshot(
        &self,
        session_id: SessionId,
        workspace_id: Option<&str>,
    ) -> Result<SessionSnapshot> {
        snapshot::build(&self.runtime, session_id, workspace_id)
    }

    pub fn session_snapshot(
        &self,
        session_id: SessionId,
        workspace_id: Option<&str>,
    ) -> Result<SessionSnapshot> {
        self.snapshot(session_id, workspace_id)
    }

    pub fn subscribe(&self, input: EventSubscribe) -> Result<EventSubscription> {
        subscription::subscribe(&self.runtime, input)
    }

    pub fn replay(&self, input: EventReplay) -> Result<crate::event_log::replay::ReplayPage> {
        subscription::replay(&self.runtime, input)
    }

    pub fn disconnect(&self, connection_id: &str) -> Result<bool> {
        Ok(self
            .connections
            .lock()
            .map_err(|_| anyhow::anyhow!("connection registry poisoned"))?
            .remove(connection_id))
    }
}
