// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use super::messages::AgentMessage;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionMetadata {
    pub original_message_count: usize,
    pub compacted_message_count: usize,
    pub original_tokens: usize,
    pub compacted_tokens: usize,
    pub max_tokens: usize,
    pub reason: String,
    /// `summary` when the oldest messages were folded into a summary, `trim`
    /// when they were dropped. Both shrink the window; only one keeps the facts,
    /// and a host that stores the result needs to know which it got.
    #[serde(default)]
    pub strategy: String,
    /// What the model was told instead of the folded messages.
    ///
    /// `None` for a trim. Carried on the event so the host can persist it: a
    /// summary that only lives for one run is re-derived — and re-paid for — on
    /// every turn of a long conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

pub fn estimate_message_tokens(message: &AgentMessage) -> usize {
    serde_json::to_string(message)
        .map(|value| value.len().div_ceil(4))
        .unwrap_or(0)
}

/// Drop tool results whose assistant call is no longer in the transcript.
///
/// A summarising fold keeps the newest N messages verbatim and replaces the rest
/// with a summary, and that cut can land between an assistant message carrying
/// `tool_calls` and the `tool` results answering it. Keeping the result without
/// the call produces a request no provider accepts — it answers "tool result …
/// without a matching assistant tool call" — and the turn ends there. The call
/// is already gone, so the result cannot be sent on its own; it goes too.
///
/// Leading `System` messages survive: that is the summary itself.
pub fn drop_orphan_tool_results(messages: Vec<AgentMessage>) -> Vec<AgentMessage> {
    let mut keep_until = 0usize;
    let mut first_kept = 0usize;
    for (index, message) in messages.iter().enumerate() {
        match message {
            AgentMessage::System { .. } => {
                keep_until = index + 1;
                first_kept = index + 1;
            }
            // A tool result at the head has nothing to answer: its call was
            // folded away.
            AgentMessage::Tool { .. } => {
                first_kept = index + 1;
            }
            _ => {
                first_kept = index;
                break;
            }
        }
    }
    if first_kept <= keep_until {
        return messages;
    }
    let mut out: Vec<AgentMessage> = messages[..keep_until].to_vec();
    out.extend(messages[first_kept..].iter().cloned());
    out
}

pub fn compact_messages(messages: &[AgentMessage], max_tokens: usize) -> Vec<AgentMessage> {
    if max_tokens == 0 {
        return messages.to_vec();
    }

    let original_tokens = messages.iter().map(estimate_message_tokens).sum::<usize>();
    if original_tokens <= max_tokens {
        return messages.to_vec();
    }

    // System instructions are stable anchors. Reserve their budget first,
    // then fill the remaining space from the newest non-system messages.
    let mut selected = vec![false; messages.len()];
    let mut used = 0usize;
    for (index, message) in messages.iter().enumerate() {
        if matches!(message, AgentMessage::System { .. }) {
            selected[index] = true;
            used = used.saturating_add(estimate_message_tokens(message));
        }
    }

    // Tool calls and their results are one provider message group. Selecting
    // either half independently creates an invalid provider transcript, so
    // reserve both indices together when walking backwards from recent data.
    for index in (0..messages.len()).rev() {
        if selected[index] {
            continue;
        }
        let mut group = vec![index];
        if let AgentMessage::Tool { invocation_id, .. } = &messages[index] {
            let assistant_index = messages[..index].iter().rposition(|message| {
                matches!(message, AgentMessage::Assistant { tool_calls, .. } if tool_calls
                    .iter()
                    .any(|call| call.invocation_id == *invocation_id))
            });
            let Some(assistant_index) = assistant_index else {
                continue;
            };
            group = vec![assistant_index];
            let call_ids = match &messages[assistant_index] {
                AgentMessage::Assistant { tool_calls, .. } => tool_calls
                    .iter()
                    .map(|call| call.invocation_id.clone())
                    .collect::<Vec<_>>(),
                _ => unreachable!(),
            };
            for (result_index, result) in messages
                .iter()
                .enumerate()
                .skip(assistant_index + 1)
            {
                if !matches!(result, AgentMessage::Tool { .. }) {
                    break;
                }
                if let AgentMessage::Tool { invocation_id, .. } = result {
                    if call_ids.iter().any(|call_id| call_id == invocation_id) {
                        group.push(result_index);
                    }
                }
            }
        } else if matches!(messages[index], AgentMessage::Assistant { ref tool_calls, .. } if !tool_calls.is_empty()) {
            // The assistant half will be picked together with its result when
            // the reverse walk reaches that result.
            continue;
        }
        let group_cost = group
            .iter()
            .filter(|index| !selected[**index])
            .map(|index| estimate_message_tokens(&messages[*index]))
            .sum::<usize>();
        if used.saturating_add(group_cost) > max_tokens {
            continue;
        }
        for group_index in group {
            selected[group_index] = true;
        }
        used = used.saturating_add(group_cost);
    }

    messages
        .iter()
        .enumerate()
        .filter_map(|(index, message)| selected[index].then_some(message.clone()))
        .collect()
}

pub(crate) fn token_cost(messages: &[AgentMessage]) -> usize {
    messages.iter().map(estimate_message_tokens).sum()
}

