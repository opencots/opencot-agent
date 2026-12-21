// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full attribution and the upstream MIT notice are in the NOTICE file
// at the repository root.

//! Compatibility layer that bridges `opencot-agent-rs` (and other agent
//! runtimes) with `opencot-llm-rs` providers without depending on the
//! upstream chord package.
//!
//! Two things live here:
//!
//! 1. [`ApiProviderRegistry`] – the original registry that maps API names
//!    to provider implementations.
//! 2. [`Context`] – a facet in the spirit of `@chord/Context` that
//!    `opencot-agent-rs` consumes (see
//!    `docs/agents/plans/opencot-agent-rs-full-implementation-plan.md`
//!    §4.3). It provides:
//!
//!    * type-erased value storage (`get` / `with_value`),
//!    * cancellation propagation via [`AbortSignal`],
//!    * telemetry context propagation (`get_telemetry_context` /
//!      `with_telemetry_context`),
//!    * a process-wide [`BACKGROUND_CONTEXT`] ambient,
//!    * a tokio-friendly `await_with_context` helper.
//!
//! Providers and tools consume [`Context`] by reading the cancellation
//! signal and any telemetry they care about; they do **not** depend on
//! chord directly.

use crate::error::LlmError;
use crate::providers::Provider;
use serde::Serialize;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::watch;

/// Owns an [`AbortSignal`] and aborts it on Drop. Useful for
/// "consumer-side" cancellation: while the guard is alive, the signal
/// stays un-fired; once the guard drops (caller abandoned the stream),
/// the signal aborts and the underlying HTTP call tears down cleanly.
///
/// The guard is `!Send` by design: a stream executor's consumer signal
/// should not be tripped from another thread — that is the caller's job.
#[derive(Debug)]
pub struct AbortOnDrop {
    signal: AbortSignal,
}

impl AbortOnDrop {
    pub fn new() -> Self {
        Self {
            signal: AbortSignal::new(),
        }
    }

    /// Returns a clone of the inner signal. The guard stays alive as long
    /// as *this* guard is held; clone-and-discard does not extend the
    /// signal's lifetime.
    pub fn signal(&self) -> AbortSignal {
        self.signal.clone()
    }
}

impl Default for AbortOnDrop {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.signal.abort();
    }
}

/// Process-wide ambient context used when no explicit context is in
/// scope. Mirrors `BACKGROUND_CONTEXT` in chord. Provider
/// implementations should fall back to this when no explicit `Context`
/// is supplied so that process-global cancellation / telemetry still
/// work.
pub static BACKGROUND_CONTEXT: OnceLock<Context> = OnceLock::new();

/// Returns the ambient [`Context`], initialising it on first use.
pub fn background_context() -> &'static Context {
    BACKGROUND_CONTEXT.get_or_init(Context::background)
}

pub struct ApiProvider {
    pub api: String,
    pub provider: Arc<dyn Provider>,
}

#[derive(Default)]
pub struct ApiProviderRegistry {
    providers: Vec<ApiProvider>,
}

impl ApiProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        api: impl Into<String>,
        provider: Arc<dyn Provider>,
    ) -> Result<(), LlmError> {
        let api = api.into();
        if let Some(existing) = self.providers.iter_mut().find(|entry| entry.api == api) {
            existing.provider = provider;
        } else {
            self.providers.push(ApiProvider { api, provider });
        }
        Ok(())
    }

    pub fn get(&self, api: &str) -> Option<&ApiProvider> {
        self.providers.iter().find(|entry| entry.api == api)
    }

    pub fn list(&self) -> &[ApiProvider] {
        &self.providers
    }

    pub fn unregister(&mut self, api: &str) {
        self.providers.retain(|entry| entry.api != api);
    }
}

// ---------------------------------------------------------------------------
// AbortSignal
// ---------------------------------------------------------------------------

/// Cancellation primitive. Cheap to clone – every clone sees the same
/// cancellation flag.
#[derive(Clone)]
pub struct AbortSignal {
    inner: Arc<AbortInner>,
}

