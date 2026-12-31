use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use camino::Utf8Path;
use ignore::WalkBuilder;

use crate::config::Config;
use crate::security;

const SKIP_DIRS: &[&str] = &[
    ".git",
    ".repolens",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".cache",
    ".venv",
    "__pycache__",
];

pub fn source_files(root: &Path, config: &Config) -> Result<Vec<PathBuf>> {
    source_files_targeted(root, config, None)
}

/// Traverse only the target's ancestor chain, using exactly the full scanner's
/// ignore, hidden, sensitive, symlink and size policies.
pub fn is_source_file(root: &Path, path: &Path, config: &Config) -> Result<bool> {
    Ok(
        source_files_targeted(root, config, Some(path.to_path_buf()))?
            .iter()
            .any(|candidate| candidate == path),
    )
}

fn source_files_targeted(
    root: &Path,
    config: &Config,
    target: Option<PathBuf>,
) -> Result<Vec<PathBuf>> {
    std::fs::read_dir(root).with_context(|| format!("failed to read {}", root.display()))?;
    let mut files = Vec::new();
    let allow_sensitive = config.allow_sensitive;
    let filter_hidden = !config.include_hidden;
    let walker = WalkBuilder::new(root)
        .hidden(filter_hidden)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(false)
        .add_custom_ignore_filename(".repolensignore")
        .filter_entry(move |entry| {
            if target
                .as_ref()
                .is_some_and(|path| !path.starts_with(entry.path()))
            {
                return false;
            }
            let name = entry.file_name().to_string_lossy();
            !SKIP_DIRS.iter().any(|skip| name.eq_ignore_ascii_case(skip))
                && (allow_sensitive || !security::is_sensitive_name(&name))
        })
        .build();

    for item in walker {
        let entry = match item {
            Ok(entry) => entry,
            // One unreadable folder must not hide the rest of the project.
            Err(error) => {
                warn_skipped(&error);
                continue;
            }
        };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        if !config.allow_sensitive && security::is_sensitive_path(entry.path()) {
            continue;
        }
        if is_generated_name(&entry.file_name().to_string_lossy()) {
            continue;
        }
        if entry
            .metadata()
            .is_ok_and(|metadata| metadata.len() > config.max_file_size)
        {
            continue;
        }
        {
            files.push(entry.into_path());
        }
    }
    // Folder order depends on the file system; file ids and search order must not.
    files.sort();

    Ok(files)
}

/// Why an existing file is left out of the index; `None` when it is missing.
pub fn exclusion_reason(root: &Utf8Path, relative: &Utf8Path, config: &Config) -> Option<String> {
    let path = root.join(relative);
    let metadata = std::fs::metadata(&path).ok()?;
    let part = |test: &dyn Fn(&str) -> bool| relative.iter().find(|name| test(name));
    if !config.allow_sensitive
        && (security::is_sensitive_path(path.as_std_path())
            || part(&security::is_sensitive_name).is_some())
    {
        return Some("sensitive name".to_owned());
    }
    if let Some(name) = part(&|name| SKIP_DIRS.iter().any(|skip| name.eq_ignore_ascii_case(skip))) {
        return Some(format!("{name} is always skipped"));
    }
    if metadata.is_dir() {
        return Some("it is a folder".to_owned());
    }
    if !config.include_hidden && part(&|name| name.starts_with('.')).is_some() {
        return Some("hidden file or folder".to_owned());
    }
    if is_generated_name(relative.file_name().unwrap_or_default()) {
        return Some("generated file".to_owned());
    }
    if metadata.len() > config.max_file_size {
        return Some(format!(
            "{} bytes, over the limit of {}",
            metadata.len(),
            config.max_file_size
        ));
    }
    Some(match std::fs::read(&path) {
        Err(error) => format!("not readable: {error}"),
        Ok(bytes) if looks_binary(&bytes) => "binary file".to_owned(),
        Ok(bytes) if looks_minified(&bytes) => "minified file".to_owned(),
        Ok(_) => "excluded by an ignore file".to_owned(),
    })
}

/// Whether the index takes a file the scanner lists. Reads no more than the
/// start of a binary file.
pub fn has_source_content(path: &Path) -> std::io::Result<bool> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.by_ref().take(8192).read_to_end(&mut bytes)?;
    if looks_binary(&bytes) {
        return Ok(false);
    }
    file.read_to_end(&mut bytes)?;
    Ok(!looks_minified(&bytes))
}

/// Denied for good, unlike a file briefly locked by another program.
pub fn is_denied(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::PermissionDenied
}

/// Warns once per message and process: a watched project is scanned repeatedly.
pub fn warn_skipped(error: &dyn std::fmt::Display) {
    static WARNED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    let mut warned = WARNED.lock().unwrap_or_else(|e| e.into_inner());
    if warned.insert(error.to_string()) {
        eprintln!("repolens: skipped, not readable: {error}");
    }
}

pub fn looks_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|byte| *byte == 0)
}

/// Minified or machine-written one-liners (bundles, JSON dumps): they flood search
/// with multi-kilobyte lines and carry no navigable structure.
pub fn looks_minified(bytes: &[u8]) -> bool {
    if bytes.len() < 4096 {
        return false;
    }
    let lines = bytes.iter().filter(|byte| **byte == b'\n').count() + 1;
    bytes.len() / lines > 400
}

