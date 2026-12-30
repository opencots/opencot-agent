// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! The host, and the maintenance commands that have to work when it cannot start.
//!
//! The default (no arguments) is the stdio host. The other modes exist because
//! the interesting failures are the ones where the app will not come up, and a
//! diagnostic that needs the app to be running is useless in exactly that case:
//!
//!   --doctor                      read-only health report, exit code 0/1/2
//!   --snapshot                    copy the database before you touch it
//!   --restore-snapshot <file>     put a copy back (app must be closed)
//!
//! The database is resolved the same way the host resolves it, so pointing the
//! CLI at a dev profile is the same `OPENCOT_RUNTIME_DB` the app already uses.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use opencot_host_core::runtime::stdio::runtime_db_path_from_env;
use opencot_host_core::storage::{doctor, lock, upgrade};

fn usage() -> &'static str {
    "opencot-host-core [--doctor | --snapshot | --list-snapshots]\n\
     [--delete-snapshot PATH | --restore-snapshot PATH] [--db PATH]\n\
     \n\
     With no mode it runs the stdio host (what the app spawns).\n\
     --serve             explicit spelling of the default stdio host\n\
     --doctor            read-only health report; exit 0 healthy, 1 warnings, 2 problems\n\
     --snapshot          take a copy of the database before changing it\n\
     --list-snapshots    print the snapshots beside the database, newest first, as JSON\n\
     --delete-snapshot   remove one snapshot file from beside the database\n\
     --restore-snapshot  put a snapshot back; every process must be closed first\n\
     --db <path>         override the database path (default: OPENCOT_RUNTIME_DB)\n"
}

#[derive(Debug, PartialEq, Eq)]
enum Mode {
    Host,
    Doctor,
    Snapshot,
    ListSnapshots,
    DeleteSnapshot(PathBuf),
    Restore(PathBuf),
    /// Asked for the text, so it goes to stdout and the exit code is 0.
    Help,
}

fn parse(args: &[String]) -> Result<(Mode, Option<PathBuf>), String> {
    let mut mode = Mode::Host;
    let mut db: Option<PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--doctor" => mode = Mode::Doctor,
            // `--serve` is the explicit spelling of the default (no arguments) —
            // the stdio host a CLI or a headless supervisor spawns. It exists so
            // "run the daemon" reads as an intention, not as "forgot the mode".
            "--serve" => mode = Mode::Host,
            "--snapshot" => mode = Mode::Snapshot,
            "--list-snapshots" => mode = Mode::ListSnapshots,
            "--delete-snapshot" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--delete-snapshot needs a file".to_owned())?;
                mode = Mode::DeleteSnapshot(PathBuf::from(value));
                index += 1;
            }
            "--restore-snapshot" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--restore-snapshot needs a file".to_owned())?;
                mode = Mode::Restore(PathBuf::from(value));
                index += 1;
            }
            "--db" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--db needs a path".to_owned())?;
                db = Some(PathBuf::from(value));
                index += 1;
            }
            "--help" | "-h" => mode = Mode::Help,
            other => return Err(format!("unknown argument: {other}\n\n{}", usage())),
        }
        index += 1;
    }
    Ok((mode, db))
}

use opencot_host_core::cloud;

// This is an OS lock, held for the process lifetime. An elapsed timeout can
// never make a live writer stale. Keep the inode in place across restarts.
fn writer_guard(db: &std::path::Path) -> Result<Option<std::fs::File>> {
    if db == std::path::Path::new(":memory:") {
        return Ok(None);
    }
    let parent = db
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    std::fs::create_dir_all(parent).context("prepare runtime directory")?;
    let target = match db.canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !db.is_symlink() => parent
            .canonicalize()?
            .join(db.file_name().context("missing database filename")?),
        Err(e) => return Err(e.into()),
    };
    let mut name = target.into_os_string();
    name.push(".host-writer");
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(name)
        .context("open runtime writer guard")?;
    file.try_lock().context(
        "runtime is already in use or cannot be locked; connect to the running instance",
    )?;
    Ok(Some(file))
}

