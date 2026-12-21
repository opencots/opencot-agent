// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Snapshot assembly: raw page facts → the snapshot document.
//!
//! Everything in this module is a pure function over the facts the page
//! reports, which is what lets the role rules, the visibility filter, the
//! name limits and the ref numbering be unit-tested without a browser.
//!
//! The page-side half lives in `snapshot-inject.js`, embedded below with
//! `include_str!` so the Rust binary and the TypeScript mirror always carry
//! the same bytes.

use super::contract::{
    format_ref, NodeRect, Snapshot, SnapshotNode, SnapshotViewport, HARD_MAX_NODES, MAX_NAME_CHARS,
};
use serde::{Deserialize, Serialize};

/// The injection script, embedded verbatim.
pub const SNAPSHOT_INJECT_JS: &str = include_str!("snapshot-inject.js");

/// Raw facts about one element, as reported by the page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElementFacts {
    pub tag: String,
    pub role_attr: Option<String>,
    pub type_attr: Option<String>,
    pub has_href: bool,
    pub content_editable: bool,
    pub rect: RawRect,
    pub style_visibility: Option<String>,
    pub style_display: Option<String>,
    pub style_opacity: Option<String>,
    pub name: String,
    pub value: Option<String>,
    pub disabled: bool,
    pub focused: bool,
    pub depth: u32,
}

/// A bounding box before it is rounded to whole pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RawRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl RawRect {
    /// Round to whole pixels. The snapshot records whole pixels so the
    /// stable-locator re-check compares like with like.
    pub fn rounded(&self) -> NodeRect {
        NodeRect {
            x: self.x.round() as i64,
            y: self.y.round() as i64,
            width: self.width.round() as i64,
            height: self.height.round() as i64,
        }
    }

    /// Centre point of the box.
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }
}

/// The viewport as the page reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawViewport {
    pub width: u32,
    pub height: u32,
}

/// One page's worth of collected facts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectedPage {
    pub url: String,
    pub title: String,
    pub viewport: RawViewport,
    pub elements: Vec<ElementFacts>,
    /// True when the page hit its own element ceiling, so the snapshot is
    /// incomplete no matter what `maxNodes` says.
    #[serde(default)]
    pub capped: bool,
}

/// One entry of the plan handed back to the page so it can publish the refs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanEntry {
    pub index: usize,
    pub r#ref: String,
    pub role: String,
    pub name: String,
}

/// A built snapshot plus the plan that publishes it.
#[derive(Debug, Clone, PartialEq)]
pub struct BuiltSnapshot {
    pub snapshot: Snapshot,
    pub plan: Vec<PlanEntry>,
}

// ── Role inference ──────────────────────────────────────────────────────────

/// Infer the accessibility role of an element.
///
/// The order is fixed by the contract: explicit `role` attribute, then the
/// tag mapping, then contenteditability, then the generic fallback.
pub fn infer_role(facts: &ElementFacts) -> String {
    if let Some(role) = facts.role_attr.as_deref() {
        let trimmed = role.trim();
        if !trimmed.is_empty() {
            return trimmed.to_ascii_lowercase();
        }
    }

    let tag = facts.tag.trim().to_ascii_lowercase();
    match tag.as_str() {
        "a" if facts.has_href => "link".to_string(),
        "button" => "button".to_string(),
        "input" => {
            let input_type = facts
                .type_attr
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            match input_type.as_str() {
                "checkbox" => "checkbox".to_string(),
                "radio" => "radio".to_string(),
                "submit" | "button" => "button".to_string(),
                _ => "textbox".to_string(),
            }
        }
        "textarea" => "textbox".to_string(),
        "select" => "combobox".to_string(),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => "heading".to_string(),
        _ => {
            if facts.content_editable {
                "textbox".to_string()
            } else {
                "generic".to_string()
            }
        }
    }
}

// ── Visibility ──────────────────────────────────────────────────────────────

