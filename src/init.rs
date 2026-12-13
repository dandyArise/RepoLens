use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use toml_edit::{Array, DocumentMut, Item, Table, value};

use crate::cli::InitTargetArg;
use crate::pathing::canonical_utf8;

/// Registers RepoLens. By default one global entry (`repolens mcp`, no
/// root) serves every project; `pin` keeps the older one-entry-per-project form.
pub fn enable(target: InitTargetArg, root: &Path, pin: bool) -> Result<()> {
    if !pin {
        return enable_global(target);
    }
    let root = canonical_utf8(root)?;
    let exe = std::env::current_exe().context("failed to locate current executable")?;

    if matches!(target, InitTargetArg::All | InitTargetArg::Codex) {
        let path = codex_config_path();
        write_codex_config(&path, &exe, root.as_std_path())?;
        println!("configured Codex: {}", path.display());
    }

    if matches!(target, InitTargetArg::All | InitTargetArg::Claude) {
        let path = claude_config_path();
        write_json_mcp_config(&path, &exe, root.as_std_path())?;
        println!("configured Claude: {}", path.display());
    }

    if matches!(target, InitTargetArg::All | InitTargetArg::Cursor) {
        let path = cursor_config_path();
        write_json_mcp_config(&path, &exe, root.as_std_path())?;
        println!("configured Cursor: {}", path.display());
    }

    Ok(())
}

fn enable_global(target: InitTargetArg) -> Result<()> {
    let exe = std::env::current_exe().context("failed to locate current executable")?;

    if matches!(target, InitTargetArg::All | InitTargetArg::Codex) {
        let path = codex_config_path();
        let replaced = write_codex_global_config(&path, &exe)?;
        println!("configured Codex (global entry): {}", path.display());
        if replaced > 0 {
            println!(
                "  replaced {replaced} per-project RepoLens entr{}",
                if replaced == 1 { "y" } else { "ies" }
            );
        }
    }

    if matches!(target, InitTargetArg::All | InitTargetArg::Claude) {
        let path = claude_config_path();
        write_json_mcp_global_config(&path, &exe)?;
        println!("configured Claude (global entry): {}", path.display());
    }

    if matches!(target, InitTargetArg::All | InitTargetArg::Cursor) {
        let path = cursor_config_path();
        write_json_mcp_global_config(&path, &exe)?;
        println!("configured Cursor (global entry): {}", path.display());
    }

    println!(
        "RepoLens now finds the project from the client's working folder or the `root` argument of each tool call."
    );
    Ok(())
}

pub fn disable(target: InitTargetArg) -> Result<()> {
    if matches!(target, InitTargetArg::All | InitTargetArg::Codex) {
        let path = codex_config_path();
        remove_codex_config(&path)?;
        println!("disabled Codex: {}", path.display());
    }

    if matches!(target, InitTargetArg::All | InitTargetArg::Claude) {
        let path = claude_config_path();
        remove_json_mcp_config(&path)?;
        println!("disabled Claude: {}", path.display());
    }

    if matches!(target, InitTargetArg::All | InitTargetArg::Cursor) {
        let path = cursor_config_path();
        remove_json_mcp_config(&path)?;
        println!("disabled Cursor: {}", path.display());
    }

    Ok(())
}

pub fn status(target: InitTargetArg) -> Result<()> {
    if matches!(target, InitTargetArg::All | InitTargetArg::Codex) {
        let path = codex_config_path();
        let project_count = codex_project_count(&path)?;
        let global = codex_global_enabled(&path)?;
        println!(
            "Codex: {} ({})",
            codex_global_status_label(global, project_count),
            path.display()
        );
    }

    if matches!(target, InitTargetArg::All | InitTargetArg::Claude) {
        let path = claude_config_path();
        println!(
            "Claude: {} ({})",
            enabled_label(json_mcp_enabled(&path)?),
            path.display()
        );
    }

    if matches!(target, InitTargetArg::All | InitTargetArg::Cursor) {
        let path = cursor_config_path();
        println!(
            "Cursor: {} ({})",
            enabled_label(json_mcp_enabled(&path)?),
            path.display()
        );
    }

    Ok(())
}