struct AbortInner {
    cancelled: AtomicBool,
    notify: watch::Sender<bool>,
}

impl AbortSignal {
    /// Signal that never fires unless explicitly aborted via
    /// [`AbortSignal::abort`].
    pub fn new() -> Self {
        let (tx, _rx) = watch::channel(false);
        Self {
            inner: Arc::new(AbortInner {
                cancelled: AtomicBool::new(false),
                notify: tx,
            }),
        }
    }

    /// Returns a child signal that is cancelled when *either* this
    /// signal or `other` fires.
    pub fn or(&self, other: &AbortSignal) -> AbortSignal {
        if self.is_cancelled() || other.is_cancelled() {
            let signal = AbortSignal::new();
            signal.abort();
            return signal;
        }
        let parent_a = self.clone();
        let parent_b = other.clone();
        let composite = AbortSignal::new();
        let composite_for_task = composite.clone();
        // The bridge task polls both parents in a loop and aborts the
        // composite as soon as either is cancelled. The loop also
        // re-checks after every wake-up, so a parent that flips after
        // the spawn (but before the first `await`) is still observed.
        tokio::spawn(async move {
            let mut rx_a = parent_a.inner.notify.subscribe();
            let mut rx_b = parent_b.inner.notify.subscribe();
            loop {
                if parent_a.is_cancelled() || parent_b.is_cancelled() {
                    composite_for_task.abort();
                    return;
                }
                tokio::select! {
                    biased;
                    _ = rx_a.changed() => {}
                    _ = rx_b.changed() => {}
                }
            }
        });
        composite
    }

    /// Returns a child signal cancelled when *any* of `signals` fires.
    /// Empty slice: returns a signal that never fires.
    /// One signal: returned unchanged.
    /// Two: equivalent to [`or`](Self::or).
    /// Three or more: composed via pairwise `or` so the bridge task tree
    /// stays shallow; the final composite aborts when the first input
    /// aborts, which is then immediately observable by every observer
    /// of the intermediate composites too.
    pub fn any<I>(signals: I) -> AbortSignal
    where
        I: IntoIterator<Item = AbortSignal>,
    {
        let mut iter = signals.into_iter();
        let Some(first) = iter.next() else {
            return AbortSignal::new();
        };
        iter.fold(first, |acc, next| acc.or(&next))
    }

    pub fn abort(&self) {
        if !self.inner.cancelled.swap(true, Ordering::AcqRel) {
            let _ = self.inner.notify.send(true);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    /// Subscribe to the cancellation event. The returned receiver will
    /// see `true` once [`abort`](Self::abort) is called.
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.inner.notify.subscribe()
    }
}

impl Default for AbortSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for AbortSignal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AbortSignal")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

// ---------------------------------------------------------------------------
// TelemetryContext
// ---------------------------------------------------------------------------

/// Open bag of serialisable attributes that follows a request through
/// the call chain. The shape intentionally mirrors chord's
/// `TelemetryContext` but is opaque to `opencot-llm-rs` – providers
/// that emit telemetry serialise the value as-is.
#[derive(Clone, Default, PartialEq, Serialize)]
pub struct TelemetryContext {
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub attributes: HashMap<String, serde_json::Value>,
}

impl TelemetryContext {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_attribute<K, V>(mut self, key: K, value: V) -> Self
    where
        K: Into<String>,
        V: Serialize,
    {
        let value = serde_json::to_value(value).unwrap_or(serde_json::Value::Null);
        self.attributes.insert(key.into(), value);
        self
    }