#[test]
fn writer_ownership_survives_database_creation_and_releases_on_drop() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runtime.sqlite");
    let held = writer_guard(&path).unwrap();
    std::fs::write(&path, []).unwrap();
    assert!(writer_guard(&dir.path().join(".").join("runtime.sqlite")).is_err());
    let other = writer_guard(&dir.path().join("other.sqlite")).unwrap();
    drop(held);
    assert!(writer_guard(&path).is_ok());
    drop(other);
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--cloud") {
        return cloud::dispatch(&args[1..]);
    }
    let (mode, db_flag) = match parse(&args) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
    };
    let db = db_flag.unwrap_or_else(runtime_db_path_from_env);

    match mode {
        Mode::Help => {
            println!("{}", usage());
            ExitCode::SUCCESS
        }
        Mode::Host => {
            // Set this before creating any worker threads. RPC storage and
            // the expert catalog must use the same path as the process lock.
            std::env::set_var("OPENCOT_RUNTIME_DB", &db);
            let _writer = match writer_guard(&db) {
                Ok(guard) => guard,
                Err(error) => {
                    eprintln!("host failed: {error:#}");
                    return ExitCode::FAILURE;
                }
            };
            init_tracing();
            match opencot_host_core::runtime::stdio::run_async_stdio() {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("host failed: {error:#}");
                    ExitCode::FAILURE
                }
            }
        }
        Mode::Doctor => match doctor::run(&db) {
            Ok(report) => {
                print!("{}", report.to_text());
                ExitCode::from(report.exit_code() as u8)
            }
            Err(error) => {
                eprintln!("doctor could not run: {error:#}");
                ExitCode::from(2)
            }
        },
        Mode::Snapshot => match take_snapshot(&db) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error:#}");
                ExitCode::FAILURE
            }
        },
        Mode::ListSnapshots => match list_snapshots(&db) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error:#}");
                ExitCode::FAILURE
            }
        },
        Mode::DeleteSnapshot(snapshot) => match delete_snapshot(&db, &snapshot) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error:#}");
                ExitCode::FAILURE
            }
        },
        Mode::Restore(snapshot) => match put_back(&db, &snapshot) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error:#}");
                ExitCode::FAILURE
            }
        },
    }
}

fn init_tracing() {
    use tracing_subscriber::{fmt, EnvFilter};
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("host_core=info,warn"));
    fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();
}

/// A copy taken on request, for the "I am about to do something" case.
fn take_snapshot(db: &std::path::Path) -> Result<()> {
    let conn = rusqlite::Connection::open(db).with_context(|| format!("open {}", db.display()))?;
    match upgrade::take(&conn, db, "manual")? {
        Some(path) => {
            println!("snapshot: {}", path.display());
            Ok(())
        }
        None => {
            println!("nothing to snapshot: {} has no tables yet", db.display());
            Ok(())
        }
    }
}

/// What is available to restore, as JSON so a caller does not parse prose.
fn list_snapshots(db: &std::path::Path) -> Result<()> {
    let directory = upgrade::snapshot_dir(db);
    let mut rows: Vec<(u64, String, u128)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&directory) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("sqlite") {
                continue;
            }
            let metadata = entry.metadata().ok();
            let bytes = metadata.as_ref().map(|meta| meta.len()).unwrap_or(0);
            let modified = metadata
                .and_then(|meta| meta.modified().ok())
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|elapsed| elapsed.as_millis())
                .unwrap_or(0);
            rows.push((modified as u64, path.display().to_string(), modified));
        }
    }
    // Newest first: the one somebody wants is almost always the last one taken.
    rows.sort_by(|left, right| right.0.cmp(&left.0));
    let snapshots: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|(_, file, modified)| {
            let bytes = std::fs::metadata(&file).map(|meta| meta.len()).unwrap_or(0);
            serde_json::json!({ "file": file, "bytes": bytes, "modified": modified as u64 })
        })
        .collect();
    println!("{}", serde_json::json!({ "snapshots": snapshots }));
    Ok(())
}

/// Remove one snapshot.
///
/// Scoped to the database's own snapshot directory: this mode exists so a UI can
/// offer "delete this backup", and a UI-facing delete that accepts an absolute
/// path from anywhere is a file-deletion primitive with a friendly name.
fn delete_snapshot(db: &std::path::Path, snapshot: &std::path::Path) -> Result<()> {
    let directory = upgrade::snapshot_dir(db);
    let directory = directory
        .canonicalize()
        .unwrap_or_else(|_| directory.clone());
    let target = snapshot
        .canonicalize()
        .with_context(|| format!("resolve {}", snapshot.display()))?;
    if target.parent() != Some(directory.as_path()) {
        anyhow::bail!(
            "{} is not one of this database's snapshots",
            snapshot.display()
        );
    }
    if target.extension().and_then(|value| value.to_str()) != Some("sqlite") {
        anyhow::bail!("{} is not a snapshot file", snapshot.display());
    }
    std::fs::remove_file(&target).with_context(|| format!("remove {}", target.display()))?;
    // Report the path the caller passed, not the canonicalised one: the
    // `\\?\` prefix is an implementation detail of Windows path resolution.
    println!(
        "{}",
        serde_json::json!({ "deleted": snapshot.display().to_string() })
    );
    Ok(())
}

/// Restore, but only when nobody is using the file — a lock the app also takes
/// while it reshapes the database.
fn put_back(db: &std::path::Path, snapshot: &std::path::Path) -> Result<()> {
    let _writer = writer_guard(db)?;
    let lock_path = db
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("opencot-maintenance.lock");
    let _guard = lock::acquire(&lock_path, "a restore")?;
    upgrade::restore(db, snapshot)?;
    println!("restored {} from {}", db.display(), snapshot.display());
    Ok(())
}
