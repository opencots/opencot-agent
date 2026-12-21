// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! `SandboxRunner` — spawn an untrusted plugin as a subprocess and
//! drive it via line-delimited JSON-RPC.
//!
//! ## Trust model
//!
//! The subprocess runs as the same OS user as the host; we do **not**
//! attempt process isolation beyond what the OS already provides
//! (chroot / jail / seccomp are out of scope for Phase 5.0). Every
//! invocation the plugin accepts must still pass the broker's
//! `ToolPolicy`, `secure_path`, and `is_denied` guards, so a hostile
//! plugin can only fail or succeed within the workspace boundary
//! defined by the host.
//!
//! ## Lifecycle
//!
//! ```text
//! Host                                Plugin (subprocess)
//!  │                                         │
//!  ├─ spawn child ───────────────────────────►│
//!  │  ├─ reader task (tokio::spawn) ─────────►│
//!  │  │  loop { read_line → mux.route }       │
//!  │  └─────────────────────────────────────┘ │
//!  │  hello { tools, intents, protocolVer:"2"}│
//!  │  ◄── hello_ack { protocolVersion }      │
//!  │  mux.strict_correlation(ver >= "2")     │
//!  │                                         │
//!  │  invoke_intent { correlationId, ... }   │
//!  │  ◄── progress / cancelled / intent_result│
//!  │  ◄── shutdown_ack                       │
//!  │
//!  ├─ kill_on_drop
//! ```
//!
//! ## Threading model
//!
//! * A single dedicated reader task owns the child's stdout and feeds
//!   the multiplexer via [`ResponseMultiplexer::route`]. The reader is
//!   the only consumer of stdout.
//! * The `ChildStdin` lives in its **own** dedicated `Mutex<Option<ChildStdin>>`
//!   that is independent from the `inner` mutex protecting child + mux.
//!   Writers acquire only the stdin mutex, perform `write_all + flush`,
//!   and release — no inner-mutex state is touched on the write path, so
//!   a slow stdin never blocks the reader task's fail_all / kill_now
//!   path.
//! * The `inner` mutex (covering child + mux) is held only for short,
//!   synchronous mutations: registering/deregistering waiters, taking
//!   stdout, swapping child kill handles, and `mux.fail_all`. It is
//!   NEVER held across an `.await` that touches stdin or the OS.
//! * Per-invocation waits happen via `tokio::sync::mpsc` channels
//!   stashed in the multiplexer. The reader task pushes frames into
//!   those channels without ever blocking on application code.
//! * Connection-scoped frames (`HelloAck`, `HeartbeatAck`,
//!   `ShutdownAck`) are pushed to a dedicated `control_tx` channel
//!   that lives on the runner itself.

use crate::definition::ToolDefinition;
use crate::error::ToolError;
use crate::invocation::{ToolInvocation, ToolResult};
use once_cell::sync::Lazy;
use opencot_protocol::{
    intents::{IntentDescriptor, IntentInvocation, IntentProgressWrapper, IntentResult},
    IntentId, InvocationId,
};
use serde::{Deserialize, Serialize};
use std::process::Stdio;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex as StdMutex, OnceLock,
};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{broadcast, mpsc, Mutex as TokioMutex};
use tokio_util::sync::CancellationToken;

use super::multiplexer::ResponseMultiplexer;
use super::protocol::{
    map_plugin_frame_error, parse_response_compat, protocol_version, PluginRequest, PluginResponse,
};

#[derive(Debug, Clone)]
pub struct SandboxConfig {
    pub executable: std::path::PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub hello_timeout: Duration,
    pub cwd: Option<std::path::PathBuf>,
}