/// Whether an element is visible.
///
/// A box with no area is not visible, and neither is an element the page
/// hides through `visibility`, `display` or `opacity`.
pub fn is_visible(facts: &ElementFacts) -> bool {
    if facts.rect.width <= 0.0 || facts.rect.height <= 0.0 {
        return false;
    }
    if let Some(display) = facts.style_display.as_deref() {
        if display.eq_ignore_ascii_case("none") {
            return false;
        }
    }
    if let Some(visibility) = facts.style_visibility.as_deref() {
        if visibility.eq_ignore_ascii_case("hidden") {
            return false;
        }
    }
    if let Some(opacity) = facts.style_opacity.as_deref() {
        if let Ok(value) = opacity.trim().parse::<f64>() {
            if value <= 0.0 {
                return false;
            }
        }
    }
    true
}

// ── Names ───────────────────────────────────────────────────────────────────

/// Collapse whitespace and clip an accessible name to the character budget.
pub fn normalize_name(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > MAX_NAME_CHARS {
        collapsed.chars().take(MAX_NAME_CHARS).collect()
    } else {
        collapsed
    }
}

// ── Snapshot assembly ───────────────────────────────────────────────────────

/// Turn collected facts into a snapshot and the plan that publishes its refs.
///
/// Refs are numbered over the *visible* nodes in document order, starting at
/// `e1` and increasing monotonically.
pub fn build_snapshot(
    collected: &CollectedPage,
    max_nodes: usize,
    snapshot_id: &str,
) -> BuiltSnapshot {
    let limit = max_nodes.clamp(1, HARD_MAX_NODES);

    let mut nodes: Vec<SnapshotNode> = Vec::new();
    let mut plan: Vec<PlanEntry> = Vec::new();

    for (index, facts) in collected.elements.iter().enumerate() {
        if !is_visible(facts) {
            continue;
        }
        let role = infer_role(facts);
        let name = normalize_name(&facts.name);
        let reference = format_ref(nodes.len() as u32 + 1);
        nodes.push(SnapshotNode {
            reference: reference.clone(),
            role: role.clone(),
            name: name.clone(),
            value: facts.value.clone(),
            disabled: facts.disabled,
            focused: facts.focused,
            depth: facts.depth,
            rect: facts.rect.rounded(),
        });
        plan.push(PlanEntry {
            index,
            r#ref: reference,
            role,
            name,
        });
    }

    let node_count = nodes.len();
    let truncated = collected.capped || node_count > limit;
    nodes.truncate(limit);
    plan.truncate(limit);

    BuiltSnapshot {
        snapshot: Snapshot {
            snapshot_id: snapshot_id.to_string(),
            url: collected.url.clone(),
            title: collected.title.clone(),
            viewport: SnapshotViewport {
                width: collected.viewport.width,
                height: collected.viewport.height,
            },
            nodes,
            node_count,
            truncated,
        },
        plan,
    }
}