pub(crate) fn codex_config_path() -> PathBuf {
    codex_config_path_from(std::env::var_os("CODEX_HOME").as_deref(), &home_dir())
}

fn codex_config_path_from(codex_home: Option<&std::ffi::OsStr>, home: &Path) -> PathBuf {
    codex_home
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"))
        .join("config.toml")
}

pub(crate) fn claude_config_path() -> PathBuf {
    if cfg!(windows) {
        data_dir().join("Claude").join("claude_desktop_config.json")
    } else {
        home_dir()
            .join("Library")
            .join("Application Support")
            .join("Claude")
            .join("claude_desktop_config.json")
    }
}

fn cursor_config_path() -> PathBuf {
    home_dir().join(".cursor").join("mcp.json")
}

fn write_codex_config(path: &Path, exe: &Path, root: &Path) -> Result<()> {
    let existing = match fs::read_to_string(path) {
        Ok(existing) => existing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", path.display()));
        }
    };
    let mut document = if existing.trim().is_empty() {
        DocumentMut::new()
    } else {
        existing
            .parse::<DocumentMut>()
            .with_context(|| format!("failed to parse {}", path.display()))?
    };

    if !document.contains_key("mcp_servers") {
        document["mcp_servers"] = Item::Table(Table::new());
    }
    let servers = document["mcp_servers"].as_table_mut().with_context(|| {
        format!(
            "failed to update {}: mcp_servers is not a table",
            path.display()
        )
    })?;

    migrate_legacy_codex_entry(servers);

    let matching_name = find_codex_server_for_root(servers, root);
    let server_name = matching_name.unwrap_or_else(|| unique_codex_server_name(servers, root));
    write_codex_server(servers, &server_name, exe, root);

    write_config_if_changed(path, &existing, document.to_string())
}

/// Name of the single global Codex entry.
const GLOBAL_SERVER_NAME: &str = "repolens";

/// Writes `[mcp_servers.repolens]` = `repolens mcp` (no root) and removes the
/// per-project RepoLens entries it replaces. Settings of the existing global
/// entry, or else of the first per-project entry (timeouts, tool approvals),
/// are kept. Returns how many per-project entries were removed.
fn write_codex_global_config(path: &Path, exe: &Path) -> Result<usize> {
    let existing = match fs::read_to_string(path) {
        Ok(existing) => existing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", path.display()));
        }
    };
    let mut document = if existing.trim().is_empty() {
        DocumentMut::new()
    } else {
        existing
            .parse::<DocumentMut>()
            .with_context(|| format!("failed to parse {}", path.display()))?
    };
    if !document.contains_key("mcp_servers") {
        document["mcp_servers"] = Item::Table(Table::new());
    }
    let servers = document["mcp_servers"].as_table_mut().with_context(|| {
        format!(
            "failed to update {}: mcp_servers is not a table",
            path.display()
        )
    })?;

    let pinned = repolens_codex_entries(servers)
        .into_iter()
        .map(|(name, _)| name)
        .collect::<Vec<_>>();
    let mut template = None;
    for name in &pinned {
        let removed = servers.remove(name);
        if template.is_none() {
            template = removed;
        }
    }
    let keep_existing = servers
        .get(GLOBAL_SERVER_NAME)
        .is_some_and(is_repolens_codex_server);
    if !keep_existing {
        servers.remove(GLOBAL_SERVER_NAME);
        servers.insert(
            GLOBAL_SERVER_NAME,
            template.unwrap_or_else(|| Item::Table(Table::new())),
        );
    }
    let server = servers
        .get_mut(GLOBAL_SERVER_NAME)
        .and_then(Item::as_table_mut)
        .with_context(|| format!("failed to update {}", path.display()))?;
    server["command"] = value(exe.to_string_lossy().as_ref());
    let mut args = Array::new();
    args.push("mcp");
    server["args"] = value(args);
    server["enabled"] = value(true);

    write_config_if_changed(path, &existing, document.to_string())?;
    Ok(pinned.len())
}

