//! Whether one file is up to date in the index and, when it is missing, why.

use std::fs;

use anyhow::{Result, anyhow, bail};
use camino::{Utf8Path, Utf8PathBuf};
use serde::Serialize;

use crate::config::Config;
use crate::index::{ProjectIndex, mtime_ms};
use crate::pathing::resolve_in_root;
use crate::{scanner, usage};

#[derive(Debug, Serialize)]
pub struct FileStatus {
    pub path: Utf8PathBuf,
    pub indexed: bool,
    /// The index was behind the disk and has just been brought up to date.
    pub updated_now: bool,
    pub indexed_at: Option<String>,
    pub modified_at: Option<String>,
    pub lines: Option<u32>,
    pub symbols: usize,
    /// Why the file is not indexed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Path of a file as the index knows it. The file may no longer exist.
fn relative_path(index: &ProjectIndex, path: &Utf8Path) -> Result<Utf8PathBuf> {
    if !path.exists()
        && let Ok(relative) = path.strip_prefix(&index.root)
    {
        return Ok(relative.to_path_buf());
    }
    if path.is_absolute() && !path.exists() {
        bail!("file not found: {path}");
    }
    let (_, relative) = resolve_in_root(&index.root, path)?;
    Ok(index
        .file_by_path(&relative)
        .map_or(relative, |file| file.path.clone()))
}

/// Brings one file up to date, so that a file written a moment ago is served
/// as it is without waiting for a file event. Returns its path in the index
/// and what had changed.
pub fn sync(
    index: &mut ProjectIndex,
    path: &Utf8Path,
) -> Result<(Utf8PathBuf, Option<&'static str>)> {
    let relative = relative_path(index, path)?;
    let known = index
        .file_by_path(&relative)
        .map(|file| (file.bytes, file.mtime_ms));
    let current = fs::metadata(index.root.join(&relative))
        .ok()
        .filter(fs::Metadata::is_file)
        .map(|metadata| (metadata.len(), mtime_ms(&metadata)));
    if known == current {
        return Ok((relative, None));
    }
    if current.is_some() {
        index.upsert_file(&relative)?;
    } else {
        index.remove_file(&relative)?;
    }
    let change = match (known, index.file_by_path(&relative)) {
        (None, Some(_)) => Some("create"),
        (Some(_), Some(_)) => Some("modify"),
        (Some(_), None) => Some("remove"),
        (None, None) => None,
    };
    Ok((relative, change))
}

/// The path of an indexed file, or an error telling why it is not indexed:
/// an empty answer would read as "nothing in this file".
pub fn check_indexed(index: &ProjectIndex, path: &Utf8Path) -> Result<Utf8PathBuf> {
    let relative = relative_path(index, path)?;
    if index.file_by_path(&relative).is_some() {
        return Ok(relative);
    }
    let reason = missing_reason(index, &relative)?;
    Err(anyhow!("{relative} is not indexed: {reason}"))
}

pub fn require_indexed(index: &mut ProjectIndex, path: &Utf8Path) -> Result<Utf8PathBuf> {
    let (relative, _) = sync(index, path)?;
    check_indexed(index, &relative)
}

pub fn file_status(index: &mut ProjectIndex, path: &Utf8Path) -> Result<FileStatus> {
    let (relative, change) = sync(index, path)?;
    describe(index, relative, change.is_some())
}

pub fn describe(
    index: &ProjectIndex,
    relative: Utf8PathBuf,
    updated_now: bool,
) -> Result<FileStatus> {
    let file = index.file_by_path(&relative);
    let modified_at = fs::metadata(index.root.join(&relative))
        .ok()
        .map(|metadata| usage::format_unix_ms(mtime_ms(&metadata)));
    Ok(FileStatus {
        indexed: file.is_some(),
        updated_now,
        indexed_at: file.map(|file| usage::format_unix_ms(file.indexed_at_ms)),
        modified_at,
        lines: file.map(|file| file.lines),
        symbols: file.map_or(0, |file| {
            index
                .symbols
                .iter()
                .filter(|symbol| symbol.file_id == file.id)
                .count()
        }),
        reason: match file {
            Some(_) => None,
            None => Some(missing_reason(index, &relative)?),
        },
        path: relative,
    })
}

fn missing_reason(index: &ProjectIndex, relative: &Utf8PathBuf) -> Result<String> {
    let config = Config::load(index.root.as_std_path())?;
    if let Some(reason) = scanner::exclusion_reason(&index.root, relative, &config) {
        return Ok(reason);
    }
    let matches = same_name(index, relative);
    Ok(if matches.is_empty() {
        "file not found".to_owned()
    } else {
        format!("file not found; did you mean: {}", matches.join(", "))
    })
}

/// Agents often guess a folder: indexed files with the same file name.
pub fn same_name<'a>(index: &'a ProjectIndex, path: &Utf8Path) -> Vec<&'a str> {
    let Some(name) = path.file_name() else {
        return Vec::new();
    };
    index
        .files
        .iter()
        .filter(|file| {
            file.path
                .file_name()
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(name))
        })
        .take(3)
        .map(|file| file.path.as_str())
        .collect()
}

