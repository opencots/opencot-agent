// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Measure only the effective request. Keep numeric observations in the local
//! instance, never prompts, tool names, paths, account IDs or run IDs.
use crate::{
    agent::types::{LlmRequest, LlmUsage, ToolDefinition},
    context::{compaction::token_cost, messages::AgentMessage},
    ports::{BudgetGroup, BudgetSample, RunStore},
};
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    Observe,
    Auto,
    On,
}

impl Mode {
    pub(super) fn current() -> Self {
        Self::parse(&std::env::var("OPENCOT_CONTEXT_CALIBRATION").unwrap_or_default())
    }

    fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "false" | "0" => Self::Off,
            "on" | "true" | "1" => Self::On,
            "" | "auto" => Self::Auto,
            _ => Self::Observe,
        }
    }
}

const MIN_SAMPLES: usize = 8;
const MAX_INPUT: u64 = 100_000_000;
const VALIDATION: usize = 4;

fn ratio(s: &BudgetSample) -> f64 {
    s.actual as f64 / s.raw as f64
}

fn valid(s: &BudgetSample) -> bool {
    (1..=MAX_INPUT).contains(&s.actual)
        && (1..=MAX_INPUT).contains(&s.raw)
        && (0.20..=4.0).contains(&ratio(s))
}

fn relative(n: u64, actual: u64) -> f64 {
    n.abs_diff(actual) as f64 / actual as f64
}

fn p95(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut sorted = values.collect::<Vec<_>>();
    sorted.sort_by(f64::total_cmp);
    sorted
        .get((sorted.len() * 95).div_ceil(100).saturating_sub(1))
        .copied()
}

// Start producing shadow forecasts before activation. Validate using the last
// four predictions as originally made, never a fit to the answers being scored.
fn calibration(window: Option<&[BudgetSample]>) -> (f64, &'static str) {
    let Some(samples) = window else {
        return (1.18, "unavailable");
    };
    if samples.len() < MIN_SAMPLES - VALIDATION {
        return (1.18, "warming");
    }
    let upper = p95(samples.iter().map(ratio)).unwrap_or(1.0);
    let factor = upper.clamp(0.50, 3.0) * 1.05;
    if samples.len() < MIN_SAMPLES {
        return (factor, "warming");
    }
    let recent = &samples[samples.len() - VALIDATION..];
    let error = p95(recent.iter().map(|s| relative(s.calibrated, s.actual))).unwrap_or(1.0);
    let baseline = p95(recent.iter().map(|s| relative(s.baseline, s.actual))).unwrap_or(0.0);
    if error > 0.20 || recent.iter().any(|s| s.calibrated < s.actual) {
        (factor, "unstable")
    } else if error >= baseline {
        (factor, "no_gain")
    } else {
        (factor, "ready")
    }
}

fn actual_input(usage: LlmUsage, additive: bool) -> Result<u64, &'static str> {
    let cached = usage
        .cache_read
        .checked_add(usage.cache_write)
        .ok_or("invalid_usage")?;
    let value = if additive {
        usage.input.checked_add(cached).ok_or("invalid_usage")?
    } else {
        usage.input
    };
    if value == 0 {
        Err("missing_usage")
    } else if value > MAX_INPUT || cached > value {
        Err("invalid_usage")
    } else {
        Ok(value)
    }
}

fn text_tokens(s: &str) -> usize {
    // CJK text, punctuation-heavy JSON and plain text have different densities.
    let ascii = s.as_bytes().iter().filter(|v| v.is_ascii()).count();
    (ascii.div_ceil(4) + (s.chars().count() - ascii)).max(s.len().div_ceil(4))
}

pub(super) struct Estimate<'a> {
    store: &'a dyn RunStore,
    window: Option<Vec<BudgetSample>>,
    status: &'static str,
    active: bool,
    mode: Mode,
    group: Option<BudgetGroup>,
    kind: &'static str,
    system: usize,
    tools: usize,
    history: usize,
    attachments: usize,
    memory: u64,
    knowledge: u64,
    reserve: usize,
    limit: usize,
    baseline: usize,
    raw: usize,
    calibrated: usize,
}

