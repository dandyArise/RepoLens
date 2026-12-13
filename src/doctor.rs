//! `repolens doctor`: finds indexes and agent config entries whose project
//! folder is gone or has not been used for N days, and removes them with
//! `--fix` after a timestamped backup of every config file it changes.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;
use toml_edit::{DocumentMut, Item};

use crate::pathing::root_key;
use crate::registry::{self, Registry};
use crate::usage::{GainFormat, format_unix_utc};

pub const DEFAULT_UNUSED_DAYS: u64 = 90;
const DAY: u64 = 86_400;

#[derive(Debug, Clone)]
pub struct DoctorPaths {
    pub registry: PathBuf,
    pub codex: PathBuf,
    pub claude_desktop: PathBuf,
    pub claude_code: PathBuf,
}

impl Default for DoctorPaths {
    fn default() -> Self {
        Self {
            registry: registry::default_registry_path(),
            codex: crate::init::codex_config_path(),
            claude_desktop: crate::init::claude_config_path(),
            claude_code: claude_code_config_path(),
        }
    }
}

/// Claude Code keeps its user and per-project MCP servers in `~/.claude.json`
/// (or `$CLAUDE_CONFIG_DIR/.claude.json`).
pub fn claude_code_config_path() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(crate::init::home_dir)
        .join(".claude.json")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Index,
    Codex,
    ClaudeDesktop,
    ClaudeCode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    MissingFolder,
    Unused,
}

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub kind: Kind,
    pub reason: Reason,
    pub root: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days_unused: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used: Option<String>,
    /// Config file, or the project's `.repolens` folder for an index.
    pub location: String,
    /// Path of the entry inside the config file, e.g. `mcp_servers.repolens_app_1234`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(skip)]
    entry_path: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct DoctorReport {
    pub days: u64,
    pub fix: bool,
    pub checked_projects: usize,
    pub checked_entries: usize,
    pub findings: Vec<Finding>,
    pub backups: Vec<String>,
    pub removed: Vec<String>,
    pub errors: Vec<String>,
}

/// A RepoLens MCP entry pinned to one project.
#[derive(Debug, Clone)]
struct ConfigEntry {
    kind: Kind,
    file: PathBuf,
    /// Keys from the document root to the entry.
    path: Vec<String>,
    root: PathBuf,
}

pub fn run(paths: &DoctorPaths, days: u64, fix: bool, now: u64) -> Result<DoctorReport> {
    let mut registry = registry::load(&paths.registry)?;
    let (entries, errors) = config_entries(paths);
    let mut report = DoctorReport {
        days,
        fix,
        checked_projects: 0,
        checked_entries: entries.len(),
        findings: Vec::new(),
        backups: Vec::new(),
        removed: Vec::new(),
        errors,
    };

    // Indexes: every project in the registry, plus configured projects that
    // have an index on disk but were never recorded in the registry.
    let mut projects: BTreeMap<String, (PathBuf, Option<u64>)> = registry
        .projects
        .iter()
        .map(|(key, entry)| {
            (
                key.clone(),
                (PathBuf::from(&entry.root), Some(entry.last_used)),
            )
        })
        .collect();
    for entry in &entries {
        let key = root_key(&entry.root.to_string_lossy());
        if !projects.contains_key(&key) && has_index(&entry.root) {
            projects.insert(key, (entry.root.clone(), None));
        }
    }
    report.checked_projects = projects.len();
    let last_used_by_key: BTreeMap<String, Option<u64>> = projects
        .iter()
        .map(|(key, (_, last))| (key.clone(), *last))
        .collect();
    for (root, last) in projects.values() {
        if let Some(finding) = staleness(root, *last, days, now) {
            report.findings.push(Finding {
                kind: Kind::Index,
                location: root.join(".repolens").display().to_string(),
                entry: None,
                entry_path: Vec::new(),
                ..finding
            });
        }
    }

    for entry in &entries {
        let key = root_key(&entry.root.to_string_lossy());
        let last = last_used_by_key.get(&key).copied().flatten();
        if let Some(finding) = staleness(&entry.root, last, days, now) {
            report.findings.push(Finding {
                kind: entry.kind,
                location: entry.file.display().to_string(),
                entry: Some(entry.path.join(".")),
                entry_path: entry.path.clone(),
                ..finding
            });
        }
    }

    if fix {
        apply_fixes(&mut report, &mut registry, paths, now);
    }
    Ok(report)
}

