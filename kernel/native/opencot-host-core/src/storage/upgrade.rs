// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! A copy of the database taken before it is reshaped, and the way back.
//!
//! Schema changes in this crate are additive and re-runnable, so a failed one
//! should be impossible — and "should be" is exactly why a copy is worth its
//! disk space. The copy is taken with `VACUUM INTO`, which is the only way to
//! get a consistent snapshot of an open WAL database: copying the file under
//! `-wal` would produce a database missing every commit that has not been
//! checkpointed yet.
//!
//! The restore path is deliberately *not* automatic. Restoring in-process means
//! overwriting a file this process has open, which Windows refuses; and a build
//! that silently rolls the user's data back to a snapshot is worse than one that
//! stops and says where the snapshot is. `--restore-snapshot` exists for the
//! case where the app cannot start at all, and `--doctor` reports what is there.

use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use std::fs;
use std::path::{Path, PathBuf};

/// How many snapshots to keep per database. Three is enough to survive a retry
/// loop that corrupts itself twice, and small enough that a 100 MB database does
/// not turn into a gigabyte of backups.
pub const SNAPSHOT_KEEP: usize = 3;

/// Where snapshots live: beside the database, in a directory of their own.
pub fn snapshot_dir(db_path: &Path) -> PathBuf {
    db_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("snapshots")
}

fn timestamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    now.to_string()
}

/// True when the database already has tables worth protecting.
///
/// A first run has nothing to lose, and snapshotting the empty file would
/// produce a directory of copies of nothing on every fresh install.
fn has_schema(conn: &Connection) -> Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
        [],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// Take a snapshot before the caller changes the schema. `None` on a fresh
/// database, where there is nothing to protect.
pub fn take(conn: &Connection, db_path: &Path, reason: &str) -> Result<Option<PathBuf>> {
    if !has_schema(conn)? {
        return Ok(None);
    }
    let directory = snapshot_dir(db_path);
    fs::create_dir_all(&directory)
        .with_context(|| format!("create snapshot directory {}", directory.display()))?;
    let file = directory.join(format!("{}-{reason}.sqlite", timestamp()));
    // `VACUUM INTO` refuses to overwrite, which is the behaviour wanted here: a
    // clashing name means a snapshot for this millisecond already exists.
    conn.execute("VACUUM INTO ?1", params![file.to_string_lossy()])
        .with_context(|| format!("snapshot {} into {}", db_path.display(), file.display()))?;
    Ok(Some(file))
}

/// `ok` or the first complaint SQLite has about the file.
pub fn integrity(conn: &Connection) -> Result<String> {
    let verdict: String = conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    Ok(verdict)
}

/// Keep the newest `keep` snapshots, delete the rest. Returns how many went.
pub fn prune(directory: &Path, keep: usize) -> Result<usize> {
    if !directory.exists() {
        return Ok(0);
    }
    let mut files: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
    for entry in fs::read_dir(directory)
        .with_context(|| format!("read snapshot directory {}", directory.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("sqlite") {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        files.push((path, modified));
    }
    files.sort_by(|left, right| right.1.cmp(&left.1));
    let mut removed = 0;
    for (path, _) in files.into_iter().skip(keep) {
        fs::remove_file(&path)
            .with_context(|| format!("remove old snapshot {}", path.display()))?;
        removed += 1;
    }
    Ok(removed)
}

/// Put a snapshot back. The caller must have closed every connection to
/// `db_path` first — this overwrites the file.
///
/// The `-wal` and `-shm` sidecars go with it: leaving a stale WAL beside a
/// restored database replays commits that the snapshot does not contain, which
/// is a worse state than either file alone.
pub fn restore(db_path: &Path, snapshot: &Path) -> Result<()> {
    if !snapshot.exists() {
        anyhow::bail!("snapshot not found: {}", snapshot.display());
    }
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", db_path.display()));
        if sidecar.exists() {
            fs::remove_file(&sidecar)
                .with_context(|| format!("remove {}", sidecar.display()))?;
        }
    }
    fs::copy(snapshot, db_path).with_context(|| {
        format!(
            "restore {} over {}",
            snapshot.display(),
            db_path.display()
        )
    })?;
    Ok(())
}
