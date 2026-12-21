// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Canonical schema normalisation for filesystem intents.
//!
//! A user / prebuilt intent is a directory shaped like:
//!
//! ```text
//! <root>/<intentId>/
//!   meta.json            ← canonical (snake_case) OR legacy (camelCase)
//!   system-prompt.md     ← required
//!   tools.json           ← optional legacy overlay (required/optional/denied)
//! ```
//!
//! Canonical `meta.json` schema (snake_case):
//!
//! ```json
//! {
//!   "id": "workspace-review",
//!   "name": "Workspace Review",
//!   "description": "...",
//!   "aliases": ["wr"],
//!   "category": "review",
//!   "tags": ["workspace"],
//!   "intent": {
//!     "max_tool_iterations": 30,
//!     "default_mode": "Plan",
//!     "termination_signal": "done"
//!   },
//!   "tools": {
//!     "required_tools": ["read_file", "grep_search"],
//!     "recommended_tools": ["get_errors"],
//!     "denied_tools": ["apply_patch"],
//!     "tool_permissions": {
//!       "file_read": true,
//!       "file_write": false,
//!       "bash_execution": false,
//!       "network_access": false
//!     }
//!   }
//! }
//! ```
//!
//! Legacy `meta.json` (camelCase) — present for backward compatibility:
//!
//! ```json
//! {
//!   "id": "review",
//!   "description": "...",
//!   "loopKind": "agent",
//!   "inputs": { ... }
//! }
//! ```
//!
//! Parser tries canonical first (presence of either `intent` or `tools`
//! as a JSON object marks the file as canonical), falls back to legacy
//! on JSON parse failure or absence of those keys. The two structs are
//! separated so the canonical schema can evolve without breaking the
//! legacy reader.
//!
//! `normalize_intent_dir` is the single entry point: it loads
//! `meta.json`, `system-prompt.md`, and the legacy `tools.json` overlay,
//! merges them into a [`NormalizedIntentPackage`], and returns any
//! soft warnings (legacy overlay precedence, id/dir mismatch, etc.)
//! alongside the canonical fields.

use crate::intent::expert::{IntentError, IntentPermissions, IntentPolicy, IntentResult, LoopKind};
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const META_FILE: &str = "meta.json";
pub const PROMPT_FILE: &str = "system-prompt.md";
pub const TOOLS_FILE: &str = "tools.json";
/// `hooks.json` —— 只为读旧副本而存在。
///
/// hooks 现在是 agent 级的（`.opencot/agents/<dir>/hooks.json`，由桌面主进程
/// 读盘）。意图包、卡片成员、卡片本身都不再产生这个文件，也不再有读写它的
/// 代码路径。常量留着只有一个原因：已固化的旧副本里可能还带着它，而当年算
/// `content_hash` 时它是输入的一部分 —— 读取旧副本要按原名打开它，旧版本的
/// 哈希才不会失效（见 `intent_package::IntentDraft` 与 `intent_set::SetDraft`）。
///
/// 仍然*不*被 [`normalize_intent_dir`] 读取：它是不是包的一部分，由加载器决定，
/// 而加载器只认 meta / prompt / tools。
pub const HOOKS_FILE: &str = "hooks.json";

/// Canonical (snake_case) intent block embedded in `meta.json`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "snake_case", default)]
pub struct CanonicalIntentBlock {
    pub max_tool_iterations: u32,
    pub default_mode: Option<String>,
    pub termination_signal: Option<String>,
}

/// Canonical tool-permissions block embedded in `meta.json#tools`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "snake_case", default)]
pub struct CanonicalToolPermissions {
    pub file_read: bool,
    pub file_write: bool,
    pub bash_execution: bool,
    pub network_access: bool,
}

/// Canonical `tools` block embedded in `meta.json`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "snake_case", default)]
pub struct CanonicalToolsBlock {
    pub required_tools: Vec<String>,
    pub recommended_tools: Vec<String>,
    pub denied_tools: Vec<String>,
    pub tool_permissions: Option<CanonicalToolPermissions>,
}