/// `Some` when `root` is gone, or when its latest activity is older than `days`.
/// A project with no recorded activity at all is never reported as unused.
fn staleness(root: &Path, registry_last: Option<u64>, days: u64, now: u64) -> Option<Finding> {
    let base = |reason, last: Option<u64>| Finding {
        kind: Kind::Index,
        reason,
        root: root.display().to_string(),
        days_unused: last.map(|last| now.saturating_sub(last) / DAY),
        last_used: last.map(|last| format_unix_utc(last as i64)),
        location: String::new(),
        entry: None,
        entry_path: Vec::new(),
    };
    if !root.is_dir() {
        return Some(base(
            Reason::MissingFolder,
            registry_last.filter(|last| *last > 0),
        ));
    }
    let last = registry::last_activity(root, registry_last)?;
    (now.saturating_sub(last) > days.saturating_mul(DAY)).then(|| base(Reason::Unused, Some(last)))
}

fn has_index(root: &Path) -> bool {
    let dir = root.join(".repolens");
    dir.join("index.json").exists() || dir.join("index.bin").exists()
}

fn apply_fixes(report: &mut DoctorReport, registry: &mut Registry, paths: &DoctorPaths, now: u64) {
    let mut registry_changed = false;
    let mut by_file: BTreeMap<(PathBuf, u8), Vec<Vec<String>>> = BTreeMap::new();

    for finding in &report.findings {
        match finding.kind {
            Kind::Index => {
                let key = root_key(&finding.root);
                if registry.projects.remove(&key).is_some() {
                    registry_changed = true;
                    report
                        .removed
                        .push(format!("registry entry {}", finding.root));
                }
                let dir = Path::new(&finding.root).join(".repolens");
                for name in ["index.json", "index.bin"] {
                    let file = dir.join(name);
                    if file.exists() {
                        match fs::remove_file(&file) {
                            Ok(()) => report.removed.push(file.display().to_string()),
                            Err(error) => {
                                report.errors.push(format!("{}: {error}", file.display()))
                            }
                        }
                    }
                }
            }
            kind => {
                let tag = match kind {
                    Kind::Codex => 0,
                    _ => 1,
                };
                by_file
                    .entry((PathBuf::from(&finding.location), tag))
                    .or_default()
                    .push(finding.entry_path.clone());
            }
        }
    }

    if registry_changed && let Err(error) = registry::save(&paths.registry, registry) {
        report
            .errors
            .push(format!("{}: {error:#}", paths.registry.display()));
    }

    for ((file, tag), entry_paths) in by_file {
        let result = if tag == 0 {
            remove_toml_entries(&file, &entry_paths, now)
        } else {
            remove_json_entries(&file, &entry_paths, now)
        };
        match result {
            Ok(Some(backup)) => {
                report.backups.push(backup.display().to_string());
                for path in entry_paths {
                    report
                        .removed
                        .push(format!("{} [{}]", file.display(), path.join(".")));
                }
            }
            Ok(None) => {}
            Err(error) => report.errors.push(format!("{}: {error:#}", file.display())),
        }
    }
}

/// Copies `file` to `<name>.bak-YYYYMMDDTHHMMSSZ` next to it.
pub(crate) fn timestamped_backup(file: &Path, now: u64) -> Result<PathBuf> {
    let stamp = format_unix_utc(now as i64).replace(['-', ':'], "");
    let name = file
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config".to_owned());
    let mut backup = file.with_file_name(format!("{name}.bak-{stamp}"));
    let mut suffix = 2;
    while backup.exists() {
        backup = file.with_file_name(format!("{name}.bak-{stamp}-{suffix}"));
        suffix += 1;
    }
    fs::copy(file, &backup).with_context(|| {
        format!(
            "failed to back up {} to {}",
            file.display(),
            backup.display()
        )
    })?;
    Ok(backup)
}

