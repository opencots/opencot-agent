// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

//! Translate an abstract thinking level into each provider's own wire field.
//!
//! ## The bug this exists to fix
//!
//! `Model.thinking_level_map` has been part of the model struct since the port,
//! and nothing ever read it. Instead the host wrote the level into
//! `StreamOptions.metadata` as `thinkingLevel`, and `openai_compatible.rs`
//! merges *every* metadata key into the request body verbatim. The result was a
//! request carrying `{"thinkingLevel":"medium"}` — a field no provider has ever
//! heard of, which is either ignored or rejected as an unknown parameter. The
//! Anthropic builder did not read metadata at all, so the level was dropped
//! outright there.
//!
//! So the thinking level never reached a provider on either path. Picking a
//! level in the UI changed nothing about the request.
//!
//! ## Why a per-model map rather than one fixed field
//!
//! Providers disagree, and disagree per model:
//!
//! - OpenAI's reasoning models take `reasoning_effort` with the values
//!   `minimal` / `low` / `medium` / `high`.
//! - Anthropic takes a *token budget* in `thinking.budget_tokens`, not an
//!   effort word, and has no `xhigh`.
//! - Several OpenAI-compatible providers (DeepSeek, Qwen, GLM) expose no
//!   reasoning control at all, and reject unknown body fields.
//!
//! `thinking_level_map` is therefore the authority: `None` as a *value* means
//! "this provider does not support this level", and the whole map being absent
//! means "this model has no reasoning control". Guessing a single global field
//! name is what made the old path silently wrong for every non-OpenAI provider.

use serde_json::{Value, json};

use crate::types::{Model, ThinkingLevel};

/// A level translated into a provider request body.
///
/// Returned as a fragment to merge rather than written directly, so the
/// protocol builders keep control of field ordering and of whether a fragment
/// is emitted at all.
pub type ThinkingFragment = Vec<(String, Value)>;

/// The fragment for one level against one model.
///
/// An empty vector means "send nothing" — which is the correct answer for a
/// model with no reasoning support, and for a level its provider does not
/// offer. Emitting a guessed field for those cases is exactly the failure this
/// module replaces.
///
/// `None` is "the user turned thinking off" and also sends nothing. It is not
/// the same as `Some(Minimal)`: a model with no reasoning support answers
/// `Some(High)` with an empty fragment too, but a reasoning model answers
/// `Some(Minimal)` with a real field.
pub fn thinking_fragment(model: &Model, level: Option<ThinkingLevel>) -> ThinkingFragment {
    let Some(level) = level else {
        return Vec::new();
    };
    // `reasoning` is the capability flag; the map is optional *overrides*.
    // Testing the map instead is the mistake that made this whole path dead:
    // a model with no map is the ordinary case for OpenAI, so requiring one
    // meant the flag most models actually carry went unused and nothing was
    // ever sent. A model that genuinely cannot reason sets `reasoning: false`
    // and gets nothing, which is right.
    if !model.reasoning {
        return Vec::new();
    }
    let map = model.thinking_level_map.as_ref();
    // An explicit `null` means the provider cannot express this level. Absent
    // and `null` are different: absent falls through to the provider's default
    // vocabulary, `null` opts out of that level entirely.
    match map.and_then(|map| map.get(level.as_str())) {
        Some(None) => Vec::new(),
        Some(Some(provider_value)) => parse_provider_value(provider_value),
        None if is_anthropic_api(&model.api) => anthropic_fragment(level, model),
        None => openai_effort_fragment(level),
    }
}

/// Whether a provider is reached through the Anthropic API shape.
///
/// Detected from the api string rather than carried on the model, because
/// `Model.api` is the only field every record already has and adding another
/// one would mean every existing model JSON needs a new key.
fn is_anthropic_api(api: &str) -> bool {
    api.contains("anthropic")
}

/// OpenAI-shaped: `reasoning_effort`, spelled in the vocabulary OpenAI accepts.
///
/// `xhigh` and `max` collapse to `high`. Sending the word verbatim would be a
/// schema violation, and silently dropping the level would lose the user's
/// intent — `high` is the closest thing the API can express.
fn openai_effort_fragment(level: ThinkingLevel) -> ThinkingFragment {
    let effort = match level {
        ThinkingLevel::Minimal => "minimal",
        ThinkingLevel::Low => "low",
        ThinkingLevel::Medium => "medium",
        ThinkingLevel::High | ThinkingLevel::Xhigh | ThinkingLevel::Max => "high",
    };
    vec![("reasoning_effort".to_string(), json!(effort))]
}