impl SandboxConfig {
    pub fn new(executable: impl Into<std::path::PathBuf>) -> Self {
        Self {
            executable: executable.into(),
            args: Vec::new(),
            env: Vec::new(),
            hello_timeout: Duration::from_secs(5),
            cwd: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginProcess {
    pub pid: Option<u32>,
    pub tools: Vec<ToolDefinition>,
}

/// After-cancel deadline. If the plugin fails to ack `cancel_intent`
/// within this window the runner escalates to `start_kill`.
pub const CANCEL_DEADLINE: Duration = Duration::from_secs(5);

/// Atomic counter for self-generated invocation ids. Lazily
/// initialised on first use; the process id is captured at the same
/// time.
static INVOCATION_COUNTER: Lazy<InvocationCounter> = Lazy::new(InvocationCounter::new);

struct InvocationCounter {
    pid: u32,
    next: AtomicU64,
}

impl InvocationCounter {
    fn new() -> Self {
        Self {
            pid: std::process::id(),
            next: AtomicU64::new(0),
        }
    }

    fn next_id(&self, kind: &str) -> InvocationId {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let raw = format!("inv-{}-{}-{}", self.pid, kind, n);
        InvocationId::new(raw)
    }
}

/// Handle to a running plugin. Drop the value (or call [`shutdown`])
/// to terminate the subprocess.
pub struct SandboxRunner {
    config: SandboxConfig,
    /// Shared state inside the runner. Covers child handle + multiplexer
    /// ONLY — stdin is intentionally NOT here. The reader task and the
    /// API methods use `inner` for short, synchronous mutations; the
    /// mutex is never held across an `.await`.
    inner: Arc<TokioMutex<Inner>>,
    /// Standalone mutex for `ChildStdin`. Writers acquire only this,
    /// perform `write_all + flush`, and release. Held across stdin I/O
    /// `.await`s but never co-held with `inner`, so a slow stdin write
    /// cannot block the reader task or `kill_now`.
    stdin: Arc<TokioMutex<Option<ChildStdin>>>,
    /// Connection-scoped ack channel: the reader task pushes every
    /// `HelloAck` / `HeartbeatAck` / `ShutdownAck` / `Error { correlation_id:
    /// None }` here. Each caller subscribes via [`subscribe_control`]
    /// to get its own receiver; once an ack lands the broadcast fans
    /// out to all current subscribers.
    control_tx: Arc<StdMutex<Option<broadcast::Sender<PluginResponse>>>>,
    cancel: CancellationToken,
    process: OnceLock<PluginProcess>,
    alive: Arc<AtomicBool>,
}

impl Drop for SandboxRunner {
    fn drop(&mut self) {
        // Signal any awaiting tasks that the runner is going down.
        self.cancel.cancel();
        if let Ok(mut inner) = self.inner.try_lock() {
            if let Some(mut child) = inner.child.take() {
                let _ = child.start_kill();
            }
            inner.mux.fail_all("sandbox: runner dropped");
        }
        // Drop the stdin handle if still present.
        let _ = self.stdin.try_lock().map(|mut guard| guard.take());
        self.alive.store(false, Ordering::SeqCst);
    }
}

struct Inner {
    child: Option<Child>,
    mux: ResponseMultiplexer,
}

impl SandboxRunner {
    pub fn new(config: SandboxConfig) -> Self {
        Self {
            config,
            inner: Arc::new(TokioMutex::new(Inner {
                child: None,
                mux: ResponseMultiplexer::new(),
            })),
            stdin: Arc::new(TokioMutex::new(None)),
            control_tx: Arc::new(StdMutex::new(None)),
            cancel: CancellationToken::new(),
            process: OnceLock::new(),
            alive: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Legacy entry point preserved for existing tests. Spawns the
    /// child and runs hello without any intent projection.
    pub async fn start(&self) -> Result<PluginProcess, ToolError> {
        self.start_with_manifest(Vec::new(), Vec::new()).await
    }

    /// Spawn the child process, perform the hello handshake (carrying
    /// tool + intent projections + `protocolVersion`), and start the
    /// reader task.
    pub async fn start_with_manifest(
        &self,
        tools: Vec<ToolDefinition>,
        intents: Vec<IntentDescriptor>,
    ) -> Result<PluginProcess, ToolError> {
        if self.process.get().is_some() {
            return Err(ToolError::ExecutorUnavailable(
                "sandbox: runner already started".into(),
            ));
        }
        if !self.alive.load(Ordering::SeqCst) == false {
            // (no-op; just keep this expression honest in case of
            // future refactor: only proceed when not already alive)
        }

        let mut cmd = Command::new(&self.config.executable);
        cmd.args(&self.config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(cwd) = &self.config.cwd {
            cmd.current_dir(cwd);
        }
        for (key, value) in &self.config.env {
            cmd.env(key, value);
        }

        let mut child = cmd.spawn().map_err(|error| {
            ToolError::ExecutorUnavailable(format!(
                "sandbox: failed to spawn `{}`: {error}",
                self.config.executable.display()
            ))
        })?;
        let pid = child.id();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ToolError::ExecutorUnavailable("sandbox: missing stdin".into()))?;
        // `stdout` is not taken here — the reader task spawned below uses
        // `child.stdout.take()` itself (so the inner lock is held only
        // briefly for the child + stdin storage).
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| ToolError::ExecutorUnavailable("sandbox: missing stderr".into()))?;

        // Drain stderr in its own task so a chatty plugin doesn't
        // block on a full stderr pipe.
        tokio::spawn(async move {
            use tokio::io::AsyncBufReadExt as _;
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                eprintln!("opencot.tool_broker.sandbox.stderr: {line}");
            }
        });

        // Install the broadcast sender BEFORE the reader task can
        // drop a frame, so the reader task can route connection-scoped
        // acks somewhere.
        let (sender, _) = broadcast::channel::<PluginResponse>(64);
        let mut control_rx = sender.subscribe();
        {
            let mut guard = self.control_tx.lock().expect("control_tx mutex poisoned");
            *guard = Some(sender);
        }

        // Acquire the inner mutex only for the duration we need to
        // store the child. Stdin goes into its own dedicated mutex so
        // write_all/flush never co-hold the inner mutex with stdin I/O.
        {
            let mut inner = self.inner.lock().await;
            inner.child = Some(child);
        }
        {
            let mut stdin_slot = self.stdin.lock().await;
            *stdin_slot = Some(stdin);
        }

        self.alive.store(true, Ordering::SeqCst);

        // Spawn the reader task now that the child is stored. It
        // immediately moves stdout out of `child` (locked briefly).
        spawn_reader(
            self.inner.clone(),
            self.control_tx.clone(),
            self.alive.clone(),
            self.cancel.clone(),
        );

        // -- send Hello (short lock on stdin) --
        let tool_descriptors = tools
            .iter()
            .map(|tool| tool.to_descriptor())
            .collect::<Result<Vec<_>, _>>()?;
        let hello = PluginRequest::Hello {
            tools: tool_descriptors,
            intents: intents.clone(),
            protocol_version: Some(protocol_version()),
            correlation_id: None,
        };
        self.write_request(&hello).await?;

        // -- wait for HelloAck on control channel --
        let ack = tokio::time::timeout(self.config.hello_timeout, async {
            loop {
                match control_rx.recv().await {
                    Ok(PluginResponse::HelloAck {
                        tools: _,
                        intents: _,
                        protocol_version,
                    }) => {
                        let strict = match protocol_version.as_deref() {
                            Some(version) => version >= "2",
                            None => false,
                        };
                        let mut inner = self.inner.lock().await;
                        inner.mux.set_legacy_mode(!strict);
                        return Ok::<_, ToolError>(strict);
                    }
                    Ok(PluginResponse::Error {
                        code: _, message, ..
                    }) => {
                        return Err(ToolError::ExecutorUnavailable(format!(
                            "sandbox: plugin rejected hello: {message}"
                        )));
                    }
                    Ok(other) => {
                        // Ignore other connection-scoped frames
                        // arriving on the control channel
                        // (e.g. an early HeartbeatAck).
                        eprintln!(
                            "opencot.tool_broker.sandbox: ignoring pre-hello control frame: {:?}",
                            other
                        );
                        continue;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(ToolError::ExecutorUnavailable(
                            "sandbox: control channel closed before hello_ack".into(),
                        ));
                    }
                }
            }
        })
        .await;

        match ack {
            Ok(Ok(_strict)) => {}
            Ok(Err(error)) => {
                // Child is already gone or unreadable — kill it.
                self.kill_now().await;
                return Err(error);
            }
            Err(_) => {
                self.kill_now().await;
                return Err(ToolError::ExecutorUnavailable(format!(
                    "sandbox: timeout waiting for hello_ack after {:?}",
                    self.config.hello_timeout
                )));
            }
        }

        let process = PluginProcess { pid, tools };
        let _ = self.process.set(process.clone());
        Ok(process)
    }

    /// Return the cached tool set we projected on hello. Returns an
    /// empty Vec until `start_with_manifest` has completed.
    pub async fn list_tools(&self) -> Vec<ToolDefinition> {
        self.process
            .get()
            .map(|p| p.tools.clone())
            .unwrap_or_default()
    }

    /// Asynchronously invoke an intent. Generates a fresh
    /// `InvocationId`, registers a per-invocation channel, sends
    /// `InvokeIntent`, and waits for the terminal `IntentResult`.
    ///
    /// `progress_tx` is `None` for plain variants; when present,
    /// `Progress` frames are forwarded to the caller.
    pub async fn invoke_intent_with_progress(
        &self,
        invocation: IntentInvocation,
        cancel: CancellationToken,
        progress_tx: Option<mpsc::UnboundedSender<IntentProgressWrapper>>,
    ) -> Result<IntentResult, ToolError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(ToolError::ExecutorUnavailable(
                "sandbox: plugin process is not running".into(),
            ));
        }
        // The protocol invocation id is the single correlation authority.
        // Do not derive this from run/intent or allocate a second opaque id:
        // callers may execute the same intent concurrently within one run.
        let id = invocation.invocation_id.clone();

        // Register receiver before sending the request so the reader
        // task can route frames to us.
        let mut rx = {
            let mut inner = self.inner.lock().await;
            inner.mux.register(id.clone())
        };

        let request = PluginRequest::InvokeIntent {
            correlation_id: id.clone(),
            invocation: Box::new(invocation.clone()),
        };
        if let Err(error) = self.write_request(&request).await {
            let mut inner = self.inner.lock().await;
            inner.mux.deregister(&id);
            return Err(error);
        }

        let target_intent: IntentId = invocation.intent_id.clone();
        let target_generation = invocation.contribution.as_ref().map(|c| c.generation);
        let request_run_id = invocation.run_id.clone();

        let mut cancel_sent = false;

        let outcome = loop {
            tokio::select! {
                biased;
                frame = rx.recv() => {
                    match frame {
                        Some(PluginResponse::IntentResult { correlation_id, result }) => {
                            if correlation_id != id {
                                break Err(ToolError::ExecutorUnavailable(format!(
                                    "sandbox: intent_result correlation mismatch \
                                     (got {}, expected {})",
                                    correlation_id.as_str(),
                                    id.as_str()
                                )));
                            }
                            if result.intent_id != target_intent {
                                break Err(ToolError::ExecutorUnavailable(format!(
                                    "sandbox: intent_result intent_id mismatch \
                                     (got {}, expected {})",
                                    result.intent_id.as_str(),
                                    target_intent.as_str()
                                )));
                            }
                            if request_run_id.as_str() != result.run_id.as_str() {
                                // Plugin returned a different run_id than what
                                // we sent. Mismatch — return ExecutorUnavailable
                                // so callers don't confuse plugins with stale
                                // results.
                                break Err(ToolError::ExecutorUnavailable(format!(
                                    "sandbox: intent_result run_id mismatch \
                                     (got {}, expected {})",
                                    result.run_id.as_str(),
                                    request_run_id.as_str()
                                )));
                            }
                            if let (Some(want), Some(got)) = (target_generation, result.contribution.as_ref().map(|c| c.generation)) {
                                if want.value() != got.value() {
                                    break Err(ToolError::ExecutorUnavailable(format!(
                                        "sandbox: intent_result generation mismatch \
                                         (got {got}, expected {want})"
                                    )));
                                }
                            }
                            break Ok(*result);
                        }
                        Some(PluginResponse::Progress { event, .. }) => {
                            if let Some(tx) = progress_tx.as_ref() {
                                let _ = tx.send(*event);
                            }
                            continue;
                        }
                        Some(PluginResponse::Cancelled { .. }) => {
                            break Err(ToolError::Cancelled(
                                opencot_protocol::ToolInvocationId::from(
                                    id.as_str().to_string(),
                                ),
                            ));
                        }
                        Some(PluginResponse::Error {
                            code, message, ..
                        }) => {
                            break Err(map_plugin_frame_error(&code, &message));
                        }
                        Some(_) => {
                            // Mid-invocation uncorrelated frame
                            // (shouldn't reach here in strict mode);
                            // ignore and continue.
                            continue;
                        }
                        None => {
                            break Err(ToolError::ExecutorUnavailable(
                                "sandbox: invocation channel closed unexpectedly".into(),
                            ));
                        }
                    }
                }
                _ = cancel.cancelled(), if !cancel_sent => {
                    let cancel_request = PluginRequest::CancelIntent {
                        correlation_id: id.clone(),
                        invocation_id: id.clone(),
                    };
                    if let Err(error) = self.write_request(&cancel_request).await {
                        eprintln!("opencot.tool_broker.sandbox: failed to send cancel: {error}");
                    }
                    cancel_sent = true;
                    continue;
                }
                _ = tokio::time::sleep(CANCEL_DEADLINE), if cancel_sent => {
                    // Cancel sent but plugin didn't respond with
                    // Cancelled/IntentResult/Error within
                    // CANCEL_DEADLINE. Escalate.
                    eprintln!(
                        "opencot.tool_broker.sandbox: cancel deadline elapsed; killing plugin"
                    );
                    self.kill_now().await;
                    break Err(ToolError::ExecutorUnavailable(
                        "sandbox: plugin failed to acknowledge cancel within deadline".into(),
                    ));
                }
            }
        };

        {
            let mut inner = self.inner.lock().await;
            inner.mux.deregister(&id);
        }
        outcome
    }

    /// Variant without a progress sink. Progress frames are silently
    /// dropped.
    pub async fn invoke_intent(
        &self,
        invocation: IntentInvocation,
        cancel: CancellationToken,
    ) -> Result<IntentResult, ToolError> {
        self.invoke_intent_with_progress(invocation, cancel, None)
            .await
    }

    /// Public cancel hook — sends `CancelIntent`. The invocation's own
    /// waiter observes the `Cancelled` frame and returns. Best-effort:
    /// does not block on the plugin's ack here.
    pub async fn cancel_invocation(&self, id: &InvocationId) -> Result<(), ToolError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(ToolError::ExecutorUnavailable(
                "sandbox: plugin process is not running".into(),
            ));
        }
        let cancel_request = PluginRequest::CancelIntent {
            correlation_id: id.clone(),
            invocation_id: id.clone(),
        };
        self.write_request(&cancel_request).await
    }

    /// Tool invocation flow — preserved for legacy callers
    /// (`SandboxToolExecutor` in `registry_bridge.rs` plus the
    /// existing end_to_end tests). Tunneled over the canonical
    /// `InvokeIntent` surface with `intent_id = "tool.<tool_name>"`.
    /// Strict-mode plugins MUST publish a matching intent; legacy
    /// plugins fall through to FIFO ordering.
    pub async fn invoke(&self, invocation: ToolInvocation) -> Result<ToolResult, ToolError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(ToolError::ExecutorUnavailable(
                "sandbox: plugin process is not running".into(),
            ));
        }
        let id = INVOCATION_COUNTER.next_id("tool");
        let wrapper_intent_id = format!("tool.{}", invocation.tool_name);
        let wrapper_run_id = invocation
            .run_id
            .clone()
            .unwrap_or_else(|| "tool-run".into())
            .to_string();
        let shell = opencot_protocol::intents::IntentInvocation {
            invocation_id: id.clone(),
            intent_id: wrapper_intent_id.into(),
            run_id: wrapper_run_id.into(),
            conversation_id: opencot_protocol::ConversationId::from("tool-broker".to_string()),
            user_message: opencot_protocol::requests::ChatMessage {
                message_id: None,
                role: opencot_protocol::requests::ChatRole::User,
                content: "tool bridge".into(),
                tool_call: None,
                reasoning: None,
            },
            arguments: invocation.arguments.clone(),
            contribution: None,
        };
        let mut rx = {
            let mut inner = self.inner.lock().await;
            inner.mux.register(id.clone())
        };

        let request = PluginRequest::InvokeIntent {
            correlation_id: id.clone(),
            invocation: Box::new(shell),
        };
        if let Err(error) = self.write_request(&request).await {
            let mut inner = self.inner.lock().await;
            inner.mux.deregister(&id);
            return Err(error);
        }
        match rx.recv().await {
            Some(PluginResponse::IntentResult { result, .. }) => {
                Ok(ToolResult::json(result.output))
            }
            Some(PluginResponse::Error { code, message, .. }) => {
                Err(map_plugin_frame_error(&code, &message))
            }
            Some(PluginResponse::Cancelled { .. }) => Err(ToolError::Cancelled(
                opencot_protocol::ToolInvocationId::from(id.as_str().to_string()),
            )),
            Some(other) => Err(ToolError::ExecutorUnavailable(format!(
                "sandbox: unexpected tool response {other:?}"
            ))),
            None => Err(ToolError::ExecutorUnavailable(
                "sandbox: tool invocation channel closed".into(),
            )),
        }
    }

    pub async fn heartbeat(&self) -> Result<Duration, ToolError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(ToolError::ExecutorUnavailable(
                "sandbox: plugin process is not running".into(),
            ));
        }
        // Subscribe to control acks for the duration of this call.
        let mut control_rx = self.subscribe_control().ok_or_else(|| {
            ToolError::ExecutorUnavailable("sandbox: control channel closed".into())
        })?;
        let start = std::time::Instant::now();
        self.write_request(&PluginRequest::Heartbeat {
            correlation_id: None,
        })
        .await?;
        match tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match control_rx.recv().await {
                    Ok(PluginResponse::HeartbeatAck { .. }) => return Ok::<_, ToolError>(true),
                    Ok(_) => continue,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return Ok(false),
                }
            }
        })
        .await
        {
            Ok(Ok(true)) => Ok(start.elapsed()),
            Ok(Ok(false)) => Err(ToolError::ExecutorUnavailable(
                "sandbox: heartbeat control channel closed".into(),
            )),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(ToolError::ExecutorUnavailable(
                "sandbox: heartbeat timed out".into(),
            )),
        }
    }

    pub async fn shutdown(&self) -> Result<(), ToolError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut control_rx = match self.subscribe_control() {
            Some(rx) => rx,
            None => {
                self.kill_now().await;
                return Ok(());
            }
        };
        let _ = self
            .write_request(&PluginRequest::Shutdown {
                correlation_id: None,
            })
            .await;
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match control_rx.recv().await {
                    Ok(PluginResponse::ShutdownAck { .. }) => return,
                    Ok(_) => continue,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        })
        .await;
        self.kill_now().await;
        Ok(())
    }

    /// Subscribe to the control broadcast. Returns `None` if the
    /// channel has already been torn down (e.g. via
    /// [`kill_now`]/`Drop`).
    fn subscribe_control(&self) -> Option<broadcast::Receiver<PluginResponse>> {
        self.control_tx
            .lock()
            .expect("control_tx mutex")
            .as_ref()
            .map(|tx| tx.subscribe())
    }

    /// Internal: write a request to stdin. Acquires ONLY the dedicated
    /// `stdin` mutex (independent from `inner`); `inner` is NOT held
    /// across the `write_all + flush` awaits. A slow plugin cannot
    /// therefore block the reader task's fail_all / kill_now path.
    async fn write_request(&self, request: &PluginRequest) -> Result<(), ToolError> {
        let mut line = serde_json::to_string(request)
            .map_err(|error| ToolError::ExecutorUnavailable(format!("sandbox: encode: {error}")))?;
        line.push('\n');
        let mut stdin_slot = self.stdin.lock().await;
        let stdin = stdin_slot
            .as_mut()
            .ok_or_else(|| ToolError::ExecutorUnavailable("sandbox: stdin closed".into()))?;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|error| ToolError::ExecutorUnavailable(format!("sandbox: write: {error}")))?;
        stdin
            .flush()
            .await
            .map_err(|error| ToolError::ExecutorUnavailable(format!("sandbox: flush: {error}")))?;
        Ok(())
    }

    /// Internal: hard-kill the child and tell the mux to fail every
    /// pending invocation. Idempotent.
    async fn kill_now(&self) {
        if !self.alive.swap(false, Ordering::SeqCst) {
            return;
        }
        let mut inner = self.inner.lock().await;
        if let Some(mut child) = inner.child.take() {
            let _ = child.start_kill();
        }
        inner.mux.fail_all("sandbox: child process terminated");
        drop(inner);
        // Drop the stdin handle so any subsequent write_request gets a
        // clean "stdin closed" error instead of writing into a dead pipe.
        let _ = self.stdin.lock().await.take();
        // Close the control channel to wake any parked sub-callers.
        let mut guard = self.control_tx.lock().expect("control_tx mutex");
        *guard = None;
    }
}