/// Whether the live facts still describe the element the snapshot recorded.
///
/// This is the `requireStableLocator` re-check: the role, the name and the
/// box must all still match, otherwise the operation is refused.
pub fn locator_is_stable(recorded: &SnapshotNode, current: &ElementFacts) -> bool {
    recorded.role == infer_role(current)
        && recorded.name == normalize_name(&current.name)
        && recorded.rect == current.rect.rounded()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::browser::contract::MAX_NAME_NODES;

    fn facts(tag: &str) -> ElementFacts {
        ElementFacts {
            tag: tag.to_string(),
            role_attr: None,
            type_attr: None,
            has_href: false,
            content_editable: false,
            rect: RawRect {
                x: 0.0,
                y: 0.0,
                width: 10.0,
                height: 10.0,
            },
            style_visibility: Some("visible".to_string()),
            style_display: Some("block".to_string()),
            style_opacity: Some("1".to_string()),
            name: String::new(),
            value: None,
            disabled: false,
            focused: false,
            depth: 0,
        }
    }

    #[test]
    fn explicit_role_attribute_wins() {
        let mut element = facts("div");
        element.role_attr = Some(" Alert ".to_string());
        assert_eq!(infer_role(&element), "alert");
    }

    #[test]
    fn explicit_role_attribute_is_skipped_when_blank() {
        let mut element = facts("button");
        element.role_attr = Some("   ".to_string());
        assert_eq!(infer_role(&element), "button");
    }

    #[test]
    fn tag_mapping_covers_the_contract_table() {
        let mut link = facts("a");
        assert_eq!(infer_role(&link), "generic");
        link.has_href = true;
        assert_eq!(infer_role(&link), "link");

        assert_eq!(infer_role(&facts("button")), "button");
        assert_eq!(infer_role(&facts("textarea")), "textbox");
        assert_eq!(infer_role(&facts("select")), "combobox");

        for level in 1..=6 {
            assert_eq!(infer_role(&facts(&format!("h{level}"))), "heading");
        }
    }

    #[test]
    fn input_types_map_to_their_roles() {
        let mut element = facts("input");
        assert_eq!(infer_role(&element), "textbox");

        element.type_attr = Some("checkbox".to_string());
        assert_eq!(infer_role(&element), "checkbox");

        element.type_attr = Some("radio".to_string());
        assert_eq!(infer_role(&element), "radio");

        element.type_attr = Some("submit".to_string());
        assert_eq!(infer_role(&element), "button");

        element.type_attr = Some("button".to_string());
        assert_eq!(infer_role(&element), "button");

        element.type_attr = Some("email".to_string());
        assert_eq!(infer_role(&element), "textbox");
    }

    #[test]
    fn contenteditable_falls_back_to_textbox() {
        let mut element = facts("div");
        assert_eq!(infer_role(&element), "generic");
        element.content_editable = true;
        assert_eq!(infer_role(&element), "textbox");
    }

    #[test]
    fn visibility_rejects_zero_sized_boxes() {
        let mut element = facts("button");
        element.rect.width = 0.0;
        assert!(!is_visible(&element));
        element.rect.width = 10.0;
        element.rect.height = 0.0;
        assert!(!is_visible(&element));
        element.rect.height = 10.0;
        assert!(is_visible(&element));
    }

    #[test]
    fn visibility_rejects_hidden_styles() {
        let mut element = facts("button");

        element.style_display = Some("none".to_string());
        assert!(!is_visible(&element));
        element.style_display = Some("block".to_string());
        assert!(is_visible(&element));

        element.style_visibility = Some("hidden".to_string());
        assert!(!is_visible(&element));
        element.style_visibility = Some("visible".to_string());
        assert!(is_visible(&element));

        element.style_opacity = Some("0".to_string());
        assert!(!is_visible(&element));
        element.style_opacity = Some("0.5".to_string());
        assert!(is_visible(&element));
    }

    #[test]
    fn names_collapse_whitespace_and_clip() {
        assert_eq!(normalize_name("  Submit \n  form "), "Submit form");
        let long = "x".repeat(MAX_NAME_CHARS + 50);
        assert_eq!(normalize_name(&long).chars().count(), MAX_NAME_CHARS);
    }

    fn page(elements: Vec<ElementFacts>) -> CollectedPage {
        CollectedPage {
            url: "https://example.com/".to_string(),
            title: "Example Domain".to_string(),
            viewport: RawViewport {
                width: 1280,
                height: 800,
            },
            elements,
            capped: false,
        }
    }

    #[test]
    fn refs_are_numbered_monotonically_over_visible_nodes() {
        let mut hidden = facts("button");
        hidden.style_display = Some("none".to_string());
        let mut first = facts("button");
        first.name = "First".to_string();
        let mut second = facts("a");
        second.has_href = true;
        second.name = "Second".to_string();

        let built = build_snapshot(&page(vec![hidden, first, second]), 500, "s-abc");
        let refs: Vec<&str> = built
            .snapshot
            .nodes
            .iter()
            .map(|node| node.reference.as_str())
            .collect();
        assert_eq!(refs, vec!["e1", "e2"]);
        assert_eq!(built.snapshot.node_count, 2);
        assert!(!built.snapshot.truncated);
        // The plan indexes the original element list, so the page can pick the
        // very same DOM objects back up.
        assert_eq!(built.plan[0].index, 1);
        assert_eq!(built.plan[1].index, 2);
    }

    #[test]
    fn truncation_keeps_the_first_max_nodes() {
        let elements: Vec<ElementFacts> = (0..10)
            .map(|index| {
                let mut element = facts("button");
                element.name = format!("Button {index}");
                element
            })
            .collect();
        let built = build_snapshot(&page(elements), 4, "s-abc");
        assert_eq!(built.snapshot.nodes.len(), 4);
        assert_eq!(built.snapshot.node_count, 10);
        assert!(built.snapshot.truncated);
        assert_eq!(built.snapshot.nodes[0].reference, "e1");
        assert_eq!(built.snapshot.nodes[3].reference, "e4");
        assert_eq!(built.plan.len(), 4);
    }

    #[test]
    fn a_capped_page_is_truncated_even_below_the_node_limit() {
        let mut collected = page(vec![facts("button")]);
        collected.capped = true;
        let built = build_snapshot(&collected, 500, "s-abc");
        assert!(built.snapshot.truncated);
    }

    #[test]
    fn snapshot_serialises_with_the_contract_field_names() {
        let mut element = facts("button");
        element.name = "Submit".to_string();
        element.rect = RawRect {
            x: 12.0,
            y: 40.0,
            width: 96.0,
            height: 32.0,
        };
        element.depth = 2;
        let built = build_snapshot(&page(vec![element]), 500, "s-3f2a91c0d4e5b6a7");
        let value = serde_json::to_value(&built.snapshot).unwrap();
        assert_eq!(value["snapshotId"], "s-3f2a91c0d4e5b6a7");
        assert_eq!(value["nodeCount"], 1);
        assert_eq!(value["truncated"], false);
        assert_eq!(value["nodes"][0]["ref"], "e1");
        assert_eq!(value["nodes"][0]["role"], "button");
        assert_eq!(value["nodes"][0]["name"], "Submit");
        assert_eq!(value["nodes"][0]["value"], serde_json::Value::Null);
        assert_eq!(value["nodes"][0]["disabled"], false);
        assert_eq!(value["nodes"][0]["focused"], false);
        assert_eq!(value["nodes"][0]["depth"], 2);
        assert_eq!(value["nodes"][0]["rect"]["x"], 12);
        assert_eq!(value["nodes"][0]["rect"]["y"], 40);
        assert_eq!(value["nodes"][0]["rect"]["width"], 96);
        assert_eq!(value["nodes"][0]["rect"]["height"], 32);
        assert_eq!(value["viewport"]["width"], 1280);
        assert_eq!(value["viewport"]["height"], 800);
    }

    #[test]
    fn stable_locator_detects_role_name_and_rect_changes() {
        let mut element = facts("button");
        element.name = "Submit".to_string();
        element.rect = RawRect {
            x: 12.0,
            y: 40.0,
            width: 96.0,
            height: 32.0,
        };
        let built = build_snapshot(&page(vec![element.clone()]), 500, "s-abc");
        let recorded = &built.snapshot.nodes[0];
        assert!(locator_is_stable(recorded, &element));

        let mut moved = element.clone();
        moved.rect.x = 20.0;
        assert!(!locator_is_stable(recorded, &moved));

        let mut renamed = element.clone();
        renamed.name = "Send".to_string();
        assert!(!locator_is_stable(recorded, &renamed));

        let mut retyped = element.clone();
        retyped.role_attr = Some("link".to_string());
        assert!(!locator_is_stable(recorded, &retyped));
    }

    #[test]
    fn the_injection_script_keeps_the_contract_budgets() {
        // The page half and the Rust half must agree on the limits, otherwise
        // the mirror silently drifts.
        assert!(SNAPSHOT_INJECT_JS.contains("var MAX_NAME_NODES = 256;"));
        assert!(SNAPSHOT_INJECT_JS.contains("var MAX_NAME_CHARS = 240;"));
        assert_eq!(MAX_NAME_NODES, 256);
        assert_eq!(MAX_NAME_CHARS, 240);
    }
}