#[cfg(test)]
mod tests {
    use camino::{Utf8Path, Utf8PathBuf};

    use super::{file_status, require_indexed};
    use crate::index::ProjectIndex;

    #[test]
    fn a_file_is_served_as_it_is_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.ts"), "export const a = 1;\n").unwrap();
        let mut index = ProjectIndex::build(dir.path()).unwrap();
        let first = file_status(&mut index, Utf8Path::new("a.ts")).unwrap();
        assert!(first.indexed && !first.updated_now && first.indexed_at.is_some());

        std::fs::create_dir(dir.path().join("ui")).unwrap();
        std::fs::write(dir.path().join("ui/New.vue"), "<template><p/></template>\n").unwrap();
        let created = file_status(&mut index, Utf8Path::new("ui/New.vue")).unwrap();
        assert!(created.indexed && created.updated_now);
        assert_eq!(crate::symbols::find(&index, "New", 5).len(), 1);

        let absolute = index.root.join("ui/New.vue");
        assert!(require_indexed(&mut index, &absolute).is_ok());
        std::fs::remove_file(&absolute).unwrap();
        let removed = file_status(&mut index, &absolute).unwrap();
        assert!(!removed.indexed && removed.updated_now);
        assert!(crate::symbols::find(&index, "New", 5).is_empty());
    }

    #[test]
    fn a_file_left_out_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("dist")).unwrap();
        std::fs::create_dir_all(root.join("src/folder.vue")).unwrap();
        for (path, content) in [
            (".gitignore", "ignored.ts\n"),
            ("src/App.vue", "<template/>\n"),
            ("ignored.ts", "x\n"),
            ("dist/a.js", "x\n"),
            (".hidden.ts", "x\n"),
            (".env", "KEY=1\n"),
            ("a.min.js", "x\n"),
            ("image.png", "\0\0"),
        ] {
            std::fs::write(root.join(path), content).unwrap();
        }
        let mut index = ProjectIndex::build(root).unwrap();
        for (path, expected) in [
            ("App.vue", "did you mean: src"),
            ("nowhere.ts", "file not found"),
            ("ignored.ts", "ignore"),
            ("dist/a.js", "dist"),
            (".hidden.ts", "hidden"),
            (".env", "sensitive"),
            ("a.min.js", "generated"),
            ("image.png", "binary"),
            ("src/folder.vue", "folder"),
        ] {
            let error = require_indexed(&mut index, &Utf8PathBuf::from(path))
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{path}: {error}");
        }
        assert!(require_indexed(&mut index, Utf8Path::new("../out.ts")).is_err());
    }
}