/// Canonical `meta.json` shape (snake_case).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "snake_case", default)]
pub struct CanonicalMetaJson {
    pub id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub aliases: Vec<String>,
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub intent: Option<CanonicalIntentBlock>,
    pub tools: Option<CanonicalToolsBlock>,
}

/// Legacy `meta.json` shape (camelCase) — see `filesystem.rs` history.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LegacyMetaJson {
    pub id: String,
    pub description: String,
    pub loop_kind: LoopKind,
    pub inputs: serde_json::Value,
    pub id_override: Option<String>,
    pub examples: Vec<crate::intent::expert::IntentExample>,
}

/// Legacy `tools.json` overlay shape.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LegacyToolsJson {
    pub required: Vec<String>,
    pub optional: Vec<String>,
    pub denied: Vec<String>,
}

/// Legacy `meta.json` shape — kept under its historical name
/// [`IntentMetaJson`] so existing call sites that depended on
/// `crate::intent::IntentMetaJson` keep compiling.
pub type IntentMetaJson = LegacyMetaJson;

/// Legacy `tools.json` shape — same compatibility alias.
pub type IntentToolsJson = LegacyToolsJson;

/// Internal normalised package — what `FileSystemIntent` ultimately
/// fills its public fields from. Not a wire type; the protocol
/// descriptor is the only thing the host sees.
#[derive(Debug, Clone)]
pub struct NormalizedIntentPackage {
    pub id: String,
    pub name: String,
    pub description: String,
    pub aliases: Vec<String>,
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub policy: IntentPolicy,
    pub max_iterations: u32,
    pub loop_kind: LoopKind,
    pub termination_signal: Option<String>,
    pub system_prompt: String,
    pub source_dir: PathBuf,
    pub warnings: Vec<String>,
}

impl NormalizedIntentPackage {
    /// The legacy `allowed_tools` derivation — concatenation of
    /// `required` followed by `recommended`, in declaration order.
    /// Mirrors the historical `FileSystemIntent::allowed_tools`
    /// accessor; the *effective* allow-list (with dedup + deny
    /// subtraction) is [`IntentPolicy::effective_allowed_tools`] on
    /// the embedded policy.
    pub fn allowed_tools(&self) -> Vec<String> {
        let mut out = self.policy.required_tools.clone();
        out.extend(self.policy.recommended_tools.iter().cloned());
        out
    }

    pub fn denied_tools(&self) -> Vec<String> {
        self.policy.denied_tools.clone()
    }
}

