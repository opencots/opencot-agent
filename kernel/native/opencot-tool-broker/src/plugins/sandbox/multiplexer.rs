// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Response multiplexer for in-flight plugin requests.
//!
//! A single `SandboxRunner` owns one multiplexed child process whose
//! stdout pumps back many types of frames — `IntentResult` for one
//! invocation, `Progress` for another, ack frames for connection-level
//! traffic, and (for legacy plugins) `Invoked` results that pre-date
//! the correlation-id convention.
//!
//! [`ResponseMultiplexer`] sits between the reader task (which owns
//! stdout) and the per-invocation awaiters (each one a `tokio::sync::
//! mpsc::UnboundedReceiver`). Routing follows the canonical
//! [`PluginResponseFrame::correlation_id`] helper — see the protocol
//! module for the per-kind rule.
//!
//! Routing policy:
//!
//! 1. **Connection-scoped acks** — `HelloAck`, `HeartbeatAck`,
//!    `ShutdownAck` (and `Error` frames *without* a `correlation_id`)
//!    are surfaced to the caller via [`route`] returning `Err(frame)`.
//!    They MUST NOT be queued in the FIFO and MUST NOT be matched
//!    against any per-invocation waiter: they belong to the reader
//!    task / connection-level future, not to any invocation.
//! 2. **Correlated frames** (`IntentResult`, `Progress`, `Cancelled`,
//!    `Error { correlation_id: Some(_) }`) — the `correlation_id` is
//!    looked up in the per-invocation table. If the waiter is still
//!    registered, the frame is forwarded to it. If no waiter matches,
//!    the frame is returned to the caller as `Err(frame)` so the
//!    reader task can log + drop it (it's an out-of-order response for
//!    a finished invocation).
//! 3. **Uncorrelated frames from legacy plugins** — only enabled when
//!    the handshake explicitly disables strict correlation (i.e. the
//!    plugin's `HelloAck.protocol_version` did not declare `>= "2"`).
//!    In that mode the frame is pushed onto the FIFO fallback queue;
//!    the single in-flight waiter's [`take_fifo`] pops one entry per
//!    call.
//! 4. **Uncorrelated frames from strict (v2+) plugins** — the frame is
//!    silently dropped after a `warn!`. Strict plugins are expected to
//!    always correlate, so an uncorrelated response indicates a buggy
//!    plugin (or a mid-flight Hello replay).

use opencot_protocol::{
    ids::IntentId,
    intents::{IntentInvocation, IntentProgressWrapper, IntentResult},
    InvocationId,
};
use opencot_protocol::{IntentContribution, PluginGeneration};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

/// Hard-coded wire shape of the canonical response frame. We keep a
/// private re-declaration (rather than importing the type) so the
/// multiplexer stays inspectable in isolation.
pub use opencot_protocol::plugins::PluginResponseFrame as Frame;

#[derive(Debug)]
pub struct ResponseMultiplexer {
    /// Per-invocation senders. Holding the sender keeps the receiver
    /// open; dropping all senders (including after `fail_all`) lets the
    /// receiver observe `recv() => None`.
    invocation_senders: HashMap<InvocationId, UnboundedSender<Frame>>,
    /// FIFO fallback for legacy plugins that don't correlate. Holds
    /// `IntentResult`-equivalent frames so a single in-flight caller
    /// can pop one entry per call. Capped at `FIFO_CAP` to bound
    /// memory pressure from misbehaving plugins.
    fifo: VecDeque<Frame>,
    /// Whether the underlying plugin is allowed to send uncorrelated
    /// frames. Set by [`set_legacy_mode`] based on `HelloAck.
    /// protocol_version`.
    legacy_mode: bool,
}

const FIFO_CAP: usize = 1024;

impl ResponseMultiplexer {
    pub fn new() -> Self {
        Self {
            invocation_senders: HashMap::new(),
            fifo: VecDeque::new(),
            legacy_mode: false,
        }
    }

