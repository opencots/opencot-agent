// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! End-to-end intent-platform tests for the sandboxed plugin runner.
//!
//! These tests spawn the `opencot-plugin-intent-test` example binary
//! (built by `cargo build --example opencot-plugin-intent-test -p
//! opencot-tool-broker`) and exercise the canonical v2 intent surface.
//!
//! Coverage:
//!
//! * `invoke_intent_round_trip` — single in-flight intent returns a
//!   populated `IntentResult`, progress frame observed.
//! * `cancel_intent_acked` — cancel propagation; runs `test.slow`
//!   and asserts the runner returns within the cancel deadline
//!   either via `Cancelled` or because the child was killed.
//! * `concurrent_invocations_correlate` — two parallel
//!   `invoke_intent` calls receive only their own results.
//! * `unrelated_tool_frame_does_not_satisfy_intent` — plugin returns
//!   an `IntentResult` whose `intent_id` does NOT match the
//!   invocation; the runner must reject the frame as a protocol
//!   error.
//! * `crash_fails_pending` — kill the child after invoking; runner
//!   returns `ExecutorUnavailable` for the pending waiter.

#[cfg(test)]
mod intent_tests {
    use crate::error::ToolError;
    use crate::plugins::sandbox::SandboxRunner;
    use crate::plugins::sandbox::CANCEL_DEADLINE;
    use opencot_protocol::intents::IntentInvocation;
    use opencot_protocol::intents::{IntentProgressWrapper, IntentResult};
    use opencot_protocol::{
        requests::{ChatMessage, ChatRole},
        ConversationId, IntentId, RunId,
    };
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    const INTENT_TEST_BINARY: &str = "opencot-plugin-intent-test";

    fn intent_test_binary() -> Option<std::path::PathBuf> {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let target = manifest.parent()?.join("target");
        for profile in &["debug", "release"] {
            let candidate = target
                .join(profile)
                .join("examples")
                .join(if cfg!(windows) {
                    format!("{INTENT_TEST_BINARY}.exe")
                } else {
                    INTENT_TEST_BINARY.to_string()
                });
            if candidate.exists() {
                return Some(candidate);
            }
        }
        None
    }

    async fn spawn_intent_test() -> Option<Arc<SandboxRunner>> {
        let binary = intent_test_binary()?;
        eprintln!(
            "sandbox test: using binary {} for {INTENT_TEST_BINARY}",
            binary.display()
        );
        let mut config = crate::plugins::sandbox::SandboxConfig::new(&binary);
        config.args = vec!["--sandbox".into()];
        config.hello_timeout = Duration::from_secs(5);
        let runner = SandboxRunner::new(config);
        runner.start().await.ok()?;
        Some(Arc::new(runner))
    }

    fn make_invocation(intent_id: &str, args: serde_json::Value) -> IntentInvocation {
        IntentInvocation {
            invocation_id: format!("e2e-{intent_id}").into(),
            intent_id: IntentId::from(intent_id.to_string()),
            run_id: RunId::from(format!("run-{}", std::process::id())),
            conversation_id: ConversationId::from("conv-test"),
            user_message: ChatMessage {
                message_id: None,
                role: ChatRole::User,
                content: "go".into(),
                tool_call: None,
                reasoning: None,
            },
            arguments: args,
            contribution: None,
        }
    }

