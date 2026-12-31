use std::path::PathBuf;

use camino::Utf8PathBuf;
use clap::{Parser, Subcommand, ValueEnum};

use crate::read::ReadLevel;
use crate::usage::GainFormat;

#[derive(Parser)]
#[command(name = "repolens")]
#[command(version)]
#[command(about = "Fast local codebase index for agents")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Build (or rebuild) the index for a repository
    Index {
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
    },
    /// List indexed files
    Tree {
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
    },
    /// Show index statistics (files, words, symbols, deps) and its last update
    Status {
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Report one file instead: whether and when it was indexed, or why it is not
        #[arg(long)]
        file: Option<Utf8PathBuf>,
    },
    /// Show the saved index files on disk (paths, sizes, format version)
    Snapshot {
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
    },
    /// Case-insensitive text search; code ranks before docs and data, long lines are clipped
    Search {
        /// Text to find
        query: String,
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Maximum number of matching lines
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
        /// Only search paths matching this glob (e.g. '*.py', 'src/**/*.rs')
        #[arg(short, long)]
        glob: Option<String>,
        /// Index order and full lines, no ranking or clipping (byte-exact with rg)
        #[arg(long)]
        raw: bool,
    },
    /// List files containing an exact identifier word
    Word {
        /// Identifier to find
        word: String,
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Maximum number of files
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
    },
    /// Read a file, optionally compacted, with a hash for later safe edits
    Read {
        /// File path, relative to the root
        path: Utf8PathBuf,
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Line range to read, e.g. 10-40
        #[arg(long)]
        lines: Option<String>,
        /// normal = full text; compact/aggressive = condensed around symbols
        #[arg(short, long, value_enum, default_value_t = ReadLevel::Normal)]
        level: ReadLevel,
        /// Stop after this many bytes
        #[arg(long)]
        max_bytes: Option<usize>,
        /// Fail unless the file still has this content hash
        #[arg(long)]
        hash: Option<String>,
    },
    /// JSON summary of a file: symbol counts and structure, without its full text
    Smart {
        /// File path, relative to the root
        path: Utf8PathBuf,
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
    },
    /// Detect test files and frameworks; count assertions, fixtures and mocks (JSON)
    #[command(name = "tests-aware")]
    TestsAware {
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
    },
    /// Report estimated tokens/bytes saved by RepoLens, per tool (estimates: bytes / 4)
    Gain {
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Output format
        #[arg(long, value_enum, default_value_t = GainFormat::Text)]
        format: GainFormat,
        /// Every known project (registry and agent configs): total, per tool and per project
        #[arg(long)]
        all: bool,
        /// Only events newer than this duration, e.g. 7d, 24h, 30m, 2w
        #[arg(long)]
        since: Option<String>,
    },
    /// List indexes and agent config entries whose folder is gone or unused; remove them with --fix
    Doctor {
        /// Remove the listed entries (each changed config is backed up first, with a timestamp)
        #[arg(long)]
        fix: bool,
        /// A project unused for more than this many days is reported
        #[arg(long, default_value_t = crate::doctor::DEFAULT_UNUSED_DAYS)]
        days: u64,
        /// Output format
        #[arg(long, value_enum, default_value_t = GainFormat::Text)]
        format: GainFormat,
    },
    /// Download and install a released version of repolens
    #[command(name = "self-update")]
    SelfUpdate {
        /// Version to install
        #[arg(long, default_value = "latest")]
        version: String,
        /// Where to install the binary
        #[arg(long)]
        install_dir: Option<PathBuf>,
    },
    /// Run the MCP server on stdio
    Mcp {
        /// Pin the server to one repository. Without it, one global server
        /// serves every project: detected from the working folder or the
        /// `root` argument of each tool call, indexed on first use.
        root: Option<PathBuf>,
        /// Run `doctor` (report only) at startup and write it to ~/.repolens/logs/mcp.log
        #[arg(long)]
        doctor_on_start: bool,
    },
    /// Run the local HTTP API and web UI
    Serve {
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Address to bind
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// Port to bind
        #[arg(long, default_value_t = 4177)]
        port: u16,
    },
    /// List the symbols of a file (local variables hidden unless --all)
    Outline {
        /// File path, relative to the root
        path: Utf8PathBuf,
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Include variables nested in functions and methods
        #[arg(short, long)]
        all: bool,
    },
    /// Find symbol definitions by name
    Symbol {
        /// Symbol name (case-insensitive)
        name: String,
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Maximum number of symbols
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
    },
    /// List the imports of a file
    Deps {
        /// File path, relative to the root
        path: Utf8PathBuf,
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
    },
    /// List the files that import a file
    Rdeps {
        /// File path, relative to the root
        path: Utf8PathBuf,
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
    },
    /// Benchmark index, search and symbol lookups (and compare with rg)
    Bench {
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Text query to benchmark
        #[arg(long, default_value = "ProjectIndex")]
        query: String,
        /// Symbol to benchmark
        #[arg(long, default_value = "ProjectIndex")]
        symbol: String,
        /// Result limit
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
        /// Print the report as JSON
        #[arg(long)]
        json: bool,
    },
    /// Edit lines of a file, guarded by its content hash
    Edit {
        /// File path, relative to the root
        path: Utf8PathBuf,
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Edit operation
        #[arg(long, value_enum)]
        op: EditOpArg,
        /// First line (1-based)
        #[arg(long)]
        start: usize,
        /// Last line, inclusive (defaults to start)
        #[arg(long)]
        end: Option<usize>,
        /// New text for replace/insert
        #[arg(long)]
        content: Option<String>,
        /// Current content hash of the file (from read)
        #[arg(long)]
        hash: String,
    },
    /// Register the RepoLens MCP server in agent configs (keeps others, writes a timestamped .bak-* copy first)
    Init {
        /// Which agent to configure
        #[arg(long, value_enum, default_value_t = InitTargetArg::All)]
        target: InitTargetArg,
        /// Repository root (only used with --pin)
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Register one entry pinned to this repository instead of the single global entry
        #[arg(long)]
        pin: bool,
    },
    /// Same as init: register the RepoLens MCP server in agent configs
    Enable {
        /// Which agent to configure
        #[arg(long, value_enum, default_value_t = InitTargetArg::All)]
        target: InitTargetArg,
        /// Repository root (only used with --pin)
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Register one entry pinned to this repository instead of the single global entry
        #[arg(long)]
        pin: bool,
    },
    /// Remove the RepoLens MCP server from agent configs
    Disable {
        /// Which agent to configure
        #[arg(long, value_enum, default_value_t = InitTargetArg::All)]
        target: InitTargetArg,
    },
    /// Show where the RepoLens MCP server is registered
    McpStatus {
        /// Which agent to inspect
        #[arg(long, value_enum, default_value_t = InitTargetArg::All)]
        target: InitTargetArg,
    },
    /// Keep the index up to date as files change
    Watch {
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Poll instead of using file-system events
        #[arg(long)]
        poll: bool,
        /// Polling interval in milliseconds
        #[arg(long, default_value_t = 1000)]
        interval_ms: u64,
    },
    /// Print the file changes recorded by `watch`
    Changes {
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
    },
    /// List the most recently changed files recorded by `watch`
    Hot {
        /// Repository root
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Maximum number of files
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
    },
}

#[derive(Copy, Clone, Debug, ValueEnum)]
pub enum EditOpArg {
    Replace,
    Insert,
    Delete,
}

#[derive(Copy, Clone, Debug, ValueEnum, PartialEq, Eq)]
pub enum InitTargetArg {
    All,
    Codex,
    Claude,
    Cursor,
}