impl<'a> Estimate<'a> {
    pub(super) fn measure(
        store: &'a dyn RunStore,
        mode: Mode,
        group: Option<BudgetGroup>,
        request: &LlmRequest,
        messages: &[AgentMessage],
        tools: &[ToolDefinition],
        limit: usize,
    ) -> Self {
        let system_text = request
            .settings
            .system_prompt
            .as_deref()
            .unwrap_or_default();
        let system = text_tokens(system_text);
        let schema = if tools.is_empty() {
            String::new()
        } else {
            serde_json::to_string(tools).unwrap_or_default()
        };
        let tool_tokens = text_tokens(&schema);
        let mut kind = if tools.is_empty() { "text" } else { "tools" };
        let mut history = 0;
        let mut attachments = 0_usize;
        for message in messages {
            history += 4;
            match message {
                AgentMessage::User {
                    content,
                    attachments: files,
                } => {
                    history += text_tokens(content);
                    for file in files {
                        if file.mime_type.to_ascii_lowercase().starts_with("image/") {
                            // Pixel dimensions are provider-specific. Avoid treating encoded
                            // binary as prompt text, reserve one high-detail image allowance.
                            kind = "image";
                            attachments = attachments.saturating_add(2048);
                        } else {
                            if kind != "image" {
                                kind = "attachment";
                            }
                            let bytes = file
                                .size_bytes
                                .max(file.data.as_ref().map_or(0, |s| s.len() as u64 * 3 / 4));
                            attachments =
                                attachments.saturating_add((bytes as usize).div_ceil(3).max(256));
                        }
                    }
                }
                AgentMessage::System { content } => history += text_tokens(content),
                AgentMessage::Assistant {
                    content,
                    thinking,
                    tool_calls,
                } if tool_calls.is_empty() => {
                    history += text_tokens(content) + text_tokens(thinking);
                }
                _ => history += text_tokens(&serde_json::to_string(message).unwrap_or_default()),
            }
        }
        let raw = (system + tool_tokens + history)
            .saturating_add(attachments)
            .max(1);
        let baseline = (system_text.len() + schema.len()).div_ceil(4) + token_cost(messages);
        let reserve = request
            .settings
            .max_output_tokens
            .map(|n| n as usize)
            .unwrap_or((limit / 10).min(4096));
        let window = group
            .filter(|_| mode != Mode::Off)
            .and_then(|g| store.budget_window(g, kind, None))
            .filter(|samples| samples.iter().all(valid));
        let (factor, status) = calibration(window.as_deref());
        let active = matches!(mode, Mode::On | Mode::Auto) && status == "ready";
        let bytes = |part: &str| {
            request
                .settings
                .context_segments
                .iter()
                .filter(|s| s.kind == part)
                .fold(0_u64, |n, s| n.saturating_add(s.bytes))
        };
        Self {
            store,
            window,
            status,
            active,
            mode,
            group,
            kind,
            system,
            tools: tool_tokens,
            history,
            attachments,
            memory: bytes("memory"),
            knowledge: bytes("knowledge"),
            limit,
            baseline,
            reserve,
            raw,
            calibrated: (raw as f64 * factor).ceil() as usize,
        }
    }

    /// Keep the original no-loss guards. Add safety room before folding, then
    /// check the actual folded request independently before the provider call.
    pub(super) fn extra_headroom(&self) -> usize {
        if !self.active || self.limit == 0 {
            return 0;
        }
        let projected_input = self.limit.saturating_sub(self.reserve);
        let margin = if self.calibrated > self.baseline && self.calibrated > 0 {
            (projected_input as f64 * (1.0 - self.baseline as f64 / self.calibrated as f64)).ceil()
                as usize
        } else {
            0
        };
        self.reserve.saturating_add(margin)
    }

    pub(super) fn too_large(&self) -> bool {
        self.active && self.limit > 0 && self.calibrated.saturating_add(self.reserve) > self.limit
    }