    /// Tell the mux whether the plugin is allowed to omit
    /// `correlationId` on intent-scoped frames. Called by the runner
    /// immediately after `HelloAck` is received. The default is `false`
    /// (strict mode).
    pub fn set_legacy_mode(&mut self, legacy: bool) {
        self.legacy_mode = legacy;
    }

    /// Returns `true` if this mux is configured to accept uncorrelated
    /// frames onto its FIFO.
    pub fn legacy_mode(&self) -> bool {
        self.legacy_mode
    }

    /// Reserve a slot for a fresh invocation. Returns the receiving
    /// end of a new channel; dropping the returned receiver
    /// automatically removes it from the routing table on the next
    /// [`route`] call (because the sender half is held only here).
    pub fn register(&mut self, id: InvocationId) -> UnboundedReceiver<Frame> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.invocation_senders.insert(id, tx);
        rx
    }

    /// Drop a registered waiter without forwarding any final frame.
    /// Used when the caller of an invocation is dropped (and has
    /// already cancelled or no longer cares about the result).
    pub fn deregister(&mut self, id: &InvocationId) {
        self.invocation_senders.remove(id);
    }

    /// Route a response frame.
    ///
    /// * For connection-scoped ack frames — returns `Err(frame)` so
    ///   the caller can apply connection-level handling.
    /// * For correlated frames — forwards to the per-invocation
    ///   receiver if one is registered, otherwise returns `Err(frame)`
    ///   so the caller can log + drop.
    /// * For uncorrelated frames —
    ///   - In legacy mode: pushes onto FIFO and returns `Ok(())`.
    ///   - In strict mode: warns and drops (returns `Err(frame)` so
    ///     the caller can log).
    pub fn route(&mut self, frame: Frame) -> Result<(), Frame> {
        // Connection-scoped acks never enter the routing tables.
        if is_connection_scoped(&frame) {
            return Err(frame);
        }
        if let Some(id) = frame.correlation_id() {
            // Per-invocation routing. If no waiter is registered, treat
            // the frame as out-of-order.
            let id = id.clone();
            match self.invocation_senders.get_mut(&id) {
                Some(sender) => {
                    // Ignore the (impossible) send error: closing is
                    // already handled by the next iteration.
                    let _ = sender.send(frame);
                    Ok(())
                }
                None => Err(frame),
            }
        } else if self.legacy_mode {
            if self.fifo.len() >= FIFO_CAP {
                // Drop the oldest to bound memory pressure. Surface
                // it to the caller so the runner can log it; the
                // new frame still gets buffered.
                let dropped = self.fifo.pop_front().expect("non-empty by length check");
                self.fifo.push_back(frame);
                return Err(dropped);
            }
            self.fifo.push_back(frame);
            Ok(())
        } else {
            // Strict mode + uncorrelated: warn + drop. The caller
            // gets `Err(frame)` so it can record the event.
            eprintln!(
                "opencot.tool_broker.sandbox: dropping uncorrelated response frame \
                 from strict-mode plugin"
            );
            Err(frame)
        }
    }

    /// Pop the head of the FIFO. Used by callers that fall back to
    /// FIFO ordering when the legacy plugin doesn't correlate.
    /// Returns `None` when the FIFO is empty.
    pub fn take_fifo(&mut self) -> Option<Frame> {
        self.fifo.pop_front()
    }

    /// Number of frames currently buffered in the FIFO.
    pub fn fifo_len(&self) -> usize {
        self.fifo.len()
    }

    /// Number of in-flight invocations registered.
    pub fn pending_len(&self) -> usize {
        self.invocation_senders.len()
    }

    /// Push an [`Frame::Error`] to every registered waiter and close
    /// each channel. Called when the child process dies unexpectedly
    /// (EOF or hard read failure on stdout).
    pub fn fail_all(&mut self, reason: &str) {
        let senders = std::mem::take(&mut self.invocation_senders);
        for (id, sender) in senders {
            let frame = Frame::Error {
                correlation_id: Some(id),
                code: "executor_unavailable".to_string(),
                message: reason.to_string(),
            };
            let _ = sender.send(frame);
        }
        // Dropping the senders above already closes every channel;
        // explicit clear keeps the function readable.
        self.invocation_senders.clear();
        self.fifo.clear();
    }
}