/// Any RepoLens MCP entry: pinned (`repolens mcp <root>`) or global (`repolens mcp`).
fn is_repolens_codex_server(item: &Item) -> bool {
    let Some(table) = item.as_table() else {
        return false;
    };
    let is_repolens = table
        .get("command")
        .and_then(Item::as_str)
        .map(|command| {
            let executable = command
                .replace('\\', "/")
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            executable == "repolens" || executable == "repolens.exe"
        })
        .unwrap_or(false);
    is_repolens
        && table
            .get("args")
            .and_then(Item::as_array)
            .and_then(|args| args.get(0))
            .and_then(|arg| arg.as_str())
            == Some("mcp")
}

fn is_global_codex_server(item: &Item) -> bool {
    is_repolens_codex_server(item) && codex_entry_root(item).is_none()
}

fn codex_global_enabled(path: &Path) -> Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let raw =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    let document = raw
        .parse::<DocumentMut>()
        .with_context(|| format!("failed to parse {}", path.display()))?;
    let Some(servers) = document.get("mcp_servers").and_then(Item::as_table) else {
        return Ok(false);
    };
    Ok(servers.iter().any(|(_, item)| {
        is_global_codex_server(item) && item.get("enabled").and_then(Item::as_bool) != Some(false)
    }))
}

fn codex_global_status_label(global: bool, project_count: usize) -> String {
    match (global, project_count) {
        (false, count) => codex_status_label(count),
        (true, 0) => "enabled (global)".to_owned(),
        (true, 1) => "enabled (global + 1 pinned project)".to_owned(),
        (true, count) => format!("enabled (global + {count} pinned projects)"),
    }
}

fn remove_codex_config(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let existing =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    let mut document = existing
        .parse::<DocumentMut>()
        .with_context(|| format!("failed to parse {}", path.display()))?;

    let Some(servers) = document.get_mut("mcp_servers").and_then(Item::as_table_mut) else {
        return Ok(());
    };

    let names = servers
        .iter()
        .filter(|(_, item)| is_repolens_codex_server(item))
        .map(|(name, _)| name.to_owned())
        .collect::<Vec<_>>();
    for name in names {
        servers.remove(&name);
    }

    write_config_if_changed(path, &existing, document.to_string())
}

fn migrate_legacy_codex_entry(servers: &mut Table) {
    let Some(legacy_root) = servers.get("repolens").and_then(codex_entry_root) else {
        return;
    };

    let target_name = unique_codex_server_name_ignoring(servers, &legacy_root, Some("repolens"));
    let Some(legacy_item) = servers.remove("repolens") else {
        return;
    };

    if let Some(existing_root) = servers.get(&target_name).and_then(codex_entry_root)
        && same_project_root(&existing_root, &legacy_root)
    {
        return;
    }

    servers.insert(&target_name, legacy_item);
}

fn find_codex_server_for_root(servers: &Table, root: &Path) -> Option<String> {
    repolens_codex_entries(servers)
        .into_iter()
        .find_map(|(name, registered_root)| {
            same_project_root(&registered_root, root).then_some(name)
        })
}

fn unique_codex_server_name(servers: &Table, root: &Path) -> String {
    unique_codex_server_name_ignoring(servers, root, None)
}

fn unique_codex_server_name_ignoring(
    servers: &Table,
    root: &Path,
    ignored_name: Option<&str>,
) -> String {
    let base = codex_server_name(root);
    let mut candidate = base.clone();
    let mut suffix = 2usize;

    loop {
        if ignored_name == Some(candidate.as_str()) || !servers.contains_key(&candidate) {
            return candidate;
        }
        if servers
            .get(&candidate)
            .and_then(codex_entry_root)
            .is_some_and(|registered_root| same_project_root(&registered_root, root))
        {
            return candidate;
        }
        candidate = format!("{base}_{suffix}");
        suffix += 1;
    }
}