/// Read `meta.json` + `system-prompt.md` + optional `tools.json` overlay
/// from `dir` and merge them into a single `NormalizedIntentPackage`.
///
/// Canonical-vs-legacy detection: presence of either an `intent` or
/// `tools` object at the top level marks the meta as canonical. Legacy
/// meta is used when neither key is present, or when canonical parsing
/// fails (e.g. unknown fields) AND legacy parses successfully.
///
/// Errors:
/// - missing `meta.json` → `IntentError::Invalid`
/// - missing `system-prompt.md` → `IntentError::Invalid`
/// - JSON parse error in both canonical and legacy attempts →
///   `IntentError::Json`
/// - symlink under the directory resolves outside the canonicalised
///   root → `IntentError::Invalid("path escapes root")`
pub fn normalize_intent_dir(dir: &Path) -> IntentResult<NormalizedIntentPackage> {
    // Step 1: refuse symlink traversal. canonicalize the directory
    // itself, then verify each file we read resolves under it. We do
    // existence checks before canonicalize so a missing file yields the
    // historical `meta.json missing` / `system-prompt.md missing`
    // message rather than a `canonicalize` IO error.
    let meta_path = dir.join(META_FILE);
    let prompt_path = dir.join(PROMPT_FILE);
    let tools_path = dir.join(TOOLS_FILE);

    if !meta_path.exists() {
        return Err(IntentError::Invalid(format!(
            "{} missing in {}",
            META_FILE,
            dir.display()
        )));
    }
    if !prompt_path.exists() {
        return Err(IntentError::Invalid(format!(
            "{} missing in {}",
            PROMPT_FILE,
            dir.display()
        )));
    }

    // Canonicalize the directory once everything we're going to read
    // exists; that way symlink-escape detection only triggers when the
    // symlink target is also a regular file the loader would otherwise
    // open.
    let dir_canon = std::fs::canonicalize(dir).map_err(|error| {
        IntentError::Invalid(format!(
            "cannot canonicalize intent directory `{}`: {error}",
            dir.display()
        ))
    })?;

    ensure_within_root(&meta_path, &dir_canon)?;
    ensure_within_root(&prompt_path, &dir_canon)?;

    // Step 2: read both files (raw bytes — we re-parse manually for
    // canonical-vs-legacy detection).
    let meta_raw = std::fs::read(&meta_path)?;
    let system_prompt = std::fs::read_to_string(&prompt_path)?;

    // Step 3: parse meta as Value first, then dispatch.
    let meta_value: serde_json::Value = serde_json::from_slice(&meta_raw)
        .map_err(|error| IntentError::Invalid(format!("invalid {META_FILE}: {error}")))?;
    let meta_object = meta_value.as_object().ok_or_else(|| {
        IntentError::Invalid(format!(
            "{META_FILE} must be a JSON object, got {}",
            meta_value_type(&meta_value)
        ))
    })?;

    let is_canonical = meta_object.contains_key("intent") || meta_object.contains_key("tools");

    let mut warnings = Vec::new();

    // Decide final id / name / description / loop_kind / max_iterations
    // / termination_signal / aliases / category / tags / policy.
    let (
        id,
        name,
        description,
        aliases,
        category,
        tags,
        loop_kind,
        max_iterations,
        termination_signal,
        policy,
    ) = if is_canonical {
        // Canonical parse.
        let canonical: CanonicalMetaJson =
            serde_json::from_value(meta_value.clone()).map_err(|error| {
                IntentError::Invalid(format!("invalid canonical {META_FILE}: {error}"))
            })?;
        // Legacy overlay (tools.json) — only used to back-fill missing
        // canonical tool lists. When canonical already has values, the
        // canonical wins and we record a warning.
        let legacy_overlay = load_legacy_tools_overlay(&tools_path, &mut warnings);
        let mut policy = policy_from_canonical(&canonical.tools);
        if let Some(overlay) = legacy_overlay {
            apply_legacy_overlay(&mut policy, overlay, &mut warnings);
        }

        // Loop kind + termination_signal from canonical `intent` block.
        let loop_kind = parse_loop_kind(
            canonical
                .intent
                .as_ref()
                .and_then(|b| b.default_mode.as_deref()),
        )?;
        let max_iterations = if canonical
            .intent
            .as_ref()
            .map(|b| b.max_tool_iterations > 0)
            .unwrap_or(false)
        {
            canonical.intent.as_ref().unwrap().max_tool_iterations
        } else {
            25
        };
        let termination_signal = canonical
            .intent
            .as_ref()
            .and_then(|b| b.termination_signal.clone());

        // id derivation: meta `id` field > directory name. Empty meta
        // id falls back to dir name with a warning.
        let dir_name = dir_canon
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_owned();
        let (id, dir_warning) = pick_id(canonical.id, dir_name);
        warnings.extend(dir_warning);

        (
            id,
            canonical.name.unwrap_or_default(),
            canonical.description.unwrap_or_default(),
            canonical.aliases,
            canonical.category,
            canonical.tags,
            loop_kind,
            max_iterations,
            termination_signal,
            policy,
        )
    } else {
        // Legacy parse.
        let legacy: LegacyMetaJson =
            serde_json::from_value(meta_value.clone()).map_err(|error| {
                IntentError::Invalid(format!("invalid legacy {META_FILE}: {error}"))
            })?;
        let overlay = load_legacy_tools_overlay(&tools_path, &mut warnings);
        let mut policy = IntentPolicy::default();
        if let Some(t) = overlay {
            policy.required_tools = t.required;
            policy.recommended_tools = t.optional;
            policy.denied_tools = t.denied;
            // Legacy-only meta: the overlay IS the source of truth.
            warnings.push("legacy tools.json overlay applied".into());
        }

        // id_override > legacy.id > dir name.
        let dir_name = dir_canon
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_owned();
        let raw_id = legacy.id_override.unwrap_or(legacy.id);
        let (id, dir_warning) = pick_id(raw_id, dir_name);
        warnings.extend(dir_warning);

        (
            id.clone(),
            id,
            legacy.description,
            Vec::new(),
            None,
            Vec::new(),
            legacy.loop_kind,
            25,
            None,
            policy,
        )
    };

    Ok(NormalizedIntentPackage {
        id,
        name,
        description,
        aliases,
        category,
        tags,
        policy,
        max_iterations,
        loop_kind,
        termination_signal,
        system_prompt,
        source_dir: dir.to_path_buf(),
        warnings,
    })
}

