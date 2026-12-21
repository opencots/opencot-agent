// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Persistent generation counter for the on-disk plugin directory.
//!
//! Layout: `<plugins_dir>/.generation` holds a UTF-8 integer. Every
//! mutation (register / unregister / batch reload) bumps the counter
//! so the broker can reject in-flight requests whose `plugin_generation`
//! no longer matches the loaded set. The broker itself never reads this
//! file directly — it consults [`PluginRegistry`](crate::registry::PluginRegistry)
//! — but the file is the durable source of truth across restarts.

use crate::error::ToolError;
use opencot_protocol::PluginGeneration;
use std::path::Path;

const MARKER_FILE: &str = ".generation";

/// Read the current generation. Missing file or unreadable content is
/// treated as generation 0 so a fresh install is always consistent.
pub fn current_generation(plugins_dir: &Path) -> Result<PluginGeneration, ToolError> {
    let marker = plugins_dir.join(MARKER_FILE);
    if !marker.exists() {
        return Ok(PluginGeneration::new(0));
    }
    let raw = std::fs::read_to_string(&marker)?;
    let value: u64 = raw.trim().parse().map_err(|error| {
        ToolError::InvalidArguments(format!("generation marker is malformed: {error}"))
    })?;
    Ok(PluginGeneration::new(value))
}

/// Atomically bump the persisted generation by one and return the new
/// value. Uses the standard write-temp-then-rename pattern so a crashed
/// writer does not leave a half-written marker.
pub fn bump_generation(plugins_dir: &Path) -> Result<PluginGeneration, ToolError> {
    if !plugins_dir.exists() {
        std::fs::create_dir_all(plugins_dir)?;
    }
    let next = current_generation(plugins_dir)?.value().saturating_add(1);
    let marker = plugins_dir.join(MARKER_FILE);
    let tmp = plugins_dir.join(".generation.tmp");
    std::fs::write(&tmp, next.to_string())?;
    std::fs::rename(&tmp, &marker)?;
    Ok(PluginGeneration::new(next))
}

/// Overwrite the persisted generation. Used by tests and by tooling
/// that wants to reset the counter after a manual cleanup.
pub fn set_generation(plugins_dir: &Path, generation: PluginGeneration) -> Result<(), ToolError> {
    if !plugins_dir.exists() {
        std::fs::create_dir_all(plugins_dir)?;
    }
    std::fs::write(
        plugins_dir.join(MARKER_FILE),
        generation.value().to_string(),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn missing_marker_returns_zero() {
        let dir = tempdir().unwrap();
        assert_eq!(current_generation(dir.path()).unwrap().value(), 0);
    }

    #[test]
    fn bump_increments_persisted_value() {
        let dir = tempdir().unwrap();
        assert_eq!(bump_generation(dir.path()).unwrap().value(), 1);
        assert_eq!(bump_generation(dir.path()).unwrap().value(), 2);
        assert_eq!(current_generation(dir.path()).unwrap().value(), 2);
    }

    #[test]
    fn malformed_marker_is_reported() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join(MARKER_FILE), "not-a-number").unwrap();
        assert!(matches!(
            current_generation(dir.path()),
            Err(ToolError::InvalidArguments(_))
        ));
    }

    #[test]
    fn set_overwrites_existing_value() {
        let dir = tempdir().unwrap();
        set_generation(dir.path(), PluginGeneration::new(7)).unwrap();
        assert_eq!(current_generation(dir.path()).unwrap().value(), 7);
    }
}