fn codex_server_name(root: &Path) -> String {
    let components = root
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .filter(|component| !component.ends_with(':'))
        .map(slugify)
        .filter(|component| !component.is_empty())
        .collect::<Vec<_>>();
    let leaf = components.last().map(String::as_str).unwrap_or("project");
    let parent = components
        .get(components.len().saturating_sub(2))
        .map(String::as_str)
        .filter(|parent| *parent != leaf);
    let slug = readable_project_slug(parent, leaf, 44);

    let identity = normalized_root_identity(root);
    let hash = blake3::hash(identity.as_bytes()).to_hex();
    format!("repolens_{slug}_{}", &hash[..8])
}

fn readable_project_slug(parent: Option<&str>, leaf: &str, max_len: usize) -> String {
    let mut leaf = leaf.to_owned();
    leaf.truncate(max_len);
    let Some(parent) = parent else {
        return leaf;
    };
    let parent_budget = max_len.saturating_sub(leaf.len() + 1);
    if parent_budget == 0 {
        return leaf;
    }
    let mut parent = parent.to_owned();
    parent.truncate(parent_budget);
    format!("{parent}_{leaf}")
}

fn slugify(input: &str) -> String {
    let mut output = String::new();
    let mut separator = false;
    for character in input.chars() {
        if character.is_ascii_alphanumeric() {
            output.push(character.to_ascii_lowercase());
            separator = false;
        } else if !separator && !output.is_empty() {
            output.push('_');
            separator = true;
        }
    }
    output.trim_matches('_').to_owned()
}

fn normalized_root_identity(root: &Path) -> String {
    let identity = root
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_owned();
    if cfg!(windows) {
        identity.to_ascii_lowercase()
    } else {
        identity
    }
}

fn same_project_root(left: &Path, right: &Path) -> bool {
    normalized_root_identity(left) == normalized_root_identity(right)
}

fn write_codex_server(servers: &mut Table, name: &str, exe: &Path, root: &Path) {
    if !servers.contains_key(name) {
        servers.insert(name, Item::Table(Table::new()));
    }
    let Some(server) = servers.get_mut(name).and_then(Item::as_table_mut) else {
        return;
    };

    server["command"] = value(exe.to_string_lossy().as_ref());
    let mut args = Array::new();
    args.push("mcp");
    args.push(root.to_string_lossy().as_ref());
    server["args"] = value(args);
    server["enabled"] = value(true);
}

fn codex_entry_root(item: &Item) -> Option<PathBuf> {
    let table = item.as_table()?;
    let command = table.get("command")?.as_str()?;
    let executable = command
        .replace('\\', "/")
        .rsplit('/')
        .next()?
        .to_ascii_lowercase();
    if executable != "repolens" && executable != "repolens.exe" {
        return None;
    }

    let args = table.get("args")?.as_array()?;
    if args.get(0)?.as_str()? != "mcp" {
        return None;
    }
    Some(PathBuf::from(args.get(1)?.as_str()?))
}

fn repolens_codex_entries(servers: &Table) -> Vec<(String, PathBuf)> {
    servers
        .iter()
        .filter_map(|(name, item)| codex_entry_root(item).map(|root| (name.to_owned(), root)))
        .collect()
}

