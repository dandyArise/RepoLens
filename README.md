# RepoLens 🔎

<p align="center">
  <a href="https://github.com/dandyArise/RepoLens/stargazers"><img src="https://img.shields.io/github/stars/dandyArise/RepoLens?style=flat-square" alt="GitHub stars"></a>
  <img src="https://img.shields.io/github/languages/top/dandyArise/RepoLens?style=flat-square" alt="Primary language">
  <img src="https://img.shields.io/github/last-commit/dandyArise/RepoLens?style=flat-square" alt="Last commit">
</p>

<p align="center">
  <a href="#highlights">Highlights</a> ·
  <a href="#observed-context-reduction">Observed Context Reduction</a>
</p>

Fast local codebase index for AI agents.

RepoLens scans a repository, builds compact local indexes, and exposes code navigation tools through a CLI, an MCP stdio server, and a localhost HTTP API/UI. It is designed to be cross-platform from the start: Windows, Linux, macOS, and Unix-like environments.

## Links

- 🚀 [Latest release](https://github.com/dandyArise/RepoLens/releases/latest)
- 📦 [Release binaries](https://github.com/dandyArise/RepoLens/releases/latest)
- ⚙️ [GitHub Actions builds](https://github.com/dandyArise/RepoLens/actions)
- 🧩 [Windows installer](https://github.com/dandyArise/RepoLens/blob/main/install/install.ps1)
- 🧩 [Linux/macOS installer](https://github.com/dandyArise/RepoLens/blob/main/install/install.sh)
- 🗺️ [Roadmap](ROADMAP.md)

## Highlights

- ⚡ Fast Rust CLI with parallel indexing.
- 🧠 MCP stdio server for AI agents.
- 🖥️ Localhost HTTP API and optional UI.
- 🧭 Symbols, search, outlines, deps, reverse deps, and guarded reads.
- ✍️ Safe edit tool with hash guard, atomic write, and immediate reindex.
- 👀 Watch mode with incremental updates and change tracking.
- Isolated MCP file events update only the affected files, checking eligibility through a pruned traversal with the same ignore and security rules as a full scan. Startup, polling, directory events and ignore-rule changes retain full reconciliation.
- MCP workspaces automatically watch source changes: queued edits are applied before the next tool call, including creation, deletion, renames and ignore-rule changes. Startup reconciles files changed while the server was stopped. Unchanged requests reuse the in-memory index; MCP updates do not rewrite snapshots. Watchers are released when a workspace leaves the cache. If native watching fails, MCP falls back to a scan on requests at most every two seconds. Inherited ignore-file changes are checked every two seconds on requests. Filesystem notifications are asynchronous: a search issued immediately after a write may precede its notification; subsequent calls apply the queued change without a manual `index` command. Tools that name one file (`outline`, `deps`, `rdeps`, `status` with `path`) check that file on disk first and are always current.
- 🧰 Auto-config for Codex, Claude Desktop, and Cursor: one global MCP entry serves every project.
- 📊 `gain` estimates savings for every tool (read, search, outline, symbol, ...), per project or across all of them.
- 🧹 `doctor` lists, and with `--fix` removes, indexes and MCP entries of deleted or long-unused projects.
- 🔐 Sensitive files are blocked by default.
- 🌍 Release binaries for Windows, Linux, and macOS.

## Observed Context Reduction

### Scope

This CLI usage snapshot covers six local projects from November 16 through December 1, 2026 (UTC). It compares the estimated content returned by RepoLens reads with reading the complete files concerned.

### Results

| Measure | Observed value |
| --- | ---: |
| CLI reads logged | 274 |
| Estimated complete-file content | 893,719 tokens |
| Estimated content returned | 191,454 tokens |
| Estimated net reduction | 702,265 tokens |
| Estimated relative reduction | 78.6% |

### Measurement Method

The supplied measurements were collected from local `.repolens/usage.jsonl` files. For each event, token counts are estimated as `floor(number of bytes / 4)` and then summed.

- Net reduction: `Σ tokens_raw_est − Σ tokens_out_est`
- Relative reduction: `(Σ tokens_raw_est − Σ tokens_out_est) / Σ tokens_raw_est × 100`

The CLI `gain` counter sums positive per-read savings and ignores overruns. For this snapshot, that yields 706,863 tokens, while the net balance is 702,265 tokens. The values differ because the net balance includes reads whose returned content exceeds the complete-file estimate.

### Interpretation and Limits

- The comparison is against reading the complete files concerned. It is not a controlled comparison with an agent already using targeted searches and reads.
- These are estimates of returned content, not tokens actually billed.
- The measurements support no conclusion about speed, answer quality, or how many reads were avoided.
- The CLI scope may not include MCP usage.
- The source usage logs are local and are not published in this repository, so these results cannot be reproduced from the repository alone.

## What AI Agents Can Do With RepoLens 🤖

RepoLens gives an AI agent a fast map of your project before it starts editing.

Without RepoLens, an agent often has to open many files, run broad searches, and spend context on code that may not matter. With RepoLens, the agent can ask targeted questions first:

- Where is this function, class, route, or config key defined?
- What files mention this word or identifier?
- What are the important symbols inside this file?
- What does this file import?
- Which files depend on this file?
- What changed since the index was built?
- Can I read only the exact lines I need?

That helps the agent use fewer tokens, avoid noisy file reads, and make safer edits. RepoLens does not replace the agent. It gives the agent better local navigation tools so it can understand the repository faster.

Typical agent workflow:

```text
search -> inspect symbols -> read focused lines -> check dependencies -> edit with hash guard
```

## Status

Implemented:

- Cross-platform Rust CLI.
- `rg`-like scanner defaults: git ignores, hidden files, common build folders, size caps, and sensitive paths.
- Safe defaults for sensitive files.
- JSON snapshot at `.repolens/index.json`.
- Binary snapshot at `.repolens/index.bin` with mmap loading for faster reloads.
- Snapshot metadata command/tool.
- Word and trigram indexes for search.
- Parallel file indexing.
- Symbol extraction for Rust, TypeScript, JavaScript, TSX/JSX, Python, Go, PHP, Java, C#, C/C++, Ruby, JSON, YAML, and TOML.
- Import/dependency extraction for Rust, TS/JS, Python, Go, PHP, Java, C#, C/C++, and Ruby.
- Relative TS/JS dependency resolution.
- Forward and reverse dependency graph for resolved imports.
- MCP stdio server with compact tools.
- Localhost HTTP API.
- Optional localhost UI at `/`.
- Watch mode with change sequence tracking and incremental file updates.
- Basic benchmark command with optional `rg` comparison.
- Generic tests-aware report for frameworks, fixtures, mocks, and assertions.
- Release builds for Windows, Linux, and macOS.
- CI for Windows, Linux, and macOS with Rust cache.

Not implemented yet:

- perf report for large repositories.

## Global Install 📦

Install RepoLens once, then register one global MCP entry (`repolens init --target all`): it serves every project.

Windows PowerShell:

```powershell
iwr https://raw.githubusercontent.com/dandyArise/RepoLens/main/install/install.ps1 -UseBasicParsing | iex
```

Update later:

```powershell
iwr https://raw.githubusercontent.com/dandyArise/RepoLens/main/install/install.ps1 -UseBasicParsing | iex
```

Linux/macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/dandyArise/RepoLens/main/install/install.sh | sh
```

Update later:

```sh
curl -fsSL https://raw.githubusercontent.com/dandyArise/RepoLens/main/install/install.sh | env REPOLENS_ACTION=update sh
```

Defaults:

- Windows installs to `%USERPROFILE%\bin`
- Windows adds `%USERPROFILE%\bin` to the user `PATH`
- Linux/macOS installs to `$HOME/.local/bin`
- checksums are verified before copying the binary
- supported assets: Windows x86_64, Linux x86_64/arm64, macOS x86_64/arm64

Then activate RepoLens once for your AI clients:

```powershell
repolens init --target all
```

This writes **one** global entry per client (`repolens mcp`, without a folder). The server finds the project from the folder the client starts it in, or from the `root` argument of each tool call, and indexes a project the first time it is used. There is nothing to run per project. Older per-project Codex entries (`repolens_<project>_<hash>`) are replaced by the global `[mcp_servers.repolens]` entry; their settings (timeouts, tool approvals) are kept.

For Claude Code, register the same global server at user scope:

```powershell
claude mcp add --scope user repolens -- repolens mcp
```

To pin one client entry to a single repository as before, add `--pin`:

```powershell
repolens init . --target codex --pin
```

Check or disable later:

```powershell
repolens mcp-status --target all
repolens disable --target codex
```

For Codex, `mcp-status` reports `enabled (global)` and, if any remain, the number of pinned projects. `disable --target codex` removes every RepoLens entry (global and pinned) while preserving unrelated MCP servers.

## Troubleshooting 🧯

### `repolens` is not recognized on Windows

Close and reopen PowerShell, then run:

```powershell
repolens --help
```

If it still fails, run with the full path:

```powershell
& "$env:USERPROFILE\bin\repolens.exe" --help
```

### I installed it, but the AI client does not see RepoLens

Run `init` once, then restart the AI client if the `repolens_*` tools are not
loaded yet:

```powershell
repolens init --target codex
repolens mcp-status --target codex
```

For all supported clients:

```powershell
repolens init --target all
repolens mcp-status --target all
```

If a tool answers `workspace root is required`, the client did not start the
server inside a project: pass `root` (or `workspaceRoot`) with the project
folder in the tool call.

### I ran `init` from the wrong folder

The global entry does not depend on the folder. Only `--pin` registrations do:
run `repolens init --target codex` to replace them with the global entry, or
`repolens doctor --fix` to remove pinned entries whose folder no longer exists.

### Disable RepoLens without uninstalling it

```powershell
repolens disable --target codex
```

### Uninstall RepoLens

```powershell
iwr https://raw.githubusercontent.com/dandyArise/RepoLens/main/install/install.ps1 -OutFile "$env:TEMP\install-repolens.ps1"
& "$env:TEMP\install-repolens.ps1" -Action uninstall
```

## Installer Options

```powershell
.\install\install.ps1 -Version v0.1.11
.\install\install.ps1 -Action update
.\install\install.ps1 -Init -InitTarget all    # install, then write the global MCP entry
.\install\install.ps1 -Action status -InitTarget all
.\install\install.ps1 -Action disable -InitTarget codex
.\install\install.ps1 -Action uninstall
```

```sh
REPOLENS_VERSION=v0.1.11 sh install/install.sh
REPOLENS_ACTION=update sh install/install.sh
REPOLENS_ACTION=status REPOLENS_INIT_TARGET=all sh install/install.sh
REPOLENS_ACTION=disable REPOLENS_INIT_TARGET=codex sh install/install.sh
REPOLENS_ACTION=uninstall sh install/install.sh
```

## Use With AI Agents 🤖

RepoLens can register itself as an MCP server for Codex, Claude Desktop, and Cursor.

Register the global server once (from any folder):

```powershell
repolens init --target all
```

Configure one client only:

```powershell
repolens init --target codex
repolens init --target claude
repolens init --target cursor
claude mcp add --scope user repolens -- repolens mcp   # Claude Code
```

Check or remove the MCP registration without uninstalling the binary:

```powershell
repolens mcp-status --target all
repolens disable --target codex
repolens disable --target all
```

`disable` only removes RepoLens from the client MCP config. It keeps the rest of the config file and first copies it to `<file>.bak-YYYYMMDDTHHMMSSZ`.

On the first registration, restart your AI client so it receives a `repolens` MCP server that runs:

```text
repolens mcp
```

How the project is chosen for each tool call:

1. the `root` (or `workspaceRoot`) argument of the call, when present: a sub-folder resolves to its repository;
2. otherwise the project of the previous call in this session;
3. otherwise the project containing the folder the client started the server in (nearest `.git`, `.hg`, `.svn`, `.jj`, `.repolens` or `.repolensrc.toml`, else the nearest `Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod`, ...).

A project without an index is indexed on first use, and the server saves that
index in `.repolens/index.bin` (ignored by git) so that other servers load it
instead of building their own. A server keeps at most 4 projects in memory and
drops a project after 10 minutes without a call; the next call loads it again.
`REPOLENS_IDLE_SECS` changes that delay (`0`: never drop). A drive root or your home
folder is never indexed. Set `REPOLENS_MCP_STRICT=1` to restore the older
behavior where only registered roots (pinned entries and `REPOLENS_MCP_ROOTS`)
can be opened.

For best results in agent workflows, add RepoLens-first instructions to your project instructions:

```md
# RepoLens

Use RepoLens MCP tools before shell-based repository exploration when the
`repolens_*` tools are available.

First call `repolens_status` and confirm that `root` is the current repository.
If the root is wrong or missing, call it again with `root` set to the project
folder: the server indexes that project on demand. Restart the client only if
the tools are absent.

Prefer:
- `repolens_status` to verify the attached repository root, or with `path` to know whether and when one file was indexed.
- `repolens_search` for text/code search.
- `repolens_word` for identifier-like word lookup.
- `repolens_symbol` for function/class/component/config symbol lookup.
- `repolens_outline` for file/module structure.
- `repolens_deps` for imports/dependencies of a file.
- `repolens_rdeps` for reverse dependencies before changing shared code.
- `repolens_read` for focused file reads and line ranges.
- `repolens_bundle` when several small RepoLens calls provide better context.
- `repolens_changes` to inspect watcher-tracked changes.
- `repolens_snapshot` when index metadata is useful.

Use normal shell/project commands for build, lint, tests, git, runtime logs,
generated output, and exact live filesystem state after recent edits.

A new project needs no setup: the first RepoLens call indexes it. Run
`repolens index .` only to rebuild an index from scratch.
```

`index` and `init` do different jobs: `repolens index .` builds or refreshes
the local `.repolens` index, while `repolens init --target codex` writes the
single global MCP registration (once per machine).

## Install From Source 🛠️

Requirements:

- Rust stable.
- `rg` optional, only used by `bench` for comparison.

```powershell
git clone https://github.com/dandyArise/RepoLens.git
cd RepoLens
cargo build --release
```

Binary:

```powershell
.\target\release\repolens.exe --help
```

## Release Builds 🚀

Release workflow targets:

- `repolens-windows-x86_64.zip`
- `repolens-linux-x86_64.tar.gz`
- `repolens-linux-arm64.tar.gz`
- `repolens-darwin-x86_64.tar.gz`
- `repolens-darwin-arm64.tar.gz`

Each archive is accompanied by a `.sha256` file. Tagged releases publish a combined `checksums.sha256`.

Published assets are available on the [latest release page](https://github.com/dandyArise/RepoLens/releases/latest).

To create a release:

```powershell
git tag v0.1.11
git push origin v0.1.11
```

During development:

```powershell
cargo run -- --help
```

## Quick Start ⚡

```powershell
cargo run -- index .
cargo run -- status .
cargo run -- search "ProjectIndex" .
cargo run -- read src/main.rs . --lines 1-40
cargo run -- read src/main.rs . --level aggressive
cargo run -- smart src/main.rs .
cargo run -- tests-aware .
cargo run -- gain . --format json
cargo run -- self-update --version latest
cargo run -- outline src/main.rs .
cargo run -- symbol ProjectIndex .
cargo run -- deps src/main.rs .
cargo run -- bench . --query ProjectIndex --symbol ProjectIndex
```

## CLI Commands 🧰

### `index`

Builds `.repolens/index.json`.

```powershell
repolens index .
```

### `status`

Prints index counts and the time of the last update. `--file` reports one file instead: when it was indexed, when it was modified, or why it is left out (ignored, hidden, sensitive, too large, binary, ...).

```powershell
repolens status .
repolens status . --file src/App.vue
```

Example:

```text
root: C:\path\to\project
files: 20
words: 1153
trigrams: 8889
symbols: 136
symbol names: 120
deps files: 14
last indexed: 2026-12-31T20:04:02Z
```

One-shot commands (`status`, `tree`, `search`, `word`, `outline`, `symbol`, `deps`, `rdeps`) first bring a saved index up to date with the disk.

### `tree`

Lists indexed files with line and byte counts and the time each one was indexed.

```powershell
repolens tree .
```

### `search`

Searches indexed content.

```powershell
repolens search "handleAuth" .
repolens search "ProjectIndex" . --limit 10
```

Files whose name contains the query, but not their content, come first as `(file name)`. When nothing contains the query, the places holding all of its words (`readDir` finds `read_directory`), else a few lines with its rarest word, are listed as approximate: a note on stderr says so, and MCP and HTTP hits carry `"matched": "approximate"`. `--raw` keeps exact matches only. Search does not translate: an English query does not find a French label.

### `word`

Finds files containing an identifier-like word.

```powershell
repolens word UserService .
```

### `read`

Reads a file with optional line range, byte cap, and hash guard.

```powershell
repolens read src/main.rs . --lines 1-80
repolens read src/main.rs . --max-bytes 4000
repolens read src/main.rs . --hash <blake3_hash>
repolens read src/main.rs . --level compact
repolens read src/main.rs . --level aggressive
```

With `--lines`, `--max-bytes` counts from the first requested line.

Read levels:

- `normal`: current behavior, full text with optional line range.
- `compact`: keeps structure and short bodies, omits long function bodies.
- `aggressive`: keeps imports and likely signatures for quick code orientation.

Compact and aggressive reads preserve original source line numbers. The `--lines` range uses source coordinates; generated omission notices have no line number.
The aggressive output limit is applied within the requested source range.
Compact reads preserve complete multiline function signatures. Explicit reads and smart summaries can analyze ignored files without adding them to saved indexes; sensitive-path restrictions still apply.

`read` records local usage estimates in `.repolens/usage.jsonl` when it can write there. Logging never blocks the read command.

### `smart`

Prints a compact JSON summary for one file using indexed symbols and imports.

```powershell
repolens smart src/main.rs .
```

The v1 summary is mechanical, not AI-generated. It is based on symbol names, imports, language, and file size.

### `tests-aware`

Prints a generic JSON report about test files, frameworks, fixtures, mocks, assertions, and important lines.

```powershell
repolens tests-aware .
```

The report is repo-generic. It uses path and content heuristics across common ecosystems instead of assuming one stack.

### `outline`

Lists symbols in one file.

```powershell
repolens outline src/main.rs .
repolens outline src/lib.ts .
repolens outline app.py .
```

Supported symbol languages:

- Rust
- TypeScript
- JavaScript
- TSX/JSX
- Vue, Svelte, Astro and HTML: the component itself, its sections (script, template, style), the symbols of its scripts at their real lines, and the components and `id`s used in the markup
- Python
- Go
- PHP
- Java
- C#
- C/C++
- Ruby
- JSON/TOML/YAML keys

### `symbol`

Finds symbols by name. Exact normalized lookup is indexed; substring fallback is kept.

```powershell
repolens symbol ProjectIndex .
repolens symbol make_user . --limit 5
```

### `deps`

Lists imports/dependencies found in one file.

```powershell
repolens deps src/main.rs .
repolens deps src/app.ts .
repolens deps main.py .
repolens rdeps src/utils.ts .
```

Resolved to files of the project, hence visible in `rdeps`:

- TypeScript and JavaScript: relative imports, and the `paths` / `baseUrl` aliases of the nearest `tsconfig.json` or `jsconfig.json` (relative `extends` included). `./x.js` also finds `x.ts`, and an import without extension also finds a component file.
- Rust: `mod x;`, `use` and inline `crate::` / `super::` paths, and library crates of the same repository. Paths written inside macro calls and `#[path]` modules are not followed.
- Vue, Svelte, Astro and HTML: imports of their scripts, `src` of scripts and styles, and components used in markup without an import when a single file of the project has that name.
- Python: absolute and relative imports. Absolute ones are looked up from the folders above the file, so a package in `backend/` is found.

Currently extracts:

- Rust: `use`, `mod`
- TS/JS: `import`, `require`, with relative path resolution for `./` and `../`
- Python: `import`, `from ... import`
- Go: `import`
- PHP: `use`, `require`, `include`
- Java: `import`
- C#: `using`
- C/C++: `#include`
- Ruby: `require`, `require_relative`

### `bench`

Measures index/search/symbol timings and compares three modes: RepoLens CLI,
a persistent RepoLens MCP server, and `rg` CLI.

```powershell
repolens bench . --query ProjectIndex --symbol ProjectIndex --limit 20
repolens bench . --query ProjectIndex --symbol ProjectIndex --json
```

The report includes build/save/load timings and JSON/binary snapshot sizes.

`search_ms` is an internal call with an already loaded index and the requested
global `--limit`; it must not be compared with a process execution time.
`cli_comparison` (the retained JSON field name) now measures all three modes,
capturing their complete responses. All search every matching line (no limit),
on exactly the indexed files, using
literal case-insensitive search. `--limit` still applies to the separate internal
search and symbol measurements. Index construction/save are setup costs reported
separately; the RepoLens CLI time includes snapshot loading.

One warmup round is discarded, followed by seven rounds with rotating mode
order. The same MCP child process remains alive throughout all eight rounds,
retaining its index. `mcp_startup_ms` reports launch and initialization separately;
`mcp_pid` identifies that process. It is terminated and reaped on success or error.
MCP requests use JSON-RPC over stdio, with a 30-second response timeout.

The text report shows equality status and a table of median, mean, minimum and
maximum latency. JSON retains the raw `repolens_cli_ms` and `rg_cli_ms` arrays,
adds `repolens_mcp_ms`, and provides a `*_summary` object for each mode.
`verified_rounds` counts successful comparisons including the discarded warmup.
The query and debug/release build profile are included. Use a release build for
performance comparisons, for example:

```powershell
cargo build --release
.\target\release\repolens.exe bench . --query ProjectIndex --json
```

All durations retain fractional milliseconds. These are warm-cache measurements,
not cold-start or index-amortization claims. CLI timings include process startup
and complete stdout capture. MCP timing covers request write/flush through
complete response capture; client-side parsing and equality checks are excluded.
Native output formatting is included: CLI text versus MCP JSON. This compares
real usage modes, not isolated search engines. No speed ratio is asserted.
The comparison is valid only when `comparable` is true: normalized paths, line
numbers and line content must agree across all three modes on every pass.
Corpus and snapshot fingerprints must also remain unchanged before/after the
measurement. Any failure clears all timing samples and summaries; the report
retains an explicit reason and any completed verification count. Unicode case-folding can
differ between engines and is deliberately detected rather than assumed equal.
Missing `rg`, command failures, multiline queries and
empty corpora produce an explicit reason, not a successful measurement. Paths
containing colons or newlines are rejected as ambiguous in CLI text output.
The indexed paths are written to a temporary gitignore-format whitelist passed
with `rg --ignore-file`. This keeps command length independent of the file count,
including on Windows. Paths are escaped literally; only indexed files and their
parent directories are admitted. `rg --files --null` verifies the exact selected
file list before and after measurement, outside the timers. The whitelist is
removed on success or error. Each sample still uses one rg process, with directory
traversal and whitelist parsing included in its time; no batching is used.
`rg --no-config --no-ignore --hidden` prevents user configuration and repository
ignore rules from changing that whitelist. Native filtering differences (for
example symlinks not followed) cause an explicit corpus mismatch, not a comparison
over different files. These rg timings include traversal, unlike earlier versions
that supplied individual file arguments.
The former ambiguous `rg_ms` JSON field is replaced by `cli_comparison`.

### `gain`

Summarizes **estimated** context savings for every RepoLens tool: `read`,
`search`, `outline`, `symbol`, `word`, `deps`, `rdeps`, `tree`, `smart`, and
the MCP-only tools (`status`, `snapshot`, `changes`, `edit`, `switch_workspace`).
MCP calls and CLI calls are both logged; a `repolens_bundle` is logged per
operation.

```powershell
repolens gain .                      # this project, all time
repolens gain . --since 7d           # last 7 days (s, m, h, d, w)
repolens gain --all                  # every known project: total, per tool, per project
repolens gain --all --since 7d --format json
```

Each call appends one line to `<project>/.repolens/usage.jsonl` with the tool,
the bytes RepoLens returned, and a "without RepoLens" baseline:

| Tool | Baseline ("without RepoLens") |
| --- | --- |
| `read`, `outline`, `deps`, `smart` | the whole file |
| `search` | the output of the equivalent `rg -n <query>` (all matches, full lines, same glob) |
| `symbol`, `word` | the output of `rg -nw <name>` |
| `rdeps` | the output of `rg -nw <module name>` |
| `tree` | the list of every indexed file (`rg --files`) |
| `status`, `snapshot`, `changes`, `edit`, `switch_workspace` | none: counted, with zero savings |

These are estimates, not measurements: tokens are bytes / 4, and the baseline
models one plausible way to get the same answer without RepoLens. Savings are
counted per call and never go below zero (a call that returns more than its
baseline saves nothing). `--all` reads the usage logs of the projects in
`~/.repolens/registry.json` and of the projects pinned in Codex/Claude configs.
Logs written by older versions (`read` and `smart` only) are still read. Set
`REPOLENS_USAGE=off` to stop logging. If no usage log exists, RepoLens prints a
short message and exits successfully.

### `doctor`

Lists what RepoLens no longer needs, and removes it only with `--fix`:

- indexes (`<project>/.repolens/index.json`, `index.bin`) and registry entries of projects whose folder is gone, or unused for more than `--days` days (90 by default);
- RepoLens MCP entries pinned to such a project in Codex (`config.toml`), Claude Desktop (`claude_desktop_config.json`) and Claude Code (`~/.claude.json`, user and per-project `mcpServers`).

```powershell
repolens doctor                 # report only, changes nothing
repolens doctor --days 30
repolens doctor --fix           # remove; each changed config is backed up first
repolens doctor --format json
```

"Last used" is the latest of the registry date and the modification time of
the project's usage log and index. A project with no recorded activity is never
reported as unused. Before changing a config, `--fix` copies it to
`<file>.bak-YYYYMMDDTHHMMSSZ` next to it; only the stale RepoLens entries are
removed, everything else (other servers, comments, key order) is kept. The
usage log (`usage.jsonl`) is kept so `gain` history survives. The global entry
(`repolens mcp` without a folder) is never removed. A config that cannot be
parsed is reported and left untouched.

To run the report automatically, start the server with `repolens mcp
--doctor-on-start` (or set `REPOLENS_DOCTOR_ON_START=1`): it runs `doctor`
without `--fix` in the background and appends the result to
`~/.repolens/logs/mcp.log` (one summary line also goes to stderr).

RepoLens keeps its own global files in `~/.repolens` (override with
`REPOLENS_HOME`): `registry.json` (projects and last use) and `logs/`. The
per-project index format is unchanged.

### `self-update`

Updates the installed `repolens` binary through the official installer.

```powershell
repolens self-update
repolens self-update --version latest
```

The replacement is started in the background after the current `repolens` process exits, so the running binary is not overwritten in-place.

### `edit`

Applies a guarded line edit and immediately rebuilds `.repolens/index.json`.

The current file hash is required. Get it from `tree`, `.repolens/index.json`, or MCP `repolens_tree`.

```powershell
repolens edit src/main.rs . --op replace --start 10 --end 12 --content "new text`n" --hash <current_hash>
repolens edit src/main.rs . --op insert --start 20 --content "inserted line`n" --hash <current_hash>
repolens edit src/main.rs . --op delete --start 30 --end 35 --hash <current_hash>
```

Safety rules:

- refuses missing or stale hashes;
- refuses path traversal;
- refuses sensitive paths unless `allow_sensitive = true`;
- refuses edits to RepoLens internal files under `.repolens`;
- refuses non-UTF-8 files;
- serializes RepoLens edits per repository with an OS lock, then checks the current hash;
- writes through a unique temp file and atomic replacement without overwriting existing temp siblings;
- reindexes immediately after write.

Appending a line after an unterminated last line adds a line separator, preserving CRLF when present. Other editors do not participate in the RepoLens edit lock.
Inserted or replacement content without a final newline is separated from any following source line. Editing an excluded file leaves it excluded from the index. Older index semantics are rebuilt automatically when loaded.

### `mcp`

Starts the MCP stdio server.

```powershell
repolens mcp                      # global: one server for every project
repolens mcp .                    # pinned to one repository
repolens mcp --doctor-on-start    # also log a doctor report at startup
```

Without a folder, the project comes from the client's working folder or from
each call's `root` argument, and is indexed on first use (see
[Use With AI Agents](#use-with-ai-agents-)).

### `serve`

Starts the localhost HTTP API. Non-loopback hosts are refused.

```powershell
repolens serve .
repolens serve . --host 127.0.0.1 --port 4177
```

Routes:

- `GET /`
- `GET /status`
- `GET /snapshot`
- `GET /tree?limit=200`
- `GET /search?q=ProjectIndex&limit=20`
- `GET /word?q=ProjectIndex&limit=20`
- `GET /read?path=src/main.rs&lines=1-40`
- `GET /outline?path=src/main.rs`
- `GET /symbol?q=ProjectIndex&limit=20`
- `GET /deps?path=src/main.rs`
- `GET /rdeps?path=src/main.rs`
- `GET /changes`
- `POST /edit`

`/outline`, `/deps` and `/rdeps` answer 400 with the reason when the file is not indexed.

### `snapshot`

Prints `.repolens/index.json` metadata.

```powershell
repolens snapshot .
```

### `watch`, `changes`, `hot`

`watch` keeps `.repolens/index.json` fresh and writes `.repolens/changes.json`. Modified, created, and removed files are applied incrementally when possible.

```powershell
repolens watch .
repolens watch . --poll --interval-ms 1000
repolens changes .
repolens hot . --limit 10
```

The MCP and HTTP servers also record the changes they see while running, latest first, and return whichever record is more recent.

`changes` returns the latest watcher sequence and changed paths. `hot` prints only the most recent changed paths.

### `init`

Writes MCP configuration for supported clients. `enable` is an explicit alias for the same operation.

```powershell
repolens init --target all               # one global entry per client
repolens init --target codex
repolens init --target claude
repolens init --target cursor
repolens init . --target codex --pin     # one entry pinned to this repository
repolens enable --target codex
```

Current targets:

- Codex: `$CODEX_HOME/config.toml` when `CODEX_HOME` is nonempty, otherwise `~/.codex/config.toml`
- Claude Desktop:
  - Windows: `%APPDATA%\Claude\claude_desktop_config.json`
  - macOS/Linux fallback: `~/Library/Application Support/Claude/claude_desktop_config.json`
- Cursor: `~/.cursor/mcp.json`

By default `init` registers the current `repolens` executable once per client:

```toml
[mcp_servers.repolens]
command = "C:\\Users\\me\\bin\\repolens.exe"
args = ["mcp"]
enabled = true
```

For Claude Desktop and Cursor the entry is `mcpServers.repolens` with
`"args": ["mcp"]`. Running the global `init --target codex` replaces the
per-project Codex entries written by older versions (their settings are carried
over to the global entry). Unrelated MCP servers, comments, and formatting in
`config.toml` are preserved. Before any change, `init`, `enable` and `disable` copy the file to `<file>.bak-YYYYMMDDTHHMMSSZ` next to it, so earlier backups are never overwritten; a run that changes nothing writes no backup.

With `--pin`, `init` keeps the previous behavior: `repolens mcp <repo-root>`,
one stable `repolens_<project>_<hash>` entry per repository in Codex, and the
initialized repository for Claude Desktop and Cursor. Example with two pinned
repositories:

```toml
[mcp_servers.repolens_github_project_a_718d9cf2]
command = "C:\\Users\\me\\bin\\repolens.exe"
args = ["mcp", "D:\\Github\\project-a"]

[mcp_servers.repolens_github_project_b_f4a29a11]
command = "C:\\Users\\me\\bin\\repolens.exe"
args = ["mcp", "D:\\Github\\project-b"]
```

### `enable`, `disable`, `mcp-status`

Manages RepoLens MCP registration without installing or uninstalling the binary.

`enable` also reactivates a disabled Codex entry while preserving its tool permissions and other settings. `mcp-status` counts only enabled Codex registrations.

```powershell
repolens enable . --target all
repolens mcp-status --target all
repolens disable --target all
```

`disable` removes only RepoLens:

- Codex: removes the global entry and every pinned RepoLens project entry
- Claude Desktop/Cursor: removes `mcpServers.repolens`

Existing unrelated MCP servers are kept.

## MCP Tools 🤖

Large `repolens_search` requests (limit at least 1024, at least 8 candidate
files totaling at least 256 KiB according to index metadata) scan files in parallel
using the persistent process's Rayon pool. Results
are merged in the original candidate order before applying the global limit.
Small searches and CLI searches remain sequential. Source files are read on each
request; no result/content cache is introduced. Search responses use compact JSON
inside their MCP text block, with unchanged fields and Unicode matching semantics.
Direct search calls serialize typed hits without an intermediate JSON object tree;
bundle calls retain their structured result. Both share search validation and
restore the previous active workspace on errors.
The stdio server buffers serialization writes in 64 KiB chunks and flushes after
each complete response, reducing small pipe writes without delaying responses.

Implemented tools:

- `repolens_status`
- `repolens_switch_workspace`
- `repolens_snapshot`
- `repolens_tree`
- `repolens_search`
- `repolens_word`
- `repolens_read`
- `repolens_outline`
- `repolens_symbol`
- `repolens_deps`
- `repolens_rdeps`
- `repolens_edit`
- `repolens_changes`
- `repolens_bundle`

All MCP tools accept an optional `workspaceRoot` argument (or `root` alias). When provided, RepoLens loads that repository index on demand (building it if needed), caches it in the running MCP process (up to 16 projects), and makes it the active root for subsequent calls. This lets a long-lived agent session hot-switch between repositories without restarting the AI client. `repolens_status` reports `mode`: `global` or `pinned`.

In global mode (`repolens mcp` without a folder) any project folder can be opened this way, except a drive root or the home folder; a sub-folder resolves to its repository. Sensitive files stay blocked. When the server is pinned (`repolens mcp <root>`), or with `REPOLENS_MCP_STRICT=1`, hot-switch roots must be explicitly allowed: the initial MCP root, RepoLens roots registered in Codex config via `repolens init . --target codex --pin`, and extra roots listed in `REPOLENS_MCP_ROOTS` separated by semicolons. Running MCP servers reload the Codex registrations before switching workspaces and when reporting status, so a newly registered project becomes available without restarting the AI client.

Example JSON-RPC call:

```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"repolens_status","arguments":{}}}
```

Hot-switch to another workspace:

```json
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"repolens_switch_workspace","arguments":{"workspaceRoot":"D:\\Github\\DataBloom"}}}
```

Call one tool against a specific workspace:

```json
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"repolens_search","arguments":{"workspaceRoot":"D:\\Github\\DataBloom","query":"askLmStudioAssistant","limit":5}}}
```

Bundle example:

```json
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"repolens_bundle","arguments":{"ops":[{"tool":"repolens_status","arguments":{}},{"tool":"repolens_search","arguments":{"query":"ProjectIndex","limit":3}}]}}}
```

If `workspaceRoot` is passed to `repolens_bundle`, nested ops inherit it unless an op supplies its own `workspaceRoot`. A bundle accepts at most 10 operations; larger bundles, and bundles containing an edit, are rejected before any operation runs. Each entry of the answer holds either a `result` or an `error`: a failed operation does not affect the others.

## Configuration ⚙️

RepoLens reads `.repolensrc.toml` from the repository root when present.

Example:

```toml
max_file_size = "1mb"
allow_sensitive = false
include_hidden = false
```

Defaults:

- `max_file_size = "1mb"`
- `allow_sensitive = false`
- `include_hidden = false`

By default RepoLens follows `rg`-like repository filtering: `.gitignore`, git excludes, global gitignore, and hidden files are respected. Set `include_hidden = true` only when hidden project files such as `.github` or `.vscode` must be indexed.
Changes to these RepoLens configuration options invalidate older snapshots and refresh running MCP/HTTP indexes on the next request.

An example file is included:

```powershell
copy .repolensrc.example.toml .repolensrc.toml
```

## Safety Defaults 🔐

RepoLens skips heavy or generated folders:

- `.git`
- `.repolens`
- `node_modules`
- `target`
- `dist`
- `build`
- `.next`
- `.cache`
- `.venv`
- `__pycache__`

RepoLens blocks sensitive names by default:

- `.env`
- `.env.*`
- `*.pem`
- `*.key`
- `id_rsa`
- `id_ed25519`
- `credentials*`
- `secrets*`

Set `allow_sensitive = true` only for controlled local testing.

Revoking `allow_sensitive` also applies to existing snapshots and running MCP/HTTP servers. Search checks the current policy before reading sensitive files.

## Development 🧪

```powershell
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
```

Current test coverage includes:

- path safety
- scanner and `.gitignore`
- binary detection
- config parsing
- word/trigram extraction
- symbol extraction
- dependency extraction
- TS/JS relative dependency resolution
- forward/reverse dependency graph
- watcher state tracking
- HTTP loopback guard
- snapshot save/load
- binary snapshot save/load
- MCP request handling

## Roadmap 🗺️

Next planned work:

- perf report for large repositories.

Longer term:

- More robust MCP auto-config variants.