fn remove_toml_entries(
    file: &Path,
    entry_paths: &[Vec<String>],
    now: u64,
) -> Result<Option<PathBuf>> {
    let raw =
        fs::read_to_string(file).with_context(|| format!("failed to read {}", file.display()))?;
    let mut document = raw
        .parse::<DocumentMut>()
        .with_context(|| format!("failed to parse {}", file.display()))?;
    let mut changed = false;
    for path in entry_paths {
        let [section, name] = path.as_slice() else {
            continue;
        };
        if let Some(table) = document.get_mut(section).and_then(Item::as_table_mut) {
            changed |= table.remove(name).is_some();
        }
    }
    if !changed {
        return Ok(None);
    }
    let backup = timestamped_backup(file, now)?;
    fs::write(file, document.to_string())
        .with_context(|| format!("failed to write {}", file.display()))?;
    Ok(Some(backup))
}

fn remove_json_entries(
    file: &Path,
    entry_paths: &[Vec<String>],
    now: u64,
) -> Result<Option<PathBuf>> {
    let raw =
        fs::read_to_string(file).with_context(|| format!("failed to read {}", file.display()))?;
    let mut config: Value = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse {}", file.display()))?;
    let mut changed = false;
    for path in entry_paths {
        let Some((last, parents)) = path.split_last() else {
            continue;
        };
        let pointer = parents
            .iter()
            .map(|key| format!("/{}", key.replace('~', "~0").replace('/', "~1")))
            .collect::<String>();
        if let Some(object) = config.pointer_mut(&pointer).and_then(Value::as_object_mut) {
            changed |= object.remove(last.as_str()).is_some();
        }
    }
    if !changed {
        return Ok(None);
    }
    let backup = timestamped_backup(file, now)?;
    fs::write(file, serde_json::to_string_pretty(&config)?)
        .with_context(|| format!("failed to write {}", file.display()))?;
    Ok(Some(backup))
}

/// Every project root pinned in an agent config (Codex, Claude Desktop, Claude Code).
pub fn configured_roots(paths: &DoctorPaths) -> Vec<PathBuf> {
    config_entries(paths)
        .0
        .into_iter()
        .map(|entry| entry.root)
        .collect()
}

/// Pinned RepoLens entries of every config. A config that cannot be read or
/// parsed is reported as an error and skipped, never rewritten.
fn config_entries(paths: &DoctorPaths) -> (Vec<ConfigEntry>, Vec<String>) {
    let mut entries = Vec::new();
    let mut errors = Vec::new();
    for result in [
        codex_entries(&paths.codex),
        json_entries(&paths.claude_desktop, Kind::ClaudeDesktop),
        json_entries(&paths.claude_code, Kind::ClaudeCode),
    ] {
        match result {
            Ok(found) => entries.extend(found),
            Err(error) => errors.push(format!("{error:#}")),
        }
    }
    (entries, errors)
}

fn read_optional(file: &Path) -> Result<Option<String>> {
    match fs::read_to_string(file) {
        Ok(raw) => Ok(Some(raw)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("failed to read {}", file.display())),
    }
}

fn is_repolens_command(command: &str) -> bool {
    let executable = command
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    executable == "repolens" || executable == "repolens.exe"
}

fn codex_entries(file: &Path) -> Result<Vec<ConfigEntry>> {
    let Some(raw) = read_optional(file)? else {
        return Ok(Vec::new());
    };
    let Ok(document) = raw.parse::<DocumentMut>() else {
        bail!("failed to parse {}", file.display());
    };
    let Some(servers) = document.get("mcp_servers").and_then(Item::as_table) else {
        return Ok(Vec::new());
    };
    Ok(servers
        .iter()
        .filter_map(|(name, item)| {
            let table = item.as_table()?;
            if !is_repolens_command(table.get("command")?.as_str()?) {
                return None;
            }
            let args = table.get("args")?.as_array()?;
            if args.get(0)?.as_str()? != "mcp" {
                return None;
            }
            let root = PathBuf::from(args.get(1)?.as_str()?);
            root.is_absolute().then(|| ConfigEntry {
                kind: Kind::Codex,
                file: file.to_path_buf(),
                path: vec!["mcp_servers".to_owned(), name.to_owned()],
                root,
            })
        })
        .collect())
}