fn write_config_if_changed(path: &Path, existing: &str, next: String) -> Result<()> {
    if existing == next {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    backup_file(path)?;
    fs::write(path, next).with_context(|| format!("failed to write {}", path.display()))
}

fn write_json_mcp_config(path: &Path, exe: &Path, root: &Path) -> Result<()> {
    write_json_mcp_entry(path, exe, Some(root))
}

/// Single `repolens` entry without a root: the project is detected per call.
fn write_json_mcp_global_config(path: &Path, exe: &Path) -> Result<()> {
    write_json_mcp_entry(path, exe, None)
}

fn write_json_mcp_entry(path: &Path, exe: &Path, root: Option<&Path>) -> Result<()> {
    let existing = if path.exists() {
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?
    } else {
        String::new()
    };
    let mut config = if existing.is_empty() {
        json!({})
    } else {
        serde_json::from_str::<Value>(&existing)
            .with_context(|| format!("failed to parse {}", path.display()))?
    };

    if !config.is_object() {
        anyhow::bail!(
            "failed to update {}: configuration is not an object",
            path.display()
        );
    }
    if config.get("mcpServers").is_none() {
        config["mcpServers"] = json!({});
    }
    if !config["mcpServers"].is_object() {
        anyhow::bail!(
            "failed to update {}: mcpServers is not an object",
            path.display()
        );
    }
    let args = match root {
        Some(root) => json!(["mcp", root.to_string_lossy()]),
        None => json!(["mcp"]),
    };
    config["mcpServers"]["repolens"] = json!({
        "command": exe.to_string_lossy(),
        "args": args
    });

    write_config_if_changed(path, &existing, serde_json::to_string_pretty(&config)?)
}

fn remove_json_mcp_config(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let raw =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    let mut config = serde_json::from_str::<Value>(&raw)
        .with_context(|| format!("failed to parse {}", path.display()))?;
    if let Some(servers) = config.get_mut("mcpServers").and_then(Value::as_object_mut) {
        servers.remove("repolens");
    }
    write_config_if_changed(path, &raw, serde_json::to_string_pretty(&config)?)
}

/// Copies an existing config to `<name>.bak-YYYYMMDDTHHMMSSZ` before it is
/// changed. Earlier backups are never overwritten.
fn backup_file(path: &Path) -> Result<()> {
    if path.exists() {
        let backup = crate::doctor::timestamped_backup(path, crate::registry::unix_now())?;
        println!("backup: {}", backup.display());
    }
    Ok(())
}

fn codex_project_count(path: &Path) -> Result<usize> {
    if !path.exists() {
        return Ok(0);
    }
    let raw =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    let document = raw
        .parse::<DocumentMut>()
        .with_context(|| format!("failed to parse {}", path.display()))?;
    let Some(servers) = document.get("mcp_servers").and_then(Item::as_table) else {
        return Ok(0);
    };
    Ok(repolens_codex_entries(servers)
        .into_iter()
        .filter(|(name, _)| {
            servers[name.as_str()]
                .get("enabled")
                .and_then(Item::as_bool)
                != Some(false)
        })
        .count())
}

fn json_mcp_enabled(path: &Path) -> Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let raw =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    let config = serde_json::from_str::<Value>(&raw).unwrap_or_else(|_| json!({}));
    Ok(config
        .get("mcpServers")
        .and_then(Value::as_object)
        .is_some_and(|servers| servers.contains_key("repolens")))
}

fn enabled_label(enabled: bool) -> &'static str {
    if enabled { "enabled" } else { "disabled" }
}

fn codex_status_label(project_count: usize) -> String {
    match project_count {
        0 => "disabled".to_owned(),
        1 => "enabled (1 project)".to_owned(),
        count => format!("enabled ({count} projects)"),
    }
}

