// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! What a session's pin actually contributes to the run it is about to take.
//!
//! A composition snapshot is recorded so that a session can be reconstructed
//! from it. Recording is not the same as obeying, and for a while this host did
//! only the first: the pin was read by the RPC surface and by the persona
//! lookup, so a session that pinned `modelId: "deepseek-chat"` and a set of
//! `skillIds` still ran on whatever model the composer passed and with no
//! skills at all. A pin nothing acts on is decoration — the session claims one
//! identity on the wire and executes another.
//!
//! [`resolve`] is the single place that turns a pin into run inputs, so the
//! precedence is stated once instead of at each of the four spawn sites:
//!
//!   1. A model named by the caller wins. The user picked it for *this* turn,
//!      and a per-turn choice the pin could veto is not a choice.
//!   2. Otherwise the session's pinned `modelId` wins.
//!   3. Otherwise the host default — `None`, which the provider layer already
//!      resolves against the configured registry.
//!
//! A `legacy` session has no pin, so it gets nothing from this module: the
//! caller's model, the caller's metadata, no skills. It must not acquire an
//! identity it never recorded.
//!
//! ## Why the permission level is recorded here but applied elsewhere
//!
//! `permission_level` is the session's approval level — the same scale as the
//! picker in the session bar (`ask` / `accept-edits` / `auto` / `plan`). It is
//! **not** overridden per run, and that is deliberate: an approval setting is a
//! live choice. The agent's level seeds the conversation when the session is
//! created (the IPC layer passes it to `session.create`), and the person can
//! change it afterwards like any other conversation setting.
//!
//! So the pin records the level the session *started* with, which is what makes
//! a later drift visible — "this conversation began at `ask` and is now `auto`"
//! is a fact worth being able to read. Overriding it here instead would take the
//! picker away from the person using it.
//!
//! The field used to be called `tool_policy_hash`, named a policy this host had
//! no resolver for, and did nothing at all. It is now a value with a meaning and
//! one place that applies it.

use crate::HostState;
use opencot_protocol::agents::AgentCompositionSnapshot;
use serde_json::Value;

/// The inputs a run takes from its session's pin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedRun {
    /// The model the run should dispatch on. `None` means "let the provider
    /// layer resolve the host default", which is what a legacy session gets.
    pub model: Option<String>,
    /// The metadata the prompt assembler should read. Identical to what the
    /// caller passed unless the pin contributed skills.
    pub metadata: Option<Value>,
}

