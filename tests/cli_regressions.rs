use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_repolens"))
}

#[test]
fn concurrent_processes_cannot_commit_the_same_guard_twice() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.txt");
    let text = format!("original\n{}", "padding\n".repeat(250_000));
    fs::write(&path, &text).unwrap();
    fs::write(
        dir.path().join(".repolensrc.toml"),
        "max_file_size = '20mb'\n",
    )
    .unwrap();
    let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
    let children = (0..4)
        .map(|writer| {
            let mut command = binary();
            command
                .arg("edit")
                .arg("sample.txt")
                .arg(dir.path())
                .args(["--op", "replace", "--start", "1", "--content"])
                .arg(format!("writer_{writer}\n"))
                .args(["--hash", &hash])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            (writer, command.spawn().unwrap())
        })
        .collect::<Vec<_>>();
    let mut winner = None;
    for (writer, child) in children {
        let output = child.wait_with_output().unwrap();
        if output.status.success() {
            assert!(
                winner.replace(writer).is_none(),
                "more than one process committed"
            );
        } else {
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("hash mismatch"),
                "{output:?}"
            );
        }
    }
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .starts_with(&format!("writer_{}\n", winner.unwrap()))
    );
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.path().join(".repolens/index.json")).unwrap())
            .unwrap();
    let file = saved["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["path"] == "sample.txt")
        .unwrap();
    assert_eq!(
        file["hash"],
        blake3::hash(&fs::read(path).unwrap()).to_hex().to_string()
    );
}

#[test]
fn codex_home_enable_status_and_mcp_discovery_work_together() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let custom = dir.path().join("custom-codex");
    let root = dir.path().join("repo");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("main.rs"), "fn sample() {}\n").unwrap();
    let command = || {
        let mut cmd = binary();
        cmd.env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("CODEX_HOME", &custom)
            .env_remove("REPOLENS_MCP_ROOTS");
        cmd
    };
    assert!(
        command()
            .args(["enable", "--target", "codex", "--pin"])
            .arg(&root)
            .output()
            .unwrap()
            .status
            .success()
    );
    let config_path = custom.join("config.toml");
    let raw = fs::read_to_string(&config_path).unwrap();
    assert!(!home.join(".codex/config.toml").exists());
    let mut config: toml::Value = toml::from_str(&raw).unwrap();
    let server = config["mcp_servers"]
        .as_table_mut()
        .unwrap()
        .iter_mut()
        .next()
        .unwrap()
        .1;
    server["enabled"] = toml::Value::Boolean(false);
    fs::write(&config_path, toml::to_string(&config).unwrap()).unwrap();
    let status = command()
        .args(["mcp-status", "--target", "codex"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&status.stdout).contains("Codex: disabled"));
    assert!(
        command()
            .args(["enable", "--target", "codex", "--pin"])
            .arg(&root)
            .output()
            .unwrap()
            .status
            .success()
    );
    let status = command()
        .args(["mcp-status", "--target", "codex"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&status.stdout).contains("enabled (1 project)"));

    let mut child = command()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let request = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"repolens_status","arguments":{"workspaceRoot": root}}});
    writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_ne!(response["result"]["isError"], true, "{response}");
    let status: serde_json::Value =
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        status["root"],
        dunce::canonicalize(root).unwrap().to_str().unwrap()
    );
}

fn isolated(home: &std::path::Path) -> Command {
    let mut cmd = binary();
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .env("APPDATA", home.join("AppData"))
        .env("CODEX_HOME", home.join(".codex"))
        .env("REPOLENS_HOME", home.join(".repolens"))
        .env("CLAUDE_CONFIG_DIR", home)
        .env_remove("REPOLENS_MCP_ROOTS")
        .env_remove("REPOLENS_MCP_STRICT")
        .env_remove("REPOLENS_USAGE");
    cmd
}

