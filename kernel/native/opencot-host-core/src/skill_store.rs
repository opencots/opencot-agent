// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The installed-skill store: durable records over the three skills roots.
//!
//! This is the skill half of the expert store, and it is deliberately the same
//! store. Both answer one question — "what is installed, and where did it come
//! from" — and both are read by the runtime from SQLite rather than by walking
//! the filesystem on every call.
//!
//! ## What is different from the expert store, and why
//!
//! Experts have two roots; skills have three. The extra one is
//! workspace-local, and it is not merely another provenance value: a skill id
//! can exist in a workspace *and* at user *and* app level at the same time, and
//! the loader resolves that by precedence at read time (`workspace > user >
//! app`). So the table is keyed `(scope_key, id)` rather than `id`:
//!
//!   ('',                 'code-review')   the machine-wide user copy
//!   ('',                 'summarize')     the machine-wide builtin copy
//!   ('C:/work/repo',     'code-review')   this project overrides it
//!
//! A workspace row is an **observation**, not an authority — it records that an
//! override exists. It is kept queryable (so "what does this project override?"
//! is answerable) and distinguishable by its `scope_key` (so it can never be
//! read as the machine-wide truth), but resolution still happens in the
//! loader. [`SkillOrigin::is_authoritative`] is the one place that says which
//! is which.
//!
//! ## The overwrite guard
//!
//! Within one scope, a `user` copy may overwrite a `builtin` one (the user's
//! directory wins; the bundled files are left alone on disk). A `builtin` copy
//! may never overwrite a `user` one — that is what an app upgrade would try, and
//! silently taking effect is exactly the "upgrade changed nothing" confusion the
//! user root exists to prevent. A workspace row never conflicts with a
//! machine-wide one because they are different keys.

use anyhow::{anyhow, Context, Result};
use opencot_protocol::ids::SkillId;
use opencot_protocol::skills::{SkillCatalogEntry, SkillOrigin, SkillPackageRecord};
use rusqlite::{params, Connection, OptionalExtension};

/// DDL for the skill store. Also present verbatim in `storage::migrations`'s
/// always-run batch; see [`ensure_schema`].
pub const SKILL_SCHEMA_SQL: &str = r#"
-- ── Installed skill packages ──
-- One row per (scope, id). `scope_key` is '' for the two machine-wide roots and
-- the workspace root for a workspace-local package, which is what lets the same
-- id exist at several precedences without them overwriting each other.
-- `version` is duplicated out of `record_json` so a pinned lookup is an indexed
-- read rather than a JSON scan.
CREATE TABLE IF NOT EXISTS skill_packages (
  id TEXT NOT NULL,
  scope_key TEXT NOT NULL DEFAULT '',
  version TEXT,
  source_dir TEXT,
  install_state TEXT NOT NULL,
  origin TEXT NOT NULL DEFAULT 'user',
  record_json TEXT NOT NULL,
  installed_at INTEGER,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (scope_key, id)
);
CREATE INDEX IF NOT EXISTS idx_skill_packages_machine_wide
  ON skill_packages(scope_key, install_state, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_skill_packages_origin
  ON skill_packages(origin, updated_at DESC);
"#;

/// Apply [`SKILL_SCHEMA_SQL`]. Idempotent.
pub fn ensure_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SKILL_SCHEMA_SQL)
        .context("apply skill store schema")
}

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

/// Insert or replace one record, unguarded. For tests and internal re-seeding;
/// production registration goes through [`upsert_record_guarded`].
pub fn upsert_record(conn: &Connection, record: &SkillPackageRecord, now: i64) -> Result<()> {
    write_record(conn, record, now)
}

fn write_record(conn: &Connection, record: &SkillPackageRecord, now: i64) -> Result<()> {
    record
        .validate()
        .map_err(|error| anyhow!("skill record {} is invalid: {error}", record.id))?;
    conn.execute(
        "INSERT INTO skill_packages (
           id, scope_key, version, source_dir, install_state, origin, record_json,
           installed_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(scope_key, id) DO UPDATE SET
           version = excluded.version,
           source_dir = excluded.source_dir,
           install_state = excluded.install_state,
           origin = excluded.origin,
           record_json = excluded.record_json,
           installed_at = excluded.installed_at,
           updated_at = excluded.updated_at",
        params![
            record.id.as_str(),
            record.scope_key,
            record.version.as_ref().map(|version| version.as_str().to_owned()),
            record.source_dir,
            install_state_str(record.install_state),
            record.origin.as_str(),
            serde_json::to_string(record)?,
            record.installed_at,
            now,
        ],
    )?;
    Ok(())
}

/// What a guarded registration did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertOutcome {
    /// The row now reflects the incoming record.
    Applied,
    /// A user-installed package already owns this id in this scope, so the
    /// incoming record was a bundled one and was **not** written. Reported, not
    /// forced: the user's install stays authoritative.
    ShadowedByUser,
}

impl UpsertOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            UpsertOutcome::Applied => "applied",
            UpsertOutcome::ShadowedByUser => "shadowedByUser",
        }
    }
}

