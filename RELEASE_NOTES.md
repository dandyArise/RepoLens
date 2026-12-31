# RepoLens v0.1.28

- **Vue, Svelte, Astro and HTML files have an outline.** It lists the component, its sections, the symbols of its scripts and the components used in its markup. `symbol` finds a component by its file name.
- **Dependencies between components are visible.** `deps` and `rdeps` follow the imports of these files, script and style `src`, and components used without an import. TypeScript imports written `./x.js` find `x.ts`. Python absolute imports are also looked up from the folders above the file.
- **Search helps when nothing matches.** Files named after the query are listed, then approximate results, marked as such.
- **Index freshness is visible.** `status` and `tree` give indexing times, `status --file` (MCP: `path`) explains one file, and `repolens_changes` now lists the changes seen by the MCP server.
- **Command-line queries no longer use an outdated saved index.** They take in changed files first.
- `outline`, `deps` and `rdeps` return an error with the reason for a file that is not indexed, instead of an empty list.
- Exported constants appear in TypeScript and JavaScript outlines, and `const a = 1, b = 2` lists both names.

Indexes are rebuilt automatically on first use.

# RepoLens v0.1.27

The MCP server uses about a third of the memory. Private memory of one server after loading a project (Windows, peak while loading in brackets):

| Project | v0.1.26 | v0.1.27, first server | v0.1.27, next servers |
|---|---|---|---|
| llama.cpp (4,900 files) | 426 MB (770) | 140 MB (639) | 123 MB (123) |
| ComfyUI (1,300 files) | 189 MB (291) | 72 MB (239) | 63 MB (66) |

- **An index is built once, then shared.** The server saves the index it builds in `.repolens/index.bin` and the next servers load it. `.repolens/.gitignore` keeps that folder out of git.
- **Memory used while building is given back**, on the first call and after a large change.
- **A project is loaded once**, not twice, on its first call.
- **Unused projects leave memory** after 10 minutes without a call (`REPOLENS_IDLE_SECS`, `0` to never drop them). A server keeps at most 4 projects instead of 16. The next call loads the project again and picks up changes made meanwhile.
- **Fixed a rare freeze on Windows** when a project stops being watched while files are still changing (`notify` 8.2.2).
- Minified files no longer cause repeated full rebuilds.

# RepoLens v0.1.26

Four fixes found by reviewing real usage history.

- **`rdeps` and `deps` follow aliases and Rust modules.** TypeScript/JavaScript imports resolve through `paths` and `baseUrl` of the nearest `tsconfig.json` or `jsconfig.json` (`extends` included). Rust resolves `mod x;`, `use` trees, inline `crate::`/`super::` paths and the library crates of the same repository. Imports placed after JSX are no longer lost. These cases used to return an empty list. Grouped Rust `use` statements are now listed one path per line by `deps`.
- **`read` with both `lines` and `max_bytes` returns the requested lines.** The cap now counts from the first requested line instead of the start of the file.
- **`repolens_bundle` survives a failed operation.** Each entry holds a `result` or an `error`. Bundles containing an edit are still refused before anything runs. When a file is missing, `repolens_read` suggests indexed files with the same name.
- **An unreadable folder or file no longer blocks a project.** It is skipped with a warning on stderr.
- Search results come in the same order on every file system.

Indexes are rebuilt automatically on first use.

# RepoLens v0.1.25

## One global MCP server for every project

- `repolens mcp` without a folder serves every project. The project comes from the `root` (or `workspaceRoot`) argument of each tool call, else the previous call, else the folder the client starts the server in (nearest `.git`, `.repolens`, ... then `Cargo.toml`, `package.json`, ...). A sub-folder resolves to its repository, a project is indexed on first use, and a drive root or the home folder is never indexed.
- `repolens init --target all` now writes a single `repolens` entry per client (`args = ["mcp"]`). For Codex it replaces the per-project `repolens_<project>_<hash>` entries and keeps their settings (timeouts, tool approvals). `--pin` keeps the previous one-entry-per-project form; `REPOLENS_MCP_STRICT=1` restores the allowlist-only server. For Claude Code: `claude mcp add --scope user repolens -- repolens mcp`.
- `repolens_status` reports `mode`: `global` or `pinned`.

## Usage metrics for every tool