#[test]
fn global_init_writes_one_entry_and_one_server_serves_every_project() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    for (root, word) in [(&first, "first_marker"), (&second, "second_marker")] {
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join("lib.rs"), format!("fn {word}() {{}}\n")).unwrap();
    }
    fs::create_dir_all(&home).unwrap();

    // An older per-project registration is replaced by the single global entry.
    assert!(
        isolated(&home)
            .args(["init", "--target", "codex", "--pin"])
            .arg(&first)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        isolated(&home)
            .args(["init", "--target", "all"])
            .status()
            .unwrap()
            .success()
    );
    let codex: toml::Value =
        toml::from_str(&fs::read_to_string(home.join(".codex/config.toml")).unwrap()).unwrap();
    let servers = codex["mcp_servers"].as_table().unwrap();
    assert_eq!(servers.len(), 1, "{servers:?}");
    assert_eq!(
        servers["repolens"]["args"],
        toml::Value::Array(vec!["mcp".into()])
    );
    let claude: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(if cfg!(windows) {
            home.join("AppData/Claude/claude_desktop_config.json")
        } else {
            home.join("Library/Application Support/Claude/claude_desktop_config.json")
        })
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        claude["mcpServers"]["repolens"]["args"],
        serde_json::json!(["mcp"])
    );
    let status = isolated(&home)
        .args(["mcp-status", "--target", "codex"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&status.stdout).contains("enabled (global)"));

    // `repolens mcp` started from inside `first` serves it with no argument,
    // and serves `second` through the `root` argument.
    let mut child = isolated(&home)
        .arg("mcp")
        .current_dir(&first)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for (id, args) in [
            (1, serde_json::json!({"query": "first_marker"})),
            (
                2,
                serde_json::json!({"query": "second_marker", "root": second}),
            ),
        ] {
            let request = serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"repolens_search","arguments":args}});
            writeln!(stdin, "{request}").unwrap();
        }
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let responses: Vec<serde_json::Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(responses.len(), 2);
    for response in &responses {
        assert_ne!(response["result"]["isError"], true, "{response}");
        let hits: serde_json::Value =
            serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(hits.as_array().unwrap().len(), 1, "{response}");
    }

    // Both projects were recorded: usage per project and in the registry.
    for root in [&first, &second] {
        assert!(root.join(".repolens/usage.jsonl").exists());
    }
    let registry = fs::read_to_string(home.join(".repolens/registry.json")).unwrap();
    assert!(
        registry.contains("first") && registry.contains("second"),
        "{registry}"
    );

    // `gain --all` sees both projects and every tool used.
    let gain = isolated(&home)
        .args(["gain", "--all", "--since", "1d", "--format", "json"])
        .arg(&first)
        .output()
        .unwrap();
    assert!(gain.status.success(), "{gain:?}");
    let report: serde_json::Value = serde_json::from_slice(&gain.stdout).unwrap();
    assert_eq!(report["events"], 2, "{report}");
    assert_eq!(report["by_tool"]["search"]["events"], 2);
    assert_eq!(report["projects"].as_array().unwrap().len(), 2);
    assert!(
        report["estimate_note"]
            .as_str()
            .unwrap()
            .contains("bytes / 4")
    );
    let text = isolated(&home).args(["gain"]).arg(&first).output().unwrap();
    assert!(String::from_utf8_lossy(&text.stdout).contains("ESTIMATES"));
}

#[test]
fn doctor_reports_then_fixes_with_a_timestamped_backup() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let gone = dir.path().join("gone");
    fs::create_dir_all(&gone).unwrap();
    fs::create_dir_all(&home).unwrap();
    assert!(
        isolated(&home)
            .args(["init", "--target", "codex", "--pin"])
            .arg(&gone)
            .status()
            .unwrap()
            .success()
    );
    let config = home.join(".codex/config.toml");
    let before = fs::read_to_string(&config).unwrap();
    fs::remove_dir_all(&gone).unwrap();

    let report = isolated(&home)
        .args(["doctor", "--format", "json"])
        .output()
        .unwrap();
    assert!(report.status.success(), "{report:?}");
    let report: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(report["findings"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(report["findings"][0]["reason"], "missing_folder");
    assert_eq!(fs::read_to_string(&config).unwrap(), before, "report only");

    let fixed = isolated(&home).args(["doctor", "--fix"]).output().unwrap();
    assert!(fixed.status.success(), "{fixed:?}");
    assert!(String::from_utf8_lossy(&fixed.stdout).contains("backup:"));
    assert!(!fs::read_to_string(&config).unwrap().contains("args"));
    let backups: Vec<_> = fs::read_dir(home.join(".codex"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("config.toml.bak-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(fs::read_to_string(backups[0].path()).unwrap(), before);
}