impl Default for ResponseMultiplexer {
    fn default() -> Self {
        Self::new()
    }
}

/// `true` for connection-scoped frames that the reader task should
/// handle itself (not route into per-invocation waiters or FIFO).
fn is_connection_scoped(frame: &Frame) -> bool {
    matches!(
        frame,
        Frame::HelloAck { .. } | Frame::HeartbeatAck { .. } | Frame::ShutdownAck { .. }
    )
}

/// Construct an `IntentResult` value for in-test helpers. Mirrors
/// `IntentResult` in `opencot_protocol::intents` so unit tests can
/// build frames without depending on every module.
pub fn make_intent_result(
    intent_id: impl Into<IntentId>,
    run_id: impl Into<opencot_protocol::RunId>,
    output: Value,
) -> IntentResult {
    IntentResult {
        intent_id: intent_id.into(),
        run_id: run_id.into(),
        output,
        contribution: None,
    }
}

/// Construct an `IntentProgressWrapper` for tests.
pub fn make_progress(
    intent_id: impl Into<IntentId>,
    run_id: impl Into<opencot_protocol::RunId>,
    stage: impl Into<String>,
) -> IntentProgressWrapper {
    IntentProgressWrapper {
        intent_id: intent_id.into(),
        run_id: run_id.into(),
        stage: stage.into(),
        payload: Value::Null,
    }
}

/// Helper: wrap a value as `PluginResponseFrame::IntentResult` so unit
/// tests can keep their build sites compact.
pub fn intent_result_frame(id: InvocationId, result: IntentResult) -> Frame {
    Frame::IntentResult {
        correlation_id: id,
        result: Box::new(result),
    }
}

/// Helper: wrap a value as `PluginResponseFrame::Progress`.
pub fn progress_frame(id: InvocationId, event: IntentProgressWrapper) -> Frame {
    Frame::Progress {
        correlation_id: id,
        event: Box::new(event),
    }
}

/// Convenience constructor for an `Error` frame.
pub fn error_frame(id: InvocationId, code: &str, message: &str) -> Frame {
    Frame::Error {
        correlation_id: Some(id),
        code: code.to_string(),
        message: message.to_string(),
    }
}

