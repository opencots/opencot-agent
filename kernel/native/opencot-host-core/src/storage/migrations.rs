// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use anyhow::{Context, Result};
use rusqlite::{Connection, params};

const INITIAL_SCHEMA_VERSION: i64 = 1;
/// Schema ledger baseline. Additions that only ensure new tables/columns do not
/// bump it — same convention as the `ensure_column` list below, which grows the
/// shape of tables created by earlier versions. The v11 → v12 upgrade that adds
/// `progress_parts` is covered by `tests/p1_progress_store.rs`. The v12 → v13
/// upgrade adds `expert_packages.origin` (bundled vs user-installed); v13 → v14
/// adds the `skill_packages` table; v14 → v15 adds `plugin_packages.origin`
/// (user vs bundled vs externally-managed); v15 → v16 lets several installed
/// versions of one plugin coexist and re-keys the fence to the installed copy.
///
/// v16 → v17 is the one version in this file that is *destructive*. It adds the
/// VS Code-style transcript tables (`session_messages` /
/// `session_message_parts` / `session_branches`), grows `turns` and
/// `logical_sessions` into the tree columns checkpoint and fork need, and drops
/// the legacy `messages` table. Everything about it is table-shape guarded and
/// therefore re-runnable, **except** the drop — see
/// [`history_cleanup_pending`], which is why that function exists and why the
/// on-disk rollout purge is gated on it rather than on table shape.
///
/// v20 → v21 adds `memory_checkpoints`, the watermark `memory::sync` folds the
/// core files against. It is additive, so it lives in the always-run batch and
/// nothing here is gated: the table has no predecessor to copy from and no
/// destructive step to run once.
///
/// v24 → v25 adds `context_checkpoints`, the record of a conversation being
/// handed over to a *new* session (`session.rotate`). Additive and inseparable
/// from `session_context_folds`: a fold is a cut inside one session, a rotation
/// is a successor session, and merging the two would make the old session's
/// window obey a summary of a conversation it no longer holds.
///
/// v25 → v26 adds `jobs`, the scheduled-task table the host's job loop reads.
/// Additive: `CREATE TABLE IF NOT EXISTS`, no predecessor to copy from and no
/// destructive step to run once, so it lives in the always-run batch exactly
/// like `context_checkpoints` above.
/// v27 adds permanent agent identities and workspace registration.
pub const RUNTIME_SCHEMA_VERSION: i64 = 27;
/// The version whose one-time cleanup ran. Kept separate from
/// [`RUNTIME_SCHEMA_VERSION`] so bumping the baseline later cannot silently
/// re-arm a destructive step: the gate asks about this literal.
pub const HISTORY_CLEANUP_VERSION: i64 = 17;
/// The version that retired the digital-human catalog.
///
/// v20 replaced `digital_human_profiles` / `_dependencies` / `_presets` with a
/// single `agents` table and reshaped `agent_session_compositions` around an
/// `agent_content_hash` pin. Both halves of that are destructive — the three
/// tables have no successor to copy into, and the composition table's old
/// columns (`digital_human_id`, `preset_id`, `expert_refs_json`,
/// `a2a_endpoint_ids_json`) have no meaning in the new model, so a rebuild is
/// the only honest move rather than a column-by-column reinterpretation.
///
/// Like [`HISTORY_CLEANUP_VERSION`], this is gated on the ledger and not on
/// table shape, because `DROP TABLE` is not idempotent the way
/// `CREATE TABLE IF NOT EXISTS` is.
///
/// It also drops the host's crew tables. The user-facing crew store is
/// `<opencotUserData>/crews.json`, so a crew graph survives the upgrade; what
/// cannot survive is a stored member of a participant kind that was removed.
pub const AGENT_CUTOVER_VERSION: i64 = 20;
/// The version that made agents belong to a workspace.
///
/// v22 re-keys `agents` from a global `id` to `(workspace_id, id)`. Gated like
/// the cutover above because a row keyed by a bare id has no workspace to be
/// assigned to — the only honest move is to rebuild and let the files re-index
/// themselves, which they do on the next read.
pub const AGENT_SCOPE_VERSION: i64 = 22;
/// The version that replaced "tool policy" with a permission level.
///
/// v23 renames `agents.core_tool_policy` and
/// `agent_session_compositions.tool_policy_hash` to `permission_level`. That is
/// not a rename: the old value was an opaque string nothing read
/// (`tool-policy:workspace`), the new one is one of `ask` / `accept-edits` /
/// `auto` / `plan`, the same scale the approval picker already uses. An old
/// value is not convertible — "workspace" is not an approval level — so both
/// tables are rebuilt, and the composition rows are dropped rather than
/// reinterpreted. The agent rows re-index themselves from their files; a session
/// whose pin was dropped reads as `legacy`, which is exactly what it is: it
/// predates a pinnable level.
pub const AGENT_PERMISSION_VERSION: i64 = 23;
/// 2 adds the distillation tables (`memory_events`, `memory_candidates`).
/// 3 adds provenance to `memory_items` (`verbatim_quote`, `quote_event_id`,
/// `source_event_ids`).
/// 4 adds the entity layer: `memory_entities`, `memory_entity_aliases`,
/// `memory_entity_pages`, and `memory_items.entity_id`.
/// 5 adds the lifespan layer: episodes, digests, journal, archives, thread
/// anchors, maintenance runs, plus `memory_items.manual` and
/// `memory_entity_pages.user_notes`.
/// 6 adds the reach layer: a real two-level scope on `memory_items`
/// (`agent` / `workspace`), the node tree, the host-file index, and extraction
/// run records.
///
/// The tables are `CREATE TABLE IF NOT EXISTS` and the columns are added by
/// `ensure_column`, so an existing database upgrades on open with no data
/// movement: the bump exists so the number on disk says what the file contains.
///
/// The scope change needs **no backfill**: every row written before v6 already
/// has `scope_type = 'agent'` and `scope_id = namespace`, which is exactly the
/// agent-wide meaning. Old facts stay agent-wide — the conservative reading,
/// since a fact that is visible everywhere is at worst noisy, while one that is
/// hidden from where it belongs is simply lost.
pub const MEMORY_SCHEMA_VERSION: i64 = 6;

/// True when the one-time history cleanup has never run on this database.
///
/// Every other step in this file is safe to repeat because it is guarded by the
/// shape of the table it touches — `CREATE TABLE IF NOT EXISTS` and
/// `ensure_column` are no-ops once converged. **Deletion is not**, and this is
/// the trap worth spelling out: a `DELETE FROM agent_events` written as an
/// "idempotent" always-run statement is idempotent in the literal sense and
/// catastrophic in practice, because it would run on every host start and
/// delete the transcript of the conversation the user just had.
///
/// So the destructive step is the one place in this file that gates on the
/// ledger instead of the schema. `apply_runtime_migrations` stamps
/// [`HISTORY_CLEANUP_VERSION`] at the end, so the answer flips to false the
/// first time the cleanup completes and stays false forever after.
///
/// Call this *before* `apply_runtime_migrations` — the migration stamps the
/// version inside itself, so reading it afterwards always reports "done".
pub fn history_cleanup_pending(conn: &Connection) -> Result<bool> {
    let applied: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations WHERE version >= ?1",
        params![HISTORY_CLEANUP_VERSION],
        |row| row.get(0),
    )?;
    Ok(applied < HISTORY_CLEANUP_VERSION)
}

/// The version that retired the expert package registry.
///
/// Separate from [`RUNTIME_SCHEMA_VERSION`] for the same reason the other
/// one-time cleanups are: bumping the baseline later must not silently re-run a
/// destructive step.
pub const EXPERT_TABLE_CLEANUP_VERSION: i64 = 24;

/// True when the retired expert tables are still present.
///
/// Read *before* the migration stamps [`EXPERT_TABLE_CLEANUP_VERSION`], because
/// after the stamp the answer is always false.
pub fn expert_table_cleanup_pending(conn: &Connection) -> Result<bool> {
    let applied: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations WHERE version >= ?1",
        params![EXPERT_TABLE_CLEANUP_VERSION],
        |row| row.get(0),
    )?;
    Ok(applied < EXPERT_TABLE_CLEANUP_VERSION)
}

/// True when the digital-human catalog has not been retired on this database.
///
/// Read *before* the migration stamps [`AGENT_CUTOVER_VERSION`], for the same
/// reason [`history_cleanup_pending`] is: after the stamp the answer is always
/// "done".
///
/// A database created by this build never has the old tables, so the drop is a
/// no-op there; the gate only matters for a database that predates v20.
pub fn agent_cutover_pending(conn: &Connection) -> Result<bool> {
    let applied: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations WHERE version >= ?1",
        params![AGENT_CUTOVER_VERSION],
        |row| row.get(0),
    )?;
    Ok(applied < AGENT_CUTOVER_VERSION)
}

/// True when agents have not yet been re-keyed to their workspace.
pub fn agent_scope_pending(conn: &Connection) -> Result<bool> {
    let applied: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations WHERE version >= ?1",
        params![AGENT_SCOPE_VERSION],
        |row| row.get(0),
    )?;
    Ok(applied < AGENT_SCOPE_VERSION)
}

/// True when the tool-policy columns have not yet become permission levels.
pub fn agent_permission_pending(conn: &Connection) -> Result<bool> {
    let applied: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations WHERE version >= ?1",
        params![AGENT_PERMISSION_VERSION],
        |row| row.get(0),
    )?;
    Ok(applied < AGENT_PERMISSION_VERSION)
}