fn json_entries(file: &Path, kind: Kind) -> Result<Vec<ConfigEntry>> {
    let Some(raw) = read_optional(file)? else {
        return Ok(Vec::new());
    };
    let config: Value = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse {}", file.display()))?;
    let mut entries = Vec::new();
    let mut collect = |servers: Option<&Value>, prefix: Vec<String>, base: Option<&Path>| {
        let Some(servers) = servers.and_then(Value::as_object) else {
            return;
        };
        for (name, server) in servers {
            let Some(root) = json_entry_root(server, base) else {
                continue;
            };
            let mut path = prefix.clone();
            path.push("mcpServers".to_owned());
            path.push(name.clone());
            entries.push(ConfigEntry {
                kind,
                file: file.to_path_buf(),
                path,
                root,
            });
        }
    };
    collect(config.get("mcpServers"), Vec::new(), None);
    if let Some(projects) = config.get("projects").and_then(Value::as_object) {
        for (project, settings) in projects {
            collect(
                settings.get("mcpServers"),
                vec!["projects".to_owned(), project.clone()],
                Some(Path::new(project)),
            );
        }
    }
    Ok(entries)
}

/// Root of a pinned `repolens mcp <root>` entry. A relative root is resolved
/// against the Claude Code project it belongs to; elsewhere it is not pinned.
fn json_entry_root(server: &Value, base: Option<&Path>) -> Option<PathBuf> {
    if !is_repolens_command(server.get("command")?.as_str()?) {
        return None;
    }
    let args = server.get("args")?.as_array()?;
    if args.first()?.as_str()? != "mcp" {
        return None;
    }
    let root = PathBuf::from(args.get(1)?.as_str()?);
    let root = if root.is_absolute() {
        root
    } else {
        base?.join(root)
    };
    // Drop `.` components so `<project>/.` and `<project>` are the same root.
    Some(root.components().collect())
}

pub fn print(report: &DoctorReport, format: GainFormat) -> Result<()> {
    if matches!(format, GainFormat::Json) {
        println!("{}", serde_json::to_string_pretty(report)?);
        return Ok(());
    }
    println!("{}", summary_line(report));
    for finding in &report.findings {
        let why = match (finding.reason, finding.days_unused) {
            (Reason::MissingFolder, _) => "folder missing".to_owned(),
            (Reason::Unused, Some(days)) => format!("unused for {days} days"),
            (Reason::Unused, None) => "unused".to_owned(),
        };
        let kind = match finding.kind {
            Kind::Index => "index",
            Kind::Codex => "codex",
            Kind::ClaudeDesktop => "claude-desktop",
            Kind::ClaudeCode => "claude-code",
        };
        match &finding.entry {
            Some(entry) => println!(
                "  [{kind}] {} ({why})\n      {} -> {entry}",
                finding.root, finding.location
            ),
            None => println!("  [{kind}] {} ({why})", finding.root),
        }
    }
    for backup in &report.backups {
        println!("backup: {backup}");
    }
    for removed in &report.removed {
        println!("removed: {removed}");
    }
    for error in &report.errors {
        println!("error: {error}");
    }
    if !report.fix && !report.findings.is_empty() {
        println!(
            "Nothing was changed. Run `repolens doctor --fix` to remove these entries (configs are backed up first)."
        );
    }
    Ok(())
}

fn summary_line(report: &DoctorReport) -> String {
    let stale: BTreeSet<_> = report
        .findings
        .iter()
        .map(|finding| root_key(&finding.root))
        .collect();
    format!(
        "RepoLens doctor: {} finding(s) across {} project(s); checked {} index(es) and {} config entr{} (unused threshold: {} days){}",
        report.findings.len(),
        stale.len(),
        report.checked_projects,
        report.checked_entries,
        if report.checked_entries == 1 {
            "y"
        } else {
            "ies"
        },
        report.days,
        if report.fix {
            ", --fix applied"
        } else {
            ", report only"
        }
    )
}