    pub(super) fn finish(self, usage: LlmUsage) -> Value {
        if self.mode == Mode::Off {
            return Value::Null;
        }
        let actual = actual_input(usage, self.group.is_some_and(|g| g.cache_is_additive));
        let mut window = self.window;
        let accepted = actual.and_then(|actual| {
            let group = self.group.ok_or("no_group")?;
            let sample = BudgetSample {
                raw: self.raw as u64,
                baseline: self.baseline as u64,
                calibrated: self.calibrated as u64,
                actual,
                over_limit: (self.limit > 0)
                    .then_some(actual.saturating_add(self.reserve as u64) > self.limit as u64),
            };
            if !valid(&sample) {
                return Err("outlier");
            }
            window = Some(
                self.store
                    .budget_window(group, self.kind, Some(sample))
                    .filter(|samples| !samples.is_empty() && samples.iter().all(valid))
                    .ok_or("storage_unavailable")?,
            );
            Ok(())
        });
        let samples = window.as_deref().unwrap_or_default();
        let limits = samples
            .iter()
            .filter_map(|s| s.over_limit)
            .collect::<Vec<_>>();
        let policy = match self.mode {
            Mode::Auto => "auto",
            Mode::On => "on",
            _ => "observe",
        };
        json!({
            "policy":policy,
            "mode":if self.active {"on"} else {"observe"},
            "calibrationStatus":self.status, "calibrationReady":self.status=="ready",
            "minSamples":MIN_SAMPLES, "sampleAccepted":accepted.is_ok(),
            "persisted":accepted.is_ok(), "rejectionReason":accepted.err(),
            "inputType":self.kind, "limit":self.limit, "baselineInput":self.baseline,
            "estimatedInput":if self.active {self.calibrated} else {self.baseline},
            "calibratedInput":self.calibrated,"actualInput":actual.ok(),
            "cacheRead":usage.cache_read,"cacheWrite":usage.cache_write,"outputReserve":self.reserve,
            "systemTokens":self.system,"toolTokens":self.tools,"historyTokens":self.history,
            "attachmentTokens":self.attachments,"memoryBytes":self.memory,"knowledgeBytes":self.knowledge,
            "samples":samples.len(),
            "p95Error":p95(samples.iter().map(|s| relative(s.baseline, s.actual))),
            "calibratedP95Error":p95(samples.iter().map(|s| relative(s.calibrated, s.actual))),
            "overLimitRate":(!limits.is_empty()).then(|| limits.iter().filter(|&&v| v).count() as f64 / limits.len() as f64),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencot_protocol::{Attachment, LaneId, RunId, SessionId};

    type Windows = std::collections::HashMap<([u8; 32], &'static str), Vec<BudgetSample>>;
    #[derive(Default)]
    struct Store(std::sync::Mutex<Windows>);

    #[async_trait::async_trait]
    impl RunStore for Store {
        fn budget_window(
            &self,
            group: BudgetGroup,
            kind: &'static str,
            append: Option<BudgetSample>,
        ) -> Option<Vec<BudgetSample>> {
            let mut windows = self.0.lock().unwrap();
            let samples = windows.entry((group.provider_model, kind)).or_default();
            if let Some(sample) = append {
                samples.push(sample);
                if samples.len() > crate::ports::BUDGET_WINDOW {
                    samples.remove(0);
                }
            }
            Some(samples.clone())
        }
        async fn load(
            &self,
            _: &RunId,
        ) -> crate::error::AgentResult<crate::agent::types::RunSnapshot> {
            unreachable!()
        }
        async fn save_checkpoint(
            &self,
            _: crate::runtime::checkpoint::RunCheckpoint,
        ) -> crate::error::AgentResult<()> {
            unreachable!()
        }
        async fn transition(
            &self,
            _: &RunId,
            _: crate::agent::state::RunStatus,
        ) -> crate::error::AgentResult<()> {
            unreachable!()
        }
    }

    fn fixture(content: &str) -> LlmRequest {
        let mut request = LlmRequest {
            session_id: SessionId::new("not-in-statistics"),
            lane_id: LaneId::new("lane"),
            run_id: RunId::new("private"),
            messages: vec![AgentMessage::user(content)],
            tools: vec![],
            model: None,
            settings: Default::default(),
        };
        request.settings.system_prompt = Some("Private memory and knowledge".to_owned());
        request.settings.context_segments = vec![
            crate::agent::types::ContextSegment {
                kind: "memory".into(),
                bytes: 14,
            },
            crate::agent::types::ContextSegment {
                kind: "knowledge".into(),
                bytes: 14,
            },
        ];
        request.settings.max_output_tokens = Some(64);
        request
    }

    fn measure<'a>(
        store: &'a Store,
        id: u8,
        r: &LlmRequest,
        mode: Mode,
        limit: usize,
    ) -> Estimate<'a> {
        Estimate::measure(
            store,
            mode,
            Some(BudgetGroup {
                provider_model: [id; 32],
                cache_is_additive: false,
            }),
            r,
            &r.messages,
            &r.tools,
            limit,
        )
    }

    #[test]
    fn disabled_observe_cache_semantics_and_absent_usage() {
        let store = Store::default();
        assert!(matches!(Mode::parse(" OFF "), Mode::Off));
        assert!(matches!(Mode::parse(""), Mode::Auto));
        assert!(matches!(Mode::parse("on"), Mode::On));
        let req = fixture(&"never retain me".repeat(20));
        let usage = LlmUsage {
            input: 105,
            cache_read: 80,
            cache_write: 10,
            ..Default::default()
        };
        let disabled = measure(&store, 50, &req, Mode::Off, 5);
        assert_eq!(disabled.extra_headroom(), 0);
        assert!(!disabled.too_large());
        assert!(disabled.finish(usage).is_null());
        let observe = measure(&store, 50, &req, Mode::Observe, 5);
        assert_eq!(observe.extra_headroom(), 0);
        assert!(!observe.too_large());
        let observed = observe.finish(usage);
        assert_eq!(observed["actualInput"], 105);
        assert_eq!(observed["estimatedInput"], observed["baselineInput"]);
        assert_eq!(observed["memoryBytes"], 14);
        assert_eq!(observed["knowledgeBytes"], 14);
        assert_eq!(observed["samples"], 1);
        assert!(!observed.to_string().contains("never retain me"));
        let unknown = measure(&store, 50, &req, Mode::Observe, 5).finish(LlmUsage::default());
        assert_eq!(unknown["samples"], 1);
        assert!(unknown["actualInput"].is_null());
        let mut additive = measure(&store, 51, &req, Mode::On, 10);
        additive.group.as_mut().unwrap().cache_is_additive = true;
        assert_eq!(additive.extra_headroom(), 0);
        assert!(!additive.too_large());
        assert_eq!(additive.finish(usage)["actualInput"], 195);
        let mut tools = req;
        tools.tools.push(ToolDefinition {
            name: "secret_tool".into(),
            description: "secret".into(),
            input_schema: json!({}),
        });
        let report = measure(&store, 50, &tools, Mode::On, 1024).finish(usage);
        assert_eq!(report["inputType"], "tools");
        assert_eq!(report["samples"], 1);
        assert!(!report.to_string().contains("secret"));
    }

    #[test]
    fn budget_prequential_activation_and_reset() {
        let store = Store::default();
        let req = fixture(&"1234567890".repeat(40));
        let usage = LlmUsage {
            input: 176,
            cache_read: 154,
            ..Default::default()
        };
        for i in 0..MIN_SAMPLES {
            let cold = measure(&store, 55, &req, Mode::Auto, 200);
            assert!(!cold.too_large());
            let data = cold.finish(usage);
            assert_eq!(data["mode"], "observe");
            assert_eq!(data["samples"], i + 1);
            assert_eq!(data["sampleAccepted"], true);
        }
        let warmed = measure(&store, 55, &req, Mode::Auto, 200);
        assert!(warmed.too_large());
        assert!(warmed.extra_headroom() > 64);
        let observed = measure(&store, 55, &req, Mode::Observe, 200);
        assert_eq!(observed.extra_headroom(), 0);
        assert!(!observed.too_large());
        let unavailable = observed.finish(LlmUsage::default());
        assert_eq!(unavailable["rejectionReason"], "missing_usage");
        assert_eq!(unavailable["samples"], MIN_SAMPLES);
        assert_eq!(unavailable["calibrationReady"], true);
        let data = warmed.finish(LlmUsage {
            input: 100000,
            ..Default::default()
        });
        assert_eq!(data["mode"], "on");
        assert_eq!(data["rejectionReason"], "outlier");
        assert_eq!(data["samples"], MIN_SAMPLES);
        assert!(!measure(&store, 56, &req, Mode::Auto, 200).active);
        let mut image = req.clone();
        image.messages.push(AgentMessage::user_with_attachments(
            "photo",
            vec![Attachment {
                name: None,
                path: None,
                mime_type: "image/png".into(),
                size_bytes: 300,
                data: Some("A".repeat(400)),
            }],
        ));
        assert!(!measure(&store, 55, &image, Mode::Auto, 200).active);
        let shifted = measure(&store, 55, &req, Mode::Auto, 200).finish(LlmUsage {
            input: 250,
            ..Default::default()
        });
        assert_eq!(shifted["sampleAccepted"], true);
        let next = measure(&store, 55, &req, Mode::Auto, 200);
        assert_eq!(next.status, "unstable");
        assert!(!next.too_large());
        assert_eq!(
            actual_input(
                LlmUsage {
                    input: 10,
                    cache_read: 11,
                    ..Default::default()
                },
                false
            ),
            Err("invalid_usage")
        );
        assert_eq!(
            actual_input(
                LlmUsage {
                    input: u64::MAX,
                    cache_read: 1,
                    ..Default::default()
                },
                true
            ),
            Err("invalid_usage")
        );
        assert_eq!(
            actual_input(
                LlmUsage {
                    input: 1418,
                    cache_read: 1370,
                    ..Default::default()
                },
                false
            ),
            Ok(1418)
        );
    }

    #[test]
    fn compare_on_identical_synthetic_usage_and_window_pressure() {
        // Offline fixture usage, not measurements from a provider. Train on
        // separate rounds, and score predictions BEFORE observing the answers.
        let store = Store::default();
        let english = fixture(&"Check the signal. ".repeat(96));
        let chinese = fixture(&"请检查蓝牙耳机的连接状态。".repeat(96));
        let long = fixture(&"分页搜索结果 chapter index ".repeat(640));
        let mut tools = fixture("List active sessions.");
        tools.tools.push(ToolDefinition {
            name: "support".into(),
            description: "按型号检索客服知识库".repeat(32),
            input_schema: json!({"type":"object","properties":{"model":{"type":"string"}}}),
        });
        let mut image = fixture("Image.");
        image.messages.push(AgentMessage::user_with_attachments(
            "Check the connector.",
            vec![Attachment {
                name: None,
                path: None,
                mime_type: "image/png".into(),
                size_bytes: 75000,
                data: Some("A".repeat(100000)),
            }],
        ));
        let mut baseline = Vec::new();
        let mut calibrated = Vec::new();
        let mut missed = [0_usize; 2];
        for (id, (kind, req, reported)) in [
            ("english", english, 525),
            ("chinese", chinese, 1320),
            ("long", long, 4360),
            ("tools", tools, 408),
            ("image", image, 1640),
        ]
        .into_iter()
        .enumerate()
        {
            for i in 0..(MIN_SAMPLES + 20) {
                let actual = reported + (i % 4) * 5;
                let limit = if i % 2 == 0 {
                    actual + 44
                } else {
                    actual + 1024
                };
                let estimation = measure(&store, id as u8, &req, Mode::Observe, limit);
                if i >= MIN_SAMPLES {
                    baseline.push(estimation.baseline.abs_diff(actual) as f64 / actual as f64);
                    calibrated.push(estimation.calibrated.abs_diff(actual) as f64 / actual as f64);
                    missed[0] += usize::from(estimation.baseline <= limit && actual + 64 > limit);
                    missed[1] +=
                        usize::from(estimation.calibrated + 64 <= limit && actual + 64 > limit);
                }
                let data = estimation.finish(LlmUsage {
                    input: actual as u64,
                    ..Default::default()
                });
                if i == MIN_SAMPLES + 19 {
                    println!(
                        "fixture {kind}: baseline={} calibrated={} actual={actual}",
                        data["baselineInput"], data["calibratedInput"]
                    );
                }
            }
        }
        let old = p95(baseline.into_iter()).unwrap();
        let new = p95(calibrated.into_iter()).unwrap();
        println!(
            "synthetic 100 samples: P95 relative error {old:.4} -> {new:.4}; undetected overflow {}/100 -> {}/100",
            missed[0], missed[1]
        );
        assert!(new < old);
        assert!(missed[1] < missed[0]);
    }
}