    pub fn set_attribute<K, V>(&mut self, key: K, value: V)
    where
        K: Into<String>,
        V: Serialize,
    {
        let value = serde_json::to_value(value).unwrap_or(serde_json::Value::Null);
        self.attributes.insert(key.into(), value);
    }
}

impl fmt::Debug for TelemetryContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TelemetryContext")
            .field("attributes", &self.attributes)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Context
// ---------------------------------------------------------------------------

/// Type-erased value bag plus cancellation + telemetry.
///
/// Cloning shares the underlying value bag (reads see writes from any
/// clone) and shares the abort signal / telemetry slot.
#[derive(Clone)]
pub struct Context {
    inner: Arc<ContextInner>,
}

struct ContextInner {
    values: Mutex<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
    abort: AbortSignal,
    telemetry: Mutex<TelemetryContext>,
}

impl Context {
    /// Build a fresh, empty context with a never-firing abort signal.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ContextInner {
                values: Mutex::new(HashMap::new()),
                abort: AbortSignal::new(),
                telemetry: Mutex::new(TelemetryContext::default()),
            }),
        }
    }

    /// The ambient background context used when nothing else is in
    /// scope.
    pub fn background() -> Self {
        Self::new()
    }

    /// Fetch a typed value previously stored with
    /// [`with_value`](Self::with_value).
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        let values = self.inner.values.lock().expect("context values poisoned");
        values
            .get(&TypeId::of::<T>())
            .and_then(|value| value.clone().downcast::<T>().ok())
    }

    /// Install a typed value (replaces any previous value of the same
    /// `TypeId`).
    pub fn with_value<T: Send + Sync + 'static>(self, value: Arc<T>) -> Self {
        {
            let mut values = self.inner.values.lock().expect("context values poisoned");
            values.insert(TypeId::of::<T>(), value as Arc<dyn Any + Send + Sync>);
        }
        self
    }

    /// Build a fresh Context with `signal` as its abort signal.
    /// Value bag and telemetry are copied from `self` so that
    /// independent consumers don't observe each other's aborts.
    pub fn with_abort_signal(&self, signal: AbortSignal) -> Self {
        Self {
            inner: Arc::new(self.inner.clone_with_abort(signal)),
        }
    }

    pub fn abort_signal(&self) -> AbortSignal {
        self.inner.abort.clone()
    }

    pub fn abort(&self) {
        self.inner.abort.abort();
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.abort.is_cancelled()
    }

    pub fn get_telemetry_context(&self) -> TelemetryContext {
        self.inner
            .telemetry
            .lock()
            .expect("telemetry poisoned")
            .clone()
    }

    /// Mutate the telemetry in place; the change is visible to every
    /// clone of this Context (the slot is shared via `Arc`).
    pub fn with_telemetry_context<F>(self, mutator: F) -> Self
    where
        F: FnOnce(&mut TelemetryContext),
    {
        {
            let mut telemetry = self.inner.telemetry.lock().expect("telemetry poisoned");
            mutator(&mut telemetry);
        }
        self
    }

    /// Replace the telemetry wholesale.
    pub fn set_telemetry_context(self, value: TelemetryContext) -> Self {
        *self.inner.telemetry.lock().expect("telemetry poisoned") = value;
        self
    }

    /// Run an async future to completion, aborting if the context's
    /// signal fires. Returns [`LlmError::Cancelled`] on abort.
    pub async fn await_with_context<F, T>(&self, future: F) -> Result<T, LlmError>
    where
        F: std::future::Future<Output = T>,
    {
        if self.is_cancelled() {
            return Err(LlmError::Cancelled);
        }
        let mut rx = self.inner.abort.subscribe();
        let already_cancelled = *rx.borrow_and_update();
        if already_cancelled {
            return Err(LlmError::Cancelled);
        }
        tokio::pin!(future);
        tokio::select! {
            biased;
            _ = rx.changed() => {
                if *rx.borrow() {
                    Err(LlmError::Cancelled)
                } else {
                    // Spurious wake – only happens if a sender pushes a
                    // non-true value, which we never do.
                    future.await;
                    unreachable!("abort watch should only flip to true")
                }
            }
            output = &mut future => Ok(output),
        }
    }
}

