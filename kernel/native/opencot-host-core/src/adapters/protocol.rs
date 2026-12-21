// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use opencot_protocol::events::EventEnvelope;

pub fn event_notification(event: EventEnvelope) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "event.notification",
        "params": event,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencot_protocol::{
        events::EventType,
        ids::{EventId, LaneId, RunId, SessionId},
    };
    use serde_json::json;

    #[test]
    fn event_notification_uses_event_envelope_as_params() {
        let notification = event_notification(EventEnvelope {
            event_id: EventId::new("event-1"),
            session_id: SessionId::new("session-1"),
            run_id: RunId::new("run-1"),
            lane_id: LaneId::new("lane-1"),
            operation_id: None,
            cursor: Some(1),
            aggregate_id: None,
            generation: None,
            session_seq: 1,
            occurred_at_ms: 1,
            event_type: EventType::RunStarted,
            payload: json!({}),
        });

        assert_eq!(notification["method"], "event.notification");
        assert_eq!(notification["params"]["eventId"], "event-1");
        assert!(notification["params"].get("event").is_none());
    }
}