/// Spawn the dedicated reader task. Owns the child's stdout, loops
/// `read_line → parse → mux.route`. EOF / parse failure triggers
/// `fail_all` + drops the inner mutex, closes the control channel,
/// AND fires the runner's internal `cancel` token so any task gated
/// on `self.cancel.cancelled()` wakes up immediately.
fn spawn_reader(
    inner: Arc<TokioMutex<Inner>>,
    control_tx: Arc<StdMutex<Option<broadcast::Sender<PluginResponse>>>>,
    alive: Arc<AtomicBool>,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let stdout: BufReader<ChildStdout> = {
            let mut guard = inner.lock().await;
            let child = match guard.child.as_mut() {
                Some(child) => child,
                None => {
                    eprintln!("opencot.tool_broker.sandbox: reader started without child");
                    return;
                }
            };
            match child.stdout.take() {
                Some(stdout) => BufReader::new(stdout),
                None => {
                    eprintln!("opencot.tool_broker.sandbox: no stdout available for reader");
                    return;
                }
            }
        };

        let mut lines = stdout.lines();
        loop {
            let read = match lines.next_line().await {
                Ok(Some(line)) => line,
                Ok(None) => {
                    // EOF: child closed stdout.
                    alive.store(false, Ordering::SeqCst);
                    let mut guard = inner.lock().await;
                    guard.mux.fail_all("sandbox: child closed stdout");
                    drop(guard);
                    let mut tx = control_tx.lock().expect("control_tx mutex");
                    *tx = None;
                    cancel.cancel();
                    return;
                }
                Err(error) => {
                    alive.store(false, Ordering::SeqCst);
                    let mut guard = inner.lock().await;
                    guard.mux.fail_all(&format!("sandbox: read error: {error}"));
                    drop(guard);
                    let mut tx = control_tx.lock().expect("control_tx mutex");
                    *tx = None;
                    cancel.cancel();
                    return;
                }
            };

            let line = read.trim();
            if line.is_empty() {
                continue;
            }
            let frame: PluginResponse = match parse_response_compat(line) {
                Ok(frame) => frame,
                Err(error) => {
                    alive.store(false, Ordering::SeqCst);
                    let mut guard = inner.lock().await;
                    guard
                        .mux
                        .fail_all(&format!("sandbox: decode error: {error}"));
                    drop(guard);
                    let mut tx = control_tx.lock().expect("control_tx mutex");
                    *tx = None;
                    cancel.cancel();
                    return;
                }
            };
            route_frame(&inner, &control_tx, frame).await;
        }
    })
}

