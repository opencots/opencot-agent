// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! A lock file for "one of these at a time" operations.
//!
//! Two processes can open the same SQLite database — that is what WAL is for —
//! but *reshaping* it while another process is midway through a write is a
//! different matter, and so is restoring a snapshot over a file someone has
//! open. This lock is advisory: it exists so the CLI and the app don't have to
//! trust each other, not to keep strangers out.
//!
//! Written with `create_new`, so the create itself is the atomic step. A lock
//! older than the timeout is treated as abandoned: a process that was killed
//! cannot clean up after itself, and a lock nobody can clear turns one crash
//! into a permanent refusal.

use anyhow::{Context, Result};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// A stale lock is one older than this. Long enough to cover a slow migration
/// on a large database, short enough that a crashed run does not lock the
/// product out for the rest of the day.
pub const STALE_AFTER: Duration = Duration::from_secs(10 * 60);

/// The held lock. Dropping it removes the file, which is what makes the
/// `let _guard = acquire(..)?;` form safe to use around a block of work.
pub struct Lock {
    path: PathBuf,
}

impl Lock {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Take the lock at `path`, or explain who has it.
pub fn acquire(path: &Path, what: &str) -> Result<Lock> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create lock directory {}", parent.display()))?;
    }
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            let _ = write!(file, "pid={}\n", std::process::id());
            Ok(Lock {
                path: path.to_path_buf(),
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let age = fs::metadata(path)
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| SystemTime::now().duration_since(modified).ok());
            match age {
                Some(age) if age > STALE_AFTER => {
                    // Abandoned by a process that died holding it. Taking it
                    // over is the recoverable reading; refusing forever is not.
                    let _ = fs::remove_file(path);
                    acquire(path, what)
                }
                _ => anyhow::bail!(
                    "{what} is already running (lock {}); wait for it to finish or remove the file",
                    path.display()
                ),
            }
        }
        Err(error) => Err(error).with_context(|| format!("create lock {}", path.display())),
    }
}

/// Take the lock, waiting up to `within` for whoever holds it.
///
/// Opening the database is not a maintenance operation and must not fail because
/// somebody else is reshaping it — but two hosts starting at once must not both
/// reshape it either. So the wait is short and the failure still surfaces if the
/// other one does not finish.
pub fn acquire_within(path: &Path, what: &str, within: Duration) -> Result<Lock> {
    let deadline = std::time::Instant::now() + within;
    loop {
        match acquire(path, what) {
            Ok(lock) => return Ok(lock),
            Err(error) if std::time::Instant::now() < deadline => {
                let _ = error;
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(error),
        }
    }
}

/// True when something currently holds the lock.
pub fn is_held(path: &Path) -> bool {
    path.exists()
}