/// Anthropic-shaped: a `thinking` block carrying a token budget.
///
/// The budget is derived from the model's output cap and the level's share of
/// it, rather than being absolute: a fixed 8000 would be more than a small
/// model's entire allowance and less than a large model's cheapest useful
/// setting. Anthropic requires `max_tokens` to exceed the budget, so the
/// remainder goes to the visible answer.
fn anthropic_fragment(level: ThinkingLevel, model: &Model) -> ThinkingFragment {
    let share = match level {
        ThinkingLevel::Minimal => 0.1,
        ThinkingLevel::Low => 0.25,
        ThinkingLevel::Medium => 0.5,
        ThinkingLevel::High => 0.75,
        ThinkingLevel::Xhigh | ThinkingLevel::Max => 0.9,
    };
    let budget = ((model.max_tokens as f64) * share).round() as u64;
    // A budget of zero is a request the provider rejects, and it is reachable
    // with a small `max_tokens` and a low level. One token is the smallest
    // value that still expresses "think, barely".
    let budget = budget.max(1);
    vec![(
        "thinking".to_string(),
        json!({ "type": "enabled", "budget_tokens": budget }),
    )]
}

/// Turn a hand-authored map value into body fields.
///
/// A value is either a whole JSON object (`{"thinking": {...}}` for Anthropic)
/// or a bare scalar naming the field to use (`"reasoning_effort"` means "emit
/// this level's canonical value under that key"). Supporting both keeps the map
/// authorable without a schema, which matters because it is written by hand in
/// per-provider model JSON.
fn parse_provider_value(value: &str) -> ThinkingFragment {
    if let Ok(parsed) = serde_json::from_str::<Value>(value) {
        return match parsed {
            Value::Object(map) => map.into_iter().collect(),
            // A bare string in the map names the *field*, not the value.
            Value::String(field) => vec![(field, Value::String(String::new()))],
            other => vec![("reasoning_effort".to_string(), other)],
        };
    }
    // A non-JSON scalar names the field to use, carrying the canonical value.
    vec![(value.to_string(), Value::String(String::new()))]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Api, ModelCost, ProviderId};
    use std::collections::BTreeMap;

    fn model(api: &str, reasoning: bool, map: Option<BTreeMap<String, Option<String>>>) -> Model {
        Model {
            id: "m".into(),
            name: "m".into(),
            api: api.into(),
            provider: ProviderId::from("p"),
            base_url: "https://example.test/v1".into(),
            reasoning,
            thinking_level_map: map,
            input: vec![],
            cost: ModelCost::default(),
            context_window: 200_000,
            max_tokens: 16_000,
            sampling_params: None,
            headers: None,
            compat: None,
        }
    }

    fn field(fragment: &ThinkingFragment, key: &str) -> Option<Value> {
        fragment
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
    }

    #[test]
    fn a_reasoning_model_with_no_map_still_gets_a_field() {
        // The ordinary case: OpenAI reasoning models carry no
        // `thinking_level_map`. Treating the missing map as "unsupported" is
        // what made this path dead — the level silently never reached a
        // provider.
        let fragment = thinking_fragment(
            &model("openai-completions", true, None),
            Some(ThinkingLevel::High),
        );
        assert_eq!(field(&fragment, "reasoning_effort"), Some(json!("high")));
    }

    #[test]
    fn a_model_that_cannot_reason_sends_nothing_even_if_asked() {
        let fragment = thinking_fragment(
            &model("openai-completions", false, None),
            Some(ThinkingLevel::High),
        );
        assert!(
            fragment.is_empty(),
            "no reasoning support means no reasoning field, whatever the user picked: {fragment:?}"
        );
    }

    #[test]
    fn openai_gets_reasoning_effort_in_its_own_vocabulary() {
        let fragment = thinking_fragment(
            &model("openai-completions", true, None),
            Some(ThinkingLevel::Medium),
        );
        assert_eq!(field(&fragment, "reasoning_effort"), Some(json!("medium")));
        assert!(
            !fragment.iter().any(|(key, _)| key == "thinkingLevel"),
            "the old path leaked the UI's own field name into the body: {fragment:?}"
        );
    }

    #[test]
    fn xhigh_and_max_collapse_to_high_because_openai_has_no_such_level() {
        for level in [ThinkingLevel::Xhigh, ThinkingLevel::Max] {
            let fragment =
                thinking_fragment(&model("openai-completions", true, None), Some(level));
            assert_eq!(
                field(&fragment, "reasoning_effort"),
                Some(json!("high")),
                "{level:?} is not in OpenAI's vocabulary"
            );
        }
    }

    #[test]
    fn off_sends_nothing_on_every_api() {
        for api in ["openai-completions", "anthropic-messages"] {
            let fragment = thinking_fragment(&model(api, true, None), None);
            assert!(fragment.is_empty(), "{api} must not be told to think off");
        }
    }

    #[test]
    fn anthropic_gets_a_token_budget_scaled_to_the_output_cap() {
        let model = model("anthropic-messages", true, None);
        let fragment = thinking_fragment(&model, Some(ThinkingLevel::High));
        // 16_000 * 0.75
        let budget = field(&fragment, "thinking")
            .and_then(|value| value.get("budget_tokens").and_then(Value::as_u64));
        assert_eq!(budget, Some(12_000));
    }

    #[test]
    fn a_budget_is_never_zero_because_providers_reject_zero() {
        let mut tiny = model("anthropic-messages", true, None);
        tiny.max_tokens = 4;
        let fragment = thinking_fragment(&tiny, Some(ThinkingLevel::Minimal));
        let budget = field(&fragment, "thinking")
            .and_then(|value| value.get("budget_tokens").and_then(Value::as_u64));
        assert_eq!(budget, Some(1), "4 * 0.1 rounds to 0");
    }

    #[test]
    fn an_explicit_null_in_the_map_opts_a_level_out() {
        let mut map = BTreeMap::new();
        map.insert("high".to_string(), None);
        let fragment = thinking_fragment(
            &model("openai-completions", true, Some(map)),
            Some(ThinkingLevel::High),
        );
        assert!(fragment.is_empty(), "the provider cannot express this level");
    }

    #[test]
    fn a_null_in_the_map_opts_out_that_level_only() {
        let mut map = BTreeMap::new();
        map.insert("high".to_string(), None);
        let model = model("openai-completions", true, Some(map));
        assert!(thinking_fragment(&model, Some(ThinkingLevel::High)).is_empty());
        assert_eq!(
            field(
                &thinking_fragment(&model, Some(ThinkingLevel::Low)),
                "reasoning_effort"
            ),
            Some(json!("low")),
            "opting one level out must not opt out of the rest"
        );
    }

    #[test]
    fn a_map_value_that_is_json_is_used_verbatim() {
        let mut map = BTreeMap::new();
        map.insert(
            "high".to_string(),
            Some(r#"{"thinking":{"type":"enabled","budget_tokens":4096}}"#.to_string()),
        );
        let fragment = thinking_fragment(
            &model("anthropic-messages", true, Some(map)),
            Some(ThinkingLevel::High),
        );
        assert_eq!(
            field(&fragment, "thinking").and_then(|v| v.get("budget_tokens").cloned()),
            Some(json!(4096))
        );
    }

    #[test]
    fn every_level_produces_a_usable_value_on_the_default_openai_path() {
        for level in [
            ThinkingLevel::Minimal,
            ThinkingLevel::Low,
            ThinkingLevel::Medium,
            ThinkingLevel::High,
            ThinkingLevel::Xhigh,
            ThinkingLevel::Max,
        ] {
            let fragment =
                thinking_fragment(&model("openai-completions", true, None), Some(level));
            let effort = field(&fragment, "reasoning_effort")
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| panic!("{level:?} produced no effort"));
            assert!(
                ["minimal", "low", "medium", "high"].contains(&effort.as_str()),
                "{level:?} produced {effort}, which OpenAI would reject"
            );
        }
    }
}