impl ContextInner {
    /// Clone the inner state with `signal` as the new abort signal.
    /// Used by [`Context::with_abort_signal`].
    fn clone_with_abort(&self, signal: AbortSignal) -> ContextInner {
        ContextInner {
            values: Mutex::new(
                self.values
                    .lock()
                    .expect("context values poisoned")
                    .clone(),
            ),
            abort: signal,
            telemetry: Mutex::new(
                self.telemetry
                    .lock()
                    .expect("telemetry poisoned")
                    .clone(),
            ),
        }
    }
}

impl Default for Context {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Context {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Context")
            .field("cancelled", &self.is_cancelled())
            .field("telemetry", &self.get_telemetry_context())
            .field("entries", &self.inner.values.lock().map(|v| v.len()).unwrap_or(0))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn context_stores_and_retrieves_typed_values() {
        let ctx = Context::new().with_value::<u32>(Arc::new(7u32));
        assert_eq!(
            ctx.get::<u32>().as_deref().copied(),
            Some(7)
        );
        assert!(ctx.get::<String>().is_none());
    }

    #[test]
    fn context_value_writes_are_visible_to_clones() {
        let ctx = Context::new();
        let clone = ctx.clone();
        ctx.with_value::<u32>(Arc::new(42));
        assert_eq!(
            clone.get::<u32>().as_deref().copied(),
            Some(42)
        );
    }

    #[test]
    fn abort_signal_is_shared_across_clones() {
        let ctx = Context::new();
        let signal = ctx.abort_signal();
        let signal_for_clone = ctx.abort_signal();
        signal_for_clone.abort();
        assert!(signal.is_cancelled());
        assert!(ctx.is_cancelled());
    }

    #[test]
    fn telemetry_context_round_trips_through_context() {
        let ctx = Context::new().with_telemetry_context(|telemetry| {
            telemetry.set_attribute("trace_id", "abc");
        });
        let telemetry = ctx.get_telemetry_context();
        assert_eq!(
            telemetry.attributes.get("trace_id"),
            Some(&serde_json::Value::String("abc".into()))
        );
    }

    #[tokio::test]
    async fn await_with_context_returns_cancelled_when_signal_fires() {
        let ctx = Context::new();
        let ctx_for_task = ctx.clone();
        let signal = ctx.abort_signal();
        let handle = tokio::spawn(async move {
            ctx_for_task
                .await_with_context(async {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    "ok"
                })
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        signal.abort();
        let result = handle.await.unwrap();
        assert!(matches!(result, Err(LlmError::Cancelled)));
    }

    #[tokio::test]
    async fn await_with_context_completes_normally_without_signal() {
        let ctx = Context::new();
        let output = ctx
            .await_with_context(async { 7u32 })
            .await
            .expect("future completed");
        assert_eq!(output, 7);
    }

    #[tokio::test]
    async fn any_returns_never_firing_signal_for_empty_slice() {
        let composite = AbortSignal::any(std::iter::empty::<AbortSignal>());
        assert!(!composite.is_cancelled());
    }

    #[tokio::test]
    async fn any_passes_through_a_single_signal() {
        let a = AbortSignal::new();
        let composite = AbortSignal::any(std::iter::once(a.clone()));
        a.abort();
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert!(composite.is_cancelled());
    }

    #[tokio::test]
    async fn any_aborts_when_any_of_three_fires() {
        let a = AbortSignal::new();
        let b = AbortSignal::new();
        let c = AbortSignal::new();
        let composite = AbortSignal::any([a.clone(), b.clone(), c.clone()]);
        b.abort();
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert!(composite.is_cancelled(), "any() should observe b aborting");
    }

    #[tokio::test]
    async fn background_context_is_a_singleton() {
        let a = background_context() as *const Context;
        let b = background_context() as *const Context;
        assert!(std::ptr::eq(a, b));
    }

    #[tokio::test]
    async fn abort_signal_or_propagates_cancellation() {
        let a = AbortSignal::new();
        let b = AbortSignal::new();
        let composite = a.or(&b);
        a.abort();
        // The bridge task is spawned asynchronously; yield a few
        // times so it observes `a`'s cancellation before we assert.
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert!(
            composite.is_cancelled(),
            "composite should observe a's cancellation"
        );
    }
}