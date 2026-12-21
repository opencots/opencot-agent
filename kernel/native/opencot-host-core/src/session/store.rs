// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Authoritative session transcript: turns, messages, parts, branches.
//!
//! This module replaces the append-only JSONL rollout files as the record of
//! what a session said. Two properties forced the move, and both are
//! structural rather than aesthetic:
//!
//! 1. **Checkpointing needs truncation.** Rolling back to an earlier point means
//!    dropping everything after it. [`RolloutWriter`] can only append, so there
//!    was no way to express "forget the last two turns" at all.
//! 2. **Forking needs a shared prefix.** A fork has to name the turn it split
//!    at and leave the prefix shared, so neither side can be an independent
//!    copy. A file per session cannot express that, and the old
//!    `conversation.fork` produced exactly such a copy — with no pointer back,
//!    so no `session.*` method could ever reach it again.
//!
//! Everything here is a plain function over a `&Connection`, like
//! [`composition`](super::composition): no handle, no cache, no interior
//! mutability. Callers that need atomicity pass a `Transaction`, which
//! derefs to `&Connection`, so the same function serves both.
//!
//! ## The one ordering rule
//!
//! Turn order is **sibling order within a parent**, not arrival order within
//! the session. Two branches off the same turn both start at `seq = 1`. That is
//! the point of the tree, and it is why nothing in this module may substitute a
//! session-wide `MAX(seq) + 1` — that number is not defined for a branch.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

/// A turn as the store sees it: the node, not the accounting.
///
/// `turns` also carries status, provider, model and token counts, which the
/// host's own bookkeeping owns. This struct deliberately does not expose them —
/// the transcript layer must not grow a second opinion about run state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    pub turn_id: String,
    pub session_id: String,
    pub parent_turn_id: Option<String>,
    pub seq: i64,
}

/// A message and, when requested, its parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub id: String,
    pub session_id: String,
    pub turn_id: String,
    pub role: String,
    pub seq: i64,
    pub content_json: String,
    pub created_at: i64,
    pub parts: Vec<Part>,
}

/// One typed element of a message's rendered shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub idx: i64,
    pub kind: String,
    pub data_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub branch_id: String,
    pub head_turn_id: Option<String>,
    pub base_turn_id: Option<String>,
    pub parent_branch_id: Option<String>,
    pub label: Option<String>,
    pub created_at: i64,
}

// ── turns ───────────────────────────────────────────────────────────────────

/// Insert a turn as a child of `parent_turn_id` (`None` for a root), and point
/// the session's current branch at it.
///
/// `seq` is assigned here rather than by the caller so that sibling ordering
/// cannot be forged by a caller that computed it from the wrong scope. Reusing
/// an existing `turn_id` is not an error: several code paths legitimately
/// observe the same turn twice, and an upsert is the honest interpretation.
///
/// **The head is moved here, not by the caller.** A turn that exists but that no
/// branch points at is invisible to every read in this module — `fork_at`
/// rejects it, `rollback_to` cannot reach it, the transcript omits it — so
/// "insert the turn" and "the branch now ends here" are one fact, not two. A
/// caller that forgot the second half would get a session that accepts writes
/// and displays nothing.
pub fn insert_turn(
    conn: &Connection,
    session_id: &str,
    turn_id: &str,
    parent_turn_id: Option<&str>,
    now: i64,
) -> Result<Turn> {
    // Resolved before the insert so the root branch exists by the time the head
    // is written; a `session_branches` row that does not exist yet would make
    // the `UPDATE` a silent no-op.
    let branch = current_branch(conn, session_id)?;
    let seq = next_turn_seq(conn, session_id, parent_turn_id)?;
    conn.execute(
        "INSERT INTO turns (id, session_id, status, parent_turn_id, seq, started_at)
         VALUES (?1, ?2, 'running', ?3, ?4, ?5)
         ON CONFLICT(id) DO UPDATE SET
           session_id = excluded.session_id,
           parent_turn_id = excluded.parent_turn_id",
        params![turn_id, session_id, parent_turn_id, seq, now],
    )
    .context("insert turn")?;
    set_branch_head(conn, session_id, &branch.branch_id, Some(turn_id))?;
    Ok(Turn {
        turn_id: turn_id.to_string(),
        session_id: session_id.to_string(),
        parent_turn_id: parent_turn_id.map(str::to_string),
        seq,
    })
}

fn set_branch_head(
    conn: &Connection,
    session_id: &str,
    branch_id: &str,
    turn_id: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE session_branches SET head_turn_id = ?3 WHERE session_id = ?1 AND branch_id = ?2",
        params![session_id, branch_id, turn_id],
    )
    .context("set branch head")?;
    Ok(())
}

/// Mark a turn finished. The branch head is already there — [`insert_turn`]
/// put it there — so this only closes the run.
pub fn complete_turn(conn: &Connection, turn_id: &str, now: i64) -> Result<()> {
    conn.execute(
        "UPDATE turns SET status = 'completed', ended_at = ?2 WHERE id = ?1",
        params![turn_id, now],
    )
    .context("complete turn")?;
    Ok(())
}

/// The next sibling order under `parent_turn_id`.
///
/// Scoped to the parent on purpose — see the module docs. A session-wide
/// `MAX(seq)` here would make the second branch of a session start after every
/// turn of the first, which is harmless to look at and wrong to fork from.
pub fn next_turn_seq(
    conn: &Connection,
    session_id: &str,
    parent_turn_id: Option<&str>,
) -> Result<i64> {
    let next: i64 = match parent_turn_id {
        Some(parent) => conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM turns
             WHERE session_id = ?1 AND parent_turn_id = ?2",
            params![session_id, parent],
            |row| row.get(0),
        )?,
        // `parent_turn_id IS NULL` is written explicitly rather than as
        // `parent_turn_id = ?` with a null parameter, because `= NULL` is never
        // true in SQL and would silently count zero rows.
        None => conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM turns
             WHERE session_id = ?1 AND parent_turn_id IS NULL",
            params![session_id],
            |row| row.get(0),
        )?,
    };
    Ok(next)
}

/// Mark a turn as failed. Same split as [`complete_turn`]: the head is not
/// touched, because the turn did happen — it just did not succeed.
pub fn fail_turn(
    conn: &Connection,
    turn_id: &str,
    error_code: Option<&str>,
    now: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE turns SET status = 'failed', error_code = ?2, ended_at = ?3 WHERE id = ?1",
        params![turn_id, error_code, now],
    )
    .context("fail turn")?;
    Ok(())
}

pub fn get_turn(conn: &Connection, turn_id: &str) -> Result<Option<Turn>> {
    conn.query_row(
        "SELECT id, session_id, parent_turn_id, COALESCE(seq, 0) FROM turns WHERE id = ?1",
        params![turn_id],
        |row| {
            Ok(Turn {
                turn_id: row.get(0)?,
                session_id: row.get(1)?,
                parent_turn_id: row.get(2)?,
                seq: row.get(3)?,
            })
        },
    )
    .optional()
    .context("get turn")
}

