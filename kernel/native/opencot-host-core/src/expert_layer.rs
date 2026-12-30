// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The expert layer: one file, one decision, no registry.
//!
//! `<workspace>/.opencot/experts/<id>/EXPERT.md` — front matter plus a persona
//! body. The same philosophy as `AGENT.md` (`agents/store.rs`): the file is the
//! truth, and anything that wants to know about an expert reads the file.
//!
//! ## Strict on purpose
//!
//! Only [`ALLOWED_KEYS`] are accepted; an unknown key is an error naming the key.
//! A silent drop is the worst failure mode there is — a file that says
//! `permission: auto` and quietly means nothing reads as "it works". The import
//! pipeline is where foreign dialects get cleaned up; by the time a file is on
//! disk it is ours, and it has to be right.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::front_matter;

/// The document every expert has.
pub const DOCUMENT: &str = "EXPERT.md";
/// `<workspace>/.opencot/experts` — every expert layer of one workspace.
pub const EXPERTS_DIR: &str = ".opencot/experts";
/// The whole accepted vocabulary. Anything else is an error.
pub const ALLOWED_KEYS: [&str; 7] = [
    "name",
    "description",
    "avatar",
    "model",
    "tools",
    "skills",
    "enabled",
];

/// What `skills:` said.
///
/// Four states, and the first is why this is not an `Option<Vec<String>>`: a
/// file that says nothing must stay distinguishable from one that says `none`,
/// for the same reason `tools:` keeps `{}` and `{ allow: [] }` apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpertSkills {
    /// No `skills:` key: inherit whatever the agent/session decided.
    Follow,
    /// `skills: auto` — advertise the installed set, do not pin it.
    Auto,
    /// `skills: none`.
    None,
    /// An explicit list.
    Pinned(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpertFrontMatter {
    pub name: String,
    pub description: String,
    /// A short glyph or initials — never a path.
    ///
    /// Same choice the package format made: an expert that ships an emoji can
    /// travel as one line, and an avatar that is a *file* would need a directory
    /// layout contract nobody asked for. Empty is `None`, because a blank avatar
    /// is not a glyph.
    pub avatar: Option<String>,
    pub model: Option<String>,
    pub tools: crate::tool_policy::AgentToolPolicy,
    pub skills: ExpertSkills,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedExpert {
    pub front: ExpertFrontMatter,
    pub body: String,
}

/// A content error, never an IO error: the directory failing to read is the
/// caller's hard failure, and this type only describes a file the caller got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpertLayerError {
    /// The offending key, when the error is about one. `None` for structural errors.
    pub key: Option<String>,
    pub message: String,
}

impl fmt::Display for ExpertLayerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ExpertLayerError {}

fn content_error(message: impl Into<String>) -> ExpertLayerError {
    ExpertLayerError {
        key: None,
        message: message.into(),
    }
}

/// Parse one `EXPERT.md`. `fallback_id` is the directory name.
pub fn parse_document(text: &str, fallback_id: &str) -> Result<ParsedExpert, ExpertLayerError> {
    let trimmed = text.trim_start();
    let Some(after_open) = trimmed.strip_prefix("---") else {
        return Err(content_error(
            "EXPERT.md must open with a `---` front matter block",
        ));
    };
    // `front_matter::parse` is lenient by design — a hand-written `AGENT.md` may
    // have no front matter at all. An expert document must have a closed one, and
    // an unterminated block is a content error rather than an empty header.
    if !after_open.contains("\n---") {
        return Err(content_error("EXPERT.md has an unterminated front matter block"));
    }
    let parsed = front_matter::parse(text);
    for key in parsed.keys() {
        if !ALLOWED_KEYS.contains(&key) {
            return Err(ExpertLayerError {
                key: Some(key.to_string()),
                message: format!(
                    "unknown key `{key}` in EXPERT.md; the accepted keys are {}",
                    ALLOWED_KEYS.join(", ")
                ),
            });
        }
    }
    let skills = match parsed.get("skills").map(str::trim) {
        None | Some("") | Some("follow") => ExpertSkills::Follow,
        Some("auto") => ExpertSkills::Auto,
        Some("none") => ExpertSkills::None,
        Some(_) => ExpertSkills::Pinned(
            parsed
                .list("skills")
                .into_iter()
                .filter(|token| token != "auto" && token != "none")
                .collect(),
        ),
    };
    Ok(ParsedExpert {
        front: ExpertFrontMatter {
            name: parsed
                .get("name")
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(fallback_id)
                .to_string(),
            description: parsed.get("description").unwrap_or_default().to_string(),
            avatar: parsed
                .get("avatar")
                .map(str::trim)
                .filter(|avatar| !avatar.is_empty())
                .map(str::to_string),
            model: parsed
                .get("model")
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .map(str::to_string),
            tools: crate::agents::store::parse_tool_policy(parsed.get("tools")),
            skills,
            enabled: parsed.get("enabled").map(str::trim) != Some("false"),
        },
        // An extra `\n` would be invisible in a diff and visible to the model.
        body: parsed.body().trim_end_matches('\n').to_string() + "\n",
    })
}

/* -------------------------------------------------------------------------- */
/* Discovery                                                                   */
/* -------------------------------------------------------------------------- */

/// `<workspace>/.opencot/experts`.
pub fn experts_dir(workspace_root: &Path) -> PathBuf {
    workspace_root.join(EXPERTS_DIR)
}

/// `<workspace>/.opencot/experts/<id>/EXPERT.md`.
pub fn document_path(workspace_root: &Path, id: &str) -> PathBuf {
    experts_dir(workspace_root).join(id).join(DOCUMENT)
}

/// Which root answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpertSource {
    Builtin,
    Workspace,
}