/// Runs `doctor` without `--fix` and appends the result to
/// `~/.repolens/logs/mcp.log` (and one line on stderr). Used at MCP startup.
pub fn log_startup_report() {
    let now = registry::unix_now();
    let text = match run(&DoctorPaths::default(), DEFAULT_UNUSED_DAYS, false, now) {
        Ok(report) => {
            let mut text = summary_line(&report);
            for finding in &report.findings {
                text.push_str(&format!(
                    "\n  {:?} {} ({:?}){}",
                    finding.kind,
                    finding.root,
                    finding.reason,
                    finding
                        .entry
                        .as_deref()
                        .map(|entry| format!(" {entry}"))
                        .unwrap_or_default()
                ));
            }
            text
        }
        Err(error) => format!("RepoLens doctor failed: {error:#}"),
    };
    eprintln!("{}", text.lines().next().unwrap_or_default());
    let dir = registry::repolens_home().join("logs");
    if fs::create_dir_all(&dir).is_ok()
        && let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("mcp.log"))
    {
        let _ = writeln!(file, "{} {text}", format_unix_utc(now as i64));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use serde_json::json;

    use super::*;

    const NOW: u64 = 1_800_000_000;

    struct Fixture {
        _dir: tempfile::TempDir,
        paths: DoctorPaths,
        live: PathBuf,
        gone: PathBuf,
        old: PathBuf,
    }

    fn quoted(path: &Path) -> String {
        serde_json::to_string(&path.to_string_lossy()).unwrap()
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(dir.path()).unwrap();
        let live = base.join("live");
        let gone = base.join("gone");
        let old = base.join("old");
        for root in [&live, &old] {
            fs::create_dir_all(root.join(".repolens")).unwrap();
            fs::write(root.join(".repolens").join("index.json"), "{}").unwrap();
            fs::write(root.join(".repolens").join("usage.jsonl"), "").unwrap();
        }
        let paths = DoctorPaths {
            registry: base.join("home").join("registry.json"),
            codex: base.join("codex").join("config.toml"),
            claude_desktop: base.join("claude").join("claude_desktop_config.json"),
            claude_code: base.join("home").join(".claude.json"),
        };
        // `live` was used at NOW, `gone` no longer exists, `old` was last used 200 days ago.
        registry::touch(&paths.registry, &live.to_string_lossy(), NOW).unwrap();
        registry::touch(&paths.registry, &gone.to_string_lossy(), NOW - 10 * DAY).unwrap();
        registry::touch(&paths.registry, &old.to_string_lossy(), NOW - 200 * DAY).unwrap();

        fs::create_dir_all(paths.codex.parent().unwrap()).unwrap();
        fs::write(
            &paths.codex,
            format!(
                "# keep me\n[mcp_servers.other]\ncommand = \"other\"\n\n[mcp_servers.repolens]\ncommand = \"repolens\"\nargs = [\"mcp\"]\n\n[mcp_servers.repolens_live]\ncommand = \"repolens\"\nargs = [\"mcp\", {}]\n\n[mcp_servers.repolens_gone]\ncommand = \"C:/bin/repolens.exe\"\nargs = [\"mcp\", {}]\n",
                quoted(&live),
                quoted(&gone)
            ),
        )
        .unwrap();
        fs::create_dir_all(paths.claude_desktop.parent().unwrap()).unwrap();
        fs::write(
            &paths.claude_desktop,
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "repolens": {"command": "repolens", "args": ["mcp", gone]},
                    "other": {"command": "node", "args": ["x.js"]}
                },
                "theme": "dark"
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            &paths.claude_code,
            serde_json::to_string_pretty(&json!({
                "numStartups": 3,
                "mcpServers": {"repolens": {"command": "repolens", "args": ["mcp"]}},
                "projects": {
                    gone.to_string_lossy(): {"mcpServers": {"repolens": {"command": "repolens", "args": ["mcp", "."]}}},
                    live.to_string_lossy(): {"mcpServers": {"repolens": {"command": "repolens", "args": ["mcp", "."]}}}
                }
            }))
            .unwrap(),
        )
        .unwrap();
        Fixture {
            _dir: dir,
            paths,
            live,
            gone,
            old,
        }
    }

    fn set_old_mtimes(root: &Path, when: u64) {
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(when);
        for name in ["index.json", "usage.jsonl"] {
            let file = fs::File::options()
                .write(true)
                .open(root.join(".repolens").join(name))
                .unwrap();
            file.set_modified(time).unwrap();
        }
    }

    #[test]
    fn reports_missing_and_unused_projects_without_changing_anything() {
        let fx = fixture();
        set_old_mtimes(&fx.old, NOW - 200 * DAY);
        set_old_mtimes(&fx.live, NOW);
        let codex_before = fs::read_to_string(&fx.paths.codex).unwrap();
        let claude_before = fs::read_to_string(&fx.paths.claude_code).unwrap();

        let report = run(&fx.paths, 90, false, NOW).unwrap();

        let summary: Vec<_> = report
            .findings
            .iter()
            .map(|f| {
                (
                    f.kind,
                    f.reason,
                    Path::new(&f.root)
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                )
            })
            .collect();
        assert!(
            summary.contains(&(Kind::Index, Reason::MissingFolder, "gone".into())),
            "{summary:?}"
        );
        assert!(
            summary.contains(&(Kind::Index, Reason::Unused, "old".into())),
            "{summary:?}"
        );
        assert!(
            summary.contains(&(Kind::Codex, Reason::MissingFolder, "gone".into())),
            "{summary:?}"
        );
        assert!(
            summary.contains(&(Kind::ClaudeDesktop, Reason::MissingFolder, "gone".into())),
            "{summary:?}"
        );
        assert!(
            summary.contains(&(Kind::ClaudeCode, Reason::MissingFolder, "gone".into())),
            "{summary:?}"
        );
        assert!(
            !summary.iter().any(|(_, _, name)| name == "live"),
            "{summary:?}"
        );
        assert_eq!(report.findings.len(), 5, "{summary:?}");
        let old = report
            .findings
            .iter()
            .find(|f| f.reason == Reason::Unused)
            .unwrap();
        assert_eq!(old.days_unused, Some(200));

        assert!(report.backups.is_empty() && report.removed.is_empty());
        assert_eq!(fs::read_to_string(&fx.paths.codex).unwrap(), codex_before);
        assert_eq!(
            fs::read_to_string(&fx.paths.claude_code).unwrap(),
            claude_before
        );
        assert!(fx.old.join(".repolens").join("index.json").exists());
    }

    #[test]
    fn threshold_in_days_is_configurable() {
        let fx = fixture();
        set_old_mtimes(&fx.old, NOW - 200 * DAY);
        set_old_mtimes(&fx.live, NOW);
        let report = run(&fx.paths, 365, false, NOW).unwrap();
        assert!(!report.findings.iter().any(|f| f.reason == Reason::Unused));
        let report = run(&fx.paths, 199, false, NOW).unwrap();
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.reason == Reason::Unused && f.root.ends_with("old"))
        );
        assert!(!report.findings.iter().any(|f| f.root.ends_with("live")));
    }

    #[test]
    fn fix_backs_up_configs_and_removes_only_stale_entries() {
        let fx = fixture();
        set_old_mtimes(&fx.old, NOW - 200 * DAY);
        set_old_mtimes(&fx.live, NOW);
        let codex_before = fs::read_to_string(&fx.paths.codex).unwrap();

        let report = run(&fx.paths, 90, true, NOW).unwrap();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.backups.len(), 3, "{:?}", report.backups);
        for backup in &report.backups {
            assert!(backup.contains(".bak-20270115T"), "{backup}");
        }
        let codex_backup = report
            .backups
            .iter()
            .find(|b| b.contains("config.toml"))
            .unwrap();
        assert_eq!(fs::read_to_string(codex_backup).unwrap(), codex_before);

        let codex = fs::read_to_string(&fx.paths.codex).unwrap();
        assert!(codex.contains("# keep me"));
        assert!(codex.contains("[mcp_servers.other]"));
        assert!(codex.contains("[mcp_servers.repolens]"));
        assert!(codex.contains("[mcp_servers.repolens_live]"));
        assert!(!codex.contains("repolens_gone"));

        let desktop: Value =
            serde_json::from_str(&fs::read_to_string(&fx.paths.claude_desktop).unwrap()).unwrap();
        assert!(desktop["mcpServers"].get("repolens").is_none());
        assert!(desktop["mcpServers"].get("other").is_some());
        assert_eq!(desktop["theme"], "dark");

        let code: Value =
            serde_json::from_str(&fs::read_to_string(&fx.paths.claude_code).unwrap()).unwrap();
        assert_eq!(code["numStartups"], 3);
        let code_text = fs::read_to_string(&fx.paths.claude_code).unwrap();
        assert!(
            code_text.find("numStartups") < code_text.find("mcpServers"),
            "key order is preserved"
        );
        assert!(code["mcpServers"].get("repolens").is_some());
        let gone_key = fx.gone.to_string_lossy().into_owned();
        let live_key = fx.live.to_string_lossy().into_owned();
        assert!(
            code["projects"][&gone_key]["mcpServers"]
                .get("repolens")
                .is_none()
        );
        assert!(
            code["projects"][&live_key]["mcpServers"]
                .get("repolens")
                .is_some()
        );

        // Stale indexes are deleted, the usage history is kept.
        assert!(!fx.old.join(".repolens").join("index.json").exists());
        assert!(fx.old.join(".repolens").join("usage.jsonl").exists());
        assert!(fx.live.join(".repolens").join("index.json").exists());
        let registry = registry::load(&fx.paths.registry).unwrap();
        assert_eq!(registry.projects.len(), 1);

        // A second pass has nothing left to do and writes no new backup.
        let again = run(&fx.paths, 90, true, NOW).unwrap();
        assert!(again.findings.is_empty(), "{:?}", again.findings);
        assert!(again.backups.is_empty());
    }

    #[test]
    fn projects_without_any_activity_are_not_reported_as_unused() {
        let dir = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(dir.path()).unwrap();
        let project = base.join("never-indexed");
        fs::create_dir_all(&project).unwrap();
        let paths = DoctorPaths {
            registry: base.join("registry.json"),
            codex: base.join("config.toml"),
            claude_desktop: base.join("missing.json"),
            claude_code: base.join("missing-too.json"),
        };
        fs::write(
            &paths.codex,
            format!(
                "[mcp_servers.repolens_x]\ncommand = \"repolens\"\nargs = [\"mcp\", {}]\n",
                quoted(&project)
            ),
        )
        .unwrap();
        let report = run(&paths, 90, true, NOW).unwrap();
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        assert_eq!(report.checked_entries, 1);
        assert_eq!(configured_roots(&paths), vec![project]);
    }

    #[test]
    fn invalid_configs_are_reported_and_left_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let paths = DoctorPaths {
            registry: dir.path().join("registry.json"),
            codex: dir.path().join("config.toml"),
            claude_desktop: dir.path().join("a.json"),
            claude_code: dir.path().join("b.json"),
        };
        fs::write(&paths.codex, "[mcp_servers\nbroken").unwrap();
        fs::write(&paths.claude_desktop, "{ nope").unwrap();
        let report = run(&paths, 90, true, NOW).unwrap();
        assert_eq!(report.errors.len(), 2, "{:?}", report.errors);
        assert!(report.backups.is_empty());
        assert_eq!(fs::read_to_string(&paths.claude_desktop).unwrap(), "{ nope");
        assert_eq!(
            fs::read_to_string(&paths.codex).unwrap(),
            "[mcp_servers\nbroken"
        );
    }
}