    /// `invoke_intent_round_trip` — single in-flight intent.
    /// Asserts the runner forwards a `Progress` frame, returns a populated
    /// `IntentResult`, and the result's `intent_id` matches the request.
    #[tokio::test]
    async fn invoke_intent_round_trip() {
        let Some(runner) = spawn_intent_test().await else {
            eprintln!(
                "sandbox test: skipping invoke_intent_round_trip — \
             opencot-plugin-intent-test binary not found. Build with \
             `cargo build --example opencot-plugin-intent-test -p opencot-tool-broker`."
            );
            return;
        };

        let (tx, mut rx) = mpsc::unbounded_channel::<IntentProgressWrapper>();
        let invocation = make_invocation("test.jest", serde_json::json!({"hello": "world"}));
        let cancel = CancellationToken::new();
        let result = runner
            .invoke_intent_with_progress(invocation.clone(), cancel, Some(tx))
            .await
            .expect("intent round-trip must succeed");

        assert_eq!(result.intent_id.as_str(), "test.jest");
        assert_eq!(
            result.run_id.as_str(),
            invocation.run_id.as_str(),
            "result run_id must match invocation"
        );

        let echo = result
            .output
            .get("echo")
            .expect("echo plugin returns the arguments under `echo`");
        assert_eq!(
            echo.get("hello").and_then(|value| value.as_str()),
            Some("world")
        );

        // We should have observed at least one Progress frame.
        let progress_seen = tokio::time::timeout(Duration::from_millis(200), async {
            while let Some(p) = rx.recv().await {
                if p.stage == "running" {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        assert!(
            progress_seen,
            "expected a Progress {{ stage: 'running' }} frame from the plugin"
        );
    }

    /// `cancel_intent_acked` — cancel propagation. The plugin's
    /// `test.slow` intent sleeps for `arguments.sleepMs` ms; we cancel
    /// after a short delay and assert the runner returns within
    /// `CANCEL_DEADLINE + slack` either with a `Cancelled` error or with
    /// `ExecutorUnavailable` (the latter indicates the plugin was killed
    /// for not responding).
    #[tokio::test]
    async fn cancel_intent_acked() {
        let Some(runner) = spawn_intent_test().await else {
            eprintln!(
                "sandbox test: skipping cancel_intent_acked — \
             opencot-plugin-intent-test binary not found. Build with \
             `cargo build --example opencot-plugin-intent-test -p opencot-tool-broker`."
            );
            return;
        };

        let invocation = make_invocation("test.slow", serde_json::json!({ "sleepMs": 1500_u64 }));
        let cancel = CancellationToken::new();
        let cancel_after = Duration::from_millis(150);
        let invocation_for_task = invocation.clone();
        let cancel_for_task = cancel.clone();
        let runner_for_task = Arc::clone(&runner);

        let outcome = tokio::time::timeout(CANCEL_DEADLINE + Duration::from_secs(2), async move {
            let caller = tokio::spawn(async move {
                runner_for_task
                    .invoke_intent(invocation_for_task, cancel_for_task)
                    .await
            });
            tokio::time::sleep(cancel_after).await;
            cancel.cancel();
            caller.await.unwrap()
        })
        .await
        .expect("cancel_intent_acked must finish within the timeout");

        // The runner either returns a Cancelled or ExecutorUnavailable
        // error (plugin killed for not responding). Both are valid
        // terminal outcomes for the cancel deadline contract.
        match outcome {
            Err(ToolError::Cancelled(_)) => {}
            Err(ToolError::ExecutorUnavailable(message)) => {
                assert!(
                    message.contains("cancel") || message.contains("terminated"),
                    "unexpected ExecutorUnavailable message: {message}"
                );
            }
            Err(ToolError::PluginGenerationUnknown { .. }) => {
                // Acceptable: the kill propagated as a process-death
                // error.
            }
            Ok(_result) => {
                panic!("expected the slow intent to be cancelled, but it returned a result")
            }
            Err(other) => panic!("unexpected error variant for cancel: {other:?}"),
        }
    }

    /// `concurrent_invocations_correlate` — fire two invocations in
    /// parallel with distinct `arguments`; each waiter must receive the
    /// echo associated with *its own* invocation only.
    #[tokio::test]
    async fn concurrent_invocations_correlate() {
        let Some(runner) = spawn_intent_test().await else {
            eprintln!(
                "sandbox test: skipping concurrent_invocations_correlate — \
             opencot-plugin-intent-test binary not found. Build with \
             `cargo build --example opencot-plugin-intent-test -p opencot-tool-broker`."
            );
            return;
        };

        let args_a = serde_json::json!({ "tag": "alpha" });
        let args_b = serde_json::json!({ "tag": "beta" });
        let invocation_a = make_invocation("test.jest", args_a.clone());
        let invocation_b = make_invocation("test.jest", args_b.clone());

        let runner_a = Arc::clone(&runner);
        let runner_b = Arc::clone(&runner);
        let cancel = CancellationToken::new();

        let (result_a, result_b) = tokio::join!(
            runner_a.invoke_intent(invocation_a, cancel.clone()),
            runner_b.invoke_intent(invocation_b, cancel.clone()),
        );

        let result_a = result_a.expect("alpha invocation succeeds");
        let result_b = result_b.expect("beta invocation succeeds");
        assert_eq!(
            result_a
                .output
                .get("echo")
                .and_then(|value| value.get("tag"))
                .and_then(|value| value.as_str()),
            Some("alpha"),
            "alpha waiter received beta's echo"
        );
        assert_eq!(
            result_b
                .output
                .get("echo")
                .and_then(|value| value.get("tag"))
                .and_then(|value| value.as_str()),
            Some("beta"),
            "beta waiter received alpha's echo"
        );
    }

    /// `unrelated_tool_frame_does_not_satisfy_intent` — the `test.bogus`
    /// intent deliberately returns an `IntentResult` whose `intent_id`
    /// is `tool.echo` (not `test.bogus`). The runner must reject the
    /// frame as a protocol mismatch and return `ExecutorUnavailable`,
    /// NOT silently satisfy the invocation with the wrong intent_id.
    #[tokio::test]
    async fn unrelated_tool_frame_does_not_satisfy_intent() {
        let Some(runner) = spawn_intent_test().await else {
            eprintln!(
                "sandbox test: skipping unrelated_tool_frame_does_not_satisfy_intent — \
             opencot-plugin-intent-test binary not found. Build with \
             `cargo build --example opencot-plugin-intent-test -p opencot-tool-broker`."
            );
            return;
        };

        let invocation = make_invocation("test.bogus", serde_json::json!({}));
        let cancel = CancellationToken::new();
        let outcome = runner.invoke_intent(invocation, cancel).await;
        match outcome {
            Err(ToolError::ExecutorUnavailable(message)) => {
                assert!(
                    message.contains("intent_id mismatch"),
                    "expected `intent_id mismatch` in error, got: {message}"
                );
            }
            Ok(result) => panic!(
                "test.bogus plugin returned a result instead of being rejected: \
             {:?}",
                result
            ),
            Err(other) => panic!("unexpected error variant for bogus intent: {other:?}"),
        }
    }

    /// `crash_fails_pending` — kick a `test.slow` invocation that sleeps
    /// for a long time, then kill the child. The pending waiter must
    /// observe `ExecutorUnavailable` promptly (well before its original
    /// 1.5 s sleep completes).
    #[tokio::test]
    async fn crash_fails_pending() {
        let Some(runner) = spawn_intent_test().await else {
            eprintln!(
                "sandbox test: skipping crash_fails_pending — \
             opencot-plugin-intent-test binary not found. Build with \
             `cargo build --example opencot-plugin-intent-test -p opencot-tool-broker`."
            );
            return;
        };

        let invocation = make_invocation("test.slow", serde_json::json!({ "sleepMs": 5_000_u64 }));
        let cancel = CancellationToken::new();
        let runner_for_task = Arc::clone(&runner);

        let outcome = tokio::time::timeout(Duration::from_secs(3), async move {
            let caller =
                tokio::spawn(
                    async move { runner_for_task.invoke_intent(invocation, cancel).await },
                );
            // Give the plugin ~250 ms to start the sleep.
            tokio::time::sleep(Duration::from_millis(250)).await;
            // Force the runner to exit; this fires the Drop path
            // on the *Arc* we hold here (no other Arc copies exist
            // after this scope), which calls start_kill and
            // fail_all, dropping the pending waiter's receiver.
            let _ = runner.shutdown().await;
            drop(runner);
            caller.await.unwrap()
        })
        .await
        .expect("crash_fails_pending must finish within the timeout");

        // After shutdown + drop, the pending waiter observes either
        // ExecutorUnavailable (fail_all on Drop) or Cancelled. Both
        // are valid terminal outcomes for the kill path.
        match outcome {
            Err(ToolError::ExecutorUnavailable(_)) => {}
            Err(ToolError::Cancelled(_)) => {}
            Err(other) => panic!("unexpected error after crash: {other:?}"),
            Ok(_result) => panic!("pending invocation returned a result after crash"),
        }
    }

    // Quiet "unused imports" while leaving helpers available for future
    // tests / debugging.
    #[allow(dead_code)]
    fn _unused_reference(_r: &IntentResult) {}
} // mod intent_tests