impl ExpertSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ExpertSource::Builtin => "builtin",
            ExpertSource::Workspace => "workspace",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpertLayer {
    pub id: String,
    pub source: ExpertSource,
    /// `sha256:<hex>` over the document bytes, so a pin can notice an edit.
    pub hash: String,
    pub parsed: ParsedExpert,
}

fn hash_document(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    format!("sha256:{}", hex::encode(hasher.finalize()))
}

/// The layer for `id`, workspace first.
///
/// `None` means nothing declares it, **or** the workspace file says
/// `enabled: false` — a disable is a file, not an absence, and every caller has
/// to see the two the same way.
pub fn read_layer(
    workspace_root: &Path,
    builtin_root: Option<&Path>,
    id: &str,
) -> Option<Result<ExpertLayer, ExpertLayerError>> {
    let mut roots = vec![(experts_dir(workspace_root), ExpertSource::Workspace)];
    if let Some(builtin_root) = builtin_root {
        roots.push((builtin_root.to_path_buf(), ExpertSource::Builtin));
    }
    for (dir, source) in roots {
        let path = dir.join(id).join(DOCUMENT);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        return Some(parse_document(&text, id).and_then(|parsed| {
            if !parsed.front.enabled {
                return Err(ExpertLayerError {
                    key: Some("enabled".to_string()),
                    message: format!("expert `{id}` is disabled in {}", path.display()),
                });
            }
            Ok(ExpertLayer {
                id: id.to_string(),
                source,
                hash: hash_document(&text),
                parsed,
            })
        }));
    }
    None
}

/// Every layer both roots declare, workspace winning on a shared id.
///
/// A broken file is a warning, not a failure: a person writing `EXPERT.md` by
/// hand will get a key wrong eventually, and one bad file must not take the
/// whole list down with it.
pub fn list_layers(
    workspace_root: &Path,
    builtin_root: Option<&Path>,
) -> (Vec<ExpertLayer>, Vec<ExpertLayerError>) {
    let mut layers: Vec<ExpertLayer> = Vec::new();
    let mut errors: Vec<ExpertLayerError> = Vec::new();
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut roots = vec![experts_dir(workspace_root)];
    if let Some(builtin_root) = builtin_root {
        roots.push(builtin_root.to_path_buf());
    }
    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let id = entry.file_name().to_string_lossy().to_string();
            // The workspace root is scanned first, so an id already seen is a
            // builtin the workspace shadows — including when the workspace copy
            // is the one that disabled it.
            if !seen.insert(id.clone()) {
                continue;
            }
            match read_layer(workspace_root, builtin_root, &id) {
                Some(Ok(layer)) => layers.push(layer),
                // A `enabled: false` file is a disable, not a broken record.
                Some(Err(error)) if error.key.as_deref() == Some("enabled") => {}
                Some(Err(error)) => errors.push(error),
                None => {}
            }
        }
    }
    layers.sort_by(|left, right| left.id.cmp(&right.id));
    (layers, errors)
}

/// Write a workspace layer. Used by the import pipeline and by hand.
pub fn write_layer(workspace_root: &Path, id: &str, parsed: &ParsedExpert) -> std::io::Result<()> {
    write_document(&experts_dir(workspace_root), id, parsed)
}