fn meta_value_type(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// Load the legacy `tools.json` overlay if it exists. Records a warning
/// when the file is present but unreadable, but otherwise returns
/// `None` to mean "no overlay".
fn load_legacy_tools_overlay(
    tools_path: &Path,
    warnings: &mut Vec<String>,
) -> Option<LegacyToolsJson> {
    if !tools_path.exists() {
        return None;
    }
    match std::fs::read(tools_path) {
        Ok(raw) => match serde_json::from_slice::<LegacyToolsJson>(&raw) {
            Ok(parsed) => Some(parsed),
            Err(error) => {
                warnings.push(format!("invalid {TOOLS_FILE}: {error}"));
                None
            }
        },
        Err(error) => {
            warnings.push(format!("cannot read {TOOLS_FILE}: {error}"));
            None
        }
    }
}

/// Build a [`IntentPolicy`] from the canonical `tools` block. All
/// fields default to empty / false when the block is missing.
fn policy_from_canonical(tools: &Option<CanonicalToolsBlock>) -> IntentPolicy {
    let (required, recommended, denied, perms) = match tools {
        Some(t) => (
            t.required_tools.clone(),
            t.recommended_tools.clone(),
            t.denied_tools.clone(),
            t.tool_permissions.clone().unwrap_or_default(),
        ),
        None => (
            Vec::new(),
            Vec::new(),
            Vec::new(),
            CanonicalToolPermissions::default(),
        ),
    };
    IntentPolicy {
        required_tools: required,
        recommended_tools: recommended,
        denied_tools: denied,
        permissions: IntentPermissions {
            file_read: perms.file_read,
            file_write: perms.file_write,
            bash_execution: perms.bash_execution,
            network_access: perms.network_access,
        },
    }
}

/// Layer a legacy `tools.json` overlay on top of a canonical policy.
/// Empty overlay lists do NOT overwrite canonical values; only entries
/// present in the overlay are merged. A canonical policy wins for any
/// field where it already had values; the legacy overlay's contribution
/// is recorded as a warning.
fn apply_legacy_overlay(
    policy: &mut IntentPolicy,
    overlay: LegacyToolsJson,
    warnings: &mut Vec<String>,
) {
    let mut changed = false;
    if !overlay.required.is_empty() {
        if !policy.required_tools.is_empty() {
            warnings
                .push("legacy tools.json overlay ignored: canonical required_tools wins".into());
        } else {
            policy.required_tools = overlay.required;
            changed = true;
        }
    }
    if !overlay.optional.is_empty() {
        if !policy.recommended_tools.is_empty() {
            warnings
                .push("legacy tools.json overlay ignored: canonical recommended_tools wins".into());
        } else {
            policy.recommended_tools = overlay.optional;
            changed = true;
        }
    }
    if !overlay.denied.is_empty() {
        if !policy.denied_tools.is_empty() {
            warnings.push("legacy tools.json overlay ignored: canonical denied_tools wins".into());
        } else {
            policy.denied_tools = overlay.denied;
            changed = true;
        }
    }
    if changed {
        warnings.push("legacy tools.json overlay applied".into());
    }
}

/// Verify a path resolves inside `root`. Catches symlink escapes where
/// a file inside the directory points back at the user's home or
/// somewhere else on disk. `canonicalize` resolves all symlinks, so
/// comparing prefixes against the canonicalized root is the reliable
/// check.
fn ensure_within_root(path: &Path, root: &Path) -> IntentResult<()> {
    let canon = std::fs::canonicalize(path).map_err(|error| {
        IntentError::Invalid(format!("cannot canonicalize `{}`: {error}", path.display()))
    })?;
    if !canon.starts_with(root) {
        return Err(IntentError::Invalid(format!(
            "path `{}` escapes root `{}`",
            path.display(),
            root.display()
        )));
    }
    Ok(())
}

/// Parse a `default_mode` string into a [`LoopKind`]. Case-insensitive.
/// `None` and the empty string both fall back to [`LoopKind::Ask`].
fn parse_loop_kind(raw: Option<&str>) -> IntentResult<LoopKind> {
    let Some(s) = raw else {
        return Ok(LoopKind::Ask);
    };
    if s.is_empty() {
        return Ok(LoopKind::Ask);
    }
    match s.to_ascii_lowercase().as_str() {
        "ask" => Ok(LoopKind::Ask),
        "edit" => Ok(LoopKind::Edit),
        "agent" => Ok(LoopKind::Agent),
        "plan" => Ok(LoopKind::Plan),
        other => Err(IntentError::Invalid(format!(
            "unknown default_mode `{other}` (expected ask|edit|agent|plan)"
        ))),
    }
}

/// Resolve the canonical id: prefer `meta_id` when non-empty; otherwise
/// fall back to the directory name. Emits a warning when the two
/// disagree.
fn pick_id(meta_id: String, dir_name: String) -> (String, Option<String>) {
    let meta_trimmed = meta_id.trim().to_owned();
    if meta_trimmed.is_empty() {
        return (dir_name, None);
    }
    if !dir_name.is_empty() && meta_trimmed != dir_name {
        let warn = format!(
            "meta id `{meta_trimmed}` differs from directory name `{dir_name}`; using meta"
        );
        return (meta_trimmed, Some(warn));
    }
    (meta_trimmed, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn write(dir: &Path, name: &str, body: &str) {
        std::fs::write(dir.join(name), body).unwrap();
    }

    fn write_meta(dir: &Path, body: serde_json::Value) {
        write(dir, META_FILE, &serde_json::to_string(&body).unwrap());
    }

    #[test]
    fn parses_canonical_meta_with_all_fields() {
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("workspace-review");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(
            &intent_dir,
            json!({
                "id": "workspace-review",
                "name": "Workspace Review",
                "description": "Audit recent workspace changes",
                "aliases": ["wr", "wrev"],
                "category": "review",
                "tags": ["workspace", "audit"],
                "intent": {
                    "max_tool_iterations": 30,
                    "default_mode": "Plan",
                    "termination_signal": "audit_complete"
                },
                "tools": {
                    "required_tools": ["read_file", "grep_search"],
                    "recommended_tools": ["get_errors"],
                    "denied_tools": ["apply_patch", "run_in_terminal"],
                    "tool_permissions": {
                        "file_read": true,
                        "file_write": false,
                        "bash_execution": false,
                        "network_access": false
                    }
                }
            }),
        );
        write(&intent_dir, PROMPT_FILE, "You review code.\n");
        let pkg = normalize_intent_dir(&intent_dir).unwrap();
        assert_eq!(pkg.id, "workspace-review");
        assert_eq!(pkg.name, "Workspace Review");
        assert_eq!(pkg.description, "Audit recent workspace changes");
        assert_eq!(pkg.aliases, vec!["wr", "wrev"]);
        assert_eq!(pkg.category.as_deref(), Some("review"));
        assert_eq!(pkg.tags, vec!["workspace", "audit"]);
        assert_eq!(pkg.loop_kind, LoopKind::Plan);
        assert_eq!(pkg.max_iterations, 30);
        assert_eq!(pkg.termination_signal.as_deref(), Some("audit_complete"));
        assert_eq!(
            pkg.policy.required_tools,
            vec!["read_file".to_string(), "grep_search".to_string()]
        );
        assert_eq!(pkg.policy.recommended_tools, vec!["get_errors".to_string()]);
        assert_eq!(
            pkg.policy.denied_tools,
            vec!["apply_patch".to_string(), "run_in_terminal".to_string()]
        );
        assert!(pkg.policy.permissions.file_read);
        assert!(!pkg.policy.permissions.file_write);
        assert!(!pkg.policy.permissions.bash_execution);
        assert!(!pkg.policy.permissions.network_access);
        assert_eq!(pkg.system_prompt, "You review code.\n");
    }

    #[test]
    fn parses_legacy_meta_with_tools_json_overlay() {
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("review");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(
            &intent_dir,
            json!({
                "id": "review",
                "description": "Code review",
                "loopKind": "agent",
                "inputs": {"type": "object"}
            }),
        );
        write(&intent_dir, PROMPT_FILE, "You review code.\n");
        write(
            &intent_dir,
            TOOLS_FILE,
            r#"{
                "required": ["read_file", "grep_search"],
                "optional": ["get_errors"],
                "denied": ["run_in_terminal"]
            }"#,
        );
        let pkg = normalize_intent_dir(&intent_dir).unwrap();
        assert_eq!(pkg.id, "review");
        assert_eq!(pkg.name, "review");
        assert_eq!(pkg.description, "Code review");
        assert_eq!(pkg.loop_kind, LoopKind::Agent);
        assert_eq!(pkg.max_iterations, 25);
        assert!(pkg.termination_signal.is_none());
        assert_eq!(
            pkg.policy.required_tools,
            vec!["read_file".to_string(), "grep_search".to_string()]
        );
        assert_eq!(pkg.policy.recommended_tools, vec!["get_errors".to_string()]);
        assert_eq!(pkg.policy.denied_tools, vec!["run_in_terminal".to_string()]);
        assert!(pkg
            .warnings
            .iter()
            .any(|w| w.contains("legacy tools.json overlay applied")));
    }

    #[test]
    fn canonical_tools_win_over_legacy_overlay() {
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("audit");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(
            &intent_dir,
            json!({
                "id": "audit",
                "tools": {
                    "required_tools": ["canonical_tool"],
                    "denied_tools": ["apply_patch"]
                }
            }),
        );
        write(&intent_dir, PROMPT_FILE, "x");
        write(
            &intent_dir,
            TOOLS_FILE,
            r#"{
                "required": ["legacy_tool"],
                "denied": ["legacy_denied"]
            }"#,
        );
        let pkg = normalize_intent_dir(&intent_dir).unwrap();
        // canonical wins for both required and denied.
        assert_eq!(
            pkg.policy.required_tools,
            vec!["canonical_tool".to_string()]
        );
        assert_eq!(pkg.policy.denied_tools, vec!["apply_patch".to_string()]);
        // canonical-wins warning is recorded.
        assert!(pkg
            .warnings
            .iter()
            .any(|w| w.contains("canonical required_tools wins")));
        assert!(pkg
            .warnings
            .iter()
            .any(|w| w.contains("canonical denied_tools wins")));
        // No "applied" warning — nothing was actually applied.
        assert!(!pkg
            .warnings
            .iter()
            .any(|w| w.contains("legacy tools.json overlay applied")));
    }

    #[test]
    fn default_mode_case_insensitive_and_invalid_rejected() {
        // "Plan" capital, "agent" lower — both accepted.
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("mixed");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(
            &intent_dir,
            json!({
                "id": "mixed",
                "intent": {"default_mode": "Plan"}
            }),
        );
        write(&intent_dir, PROMPT_FILE, "x");
        let pkg = normalize_intent_dir(&intent_dir).unwrap();
        assert_eq!(pkg.loop_kind, LoopKind::Plan);

        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("lower");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(
            &intent_dir,
            json!({
                "id": "lower",
                "intent": {"default_mode": "agent"}
            }),
        );
        write(&intent_dir, PROMPT_FILE, "x");
        let pkg = normalize_intent_dir(&intent_dir).unwrap();
        assert_eq!(pkg.loop_kind, LoopKind::Agent);

        // Invalid value rejected.
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("bogus");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(
            &intent_dir,
            json!({
                "id": "bogus",
                "intent": {"default_mode": "nope"}
            }),
        );
        write(&intent_dir, PROMPT_FILE, "x");
        let err = normalize_intent_dir(&intent_dir).unwrap_err();
        assert!(matches!(err, IntentError::Invalid(_)));
        assert!(format!("{err}").contains("unknown default_mode"));
    }

    #[test]
    fn tool_permissions_default_to_false_when_missing() {
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("permless");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(
            &intent_dir,
            json!({
                "id": "permless",
                "tools": {
                    "required_tools": ["read_file"]
                }
            }),
        );
        write(&intent_dir, PROMPT_FILE, "x");
        let pkg = normalize_intent_dir(&intent_dir).unwrap();
        assert!(!pkg.policy.permissions.file_read);
        assert!(!pkg.policy.permissions.file_write);
        assert!(!pkg.policy.permissions.bash_execution);
        assert!(!pkg.policy.permissions.network_access);
    }

    #[test]
    fn meta_id_differs_from_dir_name_emits_warning() {
        let dir = tempdir().unwrap();
        let intent_dir = dir.path().join("directory-name");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(
            &intent_dir,
            json!({
                "id": "meta-id",
                "intent": {"default_mode": "ask"}
            }),
        );
        write(&intent_dir, PROMPT_FILE, "x");
        let pkg = normalize_intent_dir(&intent_dir).unwrap();
        assert_eq!(pkg.id, "meta-id");
        assert!(pkg
            .warnings
            .iter()
            .any(|w| w.contains("meta id") && w.contains("differs from directory name")));
    }

    #[test]
    fn symlink_escape_is_rejected() {
        // Create an intent dir whose `system-prompt.md` is a symlink
        // pointing outside it — the loader must reject the path.
        let root = tempdir().unwrap();
        let outside = root.path().join("outside.md");
        std::fs::write(&outside, "secret outside content").unwrap();

        let intent_dir = root.path().join("escape");
        std::fs::create_dir(&intent_dir).unwrap();
        write_meta(&intent_dir, json!({"id": "escape"}));
        // Replace the prompt with a symlink pointing outside.
        let prompt_link = intent_dir.join(PROMPT_FILE);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &prompt_link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&outside, &prompt_link).unwrap();

        let err = normalize_intent_dir(&intent_dir).unwrap_err();
        match err {
            IntentError::Invalid(msg) => assert!(
                msg.contains("escapes root") || msg.contains("canonicalize"),
                "unexpected error message: {msg}"
            ),
            other => panic!("expected Invalid, got {other:?}"),
        }
    }
}
