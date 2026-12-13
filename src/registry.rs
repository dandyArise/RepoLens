//! Global list of the projects RepoLens has served, kept in
//! `~/.repolens/registry.json` (or `$REPOLENS_HOME/registry.json`).
//!
//! The registry is separate from each project's `.repolens/` index, so adding
//! it does not change the index format. It only records when a project was
//! last used, which `gain --all` and `doctor` rely on.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::pathing::root_key;

pub const HOME_ENV: &str = "REPOLENS_HOME";
const REGISTRY_VERSION: u32 = 1;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Registry {
    #[serde(default)]
    pub version: u32,
    /// Keyed by `root_key(root)`.
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectEntry {
    pub root: String,
    #[serde(default)]
    pub first_seen: u64,
    #[serde(default)]
    pub last_used: u64,
}

/// `$REPOLENS_HOME`, or `~/.repolens`.
pub fn repolens_home() -> PathBuf {
    std::env::var_os(HOME_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::init::home_dir().join(".repolens"))
}

pub fn default_registry_path() -> PathBuf {
    repolens_home().join("registry.json")
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

/// Missing file: empty registry. Unreadable or invalid file: error, so a
/// caller never overwrites a registry it could not parse.
pub fn load(path: &Path) -> Result<Registry> {
    match fs::read_to_string(path) {
        Ok(raw) if raw.trim().is_empty() => Ok(Registry::default()),
        Ok(raw) => serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Registry::default()),
        Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
    }
}

pub fn save(path: &Path, registry: &Registry) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let mut registry_json = serde_json::to_value(registry)?;
    registry_json["version"] = REGISTRY_VERSION.into();
    let tmp = path.with_extension(format!("json.tmp{}", std::process::id()));
    fs::write(&tmp, serde_json::to_string_pretty(&registry_json)?)
        .with_context(|| format!("failed to write {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("failed to replace {}", path.display()))
}

/// Records that `root` was used at `now`.
pub fn touch(path: &Path, root: &str, now: u64) -> Result<()> {
    let mut registry = load(path)?;
    let entry = registry
        .projects
        .entry(root_key(root))
        .or_insert_with(|| ProjectEntry {
            root: root.to_owned(),
            first_seen: now,
            last_used: now,
        });
    entry.root = root.to_owned();
    entry.last_used = entry.last_used.max(now);
    save(path, &registry)
}

/// Best-effort touch of the default registry. Unit tests never write to the
/// real home directory.
pub fn touch_default(root: &str) {
    if cfg!(test) {
        return;
    }
    let _ = touch(&default_registry_path(), root, unix_now());
}

/// Latest sign of use of a project: the registry entry, or the modification
/// time of its usage log and index files.
pub fn last_activity(root: &Path, registry_last_used: Option<u64>) -> Option<u64> {
    let dir = root.join(".repolens");
    ["usage.jsonl", "index.bin", "index.json"]
        .iter()
        .filter_map(|name| fs::metadata(dir.join(name)).ok()?.modified().ok())
        .filter_map(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .chain(registry_last_used.filter(|value| *value > 0))
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_creates_and_updates_entries_without_moving_back_in_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("registry.json");
        touch(&path, "C:/Work/App", 100).unwrap();
        touch(&path, "C:/Work/App", 50).unwrap();
        touch(&path, "C:/Work/Other", 70).unwrap();
        let registry = load(&path).unwrap();
        assert_eq!(registry.projects.len(), 2);
        let app = &registry.projects[&root_key("C:/Work/App")];
        assert_eq!((app.first_seen, app.last_used), (100, 100));
    }

    #[test]
    fn invalid_registry_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registry.json");
        fs::write(&path, "{ not json").unwrap();
        assert!(touch(&path, "/tmp/x", 1).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ not json");
    }

    #[test]
    fn last_activity_uses_registry_and_index_files() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(last_activity(dir.path(), None), None);
        assert_eq!(last_activity(dir.path(), Some(42)), Some(42));
        fs::create_dir_all(dir.path().join(".repolens")).unwrap();
        fs::write(dir.path().join(".repolens").join("index.json"), "{}").unwrap();
        assert!(last_activity(dir.path(), Some(42)).unwrap() > 1_000_000_000);
    }
}