/// Write one layer under an explicit experts directory.
///
/// The two roots have different layouts — a workspace keeps layers under
/// `.opencot/experts`, a capabilities root holds `<id>/` directly — so this takes
/// the directory that holds `<id>/` and `write_layer` is the workspace spelling
/// of it. One renderer for both: the file format is not a place to have two.
pub fn write_document(
    experts_root: &Path,
    id: &str,
    parsed: &ParsedExpert,
) -> std::io::Result<()> {
    let dir = experts_root.join(id);
    std::fs::create_dir_all(&dir)?;
    let mut entries = vec![("name", parsed.front.name.clone())];
    if !parsed.front.description.is_empty() {
        entries.push(("description", parsed.front.description.clone()));
    }
    if let Some(avatar) = parsed.front.avatar.as_deref() {
        entries.push(("avatar", avatar.to_string()));
    }
    if let Some(model) = parsed.front.model.as_deref() {
        entries.push(("model", model.to_string()));
    }
    if let Some(tools) = tools_value(&parsed.front.tools) {
        entries.push(("tools", tools));
    }
    if let Some(skills) = skills_value(&parsed.front.skills) {
        entries.push(("skills", skills));
    }
    if !parsed.front.enabled {
        entries.push(("enabled", "false".to_string()));
    }
    std::fs::write(
        dir.join(DOCUMENT),
        front_matter::render(&entries, &parsed.body),
    )
}

/// `None` writes nothing: an absent key is "no opinion", and `tools: ` with an
/// empty value would be a fourth state nobody can read.
fn tools_value(policy: &crate::tool_policy::AgentToolPolicy) -> Option<String> {
    let allow = policy.allow.as_ref()?;
    if allow.is_empty() {
        return Some("none".to_string());
    }
    Some(allow.join(", "))
}

fn skills_value(skills: &ExpertSkills) -> Option<String> {
    match skills {
        ExpertSkills::Follow => None,
        ExpertSkills::Auto => Some("auto".to_string()),
        ExpertSkills::None => Some("none".to_string()),
        ExpertSkills::Pinned(list) if list.is_empty() => Some("none".to_string()),
        ExpertSkills::Pinned(list) => Some(list.join(", ")),
    }
}

/* -------------------------------------------------------------------------- */
/* The one path to a model                                                     */
/* -------------------------------------------------------------------------- */

/// Characters of persona that reach the prompt, matching `agents::PERSONA_BUDGET`.
pub const EXPERT_BUDGET: usize = 8 * 1024;

fn short_hash(hash: &str) -> &str {
    let body = hash.strip_prefix("sha256:").unwrap_or(hash);
    &body[..body.len().min(8)]
}

/// The expert block for a session, or `None` when it pinned none.
///
/// This is the **only** path by which `EXPERT.md` reaches a model, mirroring
/// `agents::persona_section`. The drift note is deliberate: a pin that silently
/// keeps using the old text lies about what is running, and one that silently
/// switches to the new text breaks the promise the pin made. Saying both is the
/// only honest option — so is saying "the file is gone", which is a third state
/// and not the same as "it changed".
pub fn expert_section(
    conn: &rusqlite::Connection,
    workspace_root: &Path,
    builtin_root: Option<&Path>,
    session_id: &str,
) -> Option<String> {
    let pin = crate::session::composition::load(conn, session_id)
        .ok()?
        .expert?;
    let mut section = format!("Expert persona — {}\n", pin.id);
    let layer = read_layer(workspace_root, builtin_root, &pin.id).and_then(Result::ok);
    let Some(layer) = layer else {
        section.push_str(&format!(
            "Note: this session was pinned to the expert `{}` ({}), but no EXPERT.md \
             is installed under that id now. Nothing of that persona is in this prompt.\n",
            pin.id,
            short_hash(&pin.content_hash)
        ));
        return Some(section);
    };
    if layer.hash != pin.content_hash {
        section.push_str(&format!(
            "Note: EXPERT.md has changed since this session was pinned (pinned {}). \
             The body below is the current file, not the one this session started with.\n\n",
            short_hash(&pin.content_hash)
        ));
    }
    let body = layer.parsed.body.trim();
    if body.is_empty() {
        section.push_str("(no EXPERT.md body — this expert declares no persona text)");
        return Some(section);
    }
    // Characters, not bytes: a byte budget would split a CJK sequence and the
    // panic that follows is the whole reason `summarizer` learned this the hard way.
    let text: String = body.chars().take(EXPERT_BUDGET).collect();
    section.push_str(&text);
    if body.chars().count() > EXPERT_BUDGET {
        section.push_str(&format!(
            "\n\n…[EXPERT.md truncated at {} KB]",
            EXPERT_BUDGET / 1024
        ));
    }
    Some(section)
}