/// Resolve the model and prompt metadata a run should use for `session_id`.
pub fn resolve(
    state: &HostState,
    session_id: Option<&str>,
    requested_model: Option<&str>,
    metadata: Option<&Value>,
    builtin_intents: &[(String, String)],
) -> PinnedRun {
    let caller_model = requested_model.and_then(text).map(str::to_owned);
    /*
     * 输入框里那个技能选择器给出的这一轮选择。
     *
     * 读不到/形状不对就当没写：这是渲染层的一个可选字段，一个坏字段不该让整轮
     * 跑不起来（agent 的 pin 仍然成立）。MCP 那边是"拒绝非法策略"，区别在于
     * 那个策略决定工具权限；这里最坏的结果只是少列几行技能。
     */
    let policy = match opencot_protocol::commands::skill_policy_from_metadata(metadata) {
        Ok(policy) => policy,
        Err(error) => {
            tracing::warn!(error = %error, "ignoring an invalid skill selection on this run");
            None
        }
    };
    // A session with no pin changes nothing about the *identity* of the run — no
    // model, no skill list. The mounted intents are the exception: a session
    // with no agent has expressed no opinion, and the default card is what "no
    // opinion" means, so the manifest is folded in here too.
    let unpinned = || {
        // An explicit selection applies to an unpinned session too — that is the
        // common case for the composer picker (no agent = nothing pinned, so the
        // picker is the only thing that decides what the run may use).
        let base = match &policy {
            Some(policy) => with_run_skill_policy(state, metadata, policy),
            None => metadata.cloned(),
        };
        PinnedRun {
            model: caller_model.clone(),
            metadata: with_intent_manifest(
                state,
                metadata,
                &base,
                None,
                None,
                session_id,
                builtin_intents,
            ),
        }
    };
    let Some(session_id) = session_id else {
        return unpinned();
    };
    let stored = match crate::session::composition::load(&state.runtime, session_id) {
        Ok(stored) => stored,
        Err(error) => {
            // An unreadable pin is not a licence to invent one. Running on the
            // caller's values is the only honest answer available here, and the
            // failure is named rather than swallowed.
            tracing::warn!(
                session_id,
                error = %error,
                "could not read the session composition; running without its pin"
            );
            return unpinned();
        }
    };
    if !stored.snapshot.is_pinned() {
        return unpinned();
    }
    // Read before the snapshot is moved: the card pin lives beside it, not
    // inside it (the wire snapshot is shared with callers that must keep
    // round-tripping).
    let pinned_card = stored.intent_card.clone();
    let AgentCompositionSnapshot {
        agent_id,
        model_id,
        permission_level: _recorded_level,
        skill_ids,
        skill_mode,
        ..
    } = stored.snapshot;

    let auto = skill_mode.unwrap_or_default() == opencot_protocol::agents::SkillMode::Auto;
    let mut pinned_skills: Vec<String> = Vec::new();
    for id in skill_ids.into_iter().flatten() {
        let id = id.as_str().trim();
        if !id.is_empty() && !pinned_skills.iter().any(|existing| existing == id) {
            pinned_skills.push(id.to_owned());
        }
    }
    // Read the catalog when a pin names something, and always in `auto` — that
    // mode exists precisely to advertise the whole set instead of a chosen
    // subset, so it has nothing to say without it. An explicit selection reads
    // its own copy (with_run_skill_policy), because it answers to the user
    // rather than to this pin.
    let records = if policy.is_some() || (pinned_skills.is_empty() && !auto) {
        Vec::new()
    } else {
        match crate::skill_store::list_records(&state.runtime) {
            Ok(records) => records,
            Err(error) => {
                // Failing the run over a missing skill description would be
                // worse than running with unexpanded ids, which `skill_line`
                // renders as an explicit gap.
                tracing::warn!(
                    session_id,
                    error = %error,
                    "could not read the skill catalog; skill ids stay unexpanded"
                );
                Vec::new()
            }
        }
    };
    // `auto` no longer turns the catalog into "pinned" ids.
    //
    // It used to, and that was the mechanism behind the five-kilobyte prompt:
    // every installed id was treated as if the agent had chosen it, so every one
    // of them rendered a line. `auto` means "the run decides which skill it
    // needs", and the way it decides is `skill_list` + `skill_load` — the note
    // `with_pinned_skills` writes carries the count so the catalog is still
    // discoverable, just not paid for up front.

    let merged = match &policy {
        Some(policy) => with_run_skill_policy(state, metadata, policy),
        None => with_pinned_skills(&records, metadata, &pinned_skills, auto),
    };
    let pinned_model = model_id.as_deref().and_then(text).map(str::to_owned);
    let resolved_model = caller_model.clone().or_else(|| pinned_model.clone());
    let with_intents = with_intent_manifest(
        state,
        metadata,
        &merged,
        agent_id.as_ref().map(|id| id.as_str()),
        pinned_card.as_ref(),
        Some(session_id),
        builtin_intents,
    );
    // The set this agent may switch between, and the model this turn actually
    // uses. Both are read here because this is the one place that has the pin
    // (which agent) and the resolution (which model won) in hand; a prompt
    // builder that re-derived either would be a second opinion about the same
    // run.
    let with_models = with_model_choice(
        state,
        with_intents,
        agent_id.as_ref().map(|id| id.as_str()),
        resolved_model.as_deref(),
        Some(session_id),
    );
    PinnedRun {
        model: resolved_model,
        metadata: with_models,
    }
}

