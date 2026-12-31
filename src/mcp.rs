use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use toml_edit::{DocumentMut, Item};

use crate::cli::EditOpArg;
use crate::index::ProjectIndex;
use crate::init::codex_config_path;
use crate::metrics::{self, Baseline, CallDetails};
use crate::pathing::{canonical_utf8, detect_project_root, is_too_broad_root};
use crate::{
    deps, doctor, edit, freshness, read, registry, search, snapshot, symbols, usage, watcher,
};

const MAX_CACHED_ROOTS: usize = 4;
const ROOTS_ENV: &str = "REPOLENS_MCP_ROOTS";
/// `1` keeps the pre-global behavior for `repolens mcp` without a root:
/// only registered roots (Codex config, `REPOLENS_MCP_ROOTS`) can be opened.
const STRICT_ENV: &str = "REPOLENS_MCP_STRICT";
/// `1` runs `doctor` (report only) when the server starts.
pub const DOCTOR_ON_START_ENV: &str = "REPOLENS_DOCTOR_ON_START";
/// Seconds without a call after which a project leaves memory (0: never).
const IDLE_ENV: &str = "REPOLENS_IDLE_SECS";
const IDLE_RELEASE_SECS: u64 = 600;
const IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(60);
/// Minimum delay between two registry updates for the same project.
const REGISTRY_TOUCH_INTERVAL_SECS: u64 = 600;

#[derive(Debug, Default, Clone, Copy)]
pub struct ServeOptions {
    pub doctor_on_start: bool,
}

#[derive(Debug, Deserialize)]
struct Request {
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    params: Option<Value>,
}

#[derive(Debug, Serialize)]
struct Response {
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<RpcError>,
}

#[derive(Debug, Serialize)]
struct RpcError {
    code: i32,
    message: String,
}

pub fn serve(root: Option<&Path>, options: ServeOptions) -> Result<()> {
    let mut state = match root {
        Some(root) => ServerState::new(root)?,
        None if env_flag(STRICT_ENV) => ServerState::without_root()?,
        None => ServerState::global(std::env::current_dir().ok().as_deref())?,
    };
    state.usage_enabled = usage::usage_enabled();
    state.registry_path = Some(registry::default_registry_path());
    if options.doctor_on_start || env_flag(DOCTOR_ON_START_ENV) {
        std::thread::spawn(doctor::log_startup_report);
    }
    // JSON serialization emits many small writes, especially when escaping
    // large text blocks. Batch them, but flush every complete RPC response.
    let mut stdout = io::BufWriter::with_capacity(64 * 1024, io::stdout().lock());

    // Reading on another thread lets the server free memory between requests.
    let (sender, lines) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    answer_requests(&mut state, &lines, &mut stdout, idle_release_delay())
}

/// Answers requests until the client closes its side, and drops the projects
/// left unused for `idle`.
fn answer_requests(
    state: &mut ServerState,
    lines: &mpsc::Receiver<io::Result<String>>,
    stdout: &mut impl Write,
    idle: Duration,
) -> Result<()> {
    loop {
        let line = if state.indexes.is_empty() || idle.is_zero() {
            lines
                .recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        } else {
            lines.recv_timeout(idle.min(IDLE_CHECK_INTERVAL))
        };
        let line = match line {
            Ok(line) => line?,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                state.release_idle(idle);
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        };
        if line.trim().is_empty() {
            continue;
        }
        if is_notification(&line) {
            continue;
        }
        let response = handle_line(state, &line);
        serde_json::to_writer(&mut *stdout, &response)?;
        stdout.write_all(b"\n")?;
        stdout.flush()?;
        // A busy session on one project must not keep the others.
        if !idle.is_zero() {
            state.release_idle(idle);
        }
    }
}

fn idle_release_delay() -> Duration {
    let seconds = std::env::var(IDLE_ENV)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(IDLE_RELEASE_SECS);
    Duration::from_secs(seconds)
}

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

struct ServerState {
    /// Global mode: any project directory can be opened on demand (from the
    /// client's cwd or a `root`/`workspaceRoot` argument), not only registered ones.
    global: bool,
    /// Append one usage event per tool call to the project's usage log.
    usage_enabled: bool,
    /// Where project use is recorded (`None` in tests).
    registry_path: Option<PathBuf>,
    registry_touched: HashMap<String, u64>,
    active_root: Option<Utf8PathBuf>,
    fixed_allowed_roots: HashMap<String, Utf8PathBuf>,
    allowed_roots: HashMap<String, Utf8PathBuf>,
    codex_config_path: Option<PathBuf>,
    indexes: HashMap<String, ProjectIndex>,
    cache_order: VecDeque<String>,
    snapshot_stamps: HashMap<String, Vec<Option<(std::time::SystemTime, u64)>>>,
    watchers: HashMap<String, watcher::LiveWatcher>,
    last_used: HashMap<String, Instant>,
}

impl ServerState {
    fn new(root: &Path) -> Result<Self> {
        let fixed_allowed_roots = fixed_workspace_roots(Some(root))?;
        Self::with_allowed_roots_and_codex_config(
            root,
            fixed_allowed_roots.into_values(),
            Some(codex_config_path()),
        )
    }

    fn without_root() -> Result<Self> {
        let fixed_allowed_roots = fixed_workspace_roots(None)?;
        let mut state = Self {
            global: false,
            usage_enabled: false,
            registry_path: None,
            registry_touched: HashMap::new(),
            active_root: None,
            allowed_roots: fixed_allowed_roots.clone(),
            fixed_allowed_roots,
            codex_config_path: Some(codex_config_path()),
            indexes: HashMap::new(),
            cache_order: VecDeque::new(),
            snapshot_stamps: HashMap::new(),
            watchers: HashMap::new(),
            last_used: HashMap::new(),
        };
        state.refresh_allowed_roots();
        Ok(state)
    }

    /// One server for every project: the active project comes from `cwd`
    /// (when it sits inside a project) or from each call's `root` argument,
    /// and is indexed on first use.
    fn global(cwd: Option<&Path>) -> Result<Self> {
        let mut state = Self::without_root()?;
        state.global = true;
        state.active_root = cwd
            .and_then(detect_project_root)
            .and_then(|root| canonical_utf8(&root).ok());
        Ok(state)
    }

    fn root_is_usable(&self, root: &Utf8Path) -> bool {
        self.global || self.allowed_roots.contains_key(&root_key(root))
    }

    fn touch_registry(&mut self, root: &Utf8Path) {
        let Some(path) = &self.registry_path else {
            return;
        };
        let now = registry::unix_now();
        let key = root_key(root);
        if self
            .registry_touched
            .get(&key)
            .is_some_and(|last| now.saturating_sub(*last) < REGISTRY_TOUCH_INTERVAL_SECS)
        {
            return;
        }
        let _ = registry::touch(path, root.as_str(), now);
        self.registry_touched.insert(key, now);
    }

    #[cfg(test)]
    fn with_allowed_roots(
        root: &Path,
        allowed_roots: impl IntoIterator<Item = Utf8PathBuf>,
    ) -> Result<Self> {
        Self::with_allowed_roots_and_codex_config(root, allowed_roots, None)
    }

    fn with_allowed_roots_and_codex_config(
        root: &Path,
        allowed_roots: impl IntoIterator<Item = Utf8PathBuf>,
        codex_config_path: Option<PathBuf>,
    ) -> Result<Self> {
        let root = canonical_utf8(root)?;
        let active_root = root;
        let mut allowed = HashMap::new();
        add_allowed_root(&mut allowed, active_root.clone());
        for allowed_root in allowed_roots {
            add_allowed_root(&mut allowed, allowed_root);
        }

        let mut state = Self {
            global: false,
            usage_enabled: false,
            registry_path: None,
            registry_touched: HashMap::new(),
            active_root: Some(active_root.clone()),
            fixed_allowed_roots: allowed.clone(),
            allowed_roots: allowed,
            codex_config_path,
            indexes: HashMap::new(),
            cache_order: VecDeque::new(),
            snapshot_stamps: HashMap::new(),
            watchers: HashMap::new(),
            last_used: HashMap::new(),
        };
        state.open_root(&active_root)?;
        state.refresh_allowed_roots();
        Ok(state)
    }

    fn cached_roots(&self) -> Vec<Utf8PathBuf> {
        let mut roots = self
            .indexes
            .values()
            .map(|index| index.root.clone())
            .collect::<Vec<_>>();
        roots.sort_by(|left, right| left.as_str().cmp(right.as_str()));
        roots
    }

    fn allowed_roots(&self) -> Vec<Utf8PathBuf> {
        let mut roots = self.allowed_roots.values().cloned().collect::<Vec<_>>();
        roots.sort_by(|left, right| left.as_str().cmp(right.as_str()));
        roots
    }

    fn switch_root(&mut self, root: &Path) -> Result<()> {
        self.refresh_allowed_roots();
        let root = self.allowed_root(root)?;
        let key = root_key(&root);
        if !self.indexes.contains_key(&key) {
            self.open_root(&root)?;
        }
        self.active_root = Some(root);
        self.touch_cache_key(key);
        self.evict_inactive_roots();
        Ok(())
    }