/// Drop what v20 replaced. Idempotent because every statement is
/// `DROP TABLE IF EXISTS`, and gated by the caller on the ledger so it runs at
/// most once per database.
///
/// The crew tables are included, and that needs justifying because crews are
/// *not* the digital-human catalog. A stored crew definition names its members
/// as `{ kind: "digital-human", digitalHumanId }`; that arm no longer exists in
/// `CrewMember`, so a pre-v20 crew row can only ever produce a parse error — one
/// per crew, on a list that cannot be repaired because the identity it points at
/// is gone too.
///
/// What this does **not** delete is a user's crews. Those live in
/// `<opencotUserData>/crews.json`, which `opencot/crew/list` reads and the
/// renderer's own migration rewrites member-by-member. The tables here are the
/// host's mirror of that file, and a mirror of a definition that no longer
/// parses is worth less than no mirror.
fn drop_digital_human_catalog(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        DROP TABLE IF EXISTS digital_human_dependencies;
        DROP TABLE IF EXISTS digital_human_presets;
        DROP TABLE IF EXISTS digital_human_profiles;
        -- The composition table is rebuilt rather than altered: four of its
        -- columns describe a composition that no longer exists, and
        -- `agent_content_hash` is a new pin with no source column to copy from.
        DROP TABLE IF EXISTS agent_session_compositions;
        -- Runs and steps first: they reference `crews`.
        DROP TABLE IF EXISTS crew_run_artifacts;
        DROP TABLE IF EXISTS crew_run_steps;
        DROP TABLE IF EXISTS crew_runs;
        DROP TABLE IF EXISTS crew_edges;
        DROP TABLE IF EXISTS crew_members;
        DROP TABLE IF EXISTS crews;
        "#,
    )
    .context("retire the digital-human catalog")
}

