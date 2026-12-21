// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

use opencot_protocol::{
    commands::PROGRESS_NOTIFICATION_METHOD,
    progress::{
        ProgressEnvelope, ProgressPage, ProgressReplayRequest, ProgressSubscribeRequest,
        ProgressSubscription,
    },
    EventEnvelope, ProtocolError, ProtocolResult, RunId, SessionId,
};
use serde_json::{json, Value};
use tokio::sync::{broadcast, Mutex};
use tokio_util::sync::CancellationToken;

use crate::{
    adapters::SharedHostState,
    event_log::{progress::ProgressStore, projection::event_to_progress},
};

pub enum SubscriptionMode {
    Event { session_id: SessionId },
    Progress { run_id: RunId },
}

#[derive(Clone, Default)]
pub struct SubscriptionRegistry {
    active: Arc<Mutex<HashMap<String, (SubscriptionMode, CancellationToken)>>>,
}

impl SubscriptionRegistry {
    pub async fn replace(
        &self,
        subscription_id: &str,
        mode: SubscriptionMode,
    ) -> CancellationToken {
        let mut active = self.active.lock().await;
        if let Some((_, previous)) = active.remove(subscription_id) {
            previous.cancel();
        }
        let current = CancellationToken::new();
        active.insert(subscription_id.to_owned(), (mode, current.clone()));
        current
    }

    pub async fn cancel(&self, subscription_id: &str) {
        if let Some((_, active)) = self.active.lock().await.remove(subscription_id) {
            active.cancel();
        }
    }

    pub async fn cancel_all(&self) {
        let active = std::mem::take(&mut *self.active.lock().await);
        for (_, token) in active.into_values() {
            token.cancel();
        }
    }
}

pub struct LiveProgressSubscription {
    pub response: ProgressSubscription,
    pub run_id: RunId,
    state: SharedHostState,
    progress: Arc<ProgressStore>,
    receiver: broadcast::Receiver<EventEnvelope>,
    cursor: u64,
    queued: VecDeque<ProgressEnvelope>,
    replay_needed: bool,
}

impl LiveProgressSubscription {
    pub(crate) fn new(
        state: SharedHostState,
        progress: Arc<ProgressStore>,
        input: ProgressSubscribeRequest,
        receiver: broadcast::Receiver<EventEnvelope>,
    ) -> ProtocolResult<Self> {
        let page = read_progress(
            &state,
            &progress,
            ProgressReplayRequest {
                run_id: input.run_id.clone(),
                after_sequence: input.after_sequence,
                limit: 1000,
            },
        )?;
        let cursor = page.next_sequence.or(input.after_sequence).unwrap_or(0);
        let response = ProgressSubscription {
            subscription_id: input
                .subscription_id
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            replay: page.parts,
        };
        response.validate_for(&input.run_id)?;
        Ok(Self {
            response,
            run_id: input.run_id,
            state,
            progress,
            receiver,
            cursor,
            queued: VecDeque::new(),
            replay_needed: true,
        })
    }

    /// Returns durable progress envelopes, preserving their run-local sequence.
    /// EventHub is only a wakeup source; both normal and lagged reads use the
    /// same persisted projection and never synthesize a sequence from sessionSeq.
    pub async fn next_notification(
        &mut self,
        cancel: &CancellationToken,
    ) -> ProtocolResult<Option<Value>> {
        loop {
            if cancel.is_cancelled() {
                return Ok(None);
            }
            if let Some(part) = self.queued.pop_front() {
                self.cursor = part.sequence;
                return Ok(Some(
                    json!({"jsonrpc":"2.0", "method":PROGRESS_NOTIFICATION_METHOD, "params":part}),
                ));
            }
            if self.replay_needed {
                let page = read_progress(
                    &self.state,
                    &self.progress,
                    ProgressReplayRequest {
                        run_id: self.run_id.clone(),
                        after_sequence: Some(self.cursor),
                        limit: 1000,
                    },
                )?;
                self.replay_needed = page.parts.len() == 1000;
                self.queued.extend(page.parts);
                if !self.queued.is_empty() {
                    continue;
                }
            }
            let received = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(None),
                received = self.receiver.recv() => received,
            };
            match received {
                Ok(event) if event.run_id == self.run_id => {
                    if event_to_progress(&event)?.is_some() {
                        self.replay_needed = true;
                    }
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => self.replay_needed = true,
                Err(broadcast::error::RecvError::Closed) => return Ok(None),
            }
        }
    }
}

pub(crate) fn read_progress(
    state: &SharedHostState,
    progress: &ProgressStore,
    input: ProgressReplayRequest,
) -> ProtocolResult<ProgressPage> {
    input.validate()?;
    // SQLite's maximum stored sequence is i64::MAX. Larger valid wire cursors
    // are past the end of every possible row, rather than storage failures.
    if input
        .after_sequence
        .is_some_and(|after| after > i64::MAX as u64)
    {
        return Ok(ProgressPage::new(Vec::new(), None));
    }
    let state = state
        .lock()
        .map_err(|_| ProtocolError::internal("progress storage unavailable"))?;
    progress
        .read(&state.runtime, input)
        .map_err(|_| ProtocolError::internal("progress replay failed"))
}