- Every MCP and CLI call is logged (read, search, outline, symbol, word, deps, rdeps, tree, smart, status, ...), with the bytes returned and a modeled "without RepoLens" baseline: whole file for read/outline/deps, equivalent `rg -n`/`rg -nw` output for search/symbol/word/rdeps, file list for tree, none for status-like tools. Bundles are logged per operation.
- `repolens gain` reports per tool and per baseline; `--all` covers every known project (total, per tool, per project) and `--since 7d` filters by date. Output states that numbers are estimates (tokens = bytes / 4). Older logs are still read; `REPOLENS_USAGE=off` disables logging.

## `repolens doctor`

- `repolens doctor [--days 90] [--format json]` lists indexes and Codex, Claude Desktop and Claude Code (`~/.claude.json`) RepoLens entries whose folder is gone or unused for N days. `--fix` removes them after a timestamped backup of each changed config; usage history is kept and the global entry is never removed.
- `repolens mcp --doctor-on-start` (or `REPOLENS_DOCTOR_ON_START=1`) writes a report-only run to `~/.repolens/logs/mcp.log`.

## Safer config writes

- `init`, `enable` and `disable` back up a config to `<file>.bak-YYYYMMDDTHHMMSSZ` before changing it, instead of overwriting a single `.bak`. A run that changes nothing writes no backup. JSON configs keep their key order.

## Compatibility

- The per-project index format is unchanged; no migration. A new `~/.repolens/registry.json` (override with `REPOLENS_HOME`) records when each project was used.

# RepoLens v0.1.24

This release includes all improvements since v0.1.22. The v0.1.23 tag did not produce a release because GitHub retired the macOS 14 runner; macOS ARM64 builds now use macOS 15.

## Automatic MCP index updates

- Cached MCP workspaces now watch file changes and apply queued updates before tool calls. Creation, modification, deletion and renames no longer require a manual index command.
- Startup reconciles changes made while the server was stopped. Ignore-rule changes, directory events and polling use conservative reconciliation; native watcher failures fall back to polling.
- Isolated file events update only affected files, with a targeted traversal that preserves the full scanner's ignore, hidden-file, sensitive-path, symlink and size policies.
- Watchers are released when cached workspaces are evicted or access is revoked. MCP updates stay in memory and do not rewrite snapshots.
- Filesystem notifications are asynchronous: a call issued immediately after a write can precede notification delivery. Inherited ignore rules and polling are checked on requests at two-second intervals.

## Faster persistent MCP search

- Buffer JSON-RPC output and serialize search hits directly as compact JSON.
- Parallelize large searches while retaining deterministic ordering and result limits. Small searches keep the sequential path.
- Reduce repeated allocations during case-insensitive line matching while preserving Unicode behavior.

## Comparable three-mode benchmarks

- Compare CLI, persistent MCP and ripgrep over the exact same indexed file set and all matching lines.
- Validate normalized results during warmup and every measured round; reject comparisons if the corpus or snapshots change.
- Report seven rotating-order timing samples, summaries, persistent MCP startup and validation status.
- Use a temporary ripgrep whitelist instead of a long file argument list, avoiding Windows command-line length limits.

## Local validation and performance

The local Windows test suite passed 160 tests. On a ComfyUI corpus of 1,226 indexed files, all seven benchmark queries matched ripgrep. These are local measurements, not cross-platform performance guarantees.

For a 56-byte Python probe, seven measured create/modify/delete cycles after warmup produced the following median first-search times. Both versions were measured on the same machine; the MCP process remained alive and no manual indexing was performed.

| Operation | Previous automatic updates | Optimized updates | ripgrep |
| --- | ---: | ---: | ---: |
| Create | 100.71 ms | 26.52 ms | 41.66 ms |
| Modify (same length) | 100.51 ms | 27.32 ms | 41.09 ms |
| Delete | 72.99 ms | 22.22 ms | 43.44 ms |

All 21 optimized first responses matched ripgrep. Subsequent unchanged MCP searches took approximately 1.2–1.4 ms. Large batches and directory or ignore-rule changes can still require full reconciliation.

## Upgrade

Install the archive for your platform using the existing installer or replace the executable. Restart MCP clients after upgrading so existing processes load the new binary. Archives are provided for Windows x64, Linux x64/ARM64 and macOS Intel/ARM64, with SHA-256 checksums.