/// Register one package with the origin guard applied, in one transaction.
///
/// The read-then-write has to be atomic: the desktop and the CLI reconcile the
/// same database concurrently, and a check outside the transaction would let a
/// bundled record that was read first overwrite a user's install that landed
/// in between.
///
/// The refusal is unconditional on version. A user who installed the same
/// version as the bundled copy still installed those bytes themselves, and
/// `origin` records where the files came from.
pub fn upsert_record_guarded(
    conn: &mut Connection,
    record: &SkillPackageRecord,
    now: i64,
) -> Result<UpsertOutcome> {
    let tx = conn.transaction().context("begin skill registration")?;
    let existing = get_record_origin(&tx, &record.scope_key, &record.id)?;
    // Rank, not a hand-written pair table: `user` > `plugin` > `builtin`.
    // Adding an origin must not require remembering every comparison here —
    // that is how a plugin-shadows-builtin row would silently overwrite a
    // user's own copy of the same id.
    if let Some(existing) = existing {
        if existing.authority_rank() > record.origin.authority_rank() {
            return Ok(UpsertOutcome::ShadowedByUser);
        }
    }
    write_record(&tx, record, now)?;
    tx.commit().context("commit skill registration")?;
    Ok(UpsertOutcome::Applied)
}

/// Read only the origin column of one row, without parsing the record JSON.
pub fn get_record_origin(
    conn: &Connection,
    scope_key: &str,
    id: &SkillId,
) -> Result<Option<SkillOrigin>> {
    let raw = conn
        .query_row(
            "SELECT origin FROM skill_packages WHERE scope_key = ?1 AND id = ?2",
            params![scope_key, id.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(raw.as_deref().and_then(SkillOrigin::parse))
}

pub fn get_record(
    conn: &Connection,
    scope_key: &str,
    id: &SkillId,
) -> Result<Option<SkillPackageRecord>> {
    let raw = conn
        .query_row(
            "SELECT record_json FROM skill_packages WHERE scope_key = ?1 AND id = ?2",
            params![scope_key, id.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    raw.map(|raw| {
        serde_json::from_str::<SkillPackageRecord>(&raw)
            .with_context(|| format!("parse stored skill record {raw}"))
    })
    .transpose()
}

pub fn list_records(conn: &Connection) -> Result<Vec<SkillPackageRecord>> {
    let mut stmt = conn
        .prepare("SELECT record_json FROM skill_packages ORDER BY scope_key ASC, id ASC")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut records = Vec::new();
    for row in rows {
        let raw = row?;
        records.push(
            serde_json::from_str::<SkillPackageRecord>(&raw)
                .with_context(|| format!("parse stored skill record {raw}"))?,
        );
    }
    Ok(records)
}

/// Every row carrying one id, across every scope.
///
/// The same id can sit in three roots at once (a workspace override, a
/// user-installed copy, the bundled one), and which copy *is* the skill is the
/// loader's precedence rather than this table's — so a caller asking "where does
/// this skill live" has to see all of them and choose. Returning just the first
/// row would make the answer depend on `ORDER BY` and silently read the bundled
/// copy of a skill the user had replaced.
pub fn records_by_id(conn: &Connection, id: &SkillId) -> Result<Vec<SkillPackageRecord>> {
    let mut stmt = conn
        .prepare("SELECT record_json FROM skill_packages WHERE id = ?1 ORDER BY scope_key ASC")?;
    let rows = stmt.query_map(params![id.as_str()], |row| row.get::<_, String>(0))?;
    let mut records = Vec::new();
    for row in rows {
        let raw = row?;
        records.push(
            serde_json::from_str::<SkillPackageRecord>(&raw)
                .with_context(|| format!("parse stored skill record {raw}"))?,
        );
    }
    Ok(records)
}

/// Every full record in one scope, workspace observations included.
///
/// Pass `""` for the machine-wide scope, which is what startup reconciliation
/// wants: the main process has no workspace to reconcile the others against,
/// and a project's own rows are not the app's to rewrite.
pub fn list_records_in_scope(
    conn: &Connection,
    scope_key: &str,
) -> Result<Vec<SkillPackageRecord>> {
    Ok(list_records(conn)?
        .into_iter()
        .filter(|record| record.scope_key == scope_key)
        .collect())
}

/// The machine-wide catalog: the rows that actually decide what runs.
///
/// Workspace rows are excluded on purpose — they record that a project
/// overrides an id, and a caller asking "what is installed on this machine"
/// must not get a project's local copy mixed in. Use [`list_entries_in_scope`]
/// when the caller really does want one workspace's view.
pub fn list_catalog_entries(conn: &Connection) -> Result<Vec<SkillCatalogEntry>> {
    Ok(list_records(conn)?
        .iter()
        .filter(|record| record.origin.is_authoritative())
        .map(SkillCatalogEntry::from_record)
        .collect())
}

/// One scope's view, including its workspace rows. `scope_key` empty selects
/// the machine-wide rows.
pub fn list_entries_in_scope(
    conn: &Connection,
    scope_key: &str,
) -> Result<Vec<SkillCatalogEntry>> {
    Ok(list_records(conn)?
        .iter()
        .filter(|record| record.scope_key == scope_key)
        .map(SkillCatalogEntry::from_record)
        .collect())
}

/// Every row, workspace observations included, for reporting.
pub fn list_entries_all(conn: &Connection) -> Result<Vec<SkillCatalogEntry>> {
    Ok(list_records(conn)?
        .iter()
        .map(SkillCatalogEntry::from_record)
        .collect())
}

/// Remove one row. Guarded: a bundled package is not removable at runtime — it
/// leaves when the app does, or when startup reconciliation notices its
/// directory is gone.
pub fn remove_record(conn: &Connection, scope_key: &str, id: &SkillId) -> Result<bool> {
    if matches!(
        get_record_origin(conn, scope_key, id)?,
        Some(SkillOrigin::Builtin)
    ) {
        return Err(anyhow!(
            "skill {id} is bundled with the application and cannot be unregistered at runtime"
        ));
    }
    remove_record_unchecked(conn, scope_key, id)
}

/// Unguarded removal, for startup reconciliation: a bundled package whose
/// directory vanished from the shipped root must not linger as a ghost.
pub fn remove_record_unchecked(
    conn: &Connection,
    scope_key: &str,
    id: &SkillId,
) -> Result<bool> {
    let removed = conn.execute(
        "DELETE FROM skill_packages WHERE scope_key = ?1 AND id = ?2",
        params![scope_key, id.as_str()],
    )?;
    Ok(removed > 0)
}

fn install_state_str(state: opencot_protocol::skills::SkillInstallState) -> &'static str {
    state.as_str()
}

// ---------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------

/// Columns of a table, in declaration order. Used by the test that keeps the
/// two copies of this DDL honest — the columns are what has to agree, not the
/// SQL text, which differs by comments and indentation by construction.
#[cfg(test)]
fn columns_of(conn: &Connection, table: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .expect("prepare table_info");
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .expect("query table_info");
    rows.map(|row| row.expect("column name")).collect()
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    /// The DDL is written twice on purpose: once here, once folded into the
    /// always-run batch in `storage::migrations`. Running both is free (every
    /// statement is `CREATE TABLE IF NOT EXISTS`), but a table created by only
    /// one of them would be missing columns for a host that took the other path
    /// — and the symptom would be `no such column: scope_key` at registration
    /// time, in production, on one code path only.
    #[test]
    fn both_copies_of_the_ddl_produce_the_same_columns() {
        let from_store = Connection::open_in_memory().unwrap();
        ensure_schema(&from_store).unwrap();
        let from_migrations = Connection::open_in_memory().unwrap();
        crate::storage::migrations::apply_runtime_migrations(&from_migrations).unwrap();
        ensure_schema(&from_migrations).unwrap();

        assert_eq!(
            columns_of(&from_store, "skill_packages"),
            columns_of(&from_migrations, "skill_packages"),
            "skill_packages differs between skill_store::SKILL_SCHEMA_SQL and the \
             always-run migration batch",
        );

        // Spelled out: a column lost from *both* copies would still pass the
        // comparison above.
        let columns = columns_of(&from_store, "skill_packages");
        for required in [
            "id",
            "scope_key",
            "version",
            "source_dir",
            "install_state",
            "origin",
            "record_json",
            "installed_at",
            "updated_at",
        ] {
            assert!(
                columns.iter().any(|name| name == required),
                "skill_packages lost its `{required}` column: {columns:?}",
            );
        }
    }

    /// The defaults have to be the truthful ones: a row that arrives without an
    /// origin is `user`, and one without a scope is machine-wide.
    ///
    /// There is deliberately no "migrate a pre-registry skill table" case here,
    /// because no such table has ever shipped — this is the first release that
    /// has one. `CREATE TABLE IF NOT EXISTS` is enough: a host either has the
    /// table with the full `(scope_key, id)` key or has no table at all. (Had
    /// an older single-keyed table existed, `IF NOT EXISTS` would silently keep
    /// it and workspace rows would collide with machine-wide ones — which is
    /// exactly why the shape is asserted in the test above rather than assumed.)
    #[test]
    fn a_fresh_table_defaults_a_bare_row_to_machine_wide_user() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        conn.execute(
            "INSERT INTO skill_packages
               (id, version, source_dir, install_state, record_json, installed_at, updated_at)
             VALUES ('legacy', '1.0.0', NULL, 'installed', '{}', NULL, 0)",
            [],
        )
        .expect("a row written without the new columns must still insert");

        let (origin, scope_key): (String, String) = conn
            .query_row(
                "SELECT origin, scope_key FROM skill_packages WHERE id = 'legacy'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(origin, "user", "skills predate this registry and were user-local");
        assert_eq!(scope_key, "", "a pre-scope row is machine-wide");
    }
}