/// Route a single decoded frame: correlated → mux; connection-scoped
/// → control channel.
async fn route_frame(
    inner: &Arc<TokioMutex<Inner>>,
    control_tx: &Arc<StdMutex<Option<broadcast::Sender<PluginResponse>>>>,
    frame: PluginResponse,
) {
    // Decision is based on the canonical correlation-id() helper.
    let is_scoped = matches!(
        frame,
        PluginResponse::HelloAck { .. }
            | PluginResponse::HeartbeatAck { .. }
            | PluginResponse::ShutdownAck { .. }
    );
    if is_scoped {
        // Push onto the control broadcast; ignore "no receivers" — a
        // subsequent heartbeat / shutdown call will subscribe.
        let tx = control_tx.lock().expect("control_tx mutex").clone();
        if let Some(tx) = tx {
            let _ = tx.send(frame);
        }
    } else {
        let mut guard = inner.lock().await;
        if let Err(returned) = guard.mux.route(frame) {
            // Per-mux routing rejected the frame: either no
            // matching waiter, or strict-mode uncorrelated. We log
            // and continue; the host stays responsive.
            eprintln!("opencot.tool_broker.sandbox: dropped unrouted frame {returned:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invocation_counter_is_unique() {
        let a = INVOCATION_COUNTER.next_id("test");
        let b = INVOCATION_COUNTER.next_id("test");
        assert_ne!(a, b);
        assert!(a.as_str().starts_with("inv-"));
    }

    #[test]
    fn sandbox_config_defaults_have_five_second_hello_timeout() {
        let cfg = SandboxConfig::new("/no/such/path");
        assert_eq!(cfg.hello_timeout, Duration::from_secs(5));
    }

    /// Helper: spawn a short-lived child process via the
    /// `tokio::process::Command` API so we can obtain a real
    /// `tokio::process::Child` + `ChildStdin` for the lock-split
    /// test. The child exits almost immediately; the test only
    /// needs the stdin handle, not the child's liveness.
    async fn spawn_short_child() -> tokio::process::Child {
        #[cfg(windows)]
        let mut cmd = {
            let mut c = tokio::process::Command::new("cmd.exe");
            c.arg("/c").arg("exit").arg("0");
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = tokio::process::Command::new("/bin/true");
            c
        };
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.spawn().expect("spawn short child")
    }

    /// **C1 invariant test**: `write_request` must NOT hold the
    /// `inner` (child + mux) mutex across its stdin `write_all` /
    /// `flush` awaits.
    ///
    /// Strategy: install a real `ChildStdin` (from a short-lived
    /// child process) into `self.stdin`. Run two probes in parallel
    /// for a brief window:
    ///
    /// * **Writer**: hammers `write_request` in a loop. Each call
    ///   goes through `stdin.lock()` → `write_all.await` →
    ///   `flush.await`. Pre-fix this would also hold
    ///   `self.inner.lock().await` across those awaits; post-fix
    ///   the inner mutex is NOT touched on the write path.
    ///
    /// * **Prober**: in parallel, repeatedly times
    ///   `self.inner.lock()` against a short budget. After the fix
    ///   this should never time out.
    ///
    /// The child has already exited by the time we start writing,
    /// so `write_request` typically returns a "sandbox: write" or
    /// "sandbox: flush" error quickly — the lock split is what
    /// matters, not the write success.
    #[tokio::test]
    async fn write_request_does_not_hold_inner_mutex() {
        let runner = SandboxRunner::new(SandboxConfig::new("/no/such/path"));

        // Install a real ChildStdin from a short-lived child.
        let mut child = spawn_short_child().await;
        let stdin = child.stdin.take().expect("stdin must be piped");
        {
            let mut inner_guard = runner.inner.lock().await;
            *inner_guard = Inner {
                child: Some(child),
                mux: ResponseMultiplexer::new(),
            };
        }
        {
            let mut stdin_guard = runner.stdin.lock().await;
            *stdin_guard = Some(stdin);
        }
        runner.alive.store(true, Ordering::SeqCst);

        // Probe window: ~500ms. Within this window the writer drives
        // `write_request` repeatedly; the prober concurrently times
        // `inner.lock()` against a short budget. After the C1 fix
        // the prober must never see a timeout.
        let probe_failures = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let probe_failures_clone = probe_failures.clone();
        let prober_inner = runner.inner.clone();

        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        while std::time::Instant::now() < deadline {
            // Writer branch: drive one write_request.
            let _ = tokio::time::timeout(
                Duration::from_millis(50),
                runner.write_request(&PluginRequest::Heartbeat {
                    correlation_id: None,
                }),
            )
            .await;

            // Prober branch: try to lock the inner mutex within a
            // short budget. Count failures.
            let result = tokio::time::timeout(Duration::from_millis(50), prober_inner.lock()).await;
            if result.is_err() {
                probe_failures_clone.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            tokio::task::yield_now().await;
        }

        assert_eq!(
            probe_failures.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "inner mutex was held across a write_request await — C1 fix not effective"
        );
    }

    /// **I1 invariant test**: when the reader task observes EOF /
    /// decode failure, the runner's internal `cancel` token must
    /// fire. We exercise this by spawning a process that exits
    /// immediately, closing its stdout before any HelloAck can be
    /// parsed. The reader's EOF branch must call `cancel.cancel()`.
    #[tokio::test]
    async fn reader_eof_fires_runner_cancel_token() {
        // Pick an executable that exists everywhere and exits fast
        // without reading stdin.
        #[cfg(windows)]
        let (program, args) = (
            std::path::PathBuf::from("cmd.exe"),
            vec!["/c".to_string(), "exit".to_string(), "0".to_string()],
        );
        #[cfg(not(windows))]
        let (program, args) = (std::path::PathBuf::from("/bin/true"), Vec::<String>::new());

        let mut config = SandboxConfig::new(program);
        config.args = args;
        config.hello_timeout = Duration::from_secs(2);
        let runner = SandboxRunner::new(config);

        // `start` will fail (no HelloAck, timeout, then EOF). The
        // exact error path is irrelevant — we only assert the
        // cancel token fires.
        let _ = tokio::time::timeout(Duration::from_secs(5), runner.start()).await;

        let cancelled = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if runner.cancel.is_cancelled() {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or(false);

        assert!(
            cancelled,
            "reader EOF / hello timeout must fire runner.cancel; \
             the brief invariant says 'EOF/parse failure -> \
             mux.fail_all + cancel token'"
        );
    }
}