pub fn apply_runtime_migrations(conn: &Connection) -> Result<i64> {
    ensure_schema_migrations(conn)?;
    conn.execute(
        "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
        params![INITIAL_SCHEMA_VERSION, now_ms()],
    )?;
    // v20 first: the destructive step has to happen *before* the always-run DDL
    // batch, because that batch is what rebuilds `agent_session_compositions`
    // with the current shape. Dropping afterwards would delete the new table.
    if agent_cutover_pending(conn)? {
        drop_digital_human_catalog(conn)?;
    }
    // v22: the agents table is rebuilt with `(workspace_id, id)` as its key. A
    // row from the global-keyed shape cannot be assigned to a workspace, and the
    // files are the truth anyway, so the next read re-indexes whatever exists.
    if agent_scope_pending(conn)? {
        conn.execute_batch("DROP TABLE IF EXISTS agents;")
            .context("re-key the agents table to its workspace")?;
    }
    // v23: `tool_policy_hash` was an opaque string nothing read; it is now a
    // permission level, which is a different value space. Both tables are
    // rebuilt: the index from the files, the compositions from nothing.
    if agent_permission_pending(conn)? {
        conn.execute_batch(
            "DROP TABLE IF EXISTS agent_session_compositions;
             DROP TABLE IF EXISTS agents;",
        )
        .context("replace tool policy with a permission level")?;
    }
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS context_budget_samples (
            id INTEGER PRIMARY KEY,
            route BLOB NOT NULL CHECK(length(route) = 32),
            kind TEXT NOT NULL CHECK(kind IN ('text','tools','image','attachment')),
            raw INTEGER NOT NULL, baseline INTEGER NOT NULL,
            calibrated INTEGER NOT NULL, actual INTEGER NOT NULL,
            over_limit INTEGER
        );
        CREATE INDEX IF NOT EXISTS context_budget_samples_route
            ON context_budget_samples(route, kind, id);
        CREATE TABLE IF NOT EXISTS session_copies (
            request_id TEXT PRIMARY KEY, target TEXT UNIQUE NOT NULL, source TEXT NOT NULL,
            through_message TEXT NOT NULL, workspace TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS session_copy_turns (turn_id TEXT PRIMARY KEY, source_turn TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS session_recycle (
            session_id TEXT PRIMARY KEY, workspace TEXT NOT NULL, previous TEXT NOT NULL,
            deleted_at INTEGER NOT NULL, purged INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS agent_events (
          event_id TEXT PRIMARY KEY,
          session_id TEXT NOT NULL,
          run_id TEXT NOT NULL,
          lane_id TEXT NOT NULL,
          operation_id TEXT,
          session_seq INTEGER NOT NULL,
          event_type TEXT NOT NULL,
          payload_json TEXT NOT NULL,
          occurred_at INTEGER NOT NULL,
          UNIQUE(session_id, session_seq)
        );
        CREATE INDEX IF NOT EXISTS idx_agent_events_run_seq
          ON agent_events(run_id, session_seq);

        CREATE TABLE IF NOT EXISTS runs (
          id TEXT PRIMARY KEY,
          session_id TEXT NOT NULL,
          lane_id TEXT NOT NULL,
          status TEXT NOT NULL,
          prompt TEXT NOT NULL,
          checkpoint_event_id TEXT,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS run_checkpoints (
          run_id TEXT PRIMARY KEY,
          last_event_id TEXT NOT NULL,
          last_session_seq INTEGER NOT NULL,
          state_json TEXT NOT NULL,
          updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS effect_ledger (
          idempotency_key TEXT PRIMARY KEY,
          run_id TEXT NOT NULL,
          operation_id TEXT NOT NULL,
          effect_type TEXT NOT NULL,
          status TEXT NOT NULL,
          request_json TEXT NOT NULL,
          recovery TEXT NOT NULL DEFAULT '"fail_closed"',
          result_json TEXT,
          error_json TEXT,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS agent_pending_operations (
          operation_id TEXT PRIMARY KEY,
          session_id TEXT NOT NULL,
          run_id TEXT,
          kind TEXT NOT NULL,
          status TEXT NOT NULL,
          request_json TEXT NOT NULL,
          result_json TEXT,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL,
          resolved_at INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_agent_pending_operations_session
          ON agent_pending_operations(session_id, status, updated_at);

        CREATE TABLE IF NOT EXISTS conversations (
          id TEXT PRIMARY KEY,
          workspace_id TEXT NOT NULL,
          title TEXT NOT NULL DEFAULT '',
          mode TEXT NOT NULL DEFAULT 'agent' CHECK (mode IN ('plan','goal','agent')),
          thinking_level TEXT NOT NULL DEFAULT 'off',
          permission_mode TEXT NOT NULL DEFAULT 'inherit',
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL,
          FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_conversations_workspace_updated
          ON conversations(workspace_id, updated_at DESC);

        CREATE TABLE IF NOT EXISTS conversation_messages (
          mid INTEGER PRIMARY KEY AUTOINCREMENT,
          id TEXT NOT NULL UNIQUE,
          conversation_id TEXT NOT NULL,
          run_id TEXT,
          seq INTEGER NOT NULL,
          role TEXT NOT NULL CHECK (role IN ('user','assistant','tool','system')),
          tool_name TEXT,
          is_error INTEGER NOT NULL DEFAULT 0,
          text TEXT NOT NULL DEFAULT '',
          content_json TEXT NOT NULL DEFAULT '{}',
          created_at INTEGER NOT NULL,
          UNIQUE (conversation_id, seq),
          FOREIGN KEY (conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_conversation_messages_conversation
          ON conversation_messages(conversation_id, seq);
        CREATE VIRTUAL TABLE IF NOT EXISTS conversation_messages_fts USING fts5(
          text, content='conversation_messages', content_rowid='mid', tokenize='trigram'
        );
        CREATE TRIGGER IF NOT EXISTS conversation_messages_ai AFTER INSERT ON conversation_messages BEGIN
          INSERT INTO conversation_messages_fts(rowid, text) VALUES (new.mid, new.text);
        END;
        CREATE TRIGGER IF NOT EXISTS conversation_messages_ad AFTER DELETE ON conversation_messages BEGIN
          INSERT INTO conversation_messages_fts(conversation_messages_fts, rowid, text) VALUES ('delete', old.mid, old.text);
        END;
        CREATE TRIGGER IF NOT EXISTS conversation_messages_au AFTER UPDATE OF text ON conversation_messages BEGIN
          INSERT INTO conversation_messages_fts(conversation_messages_fts, rowid, text) VALUES ('delete', old.mid, old.text);
          INSERT INTO conversation_messages_fts(rowid, text) VALUES (new.mid, new.text);
        END;

        CREATE TABLE IF NOT EXISTS workspaces (
          id TEXT PRIMARY KEY,
          name TEXT NOT NULL,
          root_path TEXT NOT NULL UNIQUE,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS resources (
          id TEXT PRIMARY KEY,
          workspace_id TEXT NOT NULL,
          uri TEXT NOT NULL,
          kind TEXT NOT NULL,
          name TEXT NOT NULL,
          relative_path TEXT NOT NULL,
          size INTEGER NOT NULL DEFAULT 0,
          modified_at INTEGER NOT NULL DEFAULT 0,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL,
          UNIQUE(workspace_id, uri),
          FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_resources_workspace
          ON resources(workspace_id, relative_path);

        CREATE TABLE IF NOT EXISTS documents (
          id TEXT PRIMARY KEY,
          resource_id TEXT NOT NULL UNIQUE,
          content TEXT NOT NULL,
          version INTEGER NOT NULL,
          language_id TEXT NOT NULL,
          dirty INTEGER NOT NULL DEFAULT 0,
          updated_at INTEGER NOT NULL,
          FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
        );

        CREATE TABLE IF NOT EXISTS editors (
          id TEXT PRIMARY KEY,
          workspace_id TEXT NOT NULL,
          resource_id TEXT NOT NULL,
          document_id TEXT NOT NULL,
          language_id TEXT NOT NULL,
          selection_json TEXT NOT NULL DEFAULT '{}',
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL,
          UNIQUE(workspace_id, resource_id),
          FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE,
          FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE,
          FOREIGN KEY (document_id) REFERENCES documents(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_editors_workspace
          ON editors(workspace_id, updated_at);

        CREATE TABLE IF NOT EXISTS surfaces (
          id TEXT PRIMARY KEY,
          kind TEXT NOT NULL,
          owner TEXT NOT NULL,
          resource_id TEXT,
          editor_id TEXT,
          extension_instance_id TEXT,
          generation INTEGER NOT NULL,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_surfaces_editor
          ON surfaces(editor_id, updated_at);

        CREATE TABLE IF NOT EXISTS presentations (
          id TEXT PRIMARY KEY,
          surface_id TEXT NOT NULL,
          window_id TEXT NOT NULL,
          mode TEXT NOT NULL,
          mount_token TEXT NOT NULL,
          layout_json TEXT NOT NULL,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL,
          FOREIGN KEY (surface_id) REFERENCES surfaces(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_presentations_surface
          ON presentations(surface_id, updated_at);

        CREATE TABLE IF NOT EXISTS contexts (
          context_id TEXT PRIMARY KEY,
          revision INTEGER NOT NULL,
          generation INTEGER NOT NULL,
          snapshot_json TEXT NOT NULL,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS extension_packages (
          package_id TEXT PRIMARY KEY,
          manifest_json TEXT NOT NULL,
          source TEXT NOT NULL,
          version TEXT NOT NULL,
          trust TEXT NOT NULL,
          permissions_json TEXT NOT NULL,
          contributions_json TEXT NOT NULL,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS extension_instances (
          instance_id TEXT PRIMARY KEY,
          package_id TEXT NOT NULL,
          workspace_id TEXT NOT NULL,
          generation INTEGER NOT NULL,
          status TEXT NOT NULL,
          activation_state TEXT NOT NULL,
          last_error TEXT,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL,
          FOREIGN KEY (package_id) REFERENCES extension_packages(package_id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_extension_instances_workspace
          ON extension_instances(workspace_id, updated_at);

        CREATE TABLE IF NOT EXISTS extension_bindings (
          binding_id TEXT PRIMARY KEY,
          instance_id TEXT NOT NULL,
          target_kind TEXT NOT NULL,
          target_id TEXT NOT NULL,
          context_id TEXT NOT NULL,
          surface_id TEXT NOT NULL,
          mount_token TEXT NOT NULL,
          generation INTEGER NOT NULL,
          state TEXT NOT NULL,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL,
          FOREIGN KEY (instance_id) REFERENCES extension_instances(instance_id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_extension_bindings_instance
          ON extension_bindings(instance_id, updated_at);

        CREATE TABLE IF NOT EXISTS plugin_packages (
          -- The identity of ONE installed copy. Several copies of the same
          -- plugin (different versions) coexist, which is why `plugin_id` is
          -- no longer UNIQUE below and why the fence hangs off this instead.
          -- The desktop still sends `packageId == pluginId` (mcp-runtime.ts),
          -- so until it varies this with the version a second install of one
          -- plugin id is rejected by the (plugin_id, version) unique index
          -- rather than silently colliding.
          package_id TEXT PRIMARY KEY,
          plugin_id TEXT NOT NULL,
          version TEXT NOT NULL,
          runtime TEXT NOT NULL,
          format TEXT NOT NULL,
          -- Who owns this install's lifecycle: 'user' (ours to manage),
          -- 'bundled' (ships with the app, ours to upgrade but not to delete),
          -- 'external' (observed only — a DSH/VS Code compat surface owns it).
          -- Added in v15; rows written before it were all user installs, so
          -- the default states the truth rather than guessing.
          origin TEXT NOT NULL DEFAULT 'user',
          -- Absolute path of the installed tree. Empty until the JSON store's
          -- fields finish migrating across; the `allowedRoots` gate treats an
          -- empty value as "not yet describable" and refuses it, so a
          -- half-migrated row can never be registered against a live root.
          install_path TEXT NOT NULL DEFAULT '',
          source_json TEXT NOT NULL,
          manifest_json TEXT NOT NULL,
          permissions_json TEXT NOT NULL DEFAULT '[]',
          enabled INTEGER NOT NULL DEFAULT 0,
          trust TEXT NOT NULL DEFAULT 'unknown',
          generation INTEGER NOT NULL DEFAULT 1,
          status TEXT NOT NULL DEFAULT 'installed',
          last_error TEXT,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL,
          -- Table constraints come last: SQLite rejects one that is followed
          -- by another column definition, so this cannot be moved up next to
          -- the columns it covers. Two copies of the same plugin at the same
          -- version are one install, not two — this is the constraint that
          -- actually prevented collisions, where `plugin_id` being unique was
          -- forbidding something it had no business forbidding.
          UNIQUE (plugin_id, version)
        );
        -- NOTE: the two `plugin_packages` indexes are created in the versioned
        -- step below, not here. This batch runs against databases that predate
        -- the `origin` column, where `CREATE TABLE IF NOT EXISTS` is a no-op and
        -- an index naming `origin` has nothing to bind to. Same rule for the
        -- fence backfill at the end of this batch: anything that reads a
        -- column a versioned step adds has to run after that step, or the
        -- always-run batch is what breaks the upgrade it exists to survive.
        CREATE TABLE IF NOT EXISTS plugin_connectors (
          connector_id TEXT PRIMARY KEY,
          package_id TEXT NOT NULL REFERENCES plugin_packages(package_id) ON DELETE CASCADE,
          spec_json TEXT NOT NULL,
          status TEXT NOT NULL DEFAULT 'stopped',
          last_error TEXT,
          updated_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS plugin_generations (
          -- Fences ONE installed copy, so it is keyed by the copy's identity.
          -- It used to be keyed by `plugin_id`, which is right only while a
          -- plugin has exactly one install; with several versions installed,
          -- two of them shared one fence row and the second registration
          -- silently overwrote the first's generation and mount token.
          package_id TEXT PRIMARY KEY REFERENCES plugin_packages(package_id) ON DELETE CASCADE,
          plugin_id TEXT NOT NULL,
          generation INTEGER NOT NULL,
          mount_token TEXT NOT NULL,
          active INTEGER NOT NULL DEFAULT 0,
          updated_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS plugin_connector_generations (
          connector_id TEXT PRIMARY KEY,
          package_id TEXT NOT NULL,
          plugin_id TEXT NOT NULL,
          generation INTEGER NOT NULL,
          mount_token TEXT NOT NULL,
          active INTEGER NOT NULL DEFAULT 0,
          updated_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS plugin_tools (
          tool_id TEXT PRIMARY KEY,
          package_id TEXT NOT NULL REFERENCES plugin_packages(package_id) ON DELETE CASCADE,
          connector_id TEXT,
          tool_name TEXT NOT NULL,
          capability TEXT NOT NULL,
          schema_json TEXT NOT NULL,
          enabled INTEGER NOT NULL DEFAULT 1,
          updated_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS plugin_events (
          event_id INTEGER PRIMARY KEY AUTOINCREMENT,
          package_id TEXT NOT NULL,
          event_type TEXT NOT NULL,
          payload_json TEXT NOT NULL,
          created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_plugin_events_package ON plugin_events(package_id, created_at);
        CREATE TABLE IF NOT EXISTS external_memory_refs (
          ref_id TEXT PRIMARY KEY,
          provider TEXT NOT NULL,
          source_uri TEXT NOT NULL,
          scope_type TEXT NOT NULL,
          scope_id TEXT,
          content_hash TEXT NOT NULL,
          sensitivity TEXT NOT NULL DEFAULT 'normal',
          provenance_json TEXT NOT NULL DEFAULT '{}',
          content TEXT NOT NULL,
          context_id TEXT,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL,
          UNIQUE(provider, source_uri, content_hash, scope_type, scope_id)
        );
        CREATE INDEX IF NOT EXISTS idx_external_memory_scope ON external_memory_refs(scope_type, scope_id, updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_external_memory_context ON external_memory_refs(context_id, updated_at DESC);

        -- v21: the memory-sync watermark. Deliberately four columns and no
        -- status: the start of a checkpoint IS the previous `end_turn + 1`, so
        -- "summarised" and "not yet summarised" are adjacent intervals rather
        -- than a flag that can disagree with the rows it sits next to. A
        -- `summarized` column here would make two representations of one fact,
        -- and the flag is the one that can lie — a crash between folding the
        -- files and flipping the flag leaves a range marked done that was never
        -- folded. `memory::sync` derives every start from this table and the
        -- INSERT re-checks adjacency, so the invariant is enforced by the
        -- schema's contents rather than by a reader remembering to filter.
        CREATE TABLE IF NOT EXISTS memory_checkpoints (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          summary TEXT,
          start_turn INTEGER NOT NULL,
          end_turn INTEGER NOT NULL,
          created_at INTEGER NOT NULL
        );
    "#,
    )?;
    // v15 → v16, in this order and no other: the columns first, then the two
    // table rebuilds that need them, then the indexes and the fence backfill
    // that need the rebuilt shape. Anything reordered here fails on a database
    // that predates the change, and only on that database — which is exactly
    // the case no test in this repo was covering, because they all start from
    // an empty file and let the always-run batch above create the new shape.
    //
    // 1. `origin` / `install_path` exist, so the rebuild can name them.
    ensure_column(
        conn,
        "plugin_packages",
        "origin",
        "TEXT NOT NULL DEFAULT 'user'",
    )?;
    ensure_column(
        conn,
        "plugin_packages",
        "install_path",
        "TEXT NOT NULL DEFAULT ''",
    )?;
    // Nullable on purpose. This table has no foreign key and exists to outlive
    // the connector row, so a row that predates per-copy identity genuinely has
    // no copy to name — NOT NULL with a default would have every old row claim
    // that some default string is a package id, which is a worse lie than NULL.
    // New rows always carry one: `connector_upsert` writes it.
    ensure_column(conn, "plugin_connector_generations", "package_id", "TEXT")?;
    // 2. Re-key the fence, then drop the UNIQUE that forbade two versions.
    rebuild_plugin_generations_for_copies(conn)?;
    rebuild_plugin_packages_for_versions(conn)?;
    // 3. Now the indexes: the catalog listing filters on `origin`, so it is
    //    indexed rather than scanned — `external` rows stay in the table (they
    //    are facts about the machine) but are excluded from the authoritative
    //    answer.
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_plugin_packages_origin
           ON plugin_packages(origin, plugin_id);",
    )
    .context("create plugin_packages origin index")?;
    // Several versions may be installed side by side, but only one of them
    // runs. A partial UNIQUE index makes that a property of the schema rather
    // than a habit of `set_enabled`: a second writer, a manual SQL edit, or a
    // code path that forgets the check cannot get past it.
    conn.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_plugin_packages_one_enabled
           ON plugin_packages(plugin_id) WHERE enabled = 1;",
    )
    .context("create the one-enabled-copy-per-plugin index")?;
    // 4. Backfill a fence for any installed copy that has none.
    //
    //    Keyed by `package_id` (the installed copy) rather than `plugin_id`.
    //    The old form matched on `plugin_id`, correct only while a plugin had
    //    exactly one install; with several versions installed it would give the
    //    first copy a fence row and silently skip the rest, leaving those
    //    copies unfenced. Grouped rather than trusted to be one row per copy,
    //    because a legacy database can hold several rows sharing a
    //    `package_id` if a caller ever sent one.
    conn.execute_batch(
        "INSERT INTO plugin_generations (package_id, plugin_id, generation, mount_token, active, updated_at)
           SELECT package_id, plugin_id, MAX(generation), 'mount-' || MAX(generation), MAX(enabled), MAX(updated_at)
           FROM plugin_packages
           GROUP BY package_id
           HAVING NOT EXISTS (SELECT 1 FROM plugin_generations g WHERE g.package_id = plugin_packages.package_id);",
    )
    .context("backfill plugin_generations for installed copies")?;
    // v15 → v16: several installed versions of one plugin may coexist.
    //
    // `plugin_packages.plugin_id` loses UNIQUE in favour of
    // `UNIQUE (plugin_id, version)`: the old constraint forbade two *versions*
    // rather than two *copies*, which is the wrong thing to forbid. SQLite
    // cannot drop a UNIQUE constraint in place, so the table is rebuilt.
    //
    // `plugin_generations` re-keys from `plugin_id` to `package_id` for the
    // same reason — the fence belongs to one installed copy, and with several
    // versions sharing one `plugin_id` row the second registration overwrote
    // the first copy's generation and mount token. That is a primary-key
    // change, so it needs a new table rather than an `ALTER`.
    //
    // Both rebuilds are no-ops on a database already at v16. The guard is the
    // table's column shape, not the recorded version, because
    // `schema_migrations` can legitimately lag the actual schema — that is
    // exactly what the v11 migration fixture constructs.
    rebuild_plugin_generations_for_copies(conn)?;
    rebuild_plugin_packages_for_versions(conn)?;
    for (table, column, definition) in [
        ("runs", "workspace_id", "TEXT"),
        ("runs", "resource_id", "TEXT"),
        ("runs", "document_id", "TEXT"),
        ("runs", "editor_id", "TEXT"),
        ("runs", "surface_id", "TEXT"),
        ("runs", "context_id", "TEXT"),
        ("runs", "generation", "INTEGER"),
        (
            "runs",
            "request_metadata_json",
            "TEXT NOT NULL DEFAULT '{}'",
        ),
        (
            "effect_ledger",
            "recovery",
            "TEXT NOT NULL DEFAULT '\"fail_closed\"'",
        ),
        ("resources", "content_hash", "TEXT NOT NULL DEFAULT ''"),
        ("resources", "present", "INTEGER NOT NULL DEFAULT 1"),
        ("resources", "is_binary", "INTEGER NOT NULL DEFAULT 0"),
        ("resources", "is_large", "INTEGER NOT NULL DEFAULT 0"),
        ("documents", "content_hash", "TEXT NOT NULL DEFAULT ''"),
        (
            "documents",
            "observed_content_hash",
            "TEXT NOT NULL DEFAULT ''",
        ),
        (
            "documents",
            "observed_modified_at",
            "INTEGER NOT NULL DEFAULT 0",
        ),
        ("documents", "observed_size", "INTEGER NOT NULL DEFAULT 0"),
        (
            "documents",
            "external_change",
            "TEXT NOT NULL DEFAULT 'none'",
        ),
    ] {
        ensure_column(conn, table, column, definition)?;
    }
    if table_exists(conn, "logical_sessions")? {
        ensure_column(conn, "logical_sessions", "workspace_id", "TEXT")?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_logical_sessions_workspace
             ON logical_sessions(workspace_id, status, updated_at DESC)",
            [],
        )?;
    }
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS l1_registry_snapshots (
          singleton_id INTEGER PRIMARY KEY CHECK (singleton_id = 1),
          captured_at_ms INTEGER NOT NULL,
          hash TEXT NOT NULL,
          snapshot_json TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS progress_parts (
          run_id TEXT NOT NULL,
          sequence INTEGER NOT NULL,
          source_event_id TEXT NOT NULL UNIQUE,
          observed_at_ms INTEGER NOT NULL,
          part_json TEXT NOT NULL,
          PRIMARY KEY (run_id, sequence)
        );
        CREATE INDEX IF NOT EXISTS idx_progress_parts_run_sequence
          ON progress_parts(run_id, sequence);

        -- ── VS Code-style transcript: turns form a tree, messages hang off a
        -- turn, and the visible shape of a message is a list of typed parts ──
        -- A turn is a node in a tree, not a row in a log. `turns` already
        -- carries status / provider / token accounting for the host's own
        -- bookkeeping, so it grows the two columns that make it addressable
        -- (see the `ensure_column` calls below) rather than being duplicated
        -- by a parallel table that would then have to be kept in sync.
        --
        -- `session_messages` is keyed by id, not by (turn, seq): parts reference
        -- the id, and the renderer upserts by id, so a row that moved within a
        -- turn must not require rewriting its children. `UNIQUE (turn_id, seq)`
        -- still makes ordering deterministic and makes a double-write a
        -- constraint violation rather than a silent duplicate.
        CREATE TABLE IF NOT EXISTS session_messages (
          id           TEXT PRIMARY KEY,
          session_id   TEXT NOT NULL,
          turn_id      TEXT NOT NULL,
          role         TEXT NOT NULL CHECK (role IN ('user','assistant','system','tool')),
          seq          INTEGER NOT NULL,
          content_json TEXT NOT NULL DEFAULT '{}',
          created_at   INTEGER NOT NULL,
          UNIQUE (turn_id, seq)
        );
        CREATE INDEX IF NOT EXISTS idx_session_messages_session_seq
          ON session_messages(session_id, seq);
        CREATE INDEX IF NOT EXISTS idx_session_messages_turn_seq
          ON session_messages(turn_id, seq);
        -- `session_messages.run_id` is added by an `ensure_column` further
        -- down, not here: it is a column on a table the batch above creates, so
        -- the ALTER belongs with the other shape-guarded steps. It records
        -- which run produced a message, when one did. Nullable on purpose — a
        -- user turn typed into the composer has no run, and a placeholder would
        -- look like a run that exists. `session::agent_capture` fills it while
        -- an agent run streams, which is what lets
        -- `agent_gateway::snapshot::build_chat_history` answer a run's request
        -- from the transcript instead of from the un-schema'd
        -- `conversation_messages` table — which is exactly the second authority
        -- this migration set out to remove.

        -- The authoritative part list. `content_json` above stays for the
        -- legacy flat text, but anything the UI renders as structured content
        -- lives here, one row per part, so a checkpoint can truncate at part
        -- granularity and a fork can copy a prefix without re-parsing JSON.
        CREATE TABLE IF NOT EXISTS session_message_parts (
          message_id TEXT NOT NULL REFERENCES session_messages(id) ON DELETE CASCADE,
          idx        INTEGER NOT NULL,
          kind       TEXT NOT NULL,
          data_json  TEXT NOT NULL,
          PRIMARY KEY (message_id, idx)
        );

        -- Named branches. A branch is a head pointer into the turn tree; forking
        -- writes a new head and a new turn whose `parent_turn_id` names the turn
        -- it branched from, so the shared prefix is never copied. This is the
        -- replacement for `conversation.fork`, which produced an unlinked full
        -- duplicate that no `session.*` method could reach.
        --
        -- `base_turn_id` is what makes reading a branch cheap. Without it, "which
        -- turns are on this branch" is a graph question — walk the parent chain
        -- and decide where it crosses into the parent branch, which is not
        -- decidable from the chain alone. With it, the walk stops the moment it
        -- reaches the fork point: `NULL` on the root branch means "walk to the
        -- root and include everything", and a fork records the turn it split at.
        CREATE TABLE IF NOT EXISTS session_branches (
          session_id       TEXT NOT NULL,
          branch_id        TEXT NOT NULL,
          head_turn_id     TEXT,
          base_turn_id     TEXT,
          parent_branch_id TEXT,
          label            TEXT,
          created_at       INTEGER NOT NULL,
          PRIMARY KEY (session_id, branch_id)
        );
        CREATE INDEX IF NOT EXISTS idx_session_branches_session
          ON session_branches(session_id, created_at);

        -- Where the model's view of a session was cut, and what replaced the cut.
        --
        -- The transcript above is the *record*: every message stays, and the
        -- panel keeps drawing them. A run does not send the record — it sends a
        -- window of it, and when that window gets too long the oldest part is
        -- folded into a summary. This table is the pointer that makes the fold
        -- survive: `through_message_id` is the last message the summary stands
        -- for, so the next turn sends the summary plus everything after it
        -- instead of re-summarising the same history on every turn.
        --
        -- `through_message_id`, not a sequence number: `session_messages.seq` is
        -- per turn (`UNIQUE (turn_id, seq)`), so it cannot order two turns.
        -- One row per compaction, not one row per session.
        --
        -- The first shape kept the newest mark only, which made a second fold
        -- silently erase the record of the first: the transcript could no longer
        -- say where it had been cut before, and the earlier summary was gone with
        -- no way to get it back. The window still uses the newest row; the older
        -- ones stay so the pane can mark every place the conversation was folded.
        --
        -- `id` rather than a composite key: two folds in the same millisecond are
        -- possible when a run compacts on entry and again on overflow, and a
        -- `(session_id, created_at)` key would drop one of them.
        -- A new name, not a reshape: `CREATE TABLE IF NOT EXISTS` will not alter a
        -- table that already exists, so v18's one-row-per-session shape would have
        -- kept its old primary key and the append-only queries would fail on every
        -- start. The old table stays where it is and simply stops being read.
        CREATE TABLE IF NOT EXISTS session_context_folds (
          id                 INTEGER PRIMARY KEY AUTOINCREMENT,
          session_id         TEXT NOT NULL,
          through_message_id TEXT NOT NULL,
          summary            TEXT NOT NULL,
          model_id           TEXT,
          tokens_before      INTEGER NOT NULL DEFAULT 0,
          tokens_after       INTEGER NOT NULL DEFAULT 0,
          created_at         INTEGER NOT NULL,
          updated_at         INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_session_context_folds_session
          ON session_context_folds(session_id, created_at);

        -- Where a conversation was *handed over*, not merely folded.
        --
        -- A fold keeps the session and shrinks the window; a rotation ends the
        -- session's usefulness as a working context and starts a new one. The
        -- two are not the same record and neither can stand in for the other:
        -- `session_context_folds` is read by `assemble` to build the window of
        -- the session it belongs to, while this table is read to answer "this
        -- conversation continues in that one, and here is what was carried
        -- over". Writing a rotation into the folds table would make the old
        -- session's window start from a summary of a conversation it is no
        -- longer having.
        --
        -- `next_session_id` is nullable because not every checkpoint starts a
        -- new session: `kind` is a small enum of intents and only `rotate`
        -- names a successor today. Leaving it NULL rather than empty keeps
        -- "there is no successor" distinguishable from "the successor is ''".
        --
        -- `through_message_id` follows `session_context_folds`: `seq` is per
        -- turn (`UNIQUE (turn_id, seq)`) and cannot order two turns, so the cut
        -- is named by the message it stands for.
        CREATE TABLE IF NOT EXISTS context_checkpoints (
          id                 INTEGER PRIMARY KEY AUTOINCREMENT,
          session_id         TEXT NOT NULL,
          next_session_id    TEXT,
          kind               TEXT NOT NULL,
          through_message_id TEXT,
          summary            TEXT NOT NULL,
          model_id           TEXT,
          tokens_before      INTEGER NOT NULL DEFAULT 0,
          tokens_after       INTEGER NOT NULL DEFAULT 0,
          message_count      INTEGER NOT NULL DEFAULT 0,
          created_at         INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_context_checkpoints_session
          ON context_checkpoints(session_id, created_at);

        -- Explicitly named restore points. *Implicit* checkpoints need no table —
        -- every turn is already a place the branch can be rolled back to — so
        -- this holds only the ones a user asked to keep and named, which is the
        -- part that cannot be re-derived from the transcript.
        CREATE TABLE IF NOT EXISTS session_checkpoints (
          id         TEXT PRIMARY KEY,
          session_id TEXT NOT NULL,
          branch_id  TEXT NOT NULL,
          turn_id    TEXT NOT NULL,
          label      TEXT NOT NULL DEFAULT '',
          created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_session_checkpoints_session
          ON session_checkpoints(session_id, branch_id, created_at);

        -- ── Scheduled jobs ──
        -- The host's cron-like task loop. `id` is the business key the caller
        -- chooses (an idempotency key): re-saving the same id updates the row
        -- rather than creating a second timer. `next_run_at` is epoch
        -- milliseconds, the earliest moment the loop will fire it. `params` is
        -- the JSON a run is built from: a required `prompt` plus an optional
        -- `model` and `metadata`.
        CREATE TABLE IF NOT EXISTS jobs (
          id           TEXT PRIMARY KEY,
          cron         TEXT NOT NULL,
          enabled      INTEGER NOT NULL DEFAULT 1,
          next_run_at  INTEGER NOT NULL,
          last_run_at  INTEGER,
          params       TEXT NOT NULL DEFAULT '{}',
          created_at   INTEGER NOT NULL,
          updated_at   INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_jobs_enabled_next
          ON jobs(enabled, next_run_at);

        -- Execution history for scheduled jobs. Each fire (whether from the
        -- clock or an explicit "run now") appends one row; the scheduler updates
        -- it when the run reaches a terminal state. Kept additive like `jobs`.
        CREATE TABLE IF NOT EXISTS job_runs (
          id          INTEGER PRIMARY KEY AUTOINCREMENT,
          job_id      TEXT NOT NULL,
          status      TEXT NOT NULL,
          session_id  TEXT,
          run_id      TEXT,
          trigger     TEXT NOT NULL DEFAULT 'schedule',
          started_at  INTEGER NOT NULL,
          finished_at INTEGER,
          error       TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_job_runs_job
          ON job_runs(job_id, started_at DESC);

        -- ── Provider and model configuration ──
        -- These used to live only in the Electron frontend's
        -- `provider_settings.json`, pushed into the runtime on startup and held
        -- in a `HashMap` behind an `RwLock`. That made the runtime a mirror
        -- rather than an authority — the CLI and the stdio transport saw no
        -- provider state at all — and it dropped the per-model metadata on the
        -- way in, because the runtime's record carried `models: Vec<String>`
        -- when the frontend had a whole `ModelBinding`.
        --
        -- Models are rows rather than a JSON column because their metadata is
        -- what a run budgets against: `context_window` bounds the conversation
        -- and `max_tokens` bounds one answer, and a composer that cannot see
        -- them cannot tell a user they have headroom they do not.
        --
        -- `context_window` / `max_tokens` are nullable and `NULL` means "the
        -- provider's own value". Baking a default into the schema would
        -- silently cap a model whose real limit is larger, and the user would
        -- have no way to tell that from a genuine provider limit.
        --
        -- No secret is stored here. `has_secret` is a boolean so a listing can
        -- render "configured" without the value ever crossing this boundary;
        -- keys stay in the frontend credential store and are pushed per call.
        CREATE TABLE IF NOT EXISTS llm_providers (
          id           TEXT PRIMARY KEY,
          vendor_key   TEXT NOT NULL,
          display_name TEXT,
          protocol     TEXT,
          api_style    TEXT,
          base_url     TEXT,
          auth_kind    TEXT NOT NULL DEFAULT 'api_key_and_base_url',
          has_secret   INTEGER NOT NULL DEFAULT 0,
          enabled      INTEGER NOT NULL DEFAULT 1,
          headers_json TEXT NOT NULL DEFAULT '{}',
          created_at   INTEGER NOT NULL,
          updated_at   INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS protected_credentials (
          scope TEXT NOT NULL CHECK(scope IN ('model','account','device')),
          slot TEXT NOT NULL,
          sealed BLOB NOT NULL,
          PRIMARY KEY (scope, slot)
        );
        CREATE TRIGGER IF NOT EXISTS clear_provider_credential_delete AFTER DELETE ON llm_providers
        BEGIN DELETE FROM protected_credentials WHERE scope='model' AND slot=OLD.id; END;
        CREATE TRIGGER IF NOT EXISTS clear_provider_credential_update AFTER UPDATE ON llm_providers
        BEGIN DELETE FROM protected_credentials WHERE scope='model' AND slot=OLD.id; END;

        CREATE TABLE IF NOT EXISTS llm_models (
          provider_id                 TEXT NOT NULL,
          model_id                    TEXT NOT NULL,
          label                       TEXT,
          context_window              INTEGER,
          max_tokens                  INTEGER,
          supports_reasoning          INTEGER,
          supports_vision             INTEGER,
          supported_thinking_levels_json TEXT NOT NULL DEFAULT '[]',
          enabled                     INTEGER NOT NULL DEFAULT 1,
          updated_at                  INTEGER NOT NULL,
          PRIMARY KEY (provider_id, model_id),
          FOREIGN KEY (provider_id) REFERENCES llm_providers(id) ON DELETE CASCADE
        );
        -- `provider_for_model` resolves a bare model id back to a provider, which
        -- is the only way the agent gets a provider for a run that carried just
        -- a model string.
        CREATE INDEX IF NOT EXISTS idx_llm_models_model
          ON llm_models(model_id);

        -- ── Agents + agent session composition ──
        -- A workspace claim belongs to this database. Never infer ownership
        -- from a shared directory name or a client-provided workspace id.
        CREATE TABLE IF NOT EXISTS workspace_claims (
          workspace_id TEXT PRIMARY KEY,
          registration_id TEXT NOT NULL UNIQUE
        );
        -- The directory alias stays reserved even after deletion. This keeps
        -- old slug-only references from following a new agent.
        CREATE TABLE IF NOT EXISTS agent_identities (
          uid TEXT PRIMARY KEY,
          workspace_id TEXT NOT NULL,
          agent_id TEXT NOT NULL,
          retired_at INTEGER,
          request_id TEXT,
          request_hash TEXT,
          UNIQUE (workspace_id, agent_id),
          UNIQUE (workspace_id, request_id)
        );

        -- This row is an **index over the files**, not the truth. Every read
        -- parses `AGENT.md` and rewrites the row from it, so a `git pull` or a
        -- hand edit shows up on the next request. It exists because callers
        -- legitimately want SQL joins, not because it owns anything.
        CREATE TABLE IF NOT EXISTS agents (
          workspace_id TEXT NOT NULL,
          id TEXT NOT NULL,
          name TEXT NOT NULL,
          description TEXT NOT NULL DEFAULT '',
          avatar TEXT,
          model_id TEXT NOT NULL DEFAULT '',
          permission_level TEXT NOT NULL DEFAULT '',
          skill_ids_json TEXT NOT NULL DEFAULT '[]',
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL,
          PRIMARY KEY (workspace_id, id)
        );
        CREATE INDEX IF NOT EXISTS idx_agents_workspace_updated
          ON agents(workspace_id, updated_at DESC);

        -- One row per agent-bound session. `kind` is the whole point: 'pinned'
        -- means the row is authoritative and frozen, 'legacy' means the session
        -- predates composition snapshots and must be restored read-only. A
        -- legacy row is never backfilled with an agent id, a model or a skill
        -- list -- an upgrade is a new session, not a retrofitted fact.
        --
        -- `agent_content_hash` is what makes "the agent was edited" and "the
        -- session's history changed" two different events: the row can be
        -- rewritten, the pin cannot.
        CREATE TABLE IF NOT EXISTS agent_session_compositions (
          session_id TEXT PRIMARY KEY,
          agent_id TEXT,
          agent_content_hash TEXT NOT NULL DEFAULT '',
          model_id TEXT,
          permission_level TEXT,
          skill_ids_json TEXT NOT NULL DEFAULT '[]',
          captured_at INTEGER,
          kind TEXT NOT NULL DEFAULT 'legacy' CHECK (kind IN ('pinned', 'legacy')),
          composition_locked INTEGER NOT NULL DEFAULT 0,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_agent_session_compositions_agent
          ON agent_session_compositions(agent_id, updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_agent_session_compositions_kind
          ON agent_session_compositions(kind, updated_at DESC);

        -- Which intents a run may use, decided at three scopes.
        --
        -- A card is a suite of nineteen prompts; in practice a project wants
        -- eight of them, or wants one muted for a single conversation. Without
        -- a place to say that, the only switch is the whole card, and people
        -- edit the prompt to say "do not use this" — which is a worse place to
        -- keep the decision, because it then travels into the frozen version.
        --
        -- `scope_kind` is `global` (this install), `workspace` (this project) or
        -- `session` (this conversation). `scope_key` is the empty string for
        -- global, the workspace id, or the session id. `intent_id` is a member
        -- id, or the empty string for the card itself. The most specific scope
        -- that has a row wins, so a session can mute something its workspace
        -- enabled and vice versa — the same shape VS Code's customizations use
        -- for their enablement decisions.
        CREATE TABLE IF NOT EXISTS intent_enablement (
          scope_kind TEXT NOT NULL CHECK (scope_kind IN ('global', 'workspace', 'session')),
          scope_key TEXT NOT NULL,
          set_id TEXT NOT NULL,
          intent_id TEXT NOT NULL DEFAULT '',
          enabled INTEGER NOT NULL,
          updated_at INTEGER NOT NULL,
          PRIMARY KEY (scope_kind, scope_key, set_id, intent_id)
        );
        CREATE INDEX IF NOT EXISTS idx_intent_enablement_scope
          ON intent_enablement(scope_kind, scope_key, set_id);

        -- Which tools one conversation may use, when it disagrees with its
        -- agent.
        --
        -- The agent's own list lives in AGENT.md (	ools:), so it is diffable
        -- and the session pins it by content hash like every other part of the
        -- agent. This table is the other layer: a conversation that wants one
        -- tool off *now* without editing the agent everyone else uses. There is
        -- no global or workspace scope — the agent already is the workspace-level
        -- statement, and a third layer would be a place to hide a mistake.
        CREATE TABLE IF NOT EXISTS tool_enablement (
          session_id TEXT NOT NULL,
          item TEXT NOT NULL,
          enabled INTEGER NOT NULL,
          updated_at INTEGER NOT NULL,
          PRIMARY KEY (session_id, item)
        );

        -- ── Crew definitions ──
        -- A crew is a *reference graph*: `crew_members` holds one row per member
        -- with the member's whole wire JSON, `crew_edges` one row per edge. Both
        -- are projections of `crews.definition_json` written in the same
        -- transaction, so a definition can always be read back from either side.
        -- No identity (persona / preset / model / avatar) is ever stored here.
        CREATE TABLE IF NOT EXISTS crews (
          id TEXT PRIMARY KEY,
          name TEXT NOT NULL,
          orchestration TEXT NOT NULL,
          definition_json TEXT NOT NULL,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_crews_updated
          ON crews(updated_at DESC, id);

        CREATE TABLE IF NOT EXISTS crew_members (
          crew_id TEXT NOT NULL,
          member_id TEXT NOT NULL,
          position INTEGER NOT NULL,
          kind TEXT NOT NULL,
          role_name TEXT NOT NULL,
          enabled INTEGER NOT NULL DEFAULT 1,
          lead INTEGER NOT NULL DEFAULT 0,
          member_json TEXT NOT NULL,
          PRIMARY KEY (crew_id, member_id),
          FOREIGN KEY (crew_id) REFERENCES crews(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_crew_members_crew
          ON crew_members(crew_id, position);

        CREATE TABLE IF NOT EXISTS crew_edges (
          crew_id TEXT NOT NULL,
          edge_id TEXT NOT NULL,
          from_member_id TEXT NOT NULL,
          to_member_id TEXT NOT NULL,
          condition_expr TEXT,
          PRIMARY KEY (crew_id, edge_id),
          FOREIGN KEY (crew_id) REFERENCES crews(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_crew_edges_crew
          ON crew_edges(crew_id, from_member_id);

        -- ── Crew runs ──
        -- Deliberately *no status column and no step-status column*. Run state is
        -- folded from `agent_events` (the one authority); these rows carry only
        -- the creation record: the immutable configuration snapshot and the
        -- step roster. `crew_run_steps` is the roster, not mutable state -- a
        -- step's status lives in the log, so a crashed process can never leave
        -- a stale `running` here for recovery to trust.
        -- A run is *not* foreign-keyed to `crews`: history outlives the
        -- definition that produced it.
        CREATE TABLE IF NOT EXISTS crew_runs (
          id TEXT PRIMARY KEY,
          crew_id TEXT NOT NULL,
          configuration_snapshot_json TEXT NOT NULL,
          created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_crew_runs_crew
          ON crew_runs(crew_id, created_at DESC);

        CREATE TABLE IF NOT EXISTS crew_run_steps (
          run_id TEXT NOT NULL,
          step_id TEXT NOT NULL,
          member_id TEXT NOT NULL,
          step_order INTEGER NOT NULL,
          PRIMARY KEY (run_id, step_id),
          UNIQUE (run_id, step_order),
          FOREIGN KEY (run_id) REFERENCES crew_runs(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_crew_run_steps_order
          ON crew_run_steps(run_id, step_order);

        -- Artifact index, the same shape and the same justification as
        -- `progress_parts`: one row per artifact, written in the *same
        -- transaction* as the `artifact-produced` event that produced it, so the
        -- two can never diverge. The fold still reads artifacts from the log;
        -- this table exists for uri lookups (Task 10 writeback), not as a
        -- second authority.
        CREATE TABLE IF NOT EXISTS crew_run_artifacts (
          run_id TEXT NOT NULL,
          artifact_id TEXT NOT NULL,
          step_id TEXT NOT NULL,
          kind TEXT NOT NULL,
          uri TEXT NOT NULL,
          mime_type TEXT NOT NULL,
          source_member_id TEXT,
          created_at INTEGER NOT NULL,
          PRIMARY KEY (run_id, artifact_id),
          FOREIGN KEY (run_id) REFERENCES crew_runs(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_crew_run_artifacts_run
          ON crew_run_artifacts(run_id, step_id);
        CREATE INDEX IF NOT EXISTS idx_crew_run_artifacts_uri
          ON crew_run_artifacts(uri);

        -- ── Installed expert packages: retired ──
        -- An expert is `<root>/<id>/EXPERT.md` on disk, and the crew execution
        -- path builds its snapshot from that file. The two tables that used to
        -- hold the catalog and its resolved snapshots are dropped once, by
        -- `expert_table_cleanup_pending` below. Their DDL is deliberately gone
        -- rather than kept: an always-run `CREATE TABLE IF NOT EXISTS` would
        -- recreate them on the next open, immediately after the drop.
        -- ── Installed skill packages ──
        -- Folded in from `skill_store::SKILL_SCHEMA_SQL` so the DDL runs in the
        -- same always-run batch as everything else; `skill_store` still applies
        -- the same statements idempotently at runtime.
        --
        -- Keyed `(scope_key, id)` rather than `id`, because skills have three
        -- roots and a workspace-local package shares its id with the
        -- machine-wide one instead of replacing it. `scope_key` is '' for the
        -- two machine-wide roots and the workspace root otherwise, so a
        -- workspace row can never be read as the machine-wide truth.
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

        -- ── A2A endpoint health ──
        -- What a remote agent *is*, not what it did. `auth_ref` is a reference
        -- to a locally stored credential: there is no column for the secret
        -- itself, so the migration batch is not a place a credential could land.
        -- `cursor` is the endpoint-scoped resumption token the remote minted.
        CREATE TABLE IF NOT EXISTS a2a_endpoints (
          id TEXT PRIMARY KEY,
          display_name TEXT NOT NULL,
          url TEXT NOT NULL,
          protocol_version TEXT NOT NULL,
          auth_ref TEXT,
          capabilities_json TEXT,
          status TEXT NOT NULL,
          reason TEXT,
          cursor TEXT,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_a2a_endpoints_status
          ON a2a_endpoints(status, updated_at DESC);

        -- ── Remote sessions ──
        -- A *separate* namespace on purpose. `remote_session_id` is the remote
        -- agent's own id, it is not foreign-keyed to any local session table,
        -- and `assert_not_local_session_id` refuses an id the local store
        -- claims. Reuse is keyed on (endpoint, protocol version) so a second
        -- step continues the same remote conversation instead of forking one.
        CREATE TABLE IF NOT EXISTS a2a_remote_sessions (
          remote_session_id TEXT PRIMARY KEY,
          endpoint_id TEXT NOT NULL,
          protocol_version TEXT NOT NULL,
          status TEXT NOT NULL,
          cursor TEXT,
          created_at INTEGER NOT NULL,
          last_used_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_a2a_remote_sessions_endpoint
          ON a2a_remote_sessions(endpoint_id, status, last_used_at DESC);

        -- ── Remote runs inside a crew run ──
        -- One row per (run, step): the remote status, the stop reason *kind*,
        -- the remote's own wording, its safety notes, the sanitised final text
        -- and the cursor. The CrewEvent log stays the authority for run state;
        -- these rows exist so a restarted process can resume a remote
        -- conversation and rehydrate a member card without re-deriving anything.
        CREATE TABLE IF NOT EXISTS a2a_remote_runs (
          run_id TEXT NOT NULL,
          step_id TEXT NOT NULL,
          member_id TEXT NOT NULL,
          endpoint_id TEXT NOT NULL,
          remote_session_id TEXT NOT NULL,
          status TEXT NOT NULL,
          stop_reason TEXT NOT NULL,
          remote_stop_reason TEXT,
          diagnostics_json TEXT NOT NULL DEFAULT '[]',
          artifacts_json TEXT NOT NULL DEFAULT '[]',
          final_text TEXT,
          cursor TEXT,
          updated_at INTEGER NOT NULL,
          PRIMARY KEY (run_id, step_id)
        );
        CREATE INDEX IF NOT EXISTS idx_a2a_remote_runs_session
          ON a2a_remote_runs(remote_session_id, updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_a2a_remote_runs_run
          ON a2a_remote_runs(run_id, updated_at DESC);
        "#,
    )?;
    // v12 → v13 used to add `expert_packages.origin` here (bundled vs
    // user-installed). The table is gone — see `expert_table_cleanup_pending` —
    // so there is nothing left to alter, and an `ALTER` against a dropped table
    // is the one thing that would break every open of an existing database.
    // v13 → v14: the skill registry. The table is new in this version, so there
    // is no older shape to migrate from and no `ALTER` path needed — a host
    // either has the full `(scope_key, id)` table or has none. The statement is
    // `IF NOT EXISTS`, so on a fresh database the always-run batch above already
    // made it and this is a no-op; it is repeated here so a host that skipped
    // that batch still converges.
    conn.execute_batch(crate::skill_store::SKILL_SCHEMA_SQL)
        .context("apply skill store schema")?;
    // Serialize the shape check with ALTER when two schedulers first open the
    // same pre-upgrade database. Manual and older runs retain a NULL due time.
    {
        let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
        ensure_column(&tx, "job_runs", "scheduled_at", "INTEGER")?;
        tx.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_job_runs_occurrence
               ON job_runs(job_id, scheduled_at) WHERE scheduled_at IS NOT NULL;
             CREATE INDEX IF NOT EXISTS idx_job_runs_unfinished
               ON job_runs(status, id) WHERE scheduled_at IS NOT NULL AND finished_at IS NULL;
             CREATE INDEX IF NOT EXISTS idx_effect_ledger_run_status
               ON effect_ledger(run_id, status);",
        )?;
        tx.commit()?;
    }
    // v14 → v15: `plugin_packages.origin`. The plugin registry predates the
    // origin column and every row in it was written by our own installer, so
    // 'user' is the accurate backfill — a row that says 'user' is removable,
    // which is exactly the state the desktop was in.
    ensure_column(
        conn,
        "plugin_packages",
        "origin",
        "TEXT NOT NULL DEFAULT 'user'",
    )?;
    // Same reasoning for the install location: the gate needs a column to
    // check, and a default of '' means an un-migrated row is refused rather
    // than passed.
    ensure_column(
        conn,
        "plugin_packages",
        "install_path",
        "TEXT NOT NULL DEFAULT ''",
    )?;
    // The index is new, so it is created unconditionally rather than migrated:
    // `CREATE INDEX IF NOT EXISTS` is correct both for a fresh database (where
    // the always-run batch above already made it) and an existing one.
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_plugin_packages_origin
           ON plugin_packages(origin, plugin_id);",
    )
    .context("create plugin_packages origin index")?;
    // v16 → v17: turn tree + branch columns. Guarded by table existence as well
    // as column existence, because `turns` and `logical_sessions` are created by
    // `HostState::open_split`, not by the always-run batch above — several tests
    // call `apply_runtime_migrations` against a bare connection that never ran
    // it, and an unguarded `ALTER TABLE turns` there is `no such table: turns`.
    if table_exists(conn, "turns")? {
        // NULL parent = root of the tree; a non-NULL one names the turn this was
        // forked from. No backfill: every existing row genuinely is a root, and
        // a sentinel parent would turn the whole history into one fake chain.
        ensure_column(conn, "turns", "parent_turn_id", "TEXT")?;
        // Sibling order within a parent, not order within the session. 0 is the
        // accurate backfill for rows that predate branching — they are all roots,
        // and roots are siblings of each other.
        ensure_column(conn, "turns", "seq", "INTEGER NOT NULL DEFAULT 0")?;
    }
    if table_exists(conn, "logical_sessions")? {
        // The branch a session is currently on. NULL means "whatever the root
        // branch is", so a session that predates branching keeps working without
        // a backfill row it would not know how to name.
        ensure_column(conn, "logical_sessions", "current_branch_id", "TEXT")?;
    }
    if table_exists(conn, "session_messages")? {
        ensure_column(conn, "session_messages", "run_id", "TEXT")?;
    }
    // Columns that used to be added by `HostState::open_split`. They live here
    // because that is where a schema change belongs: the open path is a caller,
    // not a second owner of the shape, and while both existed a database could
    // come out of `apply_runtime_migrations` without them — which is exactly
    // what `tests/schema_convergence.rs` caught.
    if table_exists(conn, "turns")? {
        ensure_column(conn, "turns", "memory_usage_json", "TEXT")?;
    }
    if table_exists(conn, "logical_sessions")? {
        ensure_column(
            conn,
            "logical_sessions",
            "settings_json",
            "TEXT NOT NULL DEFAULT '{}'",
        )?;
        ensure_column(conn, "logical_sessions", "parent_session_id", "TEXT")?;
        ensure_column(
            conn,
            "logical_sessions",
            "kind",
            "TEXT NOT NULL DEFAULT 'root'",
        )?;
        ensure_column(conn, "logical_sessions", "owner_task_id", "TEXT")?;
    }
    // The index follows the column it indexes: creating it before
    // `workspace_id` exists is a `no such column` on a legacy database, which is
    // exactly the order the two owners used to disagree about. Guarded by table
    // existence because `logical_sessions` is created by `HostState::open`, and
    // several tests migrate a bare connection that never ran it.
    if table_exists(conn, "logical_sessions")? {
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_logical_sessions_workspace
               ON logical_sessions(workspace_id, status, updated_at DESC);",
        )
        .context("create logical_sessions workspace index")?;
    }
    if table_exists(conn, "tasks")? {
        ensure_column(conn, "tasks", "cancel_requested", "INTEGER NOT NULL DEFAULT 0")?;
    }
    if table_exists(conn, "embedding_jobs")? {
        ensure_column(conn, "embedding_jobs", "content", "TEXT NOT NULL DEFAULT ''")?;
    }
    if table_exists(conn, "history_chunks")? {
        ensure_column(conn, "history_chunks", "status", "TEXT NOT NULL DEFAULT 'active'")?;
    }
    if table_exists(conn, "logical_sessions")? {
        // Pinning is a property of the session, not of the view that shows it:
        // VS Code's agent-sessions rail pins a session so it stays at the top
        // across restarts and across machines. Storing it anywhere the port
        // owns would make the pin evaporate on reload, which is the one thing a
        // pin is not allowed to do.
        //
        // `0` rather than NULL so the column can be used in a plain ORDER BY
        // without a COALESCE at every read site.
        ensure_column(
            conn,
            "logical_sessions",
            "is_pinned",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
    }
    if table_exists(conn, "agents")? {
        // Additive and defaulted, so an agent created before the column existed
        // keeps working and simply declares no skills — which is the honest
        // reading, not "it declares the default set".
        ensure_column(conn, "agents", "skill_ids_json", "TEXT NOT NULL DEFAULT '[]'")?;
        // Whether the list above is the whole set, or the run advertises every
        // installed skill. Defaulted to `pinned`: an agent that predates the
        // choice keeps the behaviour it had.
        ensure_column(conn, "agents", "skill_mode", "TEXT NOT NULL DEFAULT 'pinned'")?;
    }
    if table_exists(conn, "agent_session_compositions")? {
        ensure_column(conn, "agent_session_compositions", "agent_uid", "TEXT")?;
        // Pinned alongside the list, so a session that started on `auto` keeps
        // saying so after the agent is narrowed.
        ensure_column(
            conn,
            "agent_session_compositions",
            "skill_mode",
            "TEXT NOT NULL DEFAULT 'pinned'",
        )?;
        // The intent card the session pinned, as JSON. Additive: a session that
        // predates the column reads as "no pin", and the prompt builder falls
        // back to the agent's `AGENT.md` — which is what such a session was
        // actually running with. Nullable rather than defaulted, because "no
        // card" and "not recorded" are the same answer and an empty string would
        // look like a card whose id is blank.
        ensure_column(
            conn,
            "agent_session_compositions",
            "intent_card_json",
            "TEXT",
        )?;
        // The tool list this session was created under, as JSON.
        //
        // Without it the policy is read live from `AGENT.md`, so editing an
        // agent changes what a conversation that is already running may do —
        // the opposite of what pinning the rest of the composition promises.
        // Nullable, and a session that predates the column keeps the live
        // behaviour rather than gaining a policy it never had.
        ensure_column(
            conn,
            "agent_session_compositions",
            "tool_policy_json",
            "TEXT",
        )?;
        // The expert layer this session started under, as JSON.
        //
        // Same reasoning as the two above: without a pin, editing `EXPERT.md`
        // changes a conversation that is already running. Nullable rather than
        // defaulted, because "no expert" and "not recorded" are the same answer.
        ensure_column(
            conn,
            "agent_session_compositions",
            "expert_json",
            "TEXT",
        )?;
    }
    // The one destructive step in this file, and the only one gated on the
    // ledger rather than on table shape. See `history_cleanup_pending` for why
    // the obvious `DROP TABLE IF EXISTS messages` in the always-run batch would
    // have been fine but an unconditional `DELETE` would not have been.
    //
    // Scope is deliberately one table. `messages` is the pre-rollout transcript
    // that `migrate_messages_table_to_rollout` used to convert into JSONL; that
    // converter is gone, so the table is now both unwritten and unconvertible.
    // `conversation_messages` is NOT touched — it is still written by
    // `conversation.sendMessage` and still read by the agent snapshot, so
    // deleting it would break a live feature rather than retire a dead one.
    // The expert package registry, retired. `expert.list` / `expert.resolve` /
    // `expert.register` / `expert.unregister` and the store module are gone, so
    // both tables have neither readers nor writers: an expert is a file now.
    //
    // Gated on the ledger rather than run unconditionally, because a cleanup that
    // runs on every open cannot be told apart from a table something still wants.
    if expert_table_cleanup_pending(conn)? {
        conn.execute_batch(
            "DROP TABLE IF EXISTS expert_runtime_snapshots;
             DROP TABLE IF EXISTS expert_packages;",
        )
        .context("retire the expert package registry")?;
    }
    if history_cleanup_pending(conn)? {
        conn.execute_batch("DROP TABLE IF EXISTS messages;")
            .context("drop legacy messages table")?;
    }
    conn.execute(
        "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
        params![RUNTIME_SCHEMA_VERSION, now_ms()],
    )?;
    current_schema_version(conn)
}

pub fn apply_memory_migrations(conn: &Connection) -> Result<i64> {
    ensure_schema_migrations(conn)?;
    // v3 adds provenance to `memory_items`. Added by column rather than by
    // rebuilding the table: an existing store keeps its rows, and the three
    // columns are nullable-or-defaulted so old rows stay readable.
    ensure_column(conn, "memory_items", "verbatim_quote", "TEXT")?;
    ensure_column(conn, "memory_items", "quote_event_id", "TEXT")?;
    ensure_column(
        conn,
        "memory_items",
        "source_event_ids",
        "TEXT NOT NULL DEFAULT '[]'",
    )?;
    // v4 adds the entity layer. `entity_id` is the only column an existing
    // store needs: it is nullable, so rows written before entities existed keep
    // working and simply do not belong to one. The three tables are created by
    // the always-run DDL, and backfilling `entity_id` for those old rows happens
    // on the next promotion, not here — a migration that writes rows has to
    // think about a half-finished one, and this one has nothing to guess: the
    // subject is already stored in `canonical_key`.
    ensure_column(conn, "memory_items", "entity_id", "TEXT")?;
    // The extractor may report other spellings of the subject; they ride on the
    // candidate until promotion decides the entity is worth keeping.
    ensure_column(
        conn,
        "memory_candidates",
        "entity_aliases",
        "TEXT NOT NULL DEFAULT '[]'",
    )?;
    // v5: manual memories and the user's own notes on an entity page.
    //
    // `manual` exists because a memory a person typed must not be archived by
    // the duplicate pass or expired by TTL — automation may only touch what
    // automation created. `user_notes` is a section the regenerator must
    // preserve verbatim; it lives in its own column so a rewrite cannot
    // accidentally drop it.
    ensure_column(conn, "memory_items", "manual", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(
        conn,
        "memory_entity_pages",
        "user_notes",
        "TEXT NOT NULL DEFAULT ''",
    )?;
    // The intent card a session pinned, as JSON. Additive on purpose: a session
    // that predates the column reads as "no pin", and the prompt builder falls
    // back to the agent's `AGENT.md` — which is what such a session was actually
    // running with. Nullable rather than defaulted because "no card" and "card
    // not recorded" are the same answer here, and an empty string would look
    // like a card whose id is blank.
    // Guarded: this block runs before the version that creates the table in a
    // fresh database, and `ALTER TABLE` on a missing table is an error rather
    // than a no-op.
    // Guarded: this block runs before the version that creates the table in a
    // fresh database, and `ALTER TABLE` on a missing table is an error rather
    // than a no-op.
    if table_exists(conn, "agent_session_compositions")? {
        ensure_column(
            conn,
            "agent_session_compositions",
            "intent_card_json",
            "TEXT",
        )?;
    }
    // v6: which workspace a candidate came from, so promotion can decide how far
    // the resulting fact reaches.
    ensure_column(conn, "memory_candidates", "workspace_id", "TEXT")?;
    conn.execute(
        "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
        params![MEMORY_SCHEMA_VERSION, now_ms()],
    )?;
    current_memory_schema_version(conn)
}

pub fn current_schema_version(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )?)
}

/// The version on disk, or 0 when the ledger does not exist yet.
///
/// `current_schema_version` answers the same question but refuses on a database
/// that has never been migrated, which is exactly the case a caller asking
/// "should I take a snapshot first?" is asking about.
pub fn schema_version_or_zero(conn: &Connection) -> i64 {
    current_schema_version(conn).unwrap_or(0)
}

/// True when opening this database will change its schema.
pub fn upgrade_pending(conn: &Connection) -> bool {
    schema_version_or_zero(conn) < RUNTIME_SCHEMA_VERSION
}

fn ensure_column(conn: &Connection, table: &str, column: &str, definition: &str) -> Result<()> {
    let columns: Vec<String> = conn
        .prepare(&format!("PRAGMA table_info({table})"))?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<_>>()?;
    if !columns.iter().any(|name| name == column) {
        conn.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"),
            [],
        )?;
    }
    Ok(())
}

/// True when `plugin_generations` is already keyed by the installed copy.
///
/// Shape, not recorded version: `schema_migrations` can lag the actual schema,
/// and a database whose table is already correct must not be rebuilt just
/// because its bookkeeping row says otherwise.
fn plugin_generations_are_copy_keyed(conn: &Connection) -> Result<bool> {
    let columns: Vec<String> = conn
        .prepare("PRAGMA table_info(plugin_generations)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(columns.iter().any(|name| name == "package_id"))
}

/// v15 → v16: re-key the fence from `plugin_id` to `package_id`.
///
/// The fence is per *installed copy*, and `plugin_id` is a coarser identity
/// than the thing being fenced. While a plugin had one install that was
/// invisible; with several versions installed, two copies shared one fence row
/// and the second registration overwrote the first's generation and mount
/// token, so a tool minted by the retired copy kept passing checks it should
/// have failed.
///
/// The old rows are matched to their copy through `plugin_packages`. A legacy
/// row whose plugin no longer has a package row is dropped rather than
/// re-homed onto a copy it was never associated with — it is a fence for
/// something that is not installed, so it can fence nothing.
fn rebuild_plugin_generations_for_copies(conn: &Connection) -> Result<()> {
    if plugin_generations_are_copy_keyed(conn)? {
        return Ok(());
    }
    let previously_enabled: bool = conn.query_row("PRAGMA foreign_keys", [], |row| {
        row.get::<_, i64>(0)
    })? != 0;
    if previously_enabled {
        // The documented SQLite procedure for a table rebuild. Restored below
        // even on failure, because leaving enforcement off would make every
        // later write silently unchecked.
        conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
    }
    let rebuilt = (|| -> Result<()> {
        conn.execute_batch(
            r#"
            BEGIN;
            CREATE TABLE plugin_generations_v16 (
              package_id TEXT PRIMARY KEY REFERENCES plugin_packages(package_id) ON DELETE CASCADE,
              plugin_id TEXT NOT NULL,
              generation INTEGER NOT NULL,
              mount_token TEXT NOT NULL,
              active INTEGER NOT NULL DEFAULT 0,
              updated_at INTEGER NOT NULL
            );
            INSERT INTO plugin_generations_v16 (package_id, plugin_id, generation, mount_token, active, updated_at)
              SELECT p.package_id, p.plugin_id, g.generation, g.mount_token, g.active, g.updated_at
              FROM plugin_generations g
              JOIN plugin_packages p ON p.plugin_id = g.plugin_id;
            DROP TABLE plugin_generations;
            ALTER TABLE plugin_generations_v16 RENAME TO plugin_generations;
            COMMIT;
            "#,
        )?;
        Ok(())
    })();
    if previously_enabled {
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    }
    rebuilt.context("re-key plugin_generations to installed copies")
}

/// v15 → v16: let several versions of one plugin be installed.
///
/// Drops `UNIQUE (plugin_id)` in favour of `UNIQUE (plugin_id, version)`, and
/// adds the "one enabled copy per plugin" index that makes the lifecycle
/// rule a property of the schema instead of a habit of `set_enabled`.
///
/// SQLite cannot drop a UNIQUE constraint in place, so this is the standard
/// create-copy-drop-rename. `package_id` stays the primary key with the same
/// name and type, so the `plugin_connectors` and `plugin_tools` foreign keys
/// continue to resolve across the rename.
fn rebuild_plugin_packages_for_versions(conn: &Connection) -> Result<()> {
    if !plugin_id_is_unique(conn)? {
        return Ok(());
    }
    let previously_enabled: bool = conn.query_row("PRAGMA foreign_keys", [], |row| {
        row.get::<_, i64>(0)
    })? != 0;
    if previously_enabled {
        conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
    }
    let rebuilt = (|| -> Result<()> {
        conn.execute_batch(
            r#"
            BEGIN;
            CREATE TABLE plugin_packages_v16 (
              package_id TEXT PRIMARY KEY,
              plugin_id TEXT NOT NULL,
              version TEXT NOT NULL,
              runtime TEXT NOT NULL,
              format TEXT NOT NULL,
              origin TEXT NOT NULL DEFAULT 'user',
              install_path TEXT NOT NULL DEFAULT '',
              source_json TEXT NOT NULL,
              manifest_json TEXT NOT NULL,
              permissions_json TEXT NOT NULL DEFAULT '[]',
              enabled INTEGER NOT NULL DEFAULT 0,
              trust TEXT NOT NULL DEFAULT 'unknown',
              generation INTEGER NOT NULL DEFAULT 1,
              status TEXT NOT NULL DEFAULT 'installed',
              last_error TEXT,
              created_at INTEGER NOT NULL,
              updated_at INTEGER NOT NULL,
              UNIQUE (plugin_id, version)
            );
            INSERT INTO plugin_packages_v16
              SELECT package_id, plugin_id, version, runtime, format, origin, install_path,
                     source_json, manifest_json, permissions_json, enabled, trust, generation,
                     status, last_error, created_at, updated_at
              FROM plugin_packages;
            DROP TABLE plugin_packages;
            ALTER TABLE plugin_packages_v16 RENAME TO plugin_packages;
            COMMIT;
            "#,
        )?;
        Ok(())
    })();
    if previously_enabled {
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    }
    rebuilt.context("let plugin_packages hold several versions of one plugin")
}

/// True when `plugin_packages` still carries a single-column UNIQUE index on
/// `plugin_id` — the pre-v16 shape. The `sqlite_autoindex_*` name is SQLite's
/// own name for the index behind a UNIQUE *constraint* (as opposed to a
/// separately declared `CREATE UNIQUE INDEX`).
fn plugin_id_is_unique(conn: &Connection) -> Result<bool> {
    let indexes: Vec<(String, bool)> = {
        let mut stmt = conn.prepare("PRAGMA index_list(plugin_packages)")?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, String>(1)?, row.get::<_, i64>(2)? != 0)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (name, unique) in indexes {
        if !unique {
            continue;
        }
        let columns: Vec<String> = {
            let mut stmt = conn.prepare(&format!("PRAGMA index_info('{name}')"))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(2))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        if columns.len() == 1 && columns[0] == "plugin_id" {
            return Ok(true);
        }
    }
    Ok(false)
}

fn ensure_schema_migrations(conn: &Connection) -> Result<()> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
           version INTEGER PRIMARY KEY,
           applied_at INTEGER NOT NULL
         )",
        [],
    )?;
    ensure_column(
        conn,
        "schema_migrations",
        "applied_at",
        "INTEGER NOT NULL DEFAULT 0",
    )
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1
         )",
        [table],
        |row| row.get(0),
    )?)
}

pub fn current_memory_schema_version(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )?)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