/// Every turn of a session in tree order (depth-first from each root).
pub fn list_turns(conn: &Connection, session_id: &str) -> Result<Vec<Turn>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, session_id, parent_turn_id, COALESCE(seq, 0) FROM turns
             WHERE session_id = ?1
             ORDER BY COALESCE(parent_turn_id, '') ASC, seq ASC, started_at ASC",
        )
        .context("prepare list_turns")?;
    let rows = stmt
        .query_map(params![session_id], |row| {
            Ok(Turn {
                turn_id: row.get(0)?,
                session_id: row.get(1)?,
                parent_turn_id: row.get(2)?,
                seq: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("list turns")?;
    Ok(rows)
}

/// Walk the turns a branch renders, newest first.
///
/// `head_turn_id` is the branch's own newest turn and `base_turn_id` is the turn
/// it forked at. The walk runs from the head all the way to the root, **through
/// the base rather than stopping at it**.
///
/// That is the whole point of a shared prefix: two branches off the same turn
/// both render that turn and everything before it, exactly the way two git
/// branches both contain the commit they diverged at. Treating the base as a
/// boundary to exclude would leave every fork showing only its own additions
/// and losing the conversation it was forked from.
///
/// The base is still needed as a *starting point* — a fork whose head is NULL
/// owns nothing yet, and its transcript is the base's chain.
fn turn_chain(
    conn: &Connection,
    head_turn_id: Option<&str>,
    base_turn_id: Option<&str>,
) -> Result<Vec<Turn>> {
    let mut chain = Vec::new();
    let mut cursor = head_turn_id.or(base_turn_id).map(str::to_string);
    // A fork that recorded no parent on the turn created on it is still
    // reachable: the branch names where it forked, so the walk takes one hop
    // back to the base when it runs out of parents. That is the repair for rows
    // written before `resolve_turn` started seeding the parent, and it costs
    // nothing on the ordinary path — a chain that reaches the base by itself
    // never takes the hop.
    let mut base_owed = base_turn_id.is_some();
    while let Some(current) = cursor {
        let Some(turn) = get_turn(conn, &current)? else {
            // A dangling parent means the chain was truncated by a fork that
            // referenced a turn which no longer exists. Stopping is the
            // recoverable reading; a hard error here would make one bad row
            // unread the whole session.
            break;
        };
        let reached_base = base_turn_id == Some(current.as_str());
        cursor = turn.parent_turn_id.clone();
        chain.push(turn);
        if cursor.is_none() {
            if base_owed && !reached_base {
                if let Some(base) = base_turn_id {
                    cursor = Some(base.to_string());
                }
            }
            base_owed = false;
        }
        // A cycle would otherwise spin forever. Parent ids come from callers,
        // so this is a real possibility, not a theoretical one.
        if chain.len() > 4096 {
            break;
        }
    }
    Ok(chain)
}

// ── messages ────────────────────────────────────────────────────────────────

/// The next ordering slot inside a turn.
pub fn next_message_seq(conn: &Connection, turn_id: &str) -> Result<i64> {
    let next: i64 = conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM session_messages WHERE turn_id = ?1",
        params![turn_id],
        |row| row.get(0),
    )?;
    Ok(next)
}

/// The turn a message belongs to, creating it if it does not exist.
///
/// `requested` is the caller's `turnId` when it named one. When it did not, the
/// message continues the branch's current head — a conversation is a path, so
/// an unnamed turn is the turn we are already in rather than a new root.
///
/// The parent being the *head* is the whole reason this is not just
/// `insert_turn(.., None)`: a second root turn would start a parallel thread
/// that no branch head ever points at, and every message under it would be
/// invisible to [`list_branch_transcript`].
pub fn resolve_turn(
    conn: &Connection,
    session_id: &str,
    requested: Option<&str>,
    now: i64,
) -> Result<String> {
    let branch = current_branch(conn, session_id)?;
    // A turn created on a branch continues that branch — which, for a fork that
    // owns nothing yet, means the turn it was forked at. Seeding the parent from
    // the head alone left the fork's first turn parentless, and a parentless
    // head ends the walk: the branch then rendered one exchange and lost the
    // conversation it was forked from.
    let parent = branch
        .head_turn_id
        .as_deref()
        .or(branch.base_turn_id.as_deref());
    if let Some(turn_id) = requested.filter(|id| !id.is_empty()) {
        match get_turn(conn, turn_id)? {
            None => {
                insert_turn(conn, session_id, turn_id, parent, now)?;
            }
            Some(existing) => {
                // The turn already exists — `turn.begin` writes `turns` directly
                // and never went through [`insert_turn`], so the branch head was
                // never moved. Reconciling here is what stops the turn from
                // being invisible: `fork_at` would reject it, `rollback_to`
                // could not reach it, and the transcript would omit it.
                //
                // Only *extend* the head, never rewind it. The turn is adopted
                // when the branch has no head at all, or when this turn is that
                // head's child — the ordinary "this is the next turn" case. A
                // message appended to an older turn leaves the head alone,
                // because moving it back would drop every turn in between.
                let extends = branch.head_turn_id.is_none()
                    || existing.parent_turn_id.as_deref() == branch.head_turn_id.as_deref();
                if extends {
                    set_branch_head(conn, session_id, &branch.branch_id, Some(turn_id))?;
                }
            }
        }
        return Ok(turn_id.to_string());
    }
    match branch.head_turn_id {
        Some(head) => Ok(head),
        // Nothing to continue: start the first turn, named after the moment so
        // two of them in the same millisecond still differ. `parent` is the
        // fork point when this branch is one that has not been spoken to yet.
        None => {
            let turn_id = format!("turn-{now}");
            insert_turn(conn, session_id, &turn_id, parent, now)?;
            Ok(turn_id)
        }
    }
}

/// Insert a message, assigning its order inside the turn.
///
/// Idempotent on `id`: a re-delivered message updates in place rather than
/// appending a second row. That is what makes the renderer's upsert-by-id
/// transport safe — the alternative, append, stacked ten rows with the same id
/// for one streamed answer.
#[allow(clippy::too_many_arguments)]
pub fn upsert_message(
    conn: &Connection,
    id: &str,
    session_id: &str,
    turn_id: &str,
    role: &str,
    content_json: &str,
    now: i64,
) -> Result<Message> {
    upsert_message_for_run(
        conn,
        id,
        session_id,
        turn_id,
        role,
        content_json,
        None,
        now,
    )
}

/// [`upsert_message`] with the producing run recorded.
///
/// The `run_id` column is what lets `build_chat_history` answer "which
/// transcript message is this run's request?" without consulting
/// `conversation_messages`. It is an upsert rather than an insert because an
/// agent run re-emits: a resumed run replays the same response, and without this
/// the retry would land as a second row with the same content.
#[allow(clippy::too_many_arguments)]
pub fn upsert_message_for_run(
    conn: &Connection,
    id: &str,
    session_id: &str,
    turn_id: &str,
    role: &str,
    content_json: &str,
    run_id: Option<&str>,
    now: i64,
) -> Result<Message> {
    // Reuse the row's slot when the message already exists. Computing a fresh
    // `MAX(seq) + 1` and then letting `ON CONFLICT` keep the old value would
    // store one number and return another — the row says 1, this struct says 2,
    // and the caller orders by the struct. The `UNIQUE (turn_id, seq)` guard is
    // not a substitute: the conflict is on `id`, which fires first.
    let existing: Option<i64> = conn
        .query_row(
            "SELECT seq FROM session_messages WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()
        .context("read existing message seq")?;
    let seq = match existing {
        Some(seq) => seq,
        None => next_message_seq(conn, turn_id)?,
    };
    conn.execute(
        "INSERT INTO session_messages
           (id, session_id, turn_id, role, seq, content_json, created_at, run_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(id) DO UPDATE SET
           content_json = excluded.content_json,
           role = excluded.role,
           run_id = excluded.run_id",
        params![id, session_id, turn_id, role, seq, content_json, now, run_id],
    )
    .context("upsert session message with run")?;
    Ok(Message {
        id: id.to_string(),
        session_id: session_id.to_string(),
        turn_id: turn_id.to_string(),
        role: role.to_string(),
        seq,
        content_json: content_json.to_string(),
        created_at: now,
        parts: Vec::new(),
    })
}

/// The transcript messages a run produced, oldest first.
///
/// Backs the `run_id` join in `build_chat_history`. Returns an empty list
/// rather than an error when the run has produced nothing yet, so a caller
/// mid-run reads as "no request recorded" instead of failing the snapshot.
pub fn list_messages_for_run(conn: &Connection, run_id: &str) -> Result<Vec<Message>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, session_id, turn_id, role, seq, content_json, created_at
             FROM session_messages WHERE run_id = ?1
             ORDER BY created_at ASC, seq ASC, id ASC",
        )
        .context("prepare list_messages_for_run")?;
    let mut messages = stmt
        .query_map(params![run_id], |row| {
            Ok(Message {
                id: row.get(0)?,
                session_id: row.get(1)?,
                turn_id: row.get(2)?,
                role: row.get(3)?,
                seq: row.get(4)?,
                content_json: row.get(5)?,
                created_at: row.get(6)?,
                parts: Vec::new(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("list messages for run")?;
    attach_parts(conn, &mut messages)?;
    Ok(messages)
}

/// Replace a message's parts wholesale.
///
/// Replace, not merge: the caller sends the whole rendered shape each time
/// (streaming rewrites the trailing text part on every delta), so a merge would
/// need a diffing rule nobody asked for, and `idx` is a position rather than an
/// identity — a part that moved cannot be told apart from a new one.
pub fn replace_parts(conn: &Connection, message_id: &str, parts: &[Part]) -> Result<()> {
    conn.execute(
        "DELETE FROM session_message_parts WHERE message_id = ?1",
        params![message_id],
    )
    .context("clear message parts")?;
    let mut stmt = conn
        .prepare(
            "INSERT INTO session_message_parts (message_id, idx, kind, data_json)
             VALUES (?1, ?2, ?3, ?4)",
        )
        .context("prepare insert part")?;
    for part in parts {
        stmt.execute(params![message_id, part.idx, part.kind, part.data_json])
            .context("insert message part")?;
    }
    Ok(())
}

pub fn list_parts(conn: &Connection, message_id: &str) -> Result<Vec<Part>> {
    let mut stmt = conn
        .prepare(
            "SELECT idx, kind, data_json FROM session_message_parts
             WHERE message_id = ?1 ORDER BY idx ASC",
        )
        .context("prepare list_parts")?;
    let rows = stmt
        .query_map(params![message_id], |row| {
            Ok(Part {
                idx: row.get(0)?,
                kind: row.get(1)?,
                data_json: row.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("list parts")?;
    Ok(rows)
}

fn attach_parts(conn: &Connection, messages: &mut [Message]) -> Result<()> {
    for message in messages.iter_mut() {
        message.parts = list_parts(conn, &message.id)?;
    }
    Ok(())
}

/// Messages of a specific turn chain, in the order the turns are given.
///
/// Ordering by `created_at` looks right and is not: two messages in different
/// turns routinely share a millisecond, and `seq` restarts per turn so it says
/// nothing across turns. Ordering on either alone makes the transcript order
/// depend on which row SQLite happened to return — and since the caller then
/// reverses for display, a tie becomes a visibly reversed conversation. The
/// turn order is therefore taken from `turn_ids` verbatim and `seq` only breaks
/// ties *within* a turn, which is the scope where it is defined.
pub fn list_messages_for_turns(conn: &Connection, turn_ids: &[String]) -> Result<Vec<Message>> {
    if turn_ids.is_empty() {
        return Ok(Vec::new());
    }
    // One `IN` over the chain rather than a query per turn: a long session has
    // hundreds of turns and the per-turn version is a round trip each.
    let placeholders = std::iter::repeat("?")
        .take(turn_ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT id, session_id, turn_id, role, seq, content_json, created_at
         FROM session_messages WHERE turn_id IN ({placeholders})"
    );
    let mut stmt = conn.prepare(&sql).context("prepare list_messages")?;
    let refs: Vec<&dyn rusqlite::ToSql> = turn_ids
        .iter()
        .map(|id| id as &dyn rusqlite::ToSql)
        .collect();
    let mut messages = stmt
        .query_map(refs.as_slice(), |row| {
            Ok(Message {
                id: row.get(0)?,
                session_id: row.get(1)?,
                turn_id: row.get(2)?,
                role: row.get(3)?,
                seq: row.get(4)?,
                content_json: row.get(5)?,
                created_at: row.get(6)?,
                parts: Vec::new(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("list messages")?;
    let position = |turn_id: &str| {
        turn_ids
            .iter()
            .position(|id| id == turn_id)
            .unwrap_or(usize::MAX)
    };
    messages.sort_by(|a, b| {
        position(&a.turn_id)
            .cmp(&position(&b.turn_id))
            .then(a.seq.cmp(&b.seq))
            .then(a.created_at.cmp(&b.created_at))
            .then(a.id.cmp(&b.id))
    });
    attach_parts(conn, &mut messages)?;
    Ok(messages)
}

/// Every message of a session, ignoring branches. Test and repair use.
pub fn list_messages(conn: &Connection, session_id: &str) -> Result<Vec<Message>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, session_id, turn_id, role, seq, content_json, created_at
             FROM session_messages WHERE session_id = ?1
             ORDER BY created_at ASC, seq ASC",
        )
        .context("prepare list_messages_by_session")?;
    let mut messages = stmt
        .query_map(params![session_id], |row| {
            Ok(Message {
                id: row.get(0)?,
                session_id: row.get(1)?,
                turn_id: row.get(2)?,
                role: row.get(3)?,
                seq: row.get(4)?,
                content_json: row.get(5)?,
                created_at: row.get(6)?,
                parts: Vec::new(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("list messages by session")?;
    attach_parts(conn, &mut messages)?;
    Ok(messages)
}

/// Everything a session says on the branch it is currently on.
pub fn list_branch_transcript(conn: &Connection, session_id: &str) -> Result<Vec<Message>> {
    let branch = current_branch(conn, session_id)?;
    let mut chain = turn_chain(
        conn,
        branch.head_turn_id.as_deref(),
        branch.base_turn_id.as_deref(),
    )?;
    // `turn_chain` yields newest-first (it walks head → root) while the rendered
    // transcript is oldest-first. `list_messages_for_turns` takes the turn order
    // verbatim, so this reversal is what fixes the whole transcript's order.
    chain.reverse();
    let turn_ids: Vec<String> = chain.iter().map(|turn| turn.turn_id.clone()).collect();
    list_messages_for_turns(conn, &turn_ids)
}

/// Drop a turn and everything under it, returning how many messages went.
///
/// Used by checkpoint rollback. Children are removed by walking down from the
/// target rather than by relying on `ON DELETE CASCADE`, because the tree is
/// expressed through `turns.parent_turn_id` and SQLite does not know that is a
/// foreign key.
pub fn delete_turn_subtree(conn: &Connection, session_id: &str, turn_id: &str) -> Result<usize> {
    let all = list_turns(conn, session_id)?;
    let doomed = descendants_of(&all, turn_id);
    let mut removed = 0;
    for id in &doomed {
        removed += conn.execute(
            "DELETE FROM session_message_parts WHERE message_id IN
                      (SELECT id FROM session_messages WHERE turn_id = ?1)",
            params![id],
        )?;
        removed += conn.execute(
            "DELETE FROM session_messages WHERE turn_id = ?1",
            params![id],
        )?;
        conn.execute("DELETE FROM turns WHERE id = ?1", params![id])?;
        // A checkpoint names a turn. Once that turn is gone the checkpoint has
        // nothing to point at, and every reader already has to filter those
        // rows out (`projectCheckpoints` drops them). Leaving them behind means
        // `checkpoint.list` keeps handing out pointers into deleted history —
        // and `restore_checkpoint` treats the first of them as "the beginning"
        // when the UI asks to start over.
        conn.execute(
            "DELETE FROM session_checkpoints WHERE session_id = ?1 AND turn_id = ?2",
            params![session_id, id],
        )?;
    }
    Ok(removed)
}

/// `turn_id` plus every turn that descends from it, parents before children.
fn descendants_of(turns: &[Turn], turn_id: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![turn_id.to_string()];
    let mut index = 0;
    // Breadth-first by repeated scan. The turn count per session is small
    // enough that the quadratic cost is cheaper than maintaining a child index
    // that every other query in this module would then have to keep in sync.
    while index < out.len() {
        let parent = out[index].clone();
        for turn in turns {
            if turn.parent_turn_id.as_deref() == Some(parent.as_str())
                && !out.iter().any(|existing| existing == &turn.turn_id)
            {
                out.push(turn.turn_id.clone());
            }
        }
        index += 1;
    }
    out
}

// ── branches ────────────────────────────────────────────────────────────────

/// The branch id used when nothing has said otherwise.
pub const DEFAULT_BRANCH_ID: &str = "main";

/// Read a branch by id.
pub fn get_branch(conn: &Connection, session_id: &str, branch_id: &str) -> Result<Option<Branch>> {
    conn.query_row(
        "SELECT branch_id, head_turn_id, base_turn_id, parent_branch_id, label, created_at
         FROM session_branches WHERE session_id = ?1 AND branch_id = ?2",
        params![session_id, branch_id],
        |row| {
            Ok(Branch {
                branch_id: row.get(0)?,
                head_turn_id: row.get(1)?,
                base_turn_id: row.get(2)?,
                parent_branch_id: row.get(3)?,
                label: row.get(4)?,
                created_at: row.get(5)?,
            })
        },
    )
    .optional()
    .context("get branch")
}

pub fn list_branches(conn: &Connection, session_id: &str) -> Result<Vec<Branch>> {
    let mut stmt = conn
        .prepare(
            "SELECT branch_id, head_turn_id, base_turn_id, parent_branch_id, label, created_at
             FROM session_branches WHERE session_id = ?1
             ORDER BY created_at ASC, branch_id ASC",
        )
        .context("prepare list_branches")?;
    let rows = stmt
        .query_map(params![session_id], |row| {
            Ok(Branch {
                branch_id: row.get(0)?,
                head_turn_id: row.get(1)?,
                base_turn_id: row.get(2)?,
                parent_branch_id: row.get(3)?,
                label: row.get(4)?,
                created_at: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("list branches")?;
    Ok(rows)
}

/// The session's active branch, falling back to the root branch.
///
/// A session whose `current_branch_id` is null predates branching. It reads as
/// the root branch rather than as an error, so the column needs no backfill and
/// an upgraded install behaves exactly like a fresh one.
pub fn current_branch(conn: &Connection, session_id: &str) -> Result<Branch> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT current_branch_id FROM logical_sessions WHERE id = ?1",
            params![session_id],
            |row| row.get(0),
        )
        .optional()
        .context("read current_branch_id")?
        .flatten();
    let branch_id = stored.unwrap_or_else(|| DEFAULT_BRANCH_ID.to_string());
    if let Some(branch) = get_branch(conn, session_id, &branch_id)? {
        return Ok(branch);
    }
    // Either a fresh session, or one whose root branch was dropped. Creating it
    // on read is what keeps "no branches yet" a normal state rather than a
    // special case every caller has to branch on.
    ensure_default_branch(conn, session_id, now_ms())?;
    get_branch(conn, session_id, &branch_id)?
        .ok_or_else(|| anyhow::anyhow!("root branch missing after ensure for session {session_id}"))
}

/// Create the root branch if the session has none.
pub fn ensure_default_branch(conn: &Connection, session_id: &str, now: i64) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO session_branches
           (session_id, branch_id, head_turn_id, base_turn_id, parent_branch_id, label, created_at)
         VALUES (?1, ?2, NULL, NULL, NULL, ?3, ?4)",
        params![session_id, DEFAULT_BRANCH_ID, DEFAULT_BRANCH_ID, now],
    )
    .context("ensure default branch")?;
    Ok(())
}

pub fn set_current_branch(conn: &Connection, session_id: &str, branch_id: &str) -> Result<()> {
    let changed = conn
        .execute(
            "UPDATE logical_sessions SET current_branch_id = ?2 WHERE id = ?1",
            params![session_id, branch_id],
        )
        .context("set current branch")?;
    if changed == 0 {
        return Err(anyhow::anyhow!("session not found: {session_id}"));
    }
    Ok(())
}

/// Start a new branch that shares everything up to and including `at_turn_id`.
///
/// The new branch starts with **no** head: it inherits the fork point's history
/// through `base_turn_id` and owns nothing until a turn is actually created on
/// it. Writing `head_turn_id = at_turn_id` would be simpler and would put the
/// fork point on both branches' own chains — harmless until someone rolls the
/// new branch back, at which point the rollback would silently delete turns the
/// other branch still needs.
///
/// The new branch does **not** become current. Forking to look at an
/// alternative is not the same as switching to it, and a caller that means to
/// switch should say so with [`set_current_branch`].
pub fn fork_at(
    conn: &Connection,
    session_id: &str,
    at_turn_id: &str,
    new_branch_id: &str,
    label: Option<&str>,
    now: i64,
) -> Result<Branch> {
    let source = current_branch(conn, session_id)?;
    let chain = turn_chain(
        conn,
        source.head_turn_id.as_deref(),
        source.base_turn_id.as_deref(),
    )?;
    // Refuse a fork point this session's current branch does not contain.
    // Silently accepting it would produce a branch whose base is unreachable and
    // which therefore reads as empty — a fork that looks like it lost history.
    if !chain.iter().any(|turn| turn.turn_id == at_turn_id) {
        return Err(anyhow::anyhow!(
            "turn {at_turn_id} is not on branch {} of session {session_id}",
            source.branch_id
        ));
    }
    if get_branch(conn, session_id, new_branch_id)?.is_some() {
        return Err(anyhow::anyhow!(
            "branch already exists: {new_branch_id} in session {session_id}"
        ));
    }
    conn.execute(
        "INSERT INTO session_branches
           (session_id, branch_id, head_turn_id, base_turn_id, parent_branch_id, label, created_at)
         VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6)",
        params![
            session_id,
            new_branch_id,
            at_turn_id,
            source.branch_id,
            label,
            now
        ],
    )
    .context("fork branch")?;
    Ok(Branch {
        branch_id: new_branch_id.to_string(),
        head_turn_id: None,
        base_turn_id: Some(at_turn_id.to_string()),
        parent_branch_id: Some(source.branch_id),
        label: label.map(str::to_string),
        created_at: now,
    })
}

/// Drop branches whose inherited prefix no longer exists.
///
/// A branch reads from its own head, falling back to `base_turn_id` for the
/// turns it inherited. When those turns are deleted — which a rollback on the
/// parent branch does, because a turn tree is a path and every branch hangs off
/// it — the pointer names nothing and the branch reads as an empty conversation
/// with no explanation.
///
/// A branch that owns nothing and has nothing to inherit is deleted; one that
/// still owns turns keeps them and loses the pointer, so the chain simply stops
/// where the history does. The current branch is never dropped: the session has
/// to stay on something.
fn prune_dangling_branches(conn: &Connection, session_id: &str) -> Result<()> {
    let current = current_branch(conn, session_id)?.branch_id;
    conn.execute(
        "DELETE FROM session_branches
          WHERE session_id = ?1
            AND branch_id <> ?2
            AND head_turn_id IS NULL
            AND base_turn_id IS NOT NULL
            AND base_turn_id NOT IN (SELECT id FROM turns WHERE session_id = ?1)",
        params![session_id, current],
    )
    .context("prune empty orphan branches")?;
    conn.execute(
        "UPDATE session_branches SET base_turn_id = NULL
          WHERE session_id = ?1
            AND base_turn_id IS NOT NULL
            AND base_turn_id NOT IN (SELECT id FROM turns WHERE session_id = ?1)",
        params![session_id],
    )
    .context("clear dangling branch bases")?;
    Ok(())
}

/// Roll the current branch back to `turn_id`, discarding everything after it.
///
/// The branch head moves and the orphaned turns go; the shared prefix is left
/// completely alone, which is the whole reason branches share turns instead of
/// copying them.
pub fn rollback_to(conn: &Connection, session_id: &str, turn_id: &str) -> Result<usize> {
    let branch = current_branch(conn, session_id)?;
    let chain = turn_chain(
        conn,
        branch.head_turn_id.as_deref(),
        branch.base_turn_id.as_deref(),
    )?;
    let position = chain
        .iter()
        .position(|turn| turn.turn_id == turn_id)
        .ok_or_else(|| anyhow::anyhow!("turn {turn_id} is not on branch {}", branch.branch_id))?;
    // `chain` is head-first, so everything before the target in this list is
    // *after* it chronologically.
    let doomed: Vec<String> = chain[..position]
        .iter()
        .map(|t| t.turn_id.clone())
        .collect();
    let mut removed = 0;
    for id in &doomed {
        removed += delete_turn_subtree(conn, session_id, id)?;
    }
    set_branch_head(conn, session_id, &branch.branch_id, Some(turn_id))?;
    prune_dangling_branches(conn, session_id)?;
    Ok(removed)
}

/// A restore point the user named, plus the turn it points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    pub id: String,
    pub branch_id: String,
    pub turn_id: String,
    pub label: String,
    pub created_at: i64,
}

/// Name a restore point on the session's current branch.
///
/// The branch is recorded because a checkpoint is only meaningful relative to
/// the chain it was taken on: restoring it on a fork that does not contain that
/// turn would delete turns the other branch still needs, so
/// [`restore_checkpoint`] refuses rather than guessing.
pub fn create_checkpoint(
    conn: &Connection,
    session_id: &str,
    id: &str,
    turn_id: &str,
    label: &str,
    now: i64,
) -> Result<Checkpoint> {
    let branch = current_branch(conn, session_id)?;
    if get_turn(conn, turn_id)?.is_none() {
        return Err(anyhow::anyhow!("turn not found: {turn_id}"));
    }
    conn.execute(
        "INSERT INTO session_checkpoints (id, session_id, branch_id, turn_id, label, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET label = excluded.label",
        params![id, session_id, branch.branch_id, turn_id, label, now],
    )
    .context("create checkpoint")?;
    Ok(Checkpoint {
        id: id.to_string(),
        branch_id: branch.branch_id,
        turn_id: turn_id.to_string(),
        label: label.to_string(),
        created_at: now,
    })
}

/// Every named checkpoint of a session, oldest first.
pub fn list_checkpoints(conn: &Connection, session_id: &str) -> Result<Vec<Checkpoint>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, branch_id, turn_id, label, created_at FROM session_checkpoints
             WHERE session_id = ?1 ORDER BY created_at ASC, id ASC",
        )
        .context("prepare list_checkpoints")?;
    let rows = stmt
        .query_map(params![session_id], |row| {
            Ok(Checkpoint {
                id: row.get(0)?,
                branch_id: row.get(1)?,
                turn_id: row.get(2)?,
                label: row.get(3)?,
                created_at: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("list checkpoints")?;
    Ok(rows)
}

/// Roll the named checkpoint's branch back to the turn it points at.
///
/// A checkpoint on a branch that is not current is an error rather than a
/// silent no-op: the user asked to restore a point of a conversation they are
/// no longer looking at, and quietly switching them there would be a worse lie
/// than a refusal.
pub fn restore_checkpoint(
    conn: &Connection,
    session_id: &str,
    checkpoint_id: &str,
) -> Result<usize> {
    // One transaction around "roll the branch back" and "consume the point".
    // They are one decision: a rollback that succeeded while the checkpoint
    // survived would offer a restore that can no longer be honoured, and a
    // consumed checkpoint with the turns still in place would lose the turn it
    // named with nothing to show for it.
    let tx = conn.unchecked_transaction().context("begin restore")?;
    let checkpoint: Checkpoint = tx
        .query_row(
            "SELECT id, branch_id, turn_id, label, created_at FROM session_checkpoints
             WHERE session_id = ?1 AND id = ?2",
            params![session_id, checkpoint_id],
            |row| {
                Ok(Checkpoint {
                    id: row.get(0)?,
                    branch_id: row.get(1)?,
                    turn_id: row.get(2)?,
                    label: row.get(3)?,
                    created_at: row.get(4)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| anyhow::anyhow!("checkpoint not found: {checkpoint_id}"))?;
    let branch = current_branch(&tx, session_id)?;
    if branch.branch_id != checkpoint.branch_id {
        return Err(anyhow::anyhow!(
            "checkpoint {checkpoint_id} belongs to branch {}, but the session is on {}",
            checkpoint.branch_id,
            branch.branch_id
        ));
    }
    let removed = rollback_to(&tx, session_id, &checkpoint.turn_id)?;
    // The restore point itself is consumed: leaving it would offer the same
    // "restore" a second time, which would then be a no-op over an already
    // rolled-back branch and look like a broken button.
    tx.execute(
        "DELETE FROM session_checkpoints WHERE session_id = ?1 AND id = ?2",
        params![session_id, checkpoint_id],
    )
    .context("consume checkpoint")?;
    tx.commit().context("commit restore")?;
    Ok(removed)
}

/// Discard every turn this branch created, leaving the shared prefix alone.
///
/// This is the real "start over", as opposed to [`restore_checkpoint`]: it does
/// not need a named restore point, it cannot run out of them, and it always
/// means the same thing — the branch keeps only what it inherited.
///
/// The branch keeps its `base_turn_id` and loses its head, which is exactly the
/// state [`fork_at`] creates: a branch that owns nothing yet. Writing the base
/// into the head instead would put the fork point on both chains and make a
/// later rollback delete turns the parent still needs.
pub fn reset_branch(conn: &Connection, session_id: &str) -> Result<usize> {
    let tx = conn.unchecked_transaction().context("begin reset")?;
    let branch = current_branch(&tx, session_id)?;
    let chain = turn_chain(
        &tx,
        branch.head_turn_id.as_deref(),
        branch.base_turn_id.as_deref(),
    )?;
    let mut removed = 0;
    // Head-first, so this deletes newest first and never orphans a turn it is
    // about to delete anyway. The base turn is inherited, not owned.
    for turn in &chain {
        if Some(turn.turn_id.as_str()) == branch.base_turn_id.as_deref() {
            break;
        }
        removed += delete_turn_subtree(&tx, session_id, &turn.turn_id)?;
    }
    set_branch_head(&tx, session_id, &branch.branch_id, None)?;
    prune_dangling_branches(&tx, session_id)?;
    tx.commit().context("commit reset")?;
    Ok(removed)
}

/// Delete a branch and the turns it owns, leaving the prefix it inherited.
///
/// The root branch is the session: deleting it would leave a conversation with
/// nothing to read and no branch to fall back to, so that is refused and the
/// caller deletes the session instead.
///
/// The current branch cannot be deleted while it is current — the session has to
/// keep pointing at something. [`crate::session::service`] moves the session to
/// the parent first, which is what "close this branch" means from the user's
/// side: the view returns to where the branch was cut from.
pub fn delete_branch(
    conn: &Connection,
    session_id: &str,
    branch_id: &str,
) -> Result<(usize, String)> {
    if branch_id == DEFAULT_BRANCH_ID {
        return Err(anyhow::anyhow!(
            "branch {branch_id} is the session itself and cannot be deleted"
        ));
    }
    let branch = get_branch(conn, session_id, branch_id)?
        .ok_or_else(|| anyhow::anyhow!("branch not found: {branch_id}"))?;
    let current = current_branch(conn, session_id)?;
    if current.branch_id == branch_id {
        return Err(anyhow::anyhow!(
            "branch {branch_id} is current; switch away before deleting it"
        ));
    }

    let tx = conn.unchecked_transaction().context("begin branch delete")?;
    let chain = turn_chain(
        &tx,
        branch.head_turn_id.as_deref(),
        branch.base_turn_id.as_deref(),
    )?;
    let mut removed = 0;
    // Head first, and stop at the inherited turn: the prefix belongs to the
    // parent and the parent is still readable from it.
    for turn in &chain {
        if Some(turn.turn_id.as_str()) == branch.base_turn_id.as_deref() {
            break;
        }
        removed += delete_turn_subtree(&tx, session_id, &turn.turn_id)?;
    }
    tx.execute(
        "DELETE FROM session_checkpoints WHERE session_id = ?1 AND branch_id = ?2",
        params![session_id, branch_id],
    )
    .context("delete branch checkpoints")?;
    tx.execute(
        "DELETE FROM session_branches WHERE session_id = ?1 AND branch_id = ?2",
        params![session_id, branch_id],
    )
    .context("delete branch")?;
    prune_dangling_branches(&tx, session_id)?;
    tx.commit().context("commit branch delete")?;

    // Where the pane should go now: the branch this one was cut from, or the
    // root when it was cut from nothing.
    let parent = branch
        .parent_branch_id
        .filter(|id| id != branch_id)
        .unwrap_or_else(|| DEFAULT_BRANCH_ID.to_string());
    Ok((removed, parent))
}

/// Delete a session's transcript. Callers run inside a transaction with the
/// session rows themselves.
pub fn delete_session_transcript(conn: &Connection, session_id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM session_message_parts WHERE message_id IN
           (SELECT id FROM session_messages WHERE session_id = ?1)",
        params![session_id],
    )
    .context("delete session parts")?;
    conn.execute(
        "DELETE FROM session_messages WHERE session_id = ?1",
        params![session_id],
    )
    .context("delete session messages")?;
    conn.execute(
        "DELETE FROM session_branches WHERE session_id = ?1",
        params![session_id],
    )
    .context("delete session branches")?;
    conn.execute(
        "DELETE FROM session_checkpoints WHERE session_id = ?1",
        params![session_id],
    )
    .context("delete session checkpoints")?;
    // `turns` rows are left alone: they carry the token accounting the host
    // reports on, and the session-level cascade removes them with the session.
    Ok(())
}

/// How many messages a session has produced, on any branch.
///
/// Counting across branches on purpose: this gates whether a composition may
/// still change, and a session that has content on a side branch has content.
/// Excluding them would let a composition be rewritten by forking first.
pub fn durable_message_count(conn: &Connection, session_id: &str) -> Result<u64> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM session_messages WHERE session_id = ?1",
        params![session_id],
        |row| row.get(0),
    )?;
    Ok(count as u64)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::migrations::apply_runtime_migrations;

    /// A session database with the real migration applied.
    ///
    /// `turns` and `logical_sessions` are created here rather than by the
    /// migration because in the running host they come from `HostState::open_split`
    /// (`lib.rs`), which runs first. Reproducing that order is the point: if the
    /// migration's `ensure_column` calls ever started assuming their tables exist,
    /// these tests would fail while a fresh install kept working.
    fn session_db() -> Connection {
        let conn = Connection::open_in_memory().expect("in-memory");
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE logical_sessions (
               id TEXT PRIMARY KEY,
               runtime TEXT NOT NULL,
               title TEXT NOT NULL DEFAULT '',
               status TEXT NOT NULL DEFAULT 'idle',
               created_at INTEGER NOT NULL,
               updated_at INTEGER NOT NULL
             );
             CREATE TABLE turns (
               id TEXT PRIMARY KEY,
               session_id TEXT NOT NULL,
               status TEXT NOT NULL DEFAULT 'running',
               provider_id TEXT,
               model_id TEXT,
               error_code TEXT,
               input_tokens INTEGER NOT NULL DEFAULT 0,
               output_tokens INTEGER NOT NULL DEFAULT 0,
               usage_json TEXT,
               memory_usage_json TEXT,
               started_at INTEGER NOT NULL,
               ended_at INTEGER
             );",
        )
        .expect("session tables");
        apply_runtime_migrations(&conn).expect("runtime migrations");
        conn.execute(
            "INSERT INTO logical_sessions (id, runtime, status, created_at, updated_at)
             VALUES ('s1', 'opencot', 'idle', 1, 1)",
            [],
        )
        .expect("seed session");
        conn
    }

    fn text_part(idx: i64, text: &str) -> Part {
        Part {
            idx,
            kind: "text".to_string(),
            data_json: format!("{{\"text\":\"{text}\"}}"),
        }
    }

    #[test]
    fn turn_seq_is_scoped_to_the_parent_not_the_session() {
        let conn = session_db();
        let a = insert_turn(&conn, "s1", "t1", None, 1).unwrap();
        let b = insert_turn(&conn, "s1", "t2", None, 2).unwrap();
        assert_eq!((a.seq, b.seq), (1, 2), "roots are siblings and count up");

        let child = insert_turn(&conn, "s1", "t3", Some("t1"), 3).unwrap();
        assert_eq!(
            child.seq, 1,
            "a child starts at 1 again — session-wide MAX(seq) would say 3"
        );
    }

    #[test]
    fn message_upsert_by_id_does_not_stack_rows() {
        let conn = session_db();
        insert_turn(&conn, "s1", "t1", None, 1).unwrap();

        let first =
            upsert_message(&conn, "m1", "s1", "t1", "assistant", r#"{"text":"He"}"#, 10).unwrap();
        let second = upsert_message(
            &conn,
            "m1",
            "s1",
            "t1",
            "assistant",
            r#"{"text":"Hello"}"#,
            11,
        )
        .unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(
            second.seq, first.seq,
            "the upsert reuses the row's slot instead of taking a new one"
        );

        let all = list_messages(&conn, "s1").unwrap();
        assert_eq!(all.len(), 1, "ten streamed deltas must not become ten rows");
        assert_eq!(all[0].content_json, r#"{"text":"Hello"}"#);
    }

    #[test]
    fn replace_parts_swaps_the_whole_list() {
        let conn = session_db();
        insert_turn(&conn, "s1", "t1", None, 1).unwrap();
        upsert_message(&conn, "m1", "s1", "t1", "assistant", "{}", 10).unwrap();

        replace_parts(&conn, "m1", &[text_part(0, "a"), text_part(1, "b")]).unwrap();
        assert_eq!(list_parts(&conn, "m1").unwrap().len(), 2);

        replace_parts(&conn, "m1", &[text_part(0, "only")]).unwrap();
        let parts = list_parts(&conn, "m1").unwrap();
        assert_eq!(parts.len(), 1);
        assert!(parts[0].data_json.contains("only"));
    }

    /// The regression that motivated moving transcripts into SQLite: a branch
    /// has to show the shared prefix *plus* its own turns, in order, with the
    /// prefix appearing exactly once.
    #[test]
    fn a_forked_branch_replays_the_shared_prefix_then_its_own_turns() {
        let conn = session_db();
        // A conversation is a *path*, not a bag of roots: t2 hangs off t1, so
        // the parent chain is the transcript. Two turns both parented to NULL
        // would be two unrelated threads, and no branch could reach both.
        insert_turn(&conn, "s1", "t1", None, 1).unwrap();
        insert_turn(&conn, "s1", "t2", Some("t1"), 2).unwrap();
        upsert_message(&conn, "m-t1", "s1", "t1", "user", "{}", 1).unwrap();
        upsert_message(&conn, "m-t2", "s1", "t2", "assistant", "{}", 2).unwrap();

        let branch = fork_at(&conn, "s1", "t1", "alt", Some("try something else"), 100).unwrap();
        assert_eq!(branch.head_turn_id, None, "a new fork owns nothing yet");
        assert_eq!(branch.base_turn_id.as_deref(), Some("t1"));

        let transcript = list_branch_transcript(&conn, "s1").unwrap();
        assert_eq!(transcript.len(), 2, "the main branch still has both turns");
        assert_eq!(transcript[0].id, "m-t1");
        assert_eq!(transcript[1].id, "m-t2");

        set_current_branch(&conn, "s1", "alt").unwrap();
        let forked = list_branch_transcript(&conn, "s1").unwrap();
        assert_eq!(
            forked.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["m-t1"],
            "the fork inherits the prefix up to t1 and nothing after it"
        );

        insert_turn(&conn, "s1", "t3", Some("t1"), 200).unwrap();
        upsert_message(&conn, "m-t3", "s1", "t3", "user", "{}", 200).unwrap();
        let forked = list_branch_transcript(&conn, "s1").unwrap();
        assert_eq!(
            forked.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["m-t1", "m-t3"],
            "shared prefix first, then the fork's own turn"
        );
    }

    /// The bug behind "分支聊了一轮后，上下文看不见了": the first turn written on a
    /// fork was parented to the branch *head*, which a fresh fork does not have,
    /// so it landed with no parent and the transcript walk stopped there. The
    /// branch then rendered one exchange and lost the conversation it was forked
    /// from.
    #[test]
    fn a_turn_resolved_on_a_fork_continues_the_turn_it_forked_at() {
        let conn = session_db();
        insert_turn(&conn, "s1", "t1", None, 1).unwrap();
        insert_turn(&conn, "s1", "t2", Some("t1"), 2).unwrap();
        upsert_message(&conn, "m-t1", "s1", "t1", "user", "{}", 1).unwrap();
        upsert_message(&conn, "m-t2", "s1", "t2", "assistant", "{}", 2).unwrap();
        fork_at(&conn, "s1", "t1", "alt", Some("try something else"), 100).unwrap();
        set_current_branch(&conn, "s1", "alt").unwrap();

        let turn = resolve_turn(&conn, "s1", Some("t3"), 300).unwrap();
        assert_eq!(turn, "t3");
        let stored = get_turn(&conn, "t3").unwrap().expect("the turn exists");
        assert_eq!(
            stored.parent_turn_id.as_deref(),
            Some("t1"),
            "a fork's first turn hangs off the turn it forked at"
        );

        upsert_message(&conn, "m-t3", "s1", "t3", "user", "{}", 300).unwrap();
        assert_eq!(
            list_branch_transcript(&conn, "s1")
                .unwrap()
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            vec!["m-t1", "m-t3"],
            "the prefix survives the fork's own turn"
        );
    }

    /// Rows written before that fix are still in people's databases. The walk
    /// takes one hop back to the base when a fork's turn has no parent, so the
    /// prefix is readable without a migration.
    #[test]
    fn a_fork_turn_written_without_a_parent_still_reads_the_prefix() {
        let conn = session_db();
        insert_turn(&conn, "s1", "t1", None, 1).unwrap();
        upsert_message(&conn, "m-t1", "s1", "t1", "user", "{}", 1).unwrap();
        fork_at(&conn, "s1", "t1", "alt", Some("try something else"), 100).unwrap();
        set_current_branch(&conn, "s1", "alt").unwrap();
        // Exactly what the old code wrote: head set, parent left NULL.
        insert_turn(&conn, "s1", "t3", None, 300).unwrap();
        upsert_message(&conn, "m-t3", "s1", "t3", "user", "{}", 300).unwrap();

        assert_eq!(
            list_branch_transcript(&conn, "s1")
                .unwrap()
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            vec!["m-t1", "m-t3"],
            "the base is a starting point, not a boundary"
        );
    }

    /// Rolling a fork back must not delete turns the parent branch still needs.
    /// This is why `fork_at` leaves `head_turn_id` NULL instead of pointing it
    /// at the fork point.
    #[test]
    fn rollback_on_a_fork_leaves_the_shared_prefix_intact() {
        let conn = session_db();
        insert_turn(&conn, "s1", "t1", None, 1).unwrap();
        upsert_message(&conn, "m-t1", "s1", "t1", "user", "{}", 1).unwrap();
        insert_turn(&conn, "s1", "t2", Some("t1"), 2).unwrap();
        upsert_message(&conn, "m-t2", "s1", "t2", "assistant", "{}", 2).unwrap();

        fork_at(&conn, "s1", "t1", "alt", None, 100).unwrap();
        set_current_branch(&conn, "s1", "alt").unwrap();
        insert_turn(&conn, "s1", "t3", Some("t1"), 300).unwrap();
        upsert_message(&conn, "m-t3", "s1", "t3", "user", "{}", 300).unwrap();

        rollback_to(&conn, "s1", "t1").unwrap();

        let main_branch = {
            set_current_branch(&conn, "s1", DEFAULT_BRANCH_ID).unwrap();
            list_branch_transcript(&conn, "s1")
                .unwrap()
                .iter()
                .map(|m| m.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            main_branch,
            vec!["m-t1", "m-t2"],
            "rolling the fork back must not have taken t2 with it"
        );
    }

    #[test]
    fn fork_rejects_a_turn_that_belongs_to_another_branch() {
        let conn = session_db();
        insert_turn(&conn, "s1", "t1", None, 1).unwrap();
        fork_at(&conn, "s1", "t1", "alt", None, 100).unwrap();
        // `main` keeps growing past the fork point...
        insert_turn(&conn, "s1", "t2", Some("t1"), 2).unwrap();
        set_current_branch(&conn, "s1", "alt").unwrap();
        // ...so from `alt`, t2 is on someone else's chain. Accepting it would
        // produce a branch whose base it cannot reach, which reads as empty.
        fork_at(&conn, "s1", "t2", "alt2", None, 200).unwrap_err();
    }

    #[test]
    fn rolling_back_to_the_fork_point_leaves_only_the_shared_prefix() {
        let conn = session_db();
        insert_turn(&conn, "s1", "t1", None, 1).unwrap();
        upsert_message(&conn, "m1", "s1", "t1", "user", "{}", 1).unwrap();
        fork_at(&conn, "s1", "t1", "alt", None, 100).unwrap();
        set_current_branch(&conn, "s1", "alt").unwrap();
        insert_turn(&conn, "s1", "t3", Some("t1"), 300).unwrap();
        upsert_message(&conn, "m3", "s1", "t3", "user", "{}", 300).unwrap();

        rollback_to(&conn, "s1", "t1").unwrap();

        assert_eq!(
            current_branch(&conn, "s1").unwrap().head_turn_id.as_deref(),
            Some("t1")
        );
        let forked = list_branch_transcript(&conn, "s1").unwrap();
        assert_eq!(
            forked.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["m1"],
            "the fork's own turn is gone, the shared prefix is untouched"
        );
    }

    #[test]
    fn current_branch_falls_back_to_the_root_for_a_session_that_predates_branches() {
        let conn = session_db();
        insert_turn(&conn, "s1", "t1", None, 1).unwrap();
        assert_eq!(
            current_branch(&conn, "s1").unwrap().branch_id,
            DEFAULT_BRANCH_ID
        );
        ensure_default_branch(&conn, "s1", 5).unwrap();
        assert_eq!(
            current_branch(&conn, "s1").unwrap().branch_id,
            DEFAULT_BRANCH_ID
        );
    }

    #[test]
    fn durable_count_spans_branches_so_forking_cannot_reopen_a_frozen_session() {
        let conn = session_db();
        insert_turn(&conn, "s1", "t1", None, 1).unwrap();
        assert_eq!(durable_message_count(&conn, "s1").unwrap(), 0);

        upsert_message(&conn, "m1", "s1", "t1", "user", "{}", 1).unwrap();
        assert_eq!(durable_message_count(&conn, "s1").unwrap(), 1);

        fork_at(&conn, "s1", "t1", "alt", None, 100).unwrap();
        insert_turn(&conn, "s1", "t3", Some("t1"), 300).unwrap();
        upsert_message(&conn, "m3", "s1", "t3", "user", "{}", 300).unwrap();

        assert_eq!(
            durable_message_count(&conn, "s1").unwrap(),
            2,
            "content on a side branch still counts"
        );
    }

    #[test]
    fn a_cycle_in_the_parent_chain_terminates_instead_of_spinning() {
        let conn = session_db();
        conn.execute(
            "INSERT INTO turns (id, session_id, parent_turn_id, seq, started_at)
             VALUES ('a', 's1', 'b', 0, 1), ('b', 's1', 'a', 0, 2)",
            [],
        )
        .unwrap();
        let chain = turn_chain(&conn, Some("a"), None).unwrap();
        assert!(chain.len() <= 4097, "bounded, not infinite");
    }
}