    fn open_root(&mut self, root: &Utf8Path) -> Result<()> {
        let key = root_key(root);
        // Reloading a project must not lose what was seen changing in it.
        let history = self.watchers.remove(&key).map(|watcher| watcher.state);
        let before = self.indexes.get(&key).map(watcher::indexed_signature);
        self.forget(&key);
        // Both start before the load, so that no change is missed.
        let mut stamp = snapshot::stamp(root);
        let mut live_watcher = watcher::LiveWatcher::new(root);
        let (index, built) = snapshot::open(root.as_std_path())?;
        if let (Some(history), Some(before)) = (history, before) {
            live_watcher.state = history;
            live_watcher.state.record_difference(&before, &index);
        }
        if built {
            stamp = snapshot::stamp(root);
        }
        self.indexes.insert(key.clone(), index);
        self.snapshot_stamps.insert(key.clone(), stamp);
        self.watchers.insert(key.clone(), live_watcher);
        self.touch_cache_key(key);
        Ok(())
    }

    fn forget(&mut self, key: &str) {
        self.indexes.remove(key);
        self.snapshot_stamps.remove(key);
        self.watchers.remove(key);
        self.last_used.remove(key);
        self.cache_order.retain(|cached| cached != key);
    }

    fn refresh_allowed_roots(&mut self) {
        let Some(path) = &self.codex_config_path else {
            return;
        };
        let config_roots = codex_config_roots(path).unwrap_or_default();

        let mut allowed_roots = self.fixed_allowed_roots.clone();
        for root in config_roots {
            if let Ok(root) = canonical_utf8(&root) {
                add_allowed_root(&mut allowed_roots, root);
            }
        }
        self.allowed_roots = allowed_roots;
        if self.global {
            return;
        }
        self.indexes
            .retain(|key, _| self.allowed_roots.contains_key(key));
        self.snapshot_stamps
            .retain(|key, _| self.allowed_roots.contains_key(key));
        self.watchers
            .retain(|key, _| self.allowed_roots.contains_key(key));
        self.cache_order
            .retain(|key| self.allowed_roots.contains_key(key));
        self.last_used
            .retain(|key, _| self.allowed_roots.contains_key(key));
        if self
            .active_root
            .as_ref()
            .is_some_and(|root| !self.allowed_roots.contains_key(&root_key(root)))
        {
            self.active_root = None;
        }
    }

    fn index_for_args(&mut self, args: &Value) -> Result<&ProjectIndex> {
        self.refresh_allowed_roots();
        if let Some(root) = workspace_root_arg(args)? {
            self.switch_root(Path::new(root))?;
        }
        let active_root = self.active_root.as_ref().ok_or_else(|| {
            anyhow!(
                "workspace root is required; pass workspaceRoot or call repolens_switch_workspace"
            )
        })?;
        let active_root = active_root.clone();
        self.touch_registry(&active_root);
        let active_root = &active_root;
        let key = root_key(active_root);
        if !self.indexes.contains_key(&key)
            || self.snapshot_stamps.get(&key) != Some(&snapshot::stamp(active_root))
        {
            self.open_root(active_root)?;
            self.evict_inactive_roots();
        }
        self.touch_cache_key(key.clone());
        let rebuilt = match (self.watchers.get_mut(&key), self.indexes.get_mut(&key)) {
            (Some(watcher), Some(index)) => watcher.refresh(index)?,
            _ => false,
        };
        if rebuilt && let Some(index) = self.indexes.remove(&key) {
            self.indexes
                .insert(key.clone(), snapshot::save_compact(index)?);
            self.snapshot_stamps
                .insert(key.clone(), snapshot::stamp(active_root));
        }
        self.indexes
            .get(&key)
            .ok_or_else(|| anyhow!("active workspace is not indexed: {active_root}"))
    }

    /// The index with the file named by `path` up to date, and that file as the
    /// index knows it. The last value tells whether it had to be updated.
    fn index_for_path(&mut self, args: &Value) -> Result<(&ProjectIndex, Utf8PathBuf, bool)> {
        let path = Utf8Path::new(get_str(args, "path")?);
        let key = root_key(&self.index_for_args(args)?.root);
        let index = self
            .indexes
            .get_mut(&key)
            .ok_or_else(|| anyhow!("active workspace is not indexed"))?;
        let (relative, change) = freshness::sync(index, path)?;
        if let (Some(kind), Some(watcher)) = (change, self.watchers.get_mut(&key)) {
            watcher
                .state
                .record(vec![watcher::change(relative.as_str(), kind)]);
        }
        Ok((index, relative, change.is_some()))
    }

    fn live_watcher(&self) -> Option<&watcher::LiveWatcher> {
        self.watchers.get(&root_key(self.active_root.as_ref()?))
    }

    fn allowed_root(&self, root: &Path) -> Result<Utf8PathBuf> {
        reject_unsafe_workspace_root(root)?;
        let root = canonical_utf8(root)?;
        let key = root_key(&root);
        if self.global {
            if let Some(registered) = self.allowed_roots.get(&key) {
                return Ok(registered.clone());
            }
            return global_project_root(&root);
        }
        self.allowed_roots.get(&key).cloned().ok_or_else(|| {
            anyhow!(
                "workspace root is not allowed: {}. Run `repolens init . --target codex` from that project or set {ROOTS_ENV}.",
                root
            )
        })
    }

    /// Drops the projects unused for `idle`. The next call loads them again.
    fn release_idle(&mut self, idle: Duration) {
        let unused = self
            .last_used
            .iter()
            .filter(|(_, used)| used.elapsed() >= idle)
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        for key in unused {
            self.forget(&key);
        }
    }

    fn touch_cache_key(&mut self, key: String) {
        self.cache_order.retain(|cached| cached != &key);
        self.last_used.insert(key.clone(), Instant::now());
        self.cache_order.push_back(key);
    }

    fn evict_inactive_roots(&mut self) {
        while self.indexes.len() > MAX_CACHED_ROOTS {
            let Some(candidate) = self.cache_order.pop_front() else {
                break;
            };
            if self
                .active_root
                .as_ref()
                .is_some_and(|active_root| candidate == root_key(active_root))
            {
                self.cache_order.push_back(candidate);
                break;
            }
            self.forget(&candidate);
        }
    }
}

fn root_key(root: &Utf8Path) -> String {
    crate::pathing::root_key(root.as_str())
}

/// Project opened for `root` in global mode: the enclosing repository when
/// `root` is a sub-folder, else `root` itself. Never a filesystem root or the
/// home directory.
fn global_project_root(root: &Utf8Path) -> Result<Utf8PathBuf> {
    if !root.is_dir() {
        bail!("workspace root is not a directory: {root}");
    }
    let project = detect_project_root(root.as_std_path())
        .and_then(|project| canonical_utf8(&project).ok())
        .unwrap_or_else(|| root.to_owned());
    if is_too_broad_root(project.as_std_path()) {
        bail!(
            "refusing to index {project}: pass a project folder, not a drive root or the home directory"
        );
    }
    Ok(project)
}

fn fixed_workspace_roots(initial_root: Option<&Path>) -> Result<HashMap<String, Utf8PathBuf>> {
    let mut roots = HashMap::new();
    if let Some(initial_root) = initial_root {
        add_allowed_root(&mut roots, canonical_utf8(initial_root)?);
    }
    for root in env_allowed_roots() {
        if let Ok(root) = canonical_utf8(&root) {
            add_allowed_root(&mut roots, root);
        }
    }
    Ok(roots)
}

fn add_allowed_root(roots: &mut HashMap<String, Utf8PathBuf>, root: Utf8PathBuf) {
    roots.insert(root_key(&root), root);
}

fn env_allowed_roots() -> Vec<PathBuf> {
    std::env::var_os(ROOTS_ENV)
        .map(|raw| {
            raw.to_string_lossy()
                .split(';')
                .map(str::trim)
                .filter(|root| !root.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}

fn codex_config_roots(path: &Path) -> Option<Vec<PathBuf>> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let document = raw.parse::<DocumentMut>().ok()?;
    let Some(servers) = document.get("mcp_servers").and_then(Item::as_table) else {
        return Some(Vec::new());
    };

    Some(
        servers
            .iter()
            .filter_map(|(_, item)| codex_entry_root(item))
            .collect(),
    )
}

fn codex_entry_root(item: &Item) -> Option<PathBuf> {
    let table = item.as_table()?;
    if table.get("enabled").and_then(Item::as_bool) == Some(false) {
        return None;
    }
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

fn reject_unsafe_workspace_root(root: &Path) -> Result<()> {
    if root.as_os_str().is_empty() {
        bail!("workspace root is empty");
    }
    if root
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        bail!(
            "unsafe workspace root contains parent traversal: {}",
            root.display()
        );
    }
    Ok(())
}

fn workspace_root_arg(args: &Value) -> Result<Option<&str>> {
    let workspace = get_optional_str(args, "workspaceRoot")?;
    let alias = get_optional_str(args, "root")?;
    Ok(workspace.or(alias))
}

fn get_optional_str<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>> {
    args.get(key)
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| anyhow!("'{key}' must be a string"))
        })
        .transpose()
}