const GENERATED_SUFFIXES: &[&str] = &[".min.js", ".min.mjs", ".min.css", ".map"];

fn is_generated_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    GENERATED_SUFFIXES
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

#[cfg(test)]
pub mod test_support {
    use std::path::{Path, PathBuf};

    /// Makes a path unreadable until the returned guard is dropped.
    pub struct Denied(PathBuf);

    pub fn deny(path: &Path) -> Denied {
        set_readable(path, false);
        Denied(path.to_path_buf())
    }

    impl Drop for Denied {
        fn drop(&mut self) {
            set_readable(&self.0, true);
        }
    }

    #[cfg(windows)]
    fn set_readable(path: &Path, readable: bool) {
        // S-1-1-0 is "Everyone" whatever the system language.
        let args: &[&str] = if readable {
            &["/remove:d", "*S-1-1-0"]
        } else {
            &["/deny", "*S-1-1-0:(RD)"]
        };
        let output = std::process::Command::new("icacls")
            .arg(path)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    #[cfg(unix)]
    fn set_readable(path: &Path, readable: bool) {
        use std::os::unix::fs::PermissionsExt;
        let mode = if readable { 0o755 } else { 0o000 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::config::Config;

    use super::{looks_binary, source_files};

    #[test]
    fn targeted_scan_matches_full_scan_policies_and_inherited_overrides() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::create_dir_all(root.join(".hidden")).unwrap();
        fs::create_dir_all(root.join("secrets")).unwrap();
        fs::write(temp.path().join(".ignore"), "*.py\n").unwrap();
        fs::write(root.join(".ignore"), "!/*.py\n").unwrap();
        fs::write(root.join("nested/.ignore"), "!keep.py\n").unwrap();
        fs::write(root.join(".gitignore"), "blocked.rs\n").unwrap();
        let paths = [
            "main.py",
            "nested/no.py",
            "nested/keep.py",
            "blocked.rs",
            "target/a.rs",
            ".hidden/a.rs",
            ".hidden.rs",
            "secrets/a.rs",
            ".env",
            "large.rs",
        ];
        for path in paths {
            fs::write(root.join(path), "token\n").unwrap();
        }
        fs::write(root.join("large.rs"), "x".repeat(128)).unwrap();
        for include_hidden in [false, true] {
            for allow_sensitive in [false, true] {
                let config = Config {
                    include_hidden,
                    allow_sensitive,
                    max_file_size: 64,
                };
                let full = source_files(&root, &config).unwrap();
                assert!(full.contains(&root.join("main.py")));
                assert!(full.contains(&root.join("nested/keep.py")));
                for path in paths.into_iter().chain(["absent.rs"]) {
                    let path = root.join(path);
                    assert_eq!(
                        super::is_source_file(&root, &path, &config).unwrap(),
                        full.contains(&path),
                        "{path:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn skips_minified_generated_and_repolensignored_files() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join(".repolensignore"), "gen/\n").unwrap();
        fs::create_dir(temp.path().join("gen")).unwrap();
        fs::write(temp.path().join("gen/schema.json"), "{}\n").unwrap();
        fs::write(temp.path().join("app.min.js"), "x\n").unwrap();
        fs::write(temp.path().join("app.js.map"), "{}\n").unwrap();
        fs::write(temp.path().join("main.py"), "x = 1\n").unwrap();
        let files = source_files(temp.path(), &Config::default()).unwrap();
        let names: Vec<_> = files
            .iter()
            .filter_map(|path| path.file_name()?.to_str())
            .collect();
        assert_eq!(names, vec!["main.py"]);

        assert!(super::looks_minified("x".repeat(5000).as_bytes()));
        assert!(!super::looks_minified(
            "short line\n".repeat(500).as_bytes()
        ));
        assert!(!super::looks_minified(b"{}"));
    }

    #[test]
    fn detects_binary_content() {
        assert!(looks_binary(b"abc\0def"));
        assert!(!looks_binary(b"abcdef"));
    }

    #[test]
    fn respects_gitignore_and_sensitive_defaults() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        fs::write(temp.path().join(".hidden.rs"), "fn hidden() {}\n").unwrap();
        fs::write(temp.path().join("ignored.txt"), "skip\n").unwrap();
        fs::write(temp.path().join(".env"), "SECRET=1\n").unwrap();
        fs::create_dir(temp.path().join("secrets")).unwrap();
        fs::write(temp.path().join("secrets").join("api.json"), "{}\n").unwrap();

        let files = source_files(temp.path(), &Config::default()).unwrap();
        let names: Vec<_> = files
            .iter()
            .filter_map(|path| path.file_name()?.to_str())
            .collect();

        assert!(names.contains(&"main.rs"));
        assert!(!names.contains(&".hidden.rs"));
        assert!(!names.contains(&"ignored.txt"));
        assert!(!names.contains(&".env"));
        assert!(!names.contains(&"api.json"));
    }

    #[test]
    fn can_include_hidden_files_when_configured() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join(".hidden.rs"), "fn hidden() {}\n").unwrap();

        let files = source_files(
            temp.path(),
            &Config {
                include_hidden: true,
                ..Config::default()
            },
        )
        .unwrap();
        let names: Vec<_> = files
            .iter()
            .filter_map(|path| path.file_name()?.to_str())
            .collect();

        assert!(names.contains(&".hidden.rs"));
    }
}
