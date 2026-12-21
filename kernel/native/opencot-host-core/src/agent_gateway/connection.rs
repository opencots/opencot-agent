// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionInfo {
    pub connection_id: String,
    pub client_id: String,
    pub client_type: String,
    pub workspace_id: Option<String>,
    pub last_seen_ms: i64,
}

#[derive(Debug, Default)]
pub struct ConnectionRegistry {
    connections: HashMap<String, ConnectionInfo>,
}

impl ConnectionRegistry {
    pub fn upsert(
        &mut self,
        client_id: String,
        client_type: String,
        workspace_id: Option<String>,
    ) -> &ConnectionInfo {
        let connection_id = client_id.clone();
        self.connections.insert(
            connection_id.clone(),
            ConnectionInfo {
                connection_id: connection_id.clone(),
                client_id,
                client_type,
                workspace_id,
                last_seen_ms: now_ms(),
            },
        );
        self.connections
            .get(&connection_id)
            .expect("connection was just inserted")
    }

    pub fn remove(&mut self, client_id: &str) -> bool {
        self.connections.remove(client_id).is_some()
    }

    pub fn get(&self, connection_id: &str) -> Option<&ConnectionInfo> {
        self.connections.get(connection_id)
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