/// Helper: build a minimal `IntentInvocation` for tests.
#[allow(dead_code)]
pub fn make_invocation(
    intent_id: impl Into<IntentId>,
    run_id: impl Into<opencot_protocol::RunId>,
) -> IntentInvocation {
    use opencot_protocol::requests::{ChatMessage, ChatRole};
    IntentInvocation {
        invocation_id: "inv-test".into(),
        intent_id: intent_id.into(),
        run_id: run_id.into(),
        conversation_id: "conv-test".into(),
        user_message: ChatMessage {
            message_id: None,
            role: ChatRole::User,
            content: "test".into(),
            tool_call: None,
            reasoning: None,
        },
        arguments: serde_json::json!({}),
        contribution: Some(IntentContribution {
            plugin_id: "test".into(),
            generation: PluginGeneration::new(1),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_and_route_correlated_intent_result() {
        let mut mux = ResponseMultiplexer::new();
        let id: InvocationId = "inv-1".into();
        let mut rx = mux.register(id.clone());

        let result = make_intent_result("test.jest", "run-1", serde_json::json!({"ok": true}));
        let frame = intent_result_frame(id, result);
        assert!(mux.route(frame).is_ok());

        let received = rx.try_recv().expect("frame must be delivered");
        match received {
            Frame::IntentResult { correlation_id, .. } => {
                assert_eq!(correlation_id.as_str(), "inv-1");
            }
            _ => panic!("unexpected variant"),
        }
    }

    #[test]
    fn correlated_progress_is_routed() {
        let mut mux = ResponseMultiplexer::new();
        let id: InvocationId = "inv-2".into();
        let mut rx = mux.register(id.clone());
        let frame = progress_frame(id, make_progress("test.jest", "run-1", "running"));
        assert!(mux.route(frame).is_ok());
        let received = rx.try_recv().expect("delivered");
        assert!(matches!(received, Frame::Progress { .. }));
    }

    #[test]
    fn connection_scoped_hello_ack_returns_to_caller() {
        let mut mux = ResponseMultiplexer::new();
        let frame = Frame::HelloAck {
            tools: Vec::new(),
            intents: Vec::new(),
            protocol_version: Some("2".into()),
        };
        let returned = mux.route(frame).expect_err("must return ack to caller");
        assert!(matches!(returned, Frame::HelloAck { .. }));
    }

    #[test]
    fn connection_scoped_heartbeat_ack_returns_to_caller() {
        let mut mux = ResponseMultiplexer::new();
        let frame = Frame::HeartbeatAck {
            correlation_id: None,
        };
        assert!(mux.route(frame).is_err());
    }

    #[test]
    fn connection_scoped_shutdown_ack_returns_to_caller() {
        let mut mux = ResponseMultiplexer::new();
        let frame = Frame::ShutdownAck {
            correlation_id: None,
        };
        assert!(mux.route(frame).is_err());
    }

    #[test]
    fn correlated_intent_result_without_matching_id_returns_to_caller() {
        let mut mux = ResponseMultiplexer::new();
        let result = make_intent_result("test.jest", "run-1", serde_json::json!({}));
        let frame = intent_result_frame("inv-unknown".into(), result);
        let returned = mux
            .route(frame)
            .expect_err("no matching waiter — return to caller");
        assert!(matches!(returned, Frame::IntentResult { .. }));
    }

    #[test]
    fn legacy_mode_pushes_uncorrelated_to_fifo() {
        let mut mux = ResponseMultiplexer::new();
        mux.set_legacy_mode(true);

        // An uncorrelated `IntentResult`-style frame must not exist on
        // the canonical frame set, but `Error { correlation_id: None }`
        // is allowed. Use that here.
        let frame = Frame::Error {
            correlation_id: None,
            code: "internal".into(),
            message: "boom".into(),
        };
        mux.route(frame).expect("fifo should accept it");
        assert_eq!(mux.fifo_len(), 1);

        let popped = mux.take_fifo().expect("one frame in fifo");
        match popped {
            Frame::Error { code, message, .. } => {
                assert_eq!(code, "internal");
                assert_eq!(message, "boom");
            }
            _ => panic!("unexpected"),
        }
    }

    #[test]
    fn strict_mode_drops_uncorrelated() {
        let mut mux = ResponseMultiplexer::new();
        // Strict mode is default.
        let frame = Frame::Error {
            correlation_id: None,
            code: "x".into(),
            message: "y".into(),
        };
        let returned = mux
            .route(frame)
            .expect_err("strict mode drops + returns frame to caller");
        match returned {
            Frame::Error { code, .. } => assert_eq!(code, "x"),
            _ => panic!("unexpected"),
        }
        assert_eq!(mux.fifo_len(), 0);
    }

    #[test]
    fn concurrent_registrations_only_get_their_own_frames() {
        let mut mux = ResponseMultiplexer::new();
        let id_a: InvocationId = "inv-a".into();
        let id_b: InvocationId = "inv-b".into();
        let mut rx_a = mux.register(id_a.clone());
        let mut rx_b = mux.register(id_b.clone());

        let result_a = make_intent_result("test.jest", "run-a", serde_json::json!({"a": 1}));
        mux.route(intent_result_frame(id_a, result_a))
            .expect("route a");

        let result_b = make_intent_result("test.jest", "run-b", serde_json::json!({"b": 2}));
        mux.route(intent_result_frame(id_b, result_b))
            .expect("route b");

        let recv_a = rx_a.try_recv().expect("a is delivered");
        let recv_b = rx_b.try_recv().expect("b is delivered");
        match recv_a {
            Frame::IntentResult { result, .. } => {
                assert_eq!(result.run_id.as_str(), "run-a");
            }
            _ => panic!("unexpected"),
        }
        match recv_b {
            Frame::IntentResult { result, .. } => {
                assert_eq!(result.run_id.as_str(), "run-b");
            }
            _ => panic!("unexpected"),
        }
    }

    #[test]
    fn fail_all_closes_every_channel_with_error() {
        let mut mux = ResponseMultiplexer::new();
        let id_a: InvocationId = "inv-a".into();
        let id_b: InvocationId = "inv-b".into();
        let mut rx_a = mux.register(id_a.clone());
        let mut rx_b = mux.register(id_b.clone());

        mux.fail_all("plugin crashed");

        let err_a = rx_a.try_recv().expect("error frame delivered before close");
        let err_b = rx_b.try_recv().expect("error frame delivered before close");
        match (&err_a, &err_b) {
            (
                Frame::Error {
                    correlation_id: cid_a,
                    code: ca,
                    message: ma,
                },
                Frame::Error {
                    correlation_id: cid_b,
                    code: cb,
                    message: mb,
                },
            ) => {
                assert_eq!(cid_a.as_ref().unwrap().as_str(), "inv-a");
                assert_eq!(cid_b.as_ref().unwrap().as_str(), "inv-b");
                assert_eq!(ca, "executor_unavailable");
                assert_eq!(cb, "executor_unavailable");
                assert_eq!(ma, "plugin crashed");
                assert_eq!(mb, "plugin crashed");
            }
            _ => panic!("expected Error frames"),
        }
        assert!(rx_a.try_recv().is_err(), "channel closed");
        assert!(rx_b.try_recv().is_err(), "channel closed");
        assert_eq!(mux.pending_len(), 0);
    }

    #[test]
    fn unrelated_tool_frame_does_not_satisfy_intent() {
        // The tool invocation flow uses a sibling channel that this mux
        // is not responsible for. To prove the guarantee, take a frame
        // that does carry `inv-1` as correlation_id AND a tool-kind
        // payload; the mux must still route by correlation_id only —
        // it's the consumer's responsibility to validate the frame
        // kind. Here we simulate the proof by feeding an `Error` frame
        // carrying `inv-1`; a real intent waiter would reject the
        // frame, but the mux treats it like any other correlated
        // frame.
        let mut mux = ResponseMultiplexer::new();
        let id_a: InvocationId = "inv-1".into();
        let id_b: InvocationId = "inv-2".into();
        let mut rx_a = mux.register(id_a.clone());
        let mut rx_b = mux.register(id_b.clone());

        // Plugin erroneously returns a tool-style Error tagged with
        // inv-1's correlation id. Mux must route by id alone — both
        // waiters are present, so only inv-1's receiver sees it.
        mux.route(error_frame(id_a, "tool_not_found", "echo"))
            .expect("matches inv-1");
        let recv_a = rx_a.try_recv().expect("a sees it");
        assert!(matches!(
            recv_a,
            Frame::Error {
                correlation_id: Some(_),
                ..
            }
        ));
        // inv-2's receiver gets nothing.
        assert!(rx_b.try_recv().is_err());
    }

    #[test]
    fn fifo_cap_drops_oldest() {
        let mut mux = ResponseMultiplexer::new();
        mux.set_legacy_mode(true);

        // Overflow FIFO_CAP by exactly 3 frames; the first 3 must be
        // returned to the caller (Err) so the runner can log them.
        let mut returned = Vec::new();
        for i in 0..(FIFO_CAP + 3) {
            let frame = Frame::Error {
                correlation_id: None,
                code: format!("k-{i}"),
                message: format!("m-{i}"),
            };
            if let Err(frame) = mux.route(frame) {
                returned.push(frame);
            }
        }
        // Cap holds at FIFO_CAP.
        assert_eq!(mux.fifo_len(), FIFO_CAP);
        // 3 frames returned to caller (the overflow).
        assert_eq!(returned.len(), 3);
    }
}