/// Fold the agent's model list into the prompt metadata.
///
/// Only when the agent actually has a choice: one model (or none) adds nothing
/// a prompt should pay for. The agent is read from its file rather than its row
/// so an edit takes effect on the next turn, exactly like the intent mount.
fn with_model_choice(
    state: &HostState,
    metadata: Option<Value>,
    agent_id: Option<&str>,
    current_model: Option<&str>,
    session_id: Option<&str>,
) -> Option<Value> {
    let Some(agent_id) = agent_id.filter(|id| !id.trim().is_empty()) else {
        return metadata;
    };
    // Agent ids are `(workspace_id, id)`: several repositories can each own an
    // `agent.ws-reviewer`. Looking the row up by id alone picked whichever
    // repository happened to come first, so a session could be advertised the
    // *other* repo's model list (and have it refuse the switch this repo's
    // list allows). The session knows its workspace; use it.
    let Some(session_id) = session_id else {
        return metadata;
    };
    let workspace_id: Option<String> = state
        .runtime
        .query_row(
            "SELECT workspace_id FROM logical_sessions WHERE id = ?1",
            [session_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten()
        .filter(|id| !id.trim().is_empty());
    let Some(workspace_id) = workspace_id else {
        return metadata;
    };
    let root: Option<String> = state
        .runtime
        .query_row(
            "SELECT root_path FROM workspaces WHERE id = ?1",
            [workspace_id.as_str()],
            |row| row.get::<_, String>(0),
        )
        .ok();
    let Some(root) = root else {
        return metadata;
    };
    let Ok(Some(agent)) = crate::agents::get(
        &state.runtime,
        workspace_id.as_str(),
        std::path::Path::new(&root),
        agent_id,
    ) else {
        return metadata;
    };
    let models = agent.models_it_may_use();
    if models.len() < 2 {
        return metadata;
    }
    let mut effective = match metadata {
        Some(Value::Object(object)) => Value::Object(object),
        _ => Value::Object(serde_json::Map::new()),
    };
    if let Some(object) = effective.as_object_mut() {
        object.insert("models".to_owned(), serde_json::json!(models));
        if let Some(current) = current_model.filter(|value| !value.trim().is_empty()) {
            object.insert("modelNow".to_owned(), serde_json::json!(current));
        }
    }
    Some(effective)
}

/// One entry of the mounted list, before it is rendered.
#[derive(Clone)]
struct SetMemberLine {
    id: String,
    description: String,
}

/// What one line of the mounted-intent list says.
///
/// The id comes first, because that is the token a model would name when asked
/// what it can do; a bare description reads as prose and gets ignored.
fn intent_line(id: &str, description: &str) -> String {
    let description = description.trim();
    if description.is_empty() {
        id.to_owned()
    } else {
        format!("{id} - {description}")
    }
}

/// Add the mounted card's manifest to the prompt metadata.
///
/// The body is deliberately **not** injected. A card is the 19 shipped intents;
/// inlining their system prompts would put roughly ten thousand tokens into
/// every request, whether or not this turn is a review. So the prompt carries
/// the list — id plus one line — and the full text is something the model asks
/// for.
///
/// Where the pin comes from, in order:
///
///   1. the session composition (`intent_card`), which is what a pinned session
///      recorded and therefore what it must keep using;
///   2. the agent's own `AGENT.md`, for a session that predates the pin — the
///      same file the editor writes, so an edit takes effect on the next session
///      without a second source of truth.
///
/// `Follow` mounts the shipped intents — they are Rust constants, so the caller
/// hands their `(id, description)` pairs in rather than this module reaching for
/// a registry it has no business knowing about. `Off` mounts nothing, and that
/// difference is the whole reason the field has three states.
fn with_intent_manifest(
    state: &HostState,
    caller: Option<&Value>,
    merged: &Option<Value>,
    agent_id: Option<&str>,
    pinned: Option<&opencot_protocol::agents::IntentCardPin>,
    session_id: Option<&str>,
    builtin_intents: &[(String, String)],
) -> Option<Value> {
    use opencot_protocol::agents::IntentMount;

    let Some(workspace_id) = caller
        .and_then(|value| value.get("workspaceId"))
        .or_else(|| {
            caller
                .and_then(|value| value.get("context"))
                .and_then(|context| context.get("workspaceId"))
        })
        .and_then(Value::as_str)
    else {
        return merged.clone();
    };
    let root = workspace_root(state, workspace_id);

    // The session's own pin wins: it is what this conversation started on, and a
    // later edit to the agent must not rewrite that. A session created before
    // the pin column existed has none, and falls back to the file — the same
    // file the editor writes, so an edit takes effect on the next session. A
    // session with no agent at all has expressed no opinion, which is `Follow`.
    let mount = match pinned {
        Some(pin) => IntentMount::Card {
            card_id: pin.card_id.clone(),
            version: pin.version,
        },
        None => match (agent_id, root.as_deref()) {
            (Some(agent_id), Some(root)) => {
                crate::agents::read_intent_mount(root, agent_id).unwrap_or(IntentMount::Follow)
            }
            // No agent is the common case for a plain chat, and it is exactly
            // the case the default card exists for.
            (None, _) => IntentMount::Follow,
            (Some(_), None) => return merged.clone(),
        },
    };

    // `Follow` mounts the shipped intents: they are Rust constants, so the
    // caller hands their `(id, description)` pairs in rather than this module
    // reaching for a registry it has no business knowing about. `Off` mounts
    // nothing, which is exactly the difference between the two states.
    // The key the enablement rows are stored under: the card's id, or `default`
    // for the shipped built-ins (which have no card directory — the same id
    // `intent_load` reports when it serves one of them). Read before the match
    // because `mount` is moved into it.
    let card_key = match &mount {
        IntentMount::Card { card_id, .. } => card_id.clone(),
        _ => "default".to_owned(),
    };
    let (members, heading) = match mount {
        IntentMount::Off => return merged.clone(),
        IntentMount::Follow => {
            if builtin_intents.is_empty() {
                return merged.clone();
            }
            let lines: Vec<SetMemberLine> = builtin_intents
                .iter()
                .map(|(id, description)| SetMemberLine { id: id.clone(), description: description.clone() })
                .collect();
            (lines, format!("default ({} built-in)", builtin_intents.len()))
        }
        IntentMount::Card { card_id, version } => {
            let Some(root) = root.as_deref() else {
                return merged.clone();
            };
            let sets_root = root.join(".opencot");
            let members = match version.filter(|value| *value > 0) {
                Some(exact) => crate::intent_set::read_version(&sets_root, &card_id, exact)
                    .map(|draft| draft.members)
                    .or_else(|_| {
                        crate::intent_set::read_set(&sets_root, &card_id).map(|draft| draft.members)
                    }),
                None => crate::intent_set::read_set(&sets_root, &card_id).map(|draft| draft.members),
            };
            let Ok(members) = members else {
                // A card that is gone must not take the run down: the agent still
                // has a persona and a model, and an empty list says "nothing
                // mounted" more honestly than an error the user cannot act on.
                return merged.clone();
            };
            let lines: Vec<SetMemberLine> = members
                .iter()
                .map(|member| SetMemberLine {
                    id: member.intent_id.clone(),
                    description: description_of(&member.meta),
                })
                .collect();
            (
                lines,
                match version {
                    Some(version) => format!("card {card_id} v{version}"),
                    None => format!("card {card_id} (newest build)"),
                },
            )
        }
    };

    // Which of these the run may actually use.
    //
    // The card says what it contains; the enablement rows say what this project
    // or this conversation wants out of it.
    let enabled = crate::intent_enablement::resolve(
        &state.runtime,
        &card_key,
        Some(workspace_id).filter(|value| !value.is_empty()),
        session_id,
    )
    .unwrap_or_default();
    if !enabled.card_allows() {
        // The whole card is switched off at some scope. Nothing is mounted, and
        // that is not a failure: it is the answer to "I do not want these
        // prompts in this project/conversation".
        return merged.clone();
    }
    let kept: Vec<SetMemberLine> = members
        .iter()
        .filter(|member| enabled.allows(&member.id))
        .cloned()
        .collect();
    let muted = members.len() - kept.len();
    if kept.is_empty() && muted > 0 {
        return merged.clone();
    }
    let members = kept;
    // The heading counts what the list holds, not what the card holds. "default
    // (19 built-in)" over eighteen lines is the kind of contradiction a model
    // reports back as a bug — and it is one.
    let heading = if muted == 0 {
        heading
    } else {
        format!("{heading}, {} of {} mounted", members.len(), members.len() + muted)
    };

    let mut effective = match merged {
        Some(Value::Object(object)) => Value::Object(object.clone()),
        _ => Value::Object(serde_json::Map::new()),
    };
    let lines: Vec<String> = members
        .iter()
        .map(|member| intent_line(&member.id, &member.description))
        .collect();
    if let Some(object) = effective.as_object_mut() {
        object.insert("intents".to_owned(), serde_json::json!(lines));
        object.insert("intentsHeading".to_owned(), serde_json::json!(heading));
        // A muted member is named, not silently dropped: "the list is shorter
        // than the card" is exactly the kind of difference a person blames on a
        // bug rather than on a switch they flipped last week.
        let muted_note = match (muted, enabled.decided_by) {
            (0, _) => String::new(),
            (count, Some(scope)) => format!(
                " {count} more are switched off at {} scope, so they are not listed.",
                scope.as_str()
            ),
            (count, None) => format!(" {count} more are switched off."),
        };
        object.insert(
            "intentsNote".to_owned(),
            serde_json::json!(format!(
                "The list above is what this card mounts, one line each. Their full \
                 instructions are not in this prompt - call intent_load with an \
                 intent id to read the one this task needs.{muted_note}"
            )),
        );
    }
    Some(effective)
}

/// The `description` out of a member's `meta.json`, or an empty string.
fn description_of(meta: &str) -> String {
    let Ok(parsed) = serde_json::from_str::<Value>(meta) else {
        return String::new();
    };
    parsed
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn workspace_root(state: &HostState, workspace_id: &str) -> Option<std::path::PathBuf> {
    state
        .runtime
        .query_row(
            "SELECT root_path FROM workspaces WHERE id=?1",
            [workspace_id],
            |row| row.get::<_, String>(0),
        )
        .ok()
        .map(std::path::PathBuf::from)
}

/// The caller's metadata with the pinned skill ids merged in.
///
/// The caller's `Value` is never mutated: one turn's metadata can be reused by
/// the next caller, and a helper that edits its input is a helper whose effect
/// depends on how many times it ran.
/// Resolve a pinned skill id to the line the prompt should carry.
///
/// A `SkillId` is not a skill. `prompt_context` puts every entry of
/// `metadata["skills"]` into the system prompt under a `Skill:` heading, so
/// handing it a bare id produces instructions that read `Skill: skill.diff-review`
/// — a token the model can only guess at. Every id is therefore expanded to its
/// display name and description.
///
/// The lookup is deliberately **unscoped**. A pinned id has to resolve wherever
/// the session is opened from; a scope-relative lookup would make the same
/// session lose a skill by being resumed in a different workspace, which is a
/// silent behaviour change on top of a pin that is supposed to be frozen.
///
/// An id the store has never heard of is not dropped and not invented: it is
/// rendered as an id the host cannot expand, so the model knows a capability was
/// claimed and the operator can see the gap.
fn skill_line(records: &[opencot_protocol::skills::SkillPackageRecord], id: &str) -> String {
    let Some(record) = records.iter().find(|record| record.id.as_str() == id) else {
        return format!("{id} (pinned, but not installed — the host cannot expand this skill)");
    };
    match record.description.as_deref().map(str::trim) {
        Some(description) if !description.is_empty() => {
            format!("{} — {description}", record.display_name.trim())
        }
        _ => record.display_name.trim().to_owned(),
    }
}

fn with_pinned_skills(
    records: &[opencot_protocol::skills::SkillPackageRecord],
    metadata: Option<&Value>,
    pinned: &[String],
    auto: bool,
) -> Option<Value> {
    if pinned.is_empty() && !auto {
        return metadata.cloned();
    }
    let mut effective = match metadata {
        Some(Value::Object(object)) => Value::Object(object.clone()),
        // Anything else is something the prompt assembler cannot read a field
        // out of anyway, so it has no content to preserve.
        _ => Value::Object(serde_json::Map::new()),
    };
    // Pinned skills lead: the prompt keeps only its leading skills
    // (`prompt_context::MAX_SKILLS`), and an identity that a per-turn addition
    // can crowd out is not the identity governing the run.
    //
    // Dedupe is by **id**, not by rendered line. The renderer forwards the same
    // ids it read off the pin, so a line-level comparison would let one skill
    // appear twice the moment a pinned id renders as something other than
    // itself — which is exactly what happens for an id the catalog cannot
    // expand.
    let mut skills: Vec<String> = Vec::with_capacity(pinned.len());
    for id in pinned {
        skills.push(skill_line(records, id));
    }
    // In `auto`, "the catalog" is **not** the list.
    //
    // It used to be: every installed skill, id plus one-line description, in the
    // system prompt of every request. Thirty of them cost five kilobytes a turn
    // whether or not the turn was about to use one, and an agent handed "here is
    // everything you can do" reads it as a menu to work through rather than a
    // place to look when it is stuck. The prompt now carries the count and the
    // name of `skill_list`; a turn that wants the list asks for it.
    //
    // The old comment here is worth keeping in mind, because it is what the
    // count-only version must not regress into: an empty `skills` array with a
    // note saying "the skills above" sent a model looking on disk for skills —
    // they live in the app bundle, the user root and plugin installs, none of
    // them inside the workspace — and it spent twenty turns on `dir`/`find`
    // without answering. So the note names the tool and the number.
    let auto_count = if auto { records.len() } else { 0 };

    for supplied in metadata
        .and_then(|value| value.get("skills"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(text)
    {
        if pinned.iter().any(|id| id == supplied) {
            continue;
        }
        if skills.iter().any(|existing| existing == supplied) {
            continue;
        }
        skills.push(supplied.to_owned());
    }
    if let Some(object) = effective.as_object_mut() {
        object.insert("skills".to_owned(), serde_json::json!(skills));
        if auto {
            object.insert(
                "skillsAuto".to_owned(),
                serde_json::json!(auto_skills_note(auto_count)),
            );
        }
    }
    Some(effective)
}

/// The sentence a run gets instead of a list when it may use any skill.
///
/// Say it, or the model reads the (empty) list as "nothing is installed". In
/// `auto` the run decides which skills matter, and the way it decides is to
/// look — so the note has to name the tool and say how many there are,
/// otherwise the count is invisible and the catalog might as well not exist.
fn auto_skills_note(count: usize) -> String {
    format!(
        "This agent did not pin a skill set. {count} skills are installed and \
         none are listed here: call skill_list to see them (id, name, one-line \
         description, tags), then skill_load with the id of the one this task needs. \
         Do not search the filesystem for skills — they are not inside the workspace."
    )
}

/// Apply the composer's per-run skill selection.
///
/// This is the sibling of [`with_pinned_skills`]: that one answers "what did the
/// *agent* pin", this one answers "what did the *user* tick for this turn". They
/// never both apply — an explicit pick replaces the pin, because a picker whose
/// checkboxes are silently unioned with an invisible list is a picker nobody can
/// reason about.
///
/// `selected` with no ids is honoured as "no skills at all" (`skills` becomes
/// `[]` and no note is written). That state is reachable from the UI by
/// unticking everything, and it must not fall back to the pin.
fn with_run_skill_policy(
    state: &HostState,
    metadata: Option<&Value>,
    policy: &opencot_protocol::commands::SkillRunPolicy,
) -> Option<Value> {
    let records = match crate::skill_store::list_records(&state.runtime) {
        Ok(records) => records,
        Err(error) => {
            // Same trade-off as the pinned path: running with unexpanded ids (an
            // explicit gap) beats failing the turn over a description lookup.
            tracing::warn!(error = %error, "could not read the skill catalog; skill ids stay unexpanded");
            Vec::new()
        }
    };
    let mut effective = match metadata {
        Some(Value::Object(object)) => Value::Object(object.clone()),
        _ => Value::Object(serde_json::Map::new()),
    };
    let mut skills: Vec<String> = Vec::new();
    if policy.mode == opencot_protocol::commands::SkillRunMode::Selected {
        for id in &policy.skill_ids {
            let line = skill_line(&records, id);
            if !skills.iter().any(|existing| existing == &line) {
                skills.push(line);
            }
        }
    }
    // A caller that also supplied rendered lines keeps them; the same dedupe
    // rule as the pinned path so one skill never appears twice.
    for supplied in metadata
        .and_then(|value| value.get("skills"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(text)
    {
        if !skills.iter().any(|existing| existing == supplied) {
            skills.push(supplied.to_owned());
        }
    }
    if let Some(object) = effective.as_object_mut() {
        // The policy is an input, not prompt text: strip it before the prompt
        // assembler sees the metadata.
        object.remove(opencot_protocol::commands::SkillRunPolicy::METADATA_KEY);
        object.insert("skills".to_owned(), serde_json::json!(skills));
        match policy.mode {
            opencot_protocol::commands::SkillRunMode::AllReady => {
                object.insert(
                    "skillsAuto".to_owned(),
                    serde_json::json!(auto_skills_note(records.len())),
                );
            }
            opencot_protocol::commands::SkillRunMode::Selected => {
                // An explicit selection leaves no note behind: keeping the
                // "call skill_list" sentence would advertise a catalog the user
                // just narrowed.
                object.remove("skillsAuto");
            }
        }
    }
    Some(effective)
}

/// Trimmed text, or `None` for blanks. A blank model id or skill id is an
/// absence, not a value.
fn text(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencot_protocol::agents::SessionCompositionKind;
    use opencot_protocol::{AgentMode, ids::SkillId};
    use serde_json::json;

    fn state() -> (HostState, tempfile::TempDir) {
        let directory = tempfile::tempdir().expect("tempdir");
        let state = HostState::open(directory.path().join("runtime.sqlite")).expect("open host");
        (state, directory)
    }

    /// Pin a session the way `agentSession.create` does.
    fn pin(state: &HostState, session_id: &str, model: &str, skills: &[&str]) {
        let snapshot = AgentCompositionSnapshot {
            agent_uid: None,
            agent_id: Some(opencot_protocol::ids::AgentId::new("agent.reviewer")),
            agent_content_hash: Some("sha256:abc".into()),
            model_id: Some(model.into()),
            permission_level: Some("sha256:policy".into()),
            skill_ids: Some(skills.iter().map(|id| SkillId::new(*id)).collect()),
            skill_mode: None,
            captured_at: Some(1),
            kind: Some(SessionCompositionKind::Pinned),
        };
        crate::session::composition::save(&state.runtime, session_id, &snapshot, 1).expect("pin");
    }

    fn composed_prompt(run: &PinnedRun) -> String {
        crate::runtime::prompt_context::compose(
            AgentMode::Agent,
            None,
            None,
            None,
            None,
            run.metadata.as_ref(),
        )
        .0
    }

    /// A member switched off at any scope is not in the manifest.
    ///
    /// The card says what it holds; the enablement rows say what this project or
    /// conversation wants out of it. Both facts have to reach the prompt, or the
    /// switch is a setting that changes nothing.
    #[test]
    fn a_muted_intent_is_not_in_the_manifest() {
        let (state, _directory) = state();
        let builtins = vec![
            ("review".to_owned(), "Plan-only code review".to_owned()),
            ("plan".to_owned(), "Produce an implementation plan".to_owned()),
        ];
        crate::intent_enablement::set(
            &state.runtime,
            crate::intent_enablement::ScopeKind::Workspace,
            "ws-1",
            "default",
            "forbidden",
            false,
            1,
        )
        .unwrap();
        // Not one of the built-ins; the row must not remove anything.
        let run = resolve(&state, None, None, Some(&json!({ "workspaceId": "ws-1" })), &builtins);
        assert_eq!(
            run.metadata.clone().expect("metadata")["intents"]
                .as_array()
                .map(|lines| lines.len()),
            Some(2)
        );

        crate::intent_enablement::set(
            &state.runtime,
            crate::intent_enablement::ScopeKind::Workspace,
            "ws-1",
            "default",
            "review",
            false,
            2,
        )
        .unwrap();
        let run = resolve(&state, None, None, Some(&json!({ "workspaceId": "ws-1" })), &builtins);
        let metadata = run.metadata.clone().expect("metadata");
        let lines: Vec<&str> = metadata["intents"]
            .as_array()
            .expect("lines")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(lines, vec!["plan - Produce an implementation plan"], "{lines:?}");
        // And it says so: a shorter list with no explanation is what a person
        // blames on a bug rather than on a switch they flipped. The heading has
        // to agree with the list, or the model reports the contradiction back.
        let note = metadata["intentsNote"].as_str().unwrap_or_default();
        assert!(note.contains("switched off at workspace scope"), "{note}");
        let heading = metadata["intentsHeading"].as_str().unwrap_or_default();
        assert!(heading.contains("1 of 2 mounted"), "{heading}");
    }

    #[test]
    fn a_session_with_no_agent_gets_the_default_card_manifest() {
        let (state, _directory) = state();
        let builtins = vec![
            ("review".to_owned(), "Plan-only code review".to_owned()),
            ("plan".to_owned(), "Produce an implementation plan".to_owned()),
        ];
        // No session at all: the plain-chat shape.
        let run = resolve(&state, None, None, Some(&json!({ "workspaceId": "ws-1" })), &builtins);
        let metadata = run.metadata.clone().expect("metadata");
        assert_eq!(
            metadata["intents"].as_array().map(|lines| lines.len()),
            Some(2)
        );
        assert_eq!(metadata["intentsHeading"], "default (2 built-in)");
        let prompt = composed_prompt(&run);
        assert!(prompt.contains("## Mounted intents (default (2 built-in))"), "{prompt}");
        assert!(prompt.contains("- review - Plan-only code review"), "{prompt}");
    }

    #[test]
    fn a_pinned_model_beats_the_host_default() {
        let (state, _directory) = state();
        pin(&state, "sess-1", "deepseek-chat", &[]);
        let run = resolve(&state, Some("sess-1"), None, None, &[]);
        assert_eq!(run.model.as_deref(), Some("deepseek-chat"));
    }

    #[test]
    fn an_explicit_per_run_model_beats_the_pin() {
        let (state, _directory) = state();
        pin(&state, "sess-1", "deepseek-chat", &[]);
        assert_eq!(
            resolve(&state, Some("sess-1"), Some("gpt-4o"), None, &[])
                .model
                .as_deref(),
            Some("gpt-4o")
        );
        // A blank choice is not a choice: it must fall through to the pin
        // rather than dispatch on an empty model id.
        assert_eq!(
            resolve(&state, Some("sess-1"), Some("  "), None, &[])
                .model
                .as_deref(),
            Some("deepseek-chat")
        );
    }

    #[test]
    fn a_legacy_session_produces_no_model_and_no_skills() {
        let (state, _directory) = state();
        // Neither shape — no row at all, and a row explicitly marked legacy —
        // may acquire an identity.
        crate::session::composition::save(
            &state.runtime,
            "sess-marked",
            &AgentCompositionSnapshot::legacy(),
            1,
        )
        .expect("legacy row");

        for session_id in ["sess-missing", "sess-marked"] {
            let run = resolve(&state, Some(session_id), None, Some(&json!({})), &[]);
            assert_eq!(run.model, None, "{session_id}");
            assert_eq!(run.metadata, Some(json!({})), "{session_id}");
            assert!(!composed_prompt(&run).contains("Skill:"), "{session_id}");
        }
    }

    /// 造两条已安装技能：`code-review` / `commit`。
    fn seed_catalog(state: &HostState) {
        for (id, name) in [("code-review", "Code Review"), ("commit", "Commit")] {
            let wire = json!({
                "id": id,
                "displayName": name,
                "description": format!("{name} does one job."),
                "sourceFormat": "opencot",
                "installState": "installed",
                "integrity": { "digest": "", "state": "unverified" },
                "health": { "status": "ok" },
                "capabilityRef": { "capabilityId": id, "version": "0" },
                "mode": "direct",
            });
            let record: opencot_protocol::skills::SkillPackageRecord =
                serde_json::from_value(wire).expect("record");
            crate::skill_store::upsert_record(&state.runtime, &record, 1).expect("seed");
        }
    }

    fn selection(ids: &[&str]) -> Value {
        json!({ "skillPolicy": { "skillIds": ids, "mode": "selected" } })
    }

    /// 这一轮在输入框里选了哪些技能 —— 对没有 agent 的会话也要生效。
    ///
    /// 这是 composer 选择器的常见场景：匿名会话没有 pin，选择器是唯一的来源。
    #[test]
    fn a_per_run_selection_applies_to_a_session_with_no_agent() {
        let (state, _directory) = state();
        seed_catalog(&state);
        let run = resolve(&state, None, None, Some(&selection(&["commit"])), &[]);
        let prompt = composed_prompt(&run);
        assert!(prompt.contains("Commit"), "{prompt}");
        assert!(!prompt.contains("Code Review"), "{prompt}");
    }

    /// 显式选择压过 agent 的 pin：选择器里的勾选就是这一轮的全部。
    ///
    /// 合并（pin ∪ 勾选）会让"取消勾选"失效，而一个取消不掉的勾选框比没有
    /// 选择器更糟。
    #[test]
    fn a_per_run_selection_replaces_the_pinned_list() {
        let (state, _directory) = state();
        seed_catalog(&state);
        pin(&state, "sess-1", "deepseek-chat", &["code-review", "commit"]);
        let run = resolve(&state, Some("sess-1"), None, Some(&selection(&["commit"])), &[]);
        let prompt = composed_prompt(&run);
        assert!(prompt.contains("Commit"), "{prompt}");
        assert!(!prompt.contains("Code Review"), "{prompt}");
        // 策略本身不进 prompt：它是输入，不是给模型看的文本。
        let metadata = run.metadata.clone().expect("metadata");
        assert!(metadata.get("skillPolicy").is_none(), "{metadata}");
    }

    /// 一个都不勾 = 这一轮不用技能，而不是"回到 pin"。
    #[test]
    fn selecting_no_skills_lists_nothing_and_says_nothing() {
        let (state, _directory) = state();
        seed_catalog(&state);
        pin(&state, "sess-1", "deepseek-chat", &["code-review", "commit"]);
        let run = resolve(&state, Some("sess-1"), None, Some(&selection(&[])), &[]);
        let prompt = composed_prompt(&run);
        assert!(!prompt.contains("Code Review"), "{prompt}");
        assert!(!prompt.contains("Commit"), "{prompt}");
        // 也不能留着"去调 skill_list"那句：用户刚刚把清单清空了。
        assert!(!prompt.contains("skills are installed"), "{prompt}");
        assert_eq!(run.metadata.expect("metadata")["skills"], json!([]));
    }

    /// 「自动选取」= 全部已装，但只报数量与工具名（与 agent 的 `auto` 同义）。
    #[test]
    fn all_ready_advertises_the_count_and_no_lines() {
        let (state, _directory) = state();
        seed_catalog(&state);
        let caller = json!({ "skillPolicy": { "mode": "all-ready" } });
        let run = resolve(&state, None, None, Some(&caller), &[]);
        let prompt = composed_prompt(&run);
        assert!(prompt.contains("2 skills are installed"), "{prompt}");
        assert!(prompt.contains("skill_list"), "{prompt}");
        assert!(!prompt.contains("does one job."), "{prompt}");
    }

    #[test]
    fn pinned_skill_ids_reach_the_prompt_exactly_once() {
        let (state, _directory) = state();
        pin(
            &state,
            "sess-1",
            "deepseek-chat",
            &["skill.diff-review", "skill.test-runner"],
        );
        // The renderer sends the same skills it read off the pin, so the merge
        // has to dedupe rather than list them twice.
        let caller = json!({
            "projectInstructions": "run tests",
            "skills": ["skill.diff-review"],
        });
        let run = resolve(&state, Some("sess-1"), None, Some(&caller), &[]);
        let prompt = composed_prompt(&run);

        assert_eq!(prompt.matches("skill.diff-review").count(), 1, "{prompt}");
        assert_eq!(prompt.matches("skill.test-runner").count(), 1, "{prompt}");
        assert!(prompt.contains("run tests"), "{prompt}");
        // The caller's metadata is shared with the rest of the turn; resolving
        // a pin must not edit it.
        assert_eq!(caller["skills"], json!(["skill.diff-review"]));
    }

    #[test]
    fn an_auto_agent_is_told_how_many_skills_there_are_and_where_to_look() {
        let (state, _directory) = state();
        for (id, name) in [("code-review", "Code Review"), ("commit", "Commit")] {
            let wire = json!({
                "id": id,
                "displayName": name,
                "description": format!("{name} does one job."),
                "sourceFormat": "opencot",
                "installState": "installed",
                "integrity": { "digest": "", "state": "unverified" },
                "health": { "status": "ok" },
                "capabilityRef": { "capabilityId": id, "version": "0" },
                "mode": "direct",
            });
            let record: opencot_protocol::skills::SkillPackageRecord =
                serde_json::from_value(wire).expect("record");
            crate::skill_store::upsert_record(&state.runtime, &record, 1).expect("seed");
        }

        let snapshot = AgentCompositionSnapshot {
            agent_uid: None,
            agent_id: Some(opencot_protocol::ids::AgentId::new("agent.reviewer")),
            agent_content_hash: None,
            model_id: Some("deepseek-chat".into()),
            skill_ids: Some(Vec::new()),
            skill_mode: Some(opencot_protocol::agents::SkillMode::Auto),
            permission_level: Some("sha256:policy".into()),
            captured_at: Some(1),
            kind: Some(SessionCompositionKind::Pinned),
        };
        crate::session::composition::save(&state.runtime, "sess-auto", &snapshot, 1)
            .expect("pin");

        let run = resolve(&state, Some("sess-auto"), None, None, &[]);
        let prompt = composed_prompt(&run);

        // The catalog is no longer pasted into the prompt: thirty id/description
        // lines cost five kilobytes on every request, and a model handed the
        // whole menu reads it as a plan to work through. What replaces it has to
        // carry both halves or the model is worse off than before — how many
        // there are, and the name of the tool that lists them. Without the count
        // an empty list reads as "nothing installed"; without the tool name the
        // model goes looking on disk, where skills are not.
        assert!(!prompt.contains("Code Review does one job."), "{prompt}");
        assert!(prompt.contains("2 skills are installed"), "{prompt}");
        assert!(prompt.contains("skill_list"), "{prompt}");
        assert!(prompt.contains("skill_load"), "{prompt}");
        assert!(prompt.contains("Do not search"), "{prompt}");
    }
}