fn handle_line(state: &mut ServerState, line: &str) -> Response {
    let request: Result<Request, _> = serde_json::from_str(line);
    match request {
        Ok(request) => {
            let id = request.id.clone();
            match handle_request(state, request) {
                Ok(result) => Response {
                    jsonrpc: "2.0",
                    id,
                    result: Some(result),
                    error: None,
                },
                Err(error) => Response {
                    jsonrpc: "2.0",
                    id,
                    result: None,
                    error: Some(RpcError {
                        code: -32000,
                        message: error.to_string(),
                    }),
                },
            }
        }
        Err(error) => Response {
            jsonrpc: "2.0",
            id: None,
            result: None,
            error: Some(RpcError {
                code: -32700,
                message: error.to_string(),
            }),
        },
    }
}

fn handle_request(state: &mut ServerState, request: Request) -> Result<Value> {
    let _jsonrpc = request.jsonrpc.as_deref().unwrap_or("2.0");
    match request.method.as_str() {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "serverInfo": {"name": "repolens", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"tools": {}}
        })),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => call_tool(state, request.params.unwrap_or(Value::Null)),
        method => Err(anyhow!("unknown method: {method}")),
    }
}

fn tools() -> Vec<Value> {
    vec![
        tool(
            "repolens_status",
            "Return index status and when it was last updated. With path, tell whether and when that file was indexed, or why it is not.",
            schema(json!({"path": {"type": "string"}})),
        ),
        tool(
            "repolens_switch_workspace",
            "Switch the active workspace root for subsequent RepoLens calls in this MCP process.",
            schema(json!({})).any_required([vec!["workspaceRoot"], vec!["root"]]),
        ),
        tool(
            "repolens_snapshot",
            "Return snapshot path and metadata.",
            schema(json!({})),
        ),
        tool(
            "repolens_tree",
            "List indexed files.",
            schema(json!({"limit": {"type": "integer", "minimum": 0}})),
        ),
        tool(
            "repolens_search",
            "Case-insensitive text search of indexed content. Code ranks before docs and data; long lines are clipped around the match. Files matched by name come first, marked matched=file_name; when nothing matches exactly, the closest lines are marked matched=approximate. Use glob (e.g. '*.py', 'src/**/*.rs') to restrict paths.",
            schema(json!({"query": {"type": "string"}, "limit": {"type": "integer", "minimum": 0}, "glob": {"type": "string"}})).required(["query"]),
        ),
        tool(
            "repolens_word",
            "Find files containing an identifier word.",
            schema(json!({"word": {"type": "string"}, "limit": {"type": "integer", "minimum": 0}})).required(["word"]),
        ),
        tool(
            "repolens_read",
            "Read a file with optional line range.",
            schema(json!({"path": {"type": "string"}, "lines": {"type": "string"}, "max_bytes": {"type": "integer", "minimum": 0}, "hash": {"type": "string"}})).required(["path"]),
        ),
        tool(
            "repolens_bundle",
            "Run multiple read-only RepoLens tools in one call. Each entry returns a result or its own error; a failed operation does not affect the others.",
            schema(json!({"ops": {"type": "array", "maxItems": 10, "items": {"type": "object", "required": ["tool"], "properties": {"tool": {"type": "string"}, "arguments": {"type": "object"}}}}})).required(["ops"]),
        ),
        tool(
            "repolens_outline",
            "Return symbols in one indexed file, including the sections, scripts and components of Vue, Svelte, Astro and HTML files. Variables nested in functions are omitted unless all is true.",
            schema(json!({"path": {"type": "string"}, "all": {"type": "boolean"}})).required(["path"]),
        ),
        tool(
            "repolens_symbol",
            "Find indexed symbols by name.",
            schema(json!({"name": {"type": "string"}, "limit": {"type": "integer", "minimum": 0}})).required(["name"]),
        ),
        tool(
            "repolens_deps",
            "Return imports for one indexed file.",
            schema(json!({"path": {"type": "string"}})).required(["path"]),
        ),
        tool(
            "repolens_rdeps",
            "Return files that import one indexed file.",
            schema(json!({"path": {"type": "string"}})).required(["path"]),
        ),
        tool(
            "repolens_edit",
            "Apply a guarded line edit. Requires current file hash.",
            schema(json!({"path": {"type": "string"}, "op": {"type": "string", "enum": ["replace", "insert", "delete"]}, "start": {"type": "integer", "minimum": 1}, "end": {"type": "integer", "minimum": 1}, "content": {"type": "string"}, "hash": {"type": "string"}})).required(["path", "op", "start", "hash"]),
        ),
        tool(
            "repolens_changes",
            "Return the files recently created, modified or removed, latest first.",
            schema(json!({})),
        ),
    ]
}

trait SchemaRequired {
    fn required(self, required: impl IntoIterator<Item = &'static str>) -> Value;
    fn any_required(self, required_groups: impl IntoIterator<Item = Vec<&'static str>>) -> Value;
}

impl SchemaRequired for Value {
    fn required(mut self, required: impl IntoIterator<Item = &'static str>) -> Value {
        self["required"] = json!(required.into_iter().collect::<Vec<_>>());
        self
    }

    fn any_required(
        mut self,
        required_groups: impl IntoIterator<Item = Vec<&'static str>>,
    ) -> Value {
        self["anyOf"] = json!(
            required_groups
                .into_iter()
                .map(|group| json!({"required": group}))
                .collect::<Vec<_>>()
        );
        self
    }
}

fn schema(properties: Value) -> Value {
    let mut properties = properties.as_object().cloned().unwrap_or_default();
    properties.insert(
        "workspaceRoot".to_owned(),
        json!({
            "type": "string",
            "description": "Optional repository root to use for this call. Also switches the MCP process active root."
        }),
    );
    properties.insert(
        "root".to_owned(),
        json!({
            "type": "string",
            "description": "Alias for workspaceRoot."
        }),
    );
    json!({"type": "object", "properties": properties})
}

fn tool(name: &str, description: &str, input_schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema
    })
}

fn call_tool(state: &mut ServerState, params: Value) -> Result<Value> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing tool name"))?;
    let args = params.get("arguments").cloned().unwrap_or(Value::Null);

    // Avoid constructing a Value object (and several allocations) for every
    // search hit just to serialize that object immediately afterwards.
    let content = if name == "repolens_search" {
        with_root_rollback(state, |state| {
            Ok(serde_json::to_string(&search_tool(state, &args)?)?)
        })
    } else {
        call_tool_raw(state, name, args.clone())
            .and_then(|content| Ok(serde_json::to_string_pretty(&content)?))
    };
    if let Ok(text) = &content {
        record_call(state, name, &args, text.len());
    }
    match content {
        Ok(text) => Ok(json!({
            "content": [{
                "type": "text",
                "text": text
            }]
        })),
        Err(error) => Ok(json!({
            "content": [{
                "type": "text",
                "text": error.to_string()
            }],
            "isError": true
        })),
    }
}

/// Logs one tool call with its "without RepoLens" baseline (see `metrics`).
/// Bundles are logged per operation, never as a whole.
fn record_call(state: &ServerState, name: &str, args: &Value, bytes_out: usize) {
    if !state.usage_enabled || name == "repolens_bundle" {
        return;
    }
    let Some(root) = &state.active_root else {
        return;
    };
    let Some(index) = state.indexes.get(&root_key(root)) else {
        return;
    };
    let str_arg = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
    };
    let path = str_arg("path").map(Utf8PathBuf::from);
    let mut details = CallDetails {
        file: path.as_deref(),
        ..CallDetails::default()
    };
    fn grep(query: Option<&str>, whole_word: bool) -> Baseline<'_> {
        match query {
            Some(query) => Baseline::Grep {
                query,
                glob: None,
                whole_word,
            },
            None => Baseline::None,
        }
    }
    let full_file = path.as_deref().map_or(Baseline::None, Baseline::FullFile);
    let baseline = match name {
        "repolens_read" => {
            details.level = Some("normal");
            details.savings_source = Some(read::savings_source(
                read::ReadLevel::Normal,
                str_arg("lines"),
                get_usize(args, "max_bytes").ok().flatten(),
            ));
            full_file
        }
        "repolens_outline" | "repolens_deps" => full_file,
        "repolens_search" => match str_arg("query") {
            Some(query) => Baseline::Grep {
                query,
                glob: str_arg("glob"),
                whole_word: false,
            },
            None => Baseline::None,
        },
        "repolens_symbol" => grep(str_arg("name"), true),
        "repolens_word" => grep(str_arg("word"), true),
        "repolens_rdeps" => grep(path.as_deref().map(metrics::module_name), true),
        "repolens_tree" => Baseline::FileList,
        _ => Baseline::None,
    };
    metrics::record(index, "mcp", name, baseline, bytes_out, details);
}

fn is_notification(line: &str) -> bool {
    serde_json::from_str::<Value>(line)
        .ok()
        .is_some_and(|message| message.get("method").is_some() && message.get("id").is_none())
}

fn call_tool_raw(state: &mut ServerState, name: &str, args: Value) -> Result<Value> {
    with_root_rollback(state, |state| call_tool_raw_inner(state, name, args))
}

fn with_root_rollback<T>(
    state: &mut ServerState,
    call: impl FnOnce(&mut ServerState) -> Result<T>,
) -> Result<T> {
    let previous_active = state.active_root.clone();
    let result = call(state);
    if result.is_err() {
        state.active_root = previous_active.filter(|root| state.root_is_usable(root));
    }
    result
}