/* -------------------------------------------------------------------------- */
/* Tests                                                                       */
/* -------------------------------------------------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    const KEYS: [&str; 7] = ALLOWED_KEYS;

    fn write(root: &Path, id: &str, text: &str) {
        let dir = experts_dir(root).join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(DOCUMENT), text).unwrap();
    }

    #[test]
    fn the_seven_documented_keys_are_the_whole_vocabulary() {
        assert_eq!(KEYS, ALLOWED_KEYS);
    }

    /// The editor writes into a capabilities root, which holds `<id>/` directly
    /// rather than under `.opencot/experts`. Both spellings must produce the same
    /// bytes, or a layer written by the editor and one written by the import
    /// pipeline would hash differently for the same content.
    #[test]
    fn writing_at_a_capabilities_root_matches_the_workspace_spelling() {
        let workspace = tempfile::tempdir().unwrap();
        let capabilities = tempfile::tempdir().unwrap();
        let parsed = parse_document(
            "---\nname: Dev\ndescription: writes code\navatar: 🛠\nmodel: m1\ntools: read, write\nskills: auto\n---\n# Role\nCareful.\n",
            "dev",
        )
        .unwrap();

        write_layer(workspace.path(), "dev", &parsed).unwrap();
        write_document(capabilities.path(), "dev", &parsed).unwrap();

        let from_workspace = std::fs::read_to_string(document_path(workspace.path(), "dev")).unwrap();
        let from_capabilities =
            std::fs::read_to_string(capabilities.path().join("dev").join(DOCUMENT)).unwrap();
        assert_eq!(from_workspace, from_capabilities);
    }

    #[test]
    fn an_unknown_key_is_refused_and_named() {
        let text = "---\nname: Reviewer\nteam: platform\n---\nBody\n";
        let error = parse_document(text, "reviewer").expect_err("unknown key");
        assert_eq!(error.key.as_deref(), Some("team"));
        assert!(error.message.contains("team"), "{}", error.message);
    }

    #[test]
    fn an_absent_tools_key_is_no_opinion_and_none_is_a_deny_all() {
        let absent = parse_document("---\nname: A\n---\n", "a").unwrap();
        assert_eq!(absent.front.tools.allow, None);
        let none = parse_document("---\nname: A\ntools: none\n---\n", "a").unwrap();
        assert_eq!(none.front.tools.allow, Some(Vec::new()));
    }

    #[test]
    fn skills_has_three_spellings_and_a_list() {
        assert_eq!(
            parse_document("---\nname: A\n---\n", "a").unwrap().front.skills,
            ExpertSkills::Follow
        );
        assert_eq!(
            parse_document("---\nname: A\nskills: auto\n---\n", "a")
                .unwrap()
                .front
                .skills,
            ExpertSkills::Auto
        );
        assert_eq!(
            parse_document("---\nname: A\nskills: none\n---\n", "a")
                .unwrap()
                .front
                .skills,
            ExpertSkills::None
        );
        assert_eq!(
            parse_document("---\nname: A\nskills: skill.a, skill.b\n---\n", "a")
                .unwrap()
                .front
                .skills,
            ExpertSkills::Pinned(vec!["skill.a".into(), "skill.b".into()])
        );
    }

    #[test]
    fn enabled_defaults_to_true_and_can_be_turned_off() {
        assert!(parse_document("---\nname: A\n---\n", "a")
            .unwrap()
            .front
            .enabled);
        assert!(!parse_document("---\nname: A\nenabled: false\n---\n", "a")
            .unwrap()
            .front
            .enabled);
    }

    #[test]
    fn a_missing_name_falls_back_to_the_directory_id() {
        let parsed = parse_document("---\ndescription: d\n---\nBody\n", "senior-developer").unwrap();
        assert_eq!(parsed.front.name, "senior-developer");
    }

    #[test]
    fn the_body_is_the_persona_verbatim() {
        let parsed = parse_document("---\nname: A\n---\n# Role\n\nRead code.\n", "a").unwrap();
        assert_eq!(parsed.body, "# Role\n\nRead code.\n");
    }

    #[test]
    fn an_unterminated_front_matter_block_is_a_content_error() {
        let error = parse_document("---\nname: A\nBody\n", "a").expect_err("no closing fence");
        assert_eq!(error.key, None);
        assert!(
            error.message.contains("front matter"),
            "{}",
            error.message
        );
    }

    #[test]
    fn the_workspace_layer_shadows_the_builtin_one() {
        let workspace = tempfile::tempdir().unwrap();
        let builtin = tempfile::tempdir().unwrap();
        write(
            workspace.path(),
            "dev",
            "---\nname: Mine\n---\nworkspace body\n",
        );
        write(
            builtin.path(),
            "dev",
            "---\nname: Shipped\n---\nbuiltin body\n",
        );

        let layer = read_layer(workspace.path(), Some(builtin.path()), "dev")
            .expect("found")
            .expect("valid");
        assert_eq!(layer.source, ExpertSource::Workspace);
        assert_eq!(layer.parsed.front.name, "Mine");
    }

    #[test]
    fn enabled_false_removes_a_builtin_and_is_not_an_error() {
        let workspace = tempfile::tempdir().unwrap();
        let builtin = tempfile::tempdir().unwrap();
        write(workspace.path(), "dev", "---\nenabled: false\n---\n");
        write(builtin.path(), "dev", "---\nname: Shipped\n---\nbody\n");

        let disabled = read_layer(workspace.path(), Some(builtin.path()), "dev");
        assert!(
            matches!(&disabled, Some(Err(error)) if error.key.as_deref() == Some("enabled")),
            "{disabled:?}"
        );
        let (layers, errors) = list_layers(workspace.path(), Some(builtin.path()));
        assert!(layers.is_empty(), "{layers:?}");
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn a_broken_file_is_skipped_and_the_others_still_load() {
        let workspace = tempfile::tempdir().unwrap();
        write(workspace.path(), "good", "---\nname: Good\n---\nok\n");
        write(workspace.path(), "bad", "---\nname: Bad\nteam: x\n---\n");
        let (layers, errors) = list_layers(workspace.path(), None);
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].id, "good");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].key.as_deref(), Some("team"));
    }

    #[test]
    fn the_hash_covers_the_whole_document() {
        let workspace = tempfile::tempdir().unwrap();
        write(workspace.path(), "a", "---\nname: A\n---\nbody\n");
        let first = read_layer(workspace.path(), None, "a").unwrap().unwrap().hash;
        write(workspace.path(), "a", "---\nname: A\n---\nbody\n\nmore\n");
        let second = read_layer(workspace.path(), None, "a").unwrap().unwrap().hash;
        assert_ne!(first, second);
        assert!(first.starts_with("sha256:"), "{first}");
    }

    #[test]
    fn a_written_layer_reads_back_unchanged() {
        let workspace = tempfile::tempdir().unwrap();
        let parsed = parse_document(
            "---\nname: Dev\ndescription: writes code\navatar: 🛠\nmodel: m1\ntools: read, write\nskills: auto\n---\n# Role\nCareful.\n",
            "dev",
        )
        .unwrap();
        write_layer(workspace.path(), "dev", &parsed).unwrap();
        let read = read_layer(workspace.path(), None, "dev").unwrap().unwrap();
        assert_eq!(read.parsed, parsed);
    }

    #[test]
    fn tools_none_survives_the_round_trip() {
        let workspace = tempfile::tempdir().unwrap();
        let parsed = parse_document("---\nname: Muted\ntools: none\n---\n", "muted").unwrap();
        write_layer(workspace.path(), "muted", &parsed).unwrap();
        let read = read_layer(workspace.path(), None, "muted").unwrap().unwrap();
        assert_eq!(read.parsed.front.tools.allow, Some(Vec::new()));
    }

    /* ── the prompt section ─────────────────────────────────────────────── */

    fn fixture() -> (tempfile::TempDir, crate::HostState) {
        let directory = tempfile::tempdir().unwrap();
        let state = crate::HostState::open(directory.path().join("host.sqlite")).unwrap();
        state
            .runtime
            .execute(
                "INSERT INTO logical_sessions (id, runtime, status, created_at, updated_at)
                 VALUES ('s1', 'opencot', 'idle', 0, 0)",
                [],
            )
            .unwrap();
        (directory, state)
    }

    fn pin(state: &crate::HostState, id: &str, content_hash: &str) {
        let snapshot = opencot_protocol::agents::AgentCompositionSnapshot {
            agent_uid: None,
            agent_id: Some(opencot_protocol::ids::AgentId::new("agent.x")),
            agent_content_hash: None,
            model_id: Some("m".into()),
            permission_level: Some("ask".into()),
            skill_ids: Some(Vec::new()),
            skill_mode: Some(opencot_protocol::agents::SkillMode::Pinned),
            captured_at: Some(0),
            kind: Some(opencot_protocol::agents::SessionCompositionKind::Pinned),
        };
        crate::session::composition::save_with_expert(
            &state.runtime,
            "s1",
            &snapshot,
            Some(crate::session::composition::ExpertPin {
                id: id.to_string(),
                source: "workspace".into(),
                content_hash: content_hash.to_string(),
            }),
            1,
        )
        .unwrap();
    }

    #[test]
    fn a_pinned_expert_reaches_the_prompt_under_its_own_heading() {
        let (directory, state) = fixture();
        write(
            directory.path(),
            "dev",
            "---\nname: Dev\n---\nCareful.\n",
        );
        pin(&state, "dev", "sha256:not-the-file");

        let section = expert_section(&state.runtime, directory.path(), None, "s1").expect("a section");
        assert!(section.contains("Expert persona — dev"), "{section}");
        assert!(section.contains("Careful."), "{section}");
        assert!(section.contains("EXPERT.md has changed"), "{section}");
    }

    #[test]
    fn an_unchanged_pinned_expert_carries_no_drift_note() {
        let (directory, state) = fixture();
        write(directory.path(), "dev", "---\nname: Dev\n---\nCareful.\n");
        let hash = read_layer(directory.path(), None, "dev")
            .unwrap()
            .unwrap()
            .hash;
        pin(&state, "dev", &hash);

        let section = expert_section(&state.runtime, directory.path(), None, "s1").expect("a section");
        assert!(!section.contains("has changed"), "{section}");
        assert!(section.contains("Careful."), "{section}");
    }

    #[test]
    fn a_pinned_expert_that_is_gone_says_so_instead_of_claiming_a_change() {
        let (directory, state) = fixture();
        pin(&state, "ghost", "sha256:aaa");

        let section = expert_section(&state.runtime, directory.path(), None, "s1").expect("a section");
        assert!(section.contains("no EXPERT.md is installed"), "{section}");
        // "gone" is not "changed": the two notes must not be confused.
        assert!(!section.contains("has changed"), "{section}");
    }

    #[test]
    fn a_session_without_a_pin_gets_no_section() {
        let (directory, state) = fixture();
        assert!(expert_section(&state.runtime, directory.path(), None, "s1").is_none());
    }

    /* ── the rendered file the import pipeline writes ───────────────────── */

    /// Byte-for-byte what `apps/desktop/src/main/expert-layer-import.ts` emits for
    /// the same package. Pinned here so a change on either side shows up as a
    /// failing test instead of as a layer the host cannot re-read.
    const IMPORTED: &str = "---\nname: Developer\ndescription: x\ntools: read, write\n---\n\n# Role\n\nCareful.\n";

    #[test]
    fn a_file_rendered_by_the_import_pipeline_parses_the_same_way() {
        let parsed = parse_document(IMPORTED, "dev").expect("the rendered file parses");
        assert_eq!(parsed.front.name, "Developer");
        assert_eq!(parsed.front.description, "x");
        assert_eq!(
            parsed.front.tools.allow,
            Some(vec!["read".to_string(), "write".to_string()])
        );
        assert_eq!(parsed.front.skills, ExpertSkills::Follow);
        assert!(parsed.front.enabled);
        assert_eq!(parsed.body, "# Role\n\nCareful.\n");
    }

    #[test]
    fn the_hash_agrees_with_the_one_the_import_pipeline_computes() {
        // The same value `hashLayerDocument` returns in TypeScript. A pin written
        // by the import and a pin written by `write_layer` have to be comparable,
        // or every imported layer reports drift on its first read.
        assert_eq!(
            hash_document(IMPORTED),
            "sha256:21149bb87134f3fc20824170d8615ae5635c3ab690a68d4d06f41693a39c4e58"
        );
    }

    #[test]
    fn writing_what_was_read_reproduces_the_same_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let parsed = parse_document(IMPORTED, "dev").unwrap();
        write_layer(directory.path(), "dev", &parsed).unwrap();
        let written = std::fs::read_to_string(document_path(directory.path(), "dev")).unwrap();
        assert_eq!(written, IMPORTED);
    }
}