/// A live projection must keep the task verbatim (including attachments), the
/// instructions, and the last completed tool group. Keep the full messages in
/// the checkpoint. A tool's potentially huge output is the only part of this
/// group we may shorten, and a missing receipt must never look like a retry.
pub(crate) fn fit_live_window(
    messages: &[AgentMessage],
    target: usize,
    ceiling: usize,
) -> Option<Vec<AgentMessage>> {
    let user = messages.iter().rposition(|m| matches!(m, AgentMessage::User { .. }));
    let last_group = if matches!(messages.last(), Some(AgentMessage::Tool { .. })) {
        messages.iter().rposition(|m| matches!(m, AgentMessage::Assistant { .. }))?
    } else {
        messages.len()
    };
    let mut selected: Vec<bool> = messages.iter().enumerate().map(|(i, m)| {
        Some(i) == user || i >= last_group || matches!(m, AgentMessage::System { .. })
    }).collect();
    let mut tail = messages[last_group..].to_vec();
    let anchors = messages[..last_group].iter().zip(&selected)
        .filter(|(_, keep)| **keep)
        .map(|(m, _)| estimate_message_tokens(m))
        .sum::<usize>();
    if anchors > ceiling {
        return None;
    }
    let mut used = anchors + token_cost(&tail);
    if used > ceiling {
        // Shrink the largest results first. Preserve smaller siblings, error
        // flags and invocation IDs, and cut Unicode only on char boundaries.
        let mut outputs: Vec<_> = tail.iter().enumerate()
            .filter(|(_, m)| matches!(m, AgentMessage::Tool { .. }))
            .map(|(i, m)| (estimate_message_tokens(m), i))
            .collect();
        outputs.sort_unstable_by(|a, b| b.cmp(a));
        for (size, index) in outputs {
            let AgentMessage::Tool { content, .. } = &mut tail[index] else { unreachable!() };
            let original = std::mem::take(content);
            let text = original.to_string();
            let mut chars = 1024usize;
            loop {
                let AgentMessage::Tool { content, .. } = &mut tail[index] else { unreachable!() };
                *content = serde_json::json!({
                    "truncated": true,
                    "preview": text.chars().take(chars).collect::<String>()
                });
                let cost = estimate_message_tokens(&tail[index]);
                if chars == 0 || used - size + cost <= target {
                    if cost < size {
                        used = used - size + cost;
                    } else {
                        tail[index] = messages[last_group + index].clone();
                    }
                    break;
                }
                chars /= 2;
            }
            if used <= ceiling {
                break;
            }
        }
        if used > ceiling {
            return None;
        }
    }
    // Take a contiguous recent suffix, walking only whole call/result groups.
    let mut end = last_group;
    while end > 0 {
        let mut start = end - 1;
        if selected[start] {
            end = start;
            continue;
        }
        while start > 0 && matches!(messages[start], AgentMessage::Tool { .. }) {
            start -= 1;
        }
        if start + 1 < end && !matches!(messages[start], AgentMessage::Assistant { .. }) {
            break;
        }
        let cost = token_cost(&messages[start..end]);
        if used.saturating_add(cost) > target {
            break;
        }
        selected[start..end].fill(true);
        used += cost;
        end = start;
    }
    let mut out: Vec<_> = messages[..last_group].iter().zip(selected)
        .filter_map(|(m, keep)| keep.then(|| m.clone()))
        .collect();
    out.extend(tail);
    Some(out)
}

pub fn compact_with_metadata(
    messages: &[AgentMessage],
    max_tokens: usize,
    reason: impl Into<String>,
) -> Option<(Vec<AgentMessage>, CompactionMetadata)> {
    let original_tokens = messages.iter().map(estimate_message_tokens).sum::<usize>();
    if max_tokens == 0 || original_tokens <= max_tokens {
        return None;
    }
    let compacted = compact_messages(messages, max_tokens);
    let compacted_tokens = compacted.iter().map(estimate_message_tokens).sum::<usize>();
    Some((
        compacted.clone(),
        CompactionMetadata {
            original_message_count: messages.len(),
            compacted_message_count: compacted.len(),
            original_tokens,
            compacted_tokens,
            max_tokens,
            reason: reason.into(),
            strategy: "trim".to_owned(),
            summary: None,
        },
    ))
}

#[cfg(test)]
mod orphan_tool_tests {
    use super::*;
    use opencot_protocol::ToolInvocationId;
    use serde_json::json;

    fn summary() -> AgentMessage {
        AgentMessage::System {
            content: "[summary of 12 earlier messages]".into(),
        }
    }

    fn tool(id: &str) -> AgentMessage {
        AgentMessage::tool(ToolInvocationId::new(id), json!({ "ok": true }))
    }

    /// The cut this guards: the assistant that issued the call was folded away,
    /// so the result has nothing to answer and no provider accepts it.
    #[test]
    fn a_result_whose_call_was_folded_away_is_dropped() {
        let messages = vec![summary(), tool("call-1"), AgentMessage::user("carry on")];
        let kept = drop_orphan_tool_results(messages);
        assert_eq!(kept.len(), 2, "{kept:?}");
        assert!(matches!(kept[0], AgentMessage::System { .. }));
        assert!(matches!(kept[1], AgentMessage::User { .. }));
    }

    #[test]
    fn a_summary_on_its_own_survives() {
        let messages = vec![summary(), AgentMessage::user("hi")];
        assert_eq!(drop_orphan_tool_results(messages.clone()), messages);
    }

    #[test]
    fn a_transcript_without_orphans_is_untouched() {
        let messages = vec![AgentMessage::user("hi"), AgentMessage::assistant("hello")];
        assert_eq!(drop_orphan_tool_results(messages.clone()), messages);
    }
}