fn search_tool(state: &mut ServerState, args: &Value) -> Result<Vec<search::SearchHit>> {
    let index = state.index_for_args(args)?;
    let query = get_str(args, "query")?;
    let limit = get_usize(args, "limit")?.unwrap_or(20);
    let options = search::SearchOptions {
        glob: args
            .get("glob")
            .and_then(Value::as_str)
            .filter(|glob| !glob.is_empty())
            .map(str::to_string),
        raw: false,
    };
    search::search_hits_parallel_with(index, query, limit, &options)
}

fn call_tool_raw_inner(state: &mut ServerState, name: &str, args: Value) -> Result<Value> {
    let value = match name {
        "repolens_switch_workspace" => {
            let root =
                workspace_root_arg(&args)?.ok_or_else(|| anyhow!("missing 'workspaceRoot'"))?;
            state.switch_root(Path::new(root))?;
            json!({
                "root": state.active_root,
                "active_root": state.active_root,
                "cached_roots": state.cached_roots(),
                "allowed_roots": state.allowed_roots()
            })
        }
        "repolens_status" if args.get("path").is_some_and(|path| !path.is_null()) => {
            let (index, path, updated) = state.index_for_path(&args)?;
            json!(freshness::describe(index, path, updated)?)
        }
        "repolens_status" => {
            state.refresh_allowed_roots();
            let (
                root,
                files,
                words,
                trigrams,
                symbols,
                symbol_names,
                deps_files,
                deps_forward,
                deps_reverse,
                indexed_at,
            ) = {
                let index = state.index_for_args(&args)?;
                (
                    index.root.clone(),
                    index.files.len(),
                    index.words.len(),
                    index.trigrams.len(),
                    index.symbols.len(),
                    index.symbols_by_name.len(),
                    index.deps.len(),
                    index.deps_forward.len(),
                    index.deps_reverse.len(),
                    index.indexed_at_ms().map(usage::format_unix_ms),
                )
            };
            json!({
                "root": root,
                "mode": if state.global { "global" } else { "pinned" },
                "active_root": state.active_root,
                "cached_roots": state.cached_roots(),
                "allowed_roots": state.allowed_roots(),
                "files": files,
                "words": words,
                "trigrams": trigrams,
                "symbols": symbols,
                "symbol_names": symbol_names,
                "deps_files": deps_files,
                "deps_forward": deps_forward,
                "deps_reverse": deps_reverse,
                "indexed_at": indexed_at,
                "watching": state.live_watcher().map(watcher::LiveWatcher::mode)
            })
        }
        "repolens_snapshot" => {
            let index = state.index_for_args(&args)?;
            json!(snapshot::info(index))
        }
        "repolens_tree" => {
            let index = state.index_for_args(&args)?;
            let limit = get_usize(&args, "limit")?.unwrap_or(200);
            json!(index.files.iter().take(limit).map(|file| {
                json!({"path": file.path, "lines": file.lines, "bytes": file.bytes, "hash": file.hash, "indexed_at": usage::format_unix_ms(file.indexed_at_ms)})
            }).collect::<Vec<_>>())
        }
        "repolens_search" => {
            json!(search_tool(state, &args)?)
        }
        "repolens_word" => {
            let index = state.index_for_args(&args)?;
            let word = get_str(&args, "word")?;
            let limit = get_usize(&args, "limit")?.unwrap_or(20);
            json!(search::word_paths(index, word, limit))
        }
        "repolens_read" => {
            let index = state.index_for_args(&args)?;
            let path = Utf8PathBuf::from(get_str(&args, "path")?);
            let lines = get_optional_str(&args, "lines")?;
            let max_bytes = get_usize(&args, "max_bytes")?;
            let hash = get_optional_str(&args, "hash")?;
            json!(
                read::read_text(index.root.as_std_path(), &path, lines, max_bytes, hash)
                    .map_err(|error| suggest_paths(index, &path, error))?
            )
        }
        "repolens_outline" => {
            let (index, path, _) = state.index_for_path(&args)?;
            let path = freshness::check_indexed(index, &path)?;
            let all = args.get("all").and_then(Value::as_bool).unwrap_or(false);
            json!(symbols::visible_outline(index, &path, all))
        }
        "repolens_symbol" => {
            let index = state.index_for_args(&args)?;
            let name = get_str(&args, "name")?;
            let limit = get_usize(&args, "limit")?.unwrap_or(20);
            json!(symbols::find(index, name, limit))
        }
        "repolens_deps" => {
            let (index, path, _) = state.index_for_path(&args)?;
            let path = freshness::check_indexed(index, &path)?;
            json!(deps::deps_for_file(index, &path))
        }
        "repolens_rdeps" => {
            let (index, path, _) = state.index_for_path(&args)?;
            let path = freshness::check_indexed(index, &path)?;
            json!(deps::reverse_deps_for_file(index, &path))
        }
        "repolens_edit" => {
            let index = state.index_for_args(&args)?;
            let path = Utf8PathBuf::from(get_str(&args, "path")?);
            let op = parse_edit_op(get_str(&args, "op")?)?;
            let start = get_required_usize(&args, "start")?;
            let end = get_usize(&args, "end")?;
            let content = get_optional_str(&args, "content")?;
            let hash = get_str(&args, "hash")?;
            json!(edit::apply(
                index.root.as_std_path(),
                &path,
                op,
                start,
                end,
                content,
                hash
            )?)
        }
        "repolens_changes" => {
            let root = state.index_for_args(&args)?.root.clone();
            let live = state
                .live_watcher()
                .map(|watcher| watcher.state.clone())
                .unwrap_or_default();
            json!(watcher::latest_state(&root, live)?)
        }
        "repolens_bundle" => {
            let workspace_root = workspace_root_arg(&args)?.map(str::to_owned);
            let ops = args
                .get("ops")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow!("missing 'ops'"))?;
            if ops.len() > 10 {
                return Err(anyhow!("bundle accepts at most 10 operations"));
            }
            // Refuse the whole bundle before running anything if it could write.
            for op in ops {
                match op.get("tool").and_then(Value::as_str) {
                    Some("repolens_bundle") => {
                        return Err(anyhow!("nested bundle is not allowed"));
                    }
                    Some("repolens_edit" | "repolens_switch_workspace") => {
                        return Err(anyhow!("bundle only accepts read-only tools"));
                    }
                    _ => {}
                }
            }
            // Past that point an operation fails alone: the others still answer.
            let mut run = |op: &Value| -> Result<Value> {
                let tool = get_str(op, "tool")?;
                if !matches!(
                    tool,
                    "repolens_status"
                        | "repolens_snapshot"
                        | "repolens_tree"
                        | "repolens_search"
                        | "repolens_word"
                        | "repolens_read"
                        | "repolens_outline"
                        | "repolens_symbol"
                        | "repolens_deps"
                        | "repolens_rdeps"
                        | "repolens_changes"
                ) {
                    return Err(anyhow!("unknown read-only tool: {tool}"));
                }
                let mut arguments = op.get("arguments").cloned().unwrap_or(Value::Null);
                if let Some(root) = &workspace_root
                    && workspace_root_arg(&arguments)?.is_none()
                {
                    ensure_object(&mut arguments)?;
                    arguments["workspaceRoot"] = json!(root);
                }
                let result = call_tool_raw(state, tool, arguments.clone())?;
                if state.usage_enabled {
                    let bytes_out = serde_json::to_string_pretty(&result)
                        .map(|text| text.len())
                        .unwrap_or_default();
                    record_call(state, tool, &arguments, bytes_out);
                }
                Ok(result)
            };
            let results = ops
                .iter()
                .map(|op| {
                    let tool = op.get("tool").cloned().unwrap_or(Value::Null);
                    match run(op) {
                        Ok(result) => json!({"tool": tool, "result": result}),
                        Err(error) => json!({"tool": tool, "error": error.to_string()}),
                    }
                })
                .collect::<Vec<_>>();
            json!(results)
        }
        other => return Err(anyhow!("unknown tool: {other}")),
    };
    Ok(value)
}

/// Agents often guess a folder: name the indexed files with the same file name.
fn suggest_paths(
    index: &crate::index::ProjectIndex,
    path: &Utf8PathBuf,
    error: anyhow::Error,
) -> anyhow::Error {
    let missing = error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
    if !missing {
        return error;
    }
    let matches = freshness::same_name(index, path);
    if matches.is_empty() {
        anyhow!("{error}: file not found")
    } else {
        anyhow!(
            "{error}: file not found; did you mean: {}",
            matches.join(", ")
        )
    }
}

fn ensure_object(value: &mut Value) -> Result<()> {
    if value.is_null() {
        *value = json!({});
    }
    if value.is_object() {
        Ok(())
    } else {
        Err(anyhow!("tool arguments must be an object"))
    }
}

fn get_str<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing '{key}'"))
}

fn get_usize(value: &Value, key: &str) -> Result<Option<usize>> {
    value
        .get(key)
        .map(|value| {
            value
                .as_u64()
                .and_then(|value| usize::try_from(value).ok())
                .ok_or_else(|| anyhow!("'{key}' must be a non-negative integer"))
        })
        .transpose()
}

fn get_required_usize(value: &Value, key: &str) -> Result<usize> {
    get_usize(value, key)?.ok_or_else(|| anyhow!("missing '{key}'"))
}