pub(crate) fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn data_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join("AppData").join("Roaming"))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;
    use toml_edit::{DocumentMut, Item};

    use super::{
        codex_project_count, codex_server_name, json_mcp_enabled, remove_codex_config,
        remove_json_mcp_config, repolens_codex_entries, write_codex_config,
    };

    #[test]
    fn codex_home_overrides_default_and_empty_value_falls_back() {
        let home = Path::new("user-home");
        assert_eq!(
            super::codex_config_path_from(Some(std::ffi::OsStr::new("custom-codex")), home),
            Path::new("custom-codex").join("config.toml")
        );
        for codex_home in [None, Some(std::ffi::OsStr::new(""))] {
            assert_eq!(
                super::codex_config_path_from(codex_home, home),
                home.join(".codex").join("config.toml")
            );
        }
    }

    #[test]
    fn custom_codex_home_registration_status_and_removal_leave_default_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let custom_home = dir.path().join("custom-codex");
        let default_path = home.join(".codex").join("config.toml");
        std::fs::create_dir_all(default_path.parent().unwrap()).unwrap();
        std::fs::write(&default_path, "# default must remain unchanged\n").unwrap();
        let path = super::codex_config_path_from(Some(custom_home.as_os_str()), &home);
        write_codex_config(&path, Path::new("repolens.exe"), dir.path()).unwrap();
        assert_eq!(codex_project_count(&path).unwrap(), 1);
        remove_codex_config(&path).unwrap();
        assert_eq!(codex_project_count(&path).unwrap(), 0);
        assert_eq!(
            std::fs::read_to_string(default_path).unwrap(),
            "# default must remain unchanged\n"
        );
    }

    #[test]
    fn enabling_codex_reactivates_entry_and_preserves_user_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let exe = Path::new("repolens.exe");
        write_codex_config(&path, exe, dir.path()).unwrap();
        let mut document = parse_document(&path);
        let name = codex_server_name(dir.path());
        document["mcp_servers"][&name]["enabled"] = toml_edit::value(false);
        document["mcp_servers"][&name]["startup_timeout_sec"] = toml_edit::value(42);
        document["mcp_servers"][&name]["tools"]["repolens_read"]["approval_mode"] =
            toml_edit::value("never");
        std::fs::write(&path, document.to_string()).unwrap();
        assert_eq!(codex_project_count(&path).unwrap(), 0);

        write_codex_config(&path, exe, dir.path()).unwrap();
        let document = parse_document(&path);
        let server = &document["mcp_servers"][&name];
        assert_eq!(server["enabled"].as_bool(), Some(true));
        assert_eq!(server["startup_timeout_sec"].as_integer(), Some(42));
        assert_eq!(
            server["tools"]["repolens_read"]["approval_mode"].as_str(),
            Some("never")
        );
        assert_eq!(codex_project_count(&path).unwrap(), 1);
    }

    #[test]
    fn removes_json_mcp_server_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        let raw = serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "repolens": {"command": "repolens", "args": ["mcp", "."]},
                "other": {"command": "other"}
            }
        }))
        .unwrap();
        std::fs::write(&path, raw).unwrap();

        assert!(json_mcp_enabled(&path).unwrap());
        remove_json_mcp_config(&path).unwrap();
        assert!(!json_mcp_enabled(&path).unwrap());

        let updated: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(updated["mcpServers"].get("other").is_some());
    }

    #[test]
    fn codex_server_names_are_stable_and_path_specific() {
        let first = Path::new("C:/work/client-a/frontend");
        let second = Path::new("C:/work/client-b/frontend");
        assert_eq!(codex_server_name(first), codex_server_name(first));
        assert_ne!(codex_server_name(first), codex_server_name(second));
        assert!(codex_server_name(first).starts_with("repolens_client_a_frontend_"));
    }

    #[test]
    fn codex_server_name_keeps_leaf_when_parent_is_long() {
        let root = Path::new(
            "C:/this-is-an-extremely-long-parent-directory-name-that-must-be-truncated/project-a",
        );
        let name = codex_server_name(root);
        assert!(name.contains("project_a_"));
        assert!(name.len() <= 62);
    }

    #[test]
    fn codex_config_preserves_multiple_projects() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let first = dir.path().join("project-a");
        let second = dir.path().join("project-b");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let exe = Path::new("C:/bin/repolens.exe");

        write_codex_config(&path, exe, &first).unwrap();
        write_codex_config(&path, exe, &second).unwrap();
        write_codex_config(&path, exe, &first).unwrap();

        assert_eq!(codex_project_count(&path).unwrap(), 2);
        let document = parse_document(&path);
        let servers = document["mcp_servers"].as_table().unwrap();
        assert!(!servers.contains_key("repolens"));
        assert_eq!(repolens_codex_entries(servers).len(), 2);
    }

    #[test]
    fn codex_config_migrates_legacy_entry_without_losing_other_servers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let legacy_root = dir.path().join("legacy-project");
        let new_root = dir.path().join("new-project");
        std::fs::create_dir_all(&legacy_root).unwrap();
        std::fs::create_dir_all(&new_root).unwrap();
        let legacy_root = legacy_root.to_string_lossy().replace('\\', "\\\\");
        std::fs::write(
            &path,
            format!(
                "# keep this comment\n[mcp_servers.other]\ncommand = \"other\"\n\n[mcp_servers.repolens]\ncommand = \"C:\\\\bin\\\\repolens.exe\"\nargs = [\"mcp\", \"{legacy_root}\"]\n"
            ),
        )
        .unwrap();

        write_codex_config(&path, Path::new("C:/bin/repolens.exe"), &new_root).unwrap();

        let updated = std::fs::read_to_string(&path).unwrap();
        assert!(updated.contains("# keep this comment"));
        let document = updated.parse::<DocumentMut>().unwrap();
        let servers = document["mcp_servers"].as_table().unwrap();
        assert!(servers.contains_key("other"));
        assert!(!servers.contains_key("repolens"));
        assert_eq!(repolens_codex_entries(servers).len(), 2);
    }

    #[test]
    fn disabling_codex_removes_all_repolens_projects_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let first = dir.path().join("project-a");
        let second = dir.path().join("project-b");
        let exe = Path::new("C:/bin/repolens.exe");

        write_codex_config(&path, exe, &first).unwrap();
        write_codex_config(&path, exe, &second).unwrap();
        let mut document = parse_document(&path);
        document["mcp_servers"]["other"] = Item::Table(toml_edit::Table::new());
        document["mcp_servers"]["other"]["command"] = toml_edit::value("other");
        std::fs::write(&path, document.to_string()).unwrap();

        remove_codex_config(&path).unwrap();

        assert_eq!(codex_project_count(&path).unwrap(), 0);
        let document = parse_document(&path);
        assert!(document["mcp_servers"]["other"].is_table());
    }

    #[test]
    fn invalid_codex_toml_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let invalid = "[mcp_servers.repolens\ninvalid";
        std::fs::write(&path, invalid).unwrap();

        assert!(write_codex_config(&path, Path::new("repolens.exe"), dir.path()).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), invalid);
    }

    #[test]
    fn json_registration_pins_the_initialized_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        super::write_json_mcp_config(&path, Path::new("repolens.exe"), dir.path()).unwrap();
        let config: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            config["mcpServers"]["repolens"]["args"],
            json!(["mcp", dir.path().to_string_lossy()])
        );
    }

    #[test]
    fn invalid_json_config_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        for invalid in ["{ invalid", "[]", r#"{"mcpServers":false}"#] {
            std::fs::write(&path, invalid).unwrap();
            assert!(
                super::write_json_mcp_config(&path, Path::new("repolens.exe"), dir.path()).is_err()
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), invalid);
        }
        std::fs::write(&path, "{ invalid").unwrap();
        assert!(remove_json_mcp_config(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ invalid");
    }

    #[test]
    fn global_codex_entry_replaces_per_project_entries_and_keeps_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let first = dir.path().join("project-a");
        let second = dir.path().join("project-b");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let exe = Path::new("C:/bin/repolens.exe");
        write_codex_config(&path, exe, &first).unwrap();
        write_codex_config(&path, exe, &second).unwrap();
        let mut document = parse_document(&path);
        let name = codex_server_name(&first);
        document["mcp_servers"][&name]["startup_timeout_sec"] = toml_edit::value(42);
        document["mcp_servers"]["other"] = Item::Table(toml_edit::Table::new());
        document["mcp_servers"]["other"]["command"] = toml_edit::value("other");
        std::fs::write(&path, format!("# keep this comment\n{document}")).unwrap();

        assert_eq!(super::write_codex_global_config(&path, exe).unwrap(), 2);
        // Idempotent: a second run changes nothing.
        let once = std::fs::read_to_string(&path).unwrap();
        assert_eq!(super::write_codex_global_config(&path, exe).unwrap(), 0);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), once);

        assert!(once.contains("# keep this comment"));
        let document = parse_document(&path);
        let servers = document["mcp_servers"].as_table().unwrap();
        assert!(servers.contains_key("other"));
        assert!(repolens_codex_entries(servers).is_empty());
        let global = &servers["repolens"];
        let args = global["args"].as_array().unwrap();
        assert_eq!(args.len(), 1);
        assert_eq!(args.get(0).unwrap().as_str(), Some("mcp"));
        assert_eq!(global["startup_timeout_sec"].as_integer(), Some(42));
        assert!(super::codex_global_enabled(&path).unwrap());
        assert_eq!(codex_project_count(&path).unwrap(), 0);
        assert_eq!(
            super::codex_global_status_label(true, 0),
            "enabled (global)"
        );

        remove_codex_config(&path).unwrap();
        assert!(!super::codex_global_enabled(&path).unwrap());
        assert!(parse_document(&path)["mcp_servers"]["other"].is_table());
    }

    #[test]
    fn global_json_registration_has_no_root() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("claude_desktop_config.json");
        super::write_json_mcp_config(&path, Path::new("repolens.exe"), dir.path()).unwrap();
        super::write_json_mcp_global_config(&path, Path::new("repolens.exe")).unwrap();
        let config: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(config["mcpServers"].as_object().unwrap().len(), 1);
        assert_eq!(config["mcpServers"]["repolens"]["args"], json!(["mcp"]));
    }

    fn backups(dir: &Path, name: &str) -> Vec<std::path::PathBuf> {
        let mut found: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(&format!("{name}.bak"))
            })
            .collect();
        found.sort();
        found
    }

    #[test]
    fn every_change_keeps_its_own_timestamped_backup() {
        let dir = tempfile::tempdir().unwrap();
        let exe = Path::new("C:/bin/repolens.exe");
        let toml_path = dir.path().join("config.toml");
        let json_path = dir.path().join("claude_desktop_config.json");
        let original_toml = "# original\n[mcp_servers.other]\ncommand = \"other\"\n";
        let original_json = r#"{"mcpServers":{"other":{"command":"x"}}}"#;
        std::fs::write(&toml_path, original_toml).unwrap();
        std::fs::write(&json_path, original_json).unwrap();
        let first = dir.path().join("a");
        let second = dir.path().join("b");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();

        // Several changes in the same second must not overwrite each other.
        write_codex_config(&toml_path, exe, &first).unwrap();
        write_codex_config(&toml_path, exe, &second).unwrap();
        super::write_codex_global_config(&toml_path, exe).unwrap();
        super::write_json_mcp_config(&json_path, exe, &first).unwrap();
        super::write_json_mcp_global_config(&json_path, exe).unwrap();
        remove_json_mcp_config(&json_path).unwrap();

        let toml_backups = backups(dir.path(), "config.toml");
        let json_backups = backups(dir.path(), "claude_desktop_config.json");
        assert_eq!(toml_backups.len(), 3, "{toml_backups:?}");
        assert_eq!(json_backups.len(), 3, "{json_backups:?}");
        for backup in toml_backups.iter().chain(&json_backups) {
            let name = backup.file_name().unwrap().to_string_lossy().into_owned();
            assert!(
                name.contains(".bak-") && name.contains('T') && !name.ends_with(".bak"),
                "{name}"
            );
        }
        // The very first backup is still the original file.
        let contents: Vec<_> = toml_backups
            .iter()
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect();
        assert!(contents.contains(&original_toml.to_owned()));
        let contents: Vec<_> = json_backups
            .iter()
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect();
        assert!(contents.contains(&original_json.to_owned()));

        // A run that changes nothing writes no backup.
        super::write_codex_global_config(&toml_path, exe).unwrap();
        remove_json_mcp_config(&json_path).unwrap();
        assert_eq!(backups(dir.path(), "config.toml").len(), 3);
        assert_eq!(backups(dir.path(), "claude_desktop_config.json").len(), 3);
    }

    fn parse_document(path: &Path) -> DocumentMut {
        std::fs::read_to_string(path)
            .unwrap()
            .parse::<DocumentMut>()
            .unwrap()
    }
}