fn parse_edit_op(raw: &str) -> Result<EditOpArg> {
    match raw {
        "replace" => Ok(EditOpArg::Replace),
        "insert" => Ok(EditOpArg::Insert),
        "delete" => Ok(EditOpArg::Delete),
        _ => Err(anyhow!("invalid edit op")),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn search_content_is_compact_json_with_unchanged_text() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "  torch \"é\" \\ path  \n").unwrap();
        let mut state = super::ServerState::new(dir.path()).unwrap();
        let response = super::call_tool(
            &mut state,
            serde_json::json!({
                "name": "repolens_search", "arguments": {"query": "torch", "limit": 10000}
            }),
        )
        .unwrap();
        let text = response["content"][0]["text"].as_str().unwrap();
        assert!(!text.contains('\n'));
        let hits: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(hits[0]["path"], "a.rs");
        assert_eq!(hits[0]["line"], 1);
        assert_eq!(hits[0]["text"], "torch \"é\" \\ path");
        let raw = super::call_tool_raw(
            &mut state,
            "repolens_search",
            serde_json::json!({"query":"torch", "limit":10000}),
        )
        .unwrap();
        assert_eq!(hits, raw);
    }

    #[test]
    fn direct_search_failure_restores_active_workspace() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let second_root = camino::Utf8PathBuf::from_path_buf(second.path().to_owned()).unwrap();
        let mut state =
            super::ServerState::with_allowed_roots(first.path(), [second_root.clone()]).unwrap();
        let original = state.active_root.clone();
        let response = super::call_tool(
            &mut state,
            serde_json::json!({
                "name":"repolens_search", "arguments":{"workspaceRoot":second_root, "query":42}
            }),
        )
        .unwrap();
        assert_eq!(response["isError"], true);
        assert_eq!(state.active_root, original);
    }
    #[test]
    fn live_mcp_reloads_hidden_filter_without_restarting() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join(".repolensrc.toml");
        fs::write(&config, "include_hidden=true\n").unwrap();
        fs::write(temp.path().join(".hidden.rs"), "fn hidden_marker() {}\n").unwrap();
        let index = crate::index::ProjectIndex::build(temp.path()).unwrap();
        crate::snapshot::save(&index).unwrap();
        let mut state = ServerState::with_allowed_roots(temp.path(), []).unwrap();
        assert!(
            !super::call_tool_raw(
                &mut state,
                "repolens_search",
                json!({"query":"hidden_marker"})
            )
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
        );
        fs::write(&config, "include_hidden=false\n").unwrap();
        let tree = super::call_tool_raw(&mut state, "repolens_tree", json!({})).unwrap();
        assert!(
            !tree
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["path"] == ".hidden.rs")
        );
        assert!(
            super::call_tool_raw(
                &mut state,
                "repolens_search",
                json!({"query":"hidden_marker"})
            )
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
        );
    }
    use std::fs;
    use std::time::{Duration, Instant};

    use serde_json::json;

    use super::{MAX_CACHED_ROOTS, ServerState, handle_line, is_notification, tools};

    /// Adds a word that no file contains: it is lost as soon as the project is
    /// loaded or built again.
    fn mark(state: &mut ServerState) {
        let index = state.indexes.values_mut().next().unwrap();
        // No file has this id, so updating one file keeps the word.
        index
            .words
            .insert("only_in_memory".into(), vec![crate::index::FileId::MAX]);
    }

    fn is_marked(state: &mut ServerState) -> bool {
        let index = state.index_for_args(&json!({})).unwrap();
        index.words.contains_key("only_in_memory")
    }

    #[test]
    fn a_project_is_loaded_once() {
        let first = tempfile::tempdir().unwrap();
        fs::write(first.path().join("a.py"), "token\n").unwrap();
        let mut state = ServerState::with_allowed_roots(first.path(), []).unwrap();
        mark(&mut state);
        assert!(is_marked(&mut state));

        let temp = tempfile::tempdir().unwrap();
        let root = project(temp.path(), "other");
        let mut state = ServerState::global(None).unwrap();
        state.switch_root(&root).unwrap();
        mark(&mut state);
        assert!(is_marked(&mut state));
    }

    #[test]
    fn a_large_change_is_saved_without_reloading_in_a_loop() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.py"), "token\n").unwrap();
        let mut first = ServerState::with_allowed_roots(temp.path(), []).unwrap();
        let mut second = ServerState::with_allowed_roots(temp.path(), []).unwrap();
        await_search(&mut first, "token", 1);
        await_search(&mut second, "token", 1);
        for number in 0..40 {
            fs::write(temp.path().join(format!("n{number}.py")), "bulk_token\n").unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        for state in [&mut first, &mut second] {
            while state.index_for_args(&json!({})).unwrap().files.len() != 41 {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        let (saved, built) = crate::snapshot::open(temp.path()).unwrap();
        assert!(!built);
        assert_eq!(saved.files.len(), 41);

        // Late file events may still trigger a reload or two, but not forever.
        let mut quiet_checks = 0;
        while quiet_checks < 5 {
            assert!(Instant::now() < deadline, "the servers keep reloading");
            mark(&mut first);
            mark(&mut second);
            std::thread::sleep(Duration::from_millis(200));
            let quiet = is_marked(&mut first) & is_marked(&mut second);
            quiet_checks = if quiet { quiet_checks + 1 } else { 0 };
        }
    }

    #[test]
    fn files_left_out_of_the_index_do_not_trigger_a_rebuild() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.py"), "token\n").unwrap();
        for number in 0..40 {
            fs::write(
                temp.path().join(format!("d{number}.json")),
                "x".repeat(5000),
            )
            .unwrap();
        }
        let mut state = ServerState::with_allowed_roots(temp.path(), []).unwrap();
        mark(&mut state);
        assert!(is_marked(&mut state));
    }

    #[test]
    fn idle_projects_leave_memory_and_come_back() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.py"), "before_idle\n").unwrap();
        let mut state = ServerState::with_allowed_roots(temp.path(), []).unwrap();
        await_search(&mut state, "before_idle", 1);

        state.release_idle(Duration::from_secs(600));
        assert_eq!(state.indexes.len(), 1);
        state.release_idle(Duration::ZERO);
        assert!(state.indexes.is_empty());
        assert!(state.watchers.is_empty());

        fs::write(temp.path().join("a.py"), "changed_while_idle\n").unwrap();
        await_search(&mut state, "changed_while_idle", 1);
        await_search(&mut state, "before_idle", 0);
    }

    #[test]
    fn a_waiting_server_frees_idle_projects() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.py"), "token\n").unwrap();
        let mut state = ServerState::with_allowed_roots(temp.path(), []).unwrap();
        let (sender, lines) = std::sync::mpsc::sync_channel(1);
        let client = std::thread::spawn(move || {
            let call = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"repolens_status","arguments":{}}}"#;
            sender.send(Ok(call.to_string())).unwrap();
            std::thread::sleep(Duration::from_millis(1500));
        });
        let mut output = Vec::new();
        super::answer_requests(&mut state, &lines, &mut output, Duration::from_millis(100))
            .unwrap();
        client.join().unwrap();
        assert!(String::from_utf8(output).unwrap().contains("files"));
        assert!(state.indexes.is_empty());
    }

    #[test]
    fn new_files_are_served_at_once_and_changes_are_listed() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(
            temp.path().join("App.vue"),
            "<template><Side/></template>\n",
        )
        .unwrap();
        let mut state = ServerState::with_allowed_roots(temp.path(), []).unwrap();
        let mut call =
            |tool: &str, args: super::Value| super::call_tool_raw(&mut state, tool, args);
        let status = call("repolens_status", json!({})).unwrap();
        assert!(status["indexed_at"].is_string() && status["watching"].is_string());

        fs::write(
            temp.path().join("Side.vue"),
            "<script setup lang=\"ts\">\nconst open = 1\n</script>\n",
        )
        .unwrap();
        let outline = call("repolens_outline", json!({"path": "Side.vue"})).unwrap();
        assert_eq!(outline.as_array().unwrap().len(), 3);
        let importers = call("repolens_rdeps", json!({"path": "Side.vue"})).unwrap();
        assert!(importers.to_string().contains("App.vue"));
        let changes = call("repolens_changes", json!({})).unwrap();
        assert_eq!(changes["changes"][0]["path"], "Side.vue");
        assert_eq!(changes["changes"][0]["kind"], "create");

        let file = call("repolens_status", json!({"path": "Side.vue"})).unwrap();
        assert_eq!(file["indexed"], true);
        let missing = call("repolens_outline", json!({"path": "ui/Side.vue"})).unwrap_err();
        assert!(missing.to_string().contains("did you mean: Side.vue"));
    }

    fn await_search(state: &mut ServerState, query: &str, expected: usize) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let mut hits = super::search_tool(state, &json!({"query": query})).unwrap();
            hits.retain(|hit| hit.matched.is_none());
            if hits.len() == expected {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{query}: expected {expected}, got {}",
                hits.len()
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    #[test]
    fn live_mcp_tracks_modify_create_rename_remove_and_ignore_rules() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::write(root.join("a.py"), "old_unique_token\n").unwrap();
        let mut state = ServerState::with_allowed_roots(root, []).unwrap();
        await_search(&mut state, "old_unique_token", 1);
        fs::write(root.join("a.py"), "new_unique_token\n").unwrap();
        await_search(&mut state, "new_unique_token", 1);
        await_search(&mut state, "old_unique_token", 0);
        fs::create_dir(root.join("nested")).unwrap();
        fs::write(root.join("nested/b.py"), "created_unique_token\n").unwrap();
        await_search(&mut state, "created_unique_token", 1);
        fs::rename(root.join("nested"), root.join("renamed")).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let hits =
                super::search_tool(&mut state, &json!({"query":"created_unique_token"})).unwrap();
            if hits.len() == 1 && hits[0].path.replace('\\', "/") == "renamed/b.py" {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        fs::write(root.join(".ignore"), "renamed/\n").unwrap();
        await_search(&mut state, "created_unique_token", 0);
        fs::write(root.join(".ignore"), "").unwrap();
        await_search(&mut state, "created_unique_token", 1);
        fs::remove_file(root.join("a.py")).unwrap();
        await_search(&mut state, "new_unique_token", 0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while state
            .index_for_args(&json!({}))
            .unwrap()
            .files
            .iter()
            .any(|f| f.path == "a.py")
        {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    #[test]
    fn live_mcp_reconciles_offline_edits_and_watches_switched_roots() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        fs::write(first.path().join("a.py"), "before_offline\n").unwrap();
        crate::snapshot::save(&crate::index::ProjectIndex::build(first.path()).unwrap()).unwrap();
        fs::write(first.path().join("a.py"), "after_offline_longer\n").unwrap();
        fs::write(second.path().join("b.py"), "second_before\n").unwrap();
        let mut state = ServerState::with_allowed_roots(
            first.path(),
            [crate::pathing::canonical_utf8(second.path()).unwrap()],
        )
        .unwrap();
        await_search(&mut state, "after_offline_longer", 1);
        state.switch_root(second.path()).unwrap();
        await_search(&mut state, "second_before", 1);
        fs::write(second.path().join("b.py"), "second_after\n").unwrap();
        await_search(&mut state, "second_after", 1);
        fs::write(first.path().join("new.py"), "inactive_root_token\n").unwrap();
        state.switch_root(first.path()).unwrap();
        await_search(&mut state, "inactive_root_token", 1);
    }

    #[test]
    fn rejects_invalid_optional_strings_without_switching_or_editing() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        let mut state = ServerState::with_allowed_roots(temp.path(), []).unwrap();
        let active = state.active_root.clone();
        for key in ["workspaceRoot", "root", "lines", "hash"] {
            for invalid in [json!(42), json!(null), json!([]), json!(true)] {
                let mut args = json!({"path":"main.rs"});
                args[key] = invalid;
                assert!(
                    super::call_tool_raw(&mut state, "repolens_read", args).is_err(),
                    "{key}"
                );
                assert_eq!(state.active_root, active);
            }
        }
        let result = super::call_tool_raw(
            &mut state,
            "repolens_bundle",
            json!({"workspaceRoot":42,"ops":[{"tool":"repolens_read","arguments":{"path":"main.rs"}}]}),
        );
        assert!(result.is_err());
    }

    #[test]
    fn invalid_optional_edit_bounds_never_mutate_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("main.rs");
        let original = "fn first() {}\nfn second() {}\n";
        fs::write(&path, original).unwrap();
        let mut state = ServerState::with_allowed_roots(root.path(), []).unwrap();
        let hash = state.index_for_args(&json!({})).unwrap().files[0]
            .hash
            .clone();
        for end in [json!(-1), json!(1.5), json!("2"), json!(null)] {
            let result = super::call_tool_raw(
                &mut state,
                "repolens_edit",
                json!({
                    "path":"main.rs", "op":"delete", "start":1, "end":end, "hash":hash
                }),
            );
            assert!(result.is_err(), "invalid end {end}");
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
        }
    }

    #[test]
    fn disabled_and_revoked_codex_roots_cannot_be_read_from_cache() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        let config_path = config.path().join("config.toml");
        fs::write(second.path().join("marker.rs"), "fn secret_marker() {}\n").unwrap();
        let registration = format!(
            "[mcp_servers.dynamic]\ncommand='repolens'\nargs=['mcp', {}]\n",
            serde_json::to_string(&second.path().to_string_lossy()).unwrap()
        );
        fs::write(&config_path, format!("{registration}enabled=false\n")).unwrap();
        let mut state = ServerState::with_allowed_roots_and_codex_config(
            first.path(),
            [],
            Some(config_path.clone()),
        )
        .unwrap();
        assert!(state.switch_root(second.path()).is_err());
        for revoked in [
            format!("{registration}enabled=false\n"),
            String::new(),
            "invalid = [".to_owned(),
        ] {
            fs::write(&config_path, &registration).unwrap();
            state.switch_root(second.path()).unwrap();
            assert!(
                super::call_tool_raw(&mut state, "repolens_read", json!({"path":"marker.rs"}))
                    .is_ok()
            );
            fs::write(&config_path, revoked).unwrap();
            assert!(
                super::call_tool_raw(&mut state, "repolens_read", json!({"path":"marker.rs"}))
                    .is_err()
            );
            assert!(state.active_root.is_none());
            assert!(
                !state
                    .indexes
                    .contains_key(&super::root_key(&canonical(second.path())))
            );
            assert!(state.switch_root(second.path()).is_err());
            state.switch_root(first.path()).unwrap();
        }
    }

    fn canonical(path: &std::path::Path) -> camino::Utf8PathBuf {
        camino::Utf8PathBuf::from_path_buf(dunce::canonicalize(path).unwrap()).unwrap()
    }

    fn tool_text(response: super::Response) -> String {
        response.result.unwrap()["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn tool_json(response: super::Response) -> serde_json::Value {
        serde_json::from_str(&tool_text(response)).unwrap()
    }

    #[test]
    fn handles_tools_list() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        let mut state = ServerState::new(temp.path()).unwrap();

        let response = handle_line(
            &mut state,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        );

        assert!(response.error.is_none());
        assert!(response.result.unwrap()["tools"].is_array());
    }

    #[test]
    fn starts_without_a_workspace_root() {
        let mut state = ServerState::without_root().unwrap();
        let response = handle_line(
            &mut state,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        );

        assert!(response.error.is_none());
        assert!(response.result.unwrap()["tools"].is_array());
        assert!(state.active_root.is_none());
    }

    #[test]
    fn handles_bundle() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        let mut state = ServerState::new(temp.path()).unwrap();

        let response = handle_line(
            &mut state,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"repolens_bundle","arguments":{"ops":[{"tool":"repolens_status","arguments":{}},{"tool":"repolens_search","arguments":{"query":"main","limit":1}}]}}}"#,
        );

        assert!(response.error.is_none());
        let text = response.result.unwrap()["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(text.contains("repolens_status"));
        assert!(text.contains("repolens_search"));
    }

    #[test]
    fn bundle_rejects_more_than_ten_operations_before_execution() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = ServerState::with_allowed_roots(temp.path(), []).unwrap();
        let mut ops = vec![json!({"tool": "repolens_status"}); 10];
        ops.push(json!({"tool": "repolens_status"}));
        // If any operation executes, the invalid query fails before the size error.
        ops[0] = json!({"tool": "repolens_search", "arguments": {}});
        let err =
            super::call_tool_raw(&mut state, "repolens_bundle", json!({"ops": ops})).unwrap_err();
        assert!(err.to_string().contains("at most 10"), "{err}");
    }

    #[test]
    fn bundle_accepts_ten_operations_and_advertises_limit() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = ServerState::with_allowed_roots(temp.path(), []).unwrap();
        let ops = vec![json!({"tool": "repolens_status"}); 10];
        let result =
            super::call_tool_raw(&mut state, "repolens_bundle", json!({"ops": ops})).unwrap();
        assert_eq!(result.as_array().unwrap().len(), 10);
        let tools = tools();
        let bundle = tools
            .iter()
            .find(|tool| tool["name"] == "repolens_bundle")
            .unwrap();
        assert_eq!(bundle["inputSchema"]["properties"]["ops"]["maxItems"], 10);
    }

    #[test]
    fn reloads_cached_index_when_sensitive_access_is_revoked() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join(".repolensrc.toml");
        fs::write(&config, "allow_sensitive = true\ninclude_hidden = true\n").unwrap();
        fs::write(temp.path().join(".env"), "TOKEN=revoked_secret_marker\n").unwrap();
        let index = crate::index::ProjectIndex::build(temp.path()).unwrap();
        crate::snapshot::save(&index).unwrap();
        let mut state = ServerState::with_allowed_roots(temp.path(), []).unwrap();
        let root = state.active_root.clone();

        let tree = super::call_tool_raw(&mut state, "repolens_tree", json!({})).unwrap();
        assert!(
            tree.as_array()
                .unwrap()
                .iter()
                .any(|file| file["path"] == ".env")
        );
        let hits = super::call_tool_raw(
            &mut state,
            "repolens_search",
            json!({"query": "revoked_secret_marker"}),
        )
        .unwrap();
        assert!(!hits.as_array().unwrap().is_empty());

        fs::write(&config, "allow_sensitive = false\ninclude_hidden = true\n").unwrap();

        let tree = super::call_tool_raw(&mut state, "repolens_tree", json!({})).unwrap();
        assert!(
            tree.as_array()
                .unwrap()
                .iter()
                .all(|file| file["path"] != ".env")
        );
        let hits = super::call_tool_raw(
            &mut state,
            "repolens_search",
            json!({"query": "revoked_secret_marker"}),
        )
        .unwrap();
        assert!(hits.as_array().unwrap().is_empty());
        assert_eq!(state.active_root, root);
    }

    #[test]
    fn reloads_snapshot_after_external_reindex() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("main.rs"), "fn before() {}\n").unwrap();
        let mut state = ServerState::with_allowed_roots(temp.path(), []).unwrap();
        state.index_for_args(&json!({})).unwrap();
        fs::write(temp.path().join("main.rs"), "fn after() {}\n").unwrap();
        let next = crate::index::ProjectIndex::build(temp.path()).unwrap();
        crate::snapshot::save(&next).unwrap();
        let index = state.index_for_args(&json!({})).unwrap();
        assert!(!crate::symbols::find(index, "after", 10).is_empty());
        assert!(crate::symbols::find(index, "before", 10).is_empty());
    }

    #[test]
    fn bundle_reports_a_failed_operation_and_keeps_the_others() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("src")).unwrap();
        fs::write(temp.path().join("src/main.rs"), "fn main() {}\n").unwrap();
        let mut state = ServerState::with_allowed_roots(temp.path(), []).unwrap();
        let args = json!({"ops": [
            {"tool": "repolens_read", "arguments": {"path": "lib/main.rs"}},
            {"tool": "repolens_nope"},
            {"tool": "repolens_read", "arguments": {"path": "src/main.rs"}},
        ]});
        let result = super::call_tool_raw(&mut state, "repolens_bundle", args).unwrap();
        assert_eq!(result.as_array().unwrap().len(), 3);
        assert_eq!(result[0]["tool"], "repolens_read");
        assert!(result[0].get("result").is_none());
        let error = result[0]["error"].as_str().unwrap().replace('\\', "/");
        assert!(error.contains("failed to read"), "{error}");
        assert!(error.contains("did you mean: src/main.rs"), "{error}");
        assert!(result[1]["error"].is_string());
        assert_eq!(result[2]["result"], "1: fn main() {}\n");
        assert!(result[2].get("error").is_none());
    }

    #[test]
    fn bundle_with_an_edit_runs_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = ServerState::with_allowed_roots(temp.path(), []).unwrap();
        // The first operation is invalid: it must not even be tried.
        for tool in ["repolens_edit", "repolens_switch_workspace"] {
            let args = json!({"ops": [{"tool": "repolens_search"}, {"tool": tool}]});
            let err = super::call_tool_raw(&mut state, "repolens_bundle", args).unwrap_err();
            assert!(err.to_string().contains("read-only"), "{err}");
        }
    }

    #[test]
    fn bundle_rejects_edits_before_writing() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("main.rs");
        let original = "fn before() {}\n";
        fs::write(&path, original).unwrap();
        let mut state = ServerState::with_allowed_roots(temp.path(), []).unwrap();
        let args = json!({"ops": [{"tool": "repolens_edit", "arguments": {
            "path": "main.rs", "op": "replace", "start": 1,
            "content": "fn after() {}\n", "hash": blake3::hash(original.as_bytes()).to_hex().to_string()
        }}]});
        let err = super::call_tool_raw(&mut state, "repolens_bundle", args).unwrap_err();
        assert!(err.to_string().contains("read-only"));
        assert_eq!(fs::read_to_string(path).unwrap(), original);
    }

    #[test]
    fn omits_id_for_parse_errors() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = ServerState::new(temp.path()).unwrap();

        let response = handle_line(&mut state, "{");
        let serialized = serde_json::to_value(response).unwrap();

        assert_eq!(serialized["error"]["code"], -32700);
        assert!(serialized.get("id").is_none());
    }

    #[test]
    fn recognizes_notifications_without_an_id() {
        assert!(is_notification(
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
        ));
        assert!(!is_notification(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#
        ));
    }

    #[test]
    fn returns_tool_errors_as_mcp_results() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = ServerState::new(temp.path()).unwrap();

        let response = handle_line(
            &mut state,
            r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"repolens_search","arguments":{}}}"#,
        );

        assert!(response.error.is_none());
        assert_eq!(response.id, Some(json!(12)));
        assert_eq!(response.result.unwrap()["isError"], true);
    }

    #[test]
    fn switches_workspace_root_from_tool_arguments() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        fs::write(first.path().join("first.rs"), "fn alpha() {}\n").unwrap();
        fs::write(second.path().join("second.rs"), "fn beta() {}\n").unwrap();
        let mut state =
            ServerState::with_allowed_roots(first.path(), [canonical(second.path())]).unwrap();

        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "repolens_search",
                "arguments": {
                    "query": "beta",
                    "workspaceRoot": second.path()
                }
            }
        });
        let response = handle_line(&mut state, &request.to_string());

        assert!(response.error.is_none());
        let text = tool_text(response);
        assert!(text.contains("second.rs"));

        let status = handle_line(
            &mut state,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"repolens_status","arguments":{}}}"#,
        );
        let status = tool_json(status);
        let second_root = dunce::canonicalize(second.path()).unwrap();
        assert_eq!(
            status["root"].as_str().unwrap().replace('\\', "/"),
            second_root.to_string_lossy().replace('\\', "/")
        );
    }

    #[test]
    fn switch_workspace_tool_accepts_root_alias() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        fs::write(first.path().join("first.rs"), "fn alpha() {}\n").unwrap();
        fs::write(second.path().join("second.rs"), "fn beta() {}\n").unwrap();
        let mut state =
            ServerState::with_allowed_roots(first.path(), [canonical(second.path())]).unwrap();

        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "repolens_switch_workspace",
                "arguments": {"root": second.path()}
            }
        });
        let response = handle_line(&mut state, &request.to_string());

        assert!(response.error.is_none());
        let text = tool_text(response);
        assert!(!text.contains("second.rs"));
        assert!(text.contains("allowed_roots"));
        assert_eq!(state.active_root, Some(canonical(second.path())));
    }

    #[test]
    fn rejects_unregistered_workspace_and_keeps_active_root() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        fs::write(first.path().join("first.rs"), "fn alpha() {}\n").unwrap();
        fs::write(second.path().join("second.rs"), "fn beta() {}\n").unwrap();
        let mut state = ServerState::new(first.path()).unwrap();
        let first_root = state.active_root.clone();

        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "repolens_search",
                "arguments": {
                    "query": "beta",
                    "workspaceRoot": second.path()
                }
            }
        });
        let response = handle_line(&mut state, &request.to_string());

        assert!(response.error.is_none());
        assert_eq!(response.result.unwrap()["isError"], true);
        assert_eq!(state.active_root, first_root);
    }

    #[test]
    fn reloads_new_codex_root_without_restarting_the_server() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let config_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("config.toml");
        fs::write(first.path().join("first.rs"), "fn alpha() {}\n").unwrap();
        fs::write(second.path().join("second.rs"), "fn beta() {}\n").unwrap();
        let mut state = ServerState::with_allowed_roots_and_codex_config(
            first.path(),
            [],
            Some(config_path.clone()),
        )
        .unwrap();

        assert!(state.switch_root(second.path()).is_err());

        let second_root = serde_json::to_string(&second.path().to_string_lossy()).unwrap();
        fs::write(
            &config_path,
            format!(
                "[mcp_servers.repolens_dynamic]\ncommand = \"repolens\"\nargs = [\"mcp\", {second_root}]\n"
            ),
        )
        .unwrap();

        state.switch_root(second.path()).unwrap();
        assert_eq!(state.active_root, Some(canonical(second.path())));
        assert!(state.allowed_roots().contains(&canonical(second.path())));
    }

    #[test]
    fn rejects_parent_traversal_workspace_argument() {
        let first = tempfile::tempdir().unwrap();
        fs::create_dir(first.path().join("child")).unwrap();
        fs::write(first.path().join("first.rs"), "fn alpha() {}\n").unwrap();
        let mut state =
            ServerState::with_allowed_roots(first.path(), [canonical(first.path())]).unwrap();
        let first_root = state.active_root.clone();

        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "repolens_switch_workspace",
                "arguments": {
                    "workspaceRoot": first.path().join("child").join("..")
                }
            }
        });
        let response = handle_line(&mut state, &request.to_string());

        assert!(response.error.is_none());
        assert_eq!(response.result.unwrap()["isError"], true);
        assert_eq!(state.active_root, first_root);
    }

    #[test]
    fn bundle_inherits_and_overrides_workspace_root() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        fs::write(first.path().join("first.rs"), "fn alpha() {}\n").unwrap();
        fs::write(second.path().join("second.rs"), "fn beta() {}\n").unwrap();
        let mut state =
            ServerState::with_allowed_roots(first.path(), [canonical(second.path())]).unwrap();

        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "repolens_bundle",
                "arguments": {
                    "workspaceRoot": second.path(),
                    "ops": [
                        {"tool": "repolens_search", "arguments": {"query": "beta", "limit": 1}},
                        {"tool": "repolens_search", "arguments": {"workspaceRoot": first.path(), "query": "alpha", "limit": 1}}
                    ]
                }
            }
        });
        let response = handle_line(&mut state, &request.to_string());

        assert!(response.error.is_none());
        let text = tool_text(response);
        assert!(text.contains("second.rs"));
        assert!(text.contains("first.rs"));
        assert_eq!(state.active_root, Some(canonical(first.path())));
    }

    #[test]
    fn failed_tool_call_restores_active_root() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        fs::write(first.path().join("first.rs"), "fn alpha() {}\n").unwrap();
        fs::write(second.path().join("second.rs"), "fn beta() {}\n").unwrap();
        let mut state =
            ServerState::with_allowed_roots(first.path(), [canonical(second.path())]).unwrap();
        let first_root = state.active_root.clone();

        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "repolens_search",
                "arguments": {"workspaceRoot": second.path()}
            }
        });
        let response = handle_line(&mut state, &request.to_string());

        assert!(response.error.is_none());
        assert_eq!(response.result.unwrap()["isError"], true);
        assert_eq!(state.active_root, first_root);
    }

    #[test]
    fn cache_is_bounded() {
        let first = tempfile::tempdir().unwrap();
        fs::write(first.path().join("root.rs"), "fn root() {}\n").unwrap();
        let mut dirs = Vec::new();
        let mut allowed = Vec::new();
        for index in 0..(MAX_CACHED_ROOTS + 3) {
            let dir = tempfile::tempdir().unwrap();
            fs::write(
                dir.path().join("file.rs"),
                format!("fn item_{index}() {{}}\n"),
            )
            .unwrap();
            allowed.push(canonical(dir.path()));
            dirs.push(dir);
        }
        let mut state = ServerState::with_allowed_roots(first.path(), allowed.clone()).unwrap();

        for root in allowed {
            state.switch_root(root.as_std_path()).unwrap();
        }

        assert!(state.indexes.len() <= MAX_CACHED_ROOTS);
    }

    #[test]
    fn switch_workspace_schema_requires_root_or_alias() {
        let switch_tool = tools()
            .into_iter()
            .find(|tool| tool["name"] == "repolens_switch_workspace")
            .unwrap();

        assert!(switch_tool["inputSchema"]["anyOf"].is_array());
    }

    fn project(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
        let root = dir.join(name);
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src").join("lib.rs"),
            format!(
                "pub fn {name}_marker() {{}}\n{}",
                "// filler line\n".repeat(50)
            ),
        )
        .unwrap();
        root
    }

    #[test]
    fn global_mode_detects_the_project_from_cwd_and_indexes_on_demand() {
        let dir = tempfile::tempdir().unwrap();
        let alpha = project(dir.path(), "alpha");
        let mut state = ServerState::global(Some(&alpha.join("src"))).unwrap();
        assert!(state.global);
        assert_eq!(state.active_root, Some(canonical(&alpha)));
        assert!(
            state.indexes.is_empty(),
            "nothing is indexed before the first call"
        );

        let status = super::call_tool_raw(&mut state, "repolens_status", json!({})).unwrap();
        assert_eq!(status["mode"], "global");
        assert_eq!(status["files"], 1);
        let hits = super::call_tool_raw(
            &mut state,
            "repolens_search",
            json!({"query": "alpha_marker"}),
        )
        .unwrap();
        assert_eq!(
            hits[0]["path"].as_str().unwrap().replace('\\', "/"),
            "src/lib.rs"
        );
    }

    #[test]
    fn global_mode_opens_any_project_from_the_root_argument() {
        let dir = tempfile::tempdir().unwrap();
        let alpha = project(dir.path(), "alpha");
        let beta = project(dir.path(), "beta");
        let mut state = ServerState::global(None).unwrap();
        assert!(state.active_root.is_none());

        // No registration needed; a sub-folder resolves to its repository.
        let hits = super::call_tool_raw(
            &mut state,
            "repolens_search",
            json!({"query": "beta_marker", "root": beta.join("src")}),
        )
        .unwrap();
        assert_eq!(hits.as_array().unwrap().len(), 1);
        assert_eq!(state.active_root, Some(canonical(&beta)));

        let hits = super::call_tool_raw(
            &mut state,
            "repolens_search",
            json!({"query": "alpha_marker", "workspaceRoot": alpha}),
        )
        .unwrap();
        assert_eq!(hits.as_array().unwrap().len(), 1);
        assert_eq!(state.cached_roots().len(), 2);

        // Codex config changes must not evict projects opened in global mode.
        state.refresh_allowed_roots();
        assert_eq!(state.cached_roots().len(), 2);
        assert_eq!(state.active_root, Some(canonical(&alpha)));
    }

    #[test]
    fn global_mode_refuses_drive_roots_missing_folders_and_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let alpha = project(dir.path(), "alpha");
        let mut state = ServerState::global(Some(&alpha)).unwrap();
        let drive_root = canonical(&alpha).ancestors().last().unwrap().to_path_buf();
        for root in [
            json!(drive_root),
            json!(dir.path().join("does-not-exist")),
            json!(format!("{}/../alpha", alpha.display())),
        ] {
            let error = super::call_tool_raw(&mut state, "repolens_status", json!({"root": root}))
                .unwrap_err();
            assert!(!error.to_string().is_empty());
            assert_eq!(state.active_root, Some(canonical(&alpha)), "{root}");
        }
    }

    #[test]
    fn records_every_tool_call_with_a_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let alpha = project(dir.path(), "alpha");
        fs::write(
            alpha.join("src").join("main.rs"),
            "mod lib;\nfn main() { alpha_marker(); }\n",
        )
        .unwrap();
        let mut state = ServerState::new(&alpha).unwrap();
        state.usage_enabled = true;
        let call = |state: &mut ServerState, name: &str, arguments: serde_json::Value| {
            let response =
                super::call_tool(state, json!({"name": name, "arguments": arguments})).unwrap();
            assert_ne!(response["isError"], true, "{name}: {response}");
        };
        call(
            &mut state,
            "repolens_read",
            json!({"path": "src/lib.rs", "lines": "1-2"}),
        );
        call(
            &mut state,
            "repolens_search",
            json!({"query": "filler", "limit": 2}),
        );
        call(
            &mut state,
            "repolens_outline",
            json!({"path": "src/lib.rs"}),
        );
        call(
            &mut state,
            "repolens_symbol",
            json!({"name": "alpha_marker"}),
        );
        call(&mut state, "repolens_tree", json!({}));
        call(&mut state, "repolens_status", json!({}));
        call(
            &mut state,
            "repolens_bundle",
            json!({"ops": [
                {"tool": "repolens_word", "arguments": {"word": "alpha_marker"}},
                {"tool": "repolens_deps", "arguments": {"path": "src/main.rs"}},
                {"tool": "repolens_rdeps", "arguments": {"path": "src/lib.rs"}}
            ]}),
        );
        // Failed calls are not counted.
        let failed = super::call_tool(
            &mut state,
            json!({"name": "repolens_read", "arguments": {"path": "missing.rs"}}),
        )
        .unwrap();
        assert_eq!(failed["isError"], true);

        let log = fs::read_to_string(alpha.join(".repolens").join("usage.jsonl")).unwrap();
        let events: Vec<serde_json::Value> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let by_tool = |tool: &str| {
            events
                .iter()
                .find(|event| event["cmd"] == tool)
                .unwrap_or_else(|| panic!("{tool} missing: {log}"))
        };
        let tools: Vec<_> = events
            .iter()
            .map(|event| event["cmd"].as_str().unwrap())
            .collect();
        assert_eq!(
            tools,
            [
                "read", "search", "outline", "symbol", "tree", "status", "word", "deps", "rdeps"
            ]
        );
        for event in &events {
            assert_eq!(event["mode"], "mcp");
            assert_eq!(event["v"], 2);
        }
        let lib_bytes = fs::metadata(alpha.join("src").join("lib.rs"))
            .unwrap()
            .len();
        for (tool, baseline) in [
            ("read", "full_file"),
            ("outline", "full_file"),
            ("deps", "full_file"),
            ("search", "grep_equivalent"),
            ("symbol", "grep_equivalent"),
            ("word", "grep_equivalent"),
            ("rdeps", "grep_equivalent"),
            ("tree", "file_list"),
            ("status", "none"),
        ] {
            assert_eq!(by_tool(tool)["baseline"], baseline, "{tool}");
        }
        assert_eq!(by_tool("read")["bytes_raw"], lib_bytes);
        assert_eq!(by_tool("read")["savings_source"], "line_range");
        assert_eq!(by_tool("outline")["bytes_raw"], lib_bytes);
        // 50 filler lines would come back from grep; RepoLens returned 2.
        assert!(
            by_tool("search")["bytes_raw"].as_u64().unwrap()
                > 10 * by_tool("search")["bytes_out"].as_u64().unwrap()
        );
        let status = by_tool("status");
        assert_eq!(status["bytes_raw"], status["bytes_out"]);
        assert_eq!(status["tokens_saved_est"], 0);
    }

    #[test]
    fn usage_is_not_recorded_unless_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let alpha = project(dir.path(), "alpha");
        let mut state = ServerState::new(&alpha).unwrap();
        super::call_tool(
            &mut state,
            json!({"name": "repolens_status", "arguments": {}}),
        )
        .unwrap();
        assert!(!alpha.join(".repolens").join("usage.jsonl").exists());
    }
}
