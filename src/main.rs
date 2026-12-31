mod bench;
mod cli;
mod config;
mod deps;
mod doctor;
mod edit;
mod embedded;
mod freshness;
mod http;
mod index;
mod init;
mod mcp;
mod metrics;
mod pathing;
mod read;
mod registry;
mod resolve;
mod scanner;
mod search;
mod security;
mod self_update;
mod smart;
mod snapshot;
mod symbols;
mod tests_aware;
mod usage;
mod watcher;

use anyhow::Result;
use clap::Parser;
use cli::{Cli, Command};
use metrics::{Baseline, CallDetails};

/// Prints a CLI result and records it in the project's usage log.
fn emit(
    index: &index::ProjectIndex,
    tool: &str,
    baseline: Baseline<'_>,
    details: CallDetails<'_>,
    output: String,
) {
    print!("{output}");
    metrics::record(index, "cli", tool, baseline, output.len(), details);
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Index { root } => {
            let index = index::ProjectIndex::build(&root)?;
            snapshot::save(&index)?;
            println!("indexed {} files", index.files.len());
        }
        Command::Tree { root } => {
            let index = snapshot::load_fresh(&root)?;
            let output = index
                .files
                .iter()
                .map(|file| {
                    format!(
                        "{}\t{} lines\t{} bytes\tindexed {}\n",
                        file.path,
                        file.lines,
                        file.bytes,
                        usage::format_unix_ms(file.indexed_at_ms)
                    )
                })
                .collect();
            emit(
                &index,
                "tree",
                Baseline::FileList,
                CallDetails::default(),
                output,
            );
        }
        Command::Status { root, file } => {
            let mut index = snapshot::load_fresh(&root)?;
            if let Some(path) = file {
                let status = freshness::file_status(&mut index, &path)?;
                println!("{}", serde_json::to_string_pretty(&status)?);
                return Ok(());
            }
            println!("root: {}", index.root);
            println!("files: {}", index.files.len());
            println!("words: {}", index.words.len());
            println!("trigrams: {}", index.trigrams.len());
            println!("symbols: {}", index.symbols.len());
            println!("symbol names: {}", index.symbols_by_name.len());
            println!("deps files: {}", index.deps.len());
            if let Some(at) = index.indexed_at_ms() {
                println!("last indexed: {}", usage::format_unix_ms(at));
            }
        }
        Command::Snapshot { root } => {
            let index = snapshot::load_or_build(&root)?;
            snapshot::print_info(&index);
        }
        Command::Search {
            query,
            root,
            limit,
            glob,
            raw,
        } => {
            let index = snapshot::load_fresh(&root)?;
            let options = search::SearchOptions {
                glob: glob.clone(),
                raw,
            };
            let (output, approximate) = search::render_search(&index, &query, limit, &options)?;
            if approximate {
                eprintln!(
                    "repolens: no exact match for {query:?}; showing where all its words appear"
                );
            }
            let baseline = Baseline::Grep {
                query: &query,
                glob: glob.as_deref(),
                whole_word: false,
            };
            emit(&index, "search", baseline, CallDetails::default(), output);
        }
        Command::Word { word, root, limit } => {
            let index = snapshot::load_fresh(&root)?;
            let output = search::render_word(&index, &word, limit);
            let baseline = Baseline::Grep {
                query: &word,
                glob: None,
                whole_word: true,
            };
            emit(&index, "word", baseline, CallDetails::default(), output);
        }
        Command::Read {
            path,
            root,
            lines,
            level,
            max_bytes,
            hash,
        } => {
            read::read(
                &root,
                &path,
                lines.as_deref(),
                level,
                max_bytes,
                hash.as_deref(),
            )?;
        }
        Command::Smart { path, root } => {
            smart::print(&root, &path)?;
        }
        Command::TestsAware { root } => {
            tests_aware::print(&root)?;
        }
        Command::Gain {
            root,
            format,
            all,
            since,
        } => {
            usage::print_gain(&usage::GainOptions {
                root: &root,
                all,
                since: since.as_deref(),
                format,
            })?;
        }
        Command::Doctor { fix, days, format } => {
            let report = doctor::run(
                &doctor::DoctorPaths::default(),
                days,
                fix,
                registry::unix_now(),
            )?;
            doctor::print(&report, format)?;
        }
        Command::SelfUpdate {
            version,
            install_dir,
        } => {
            self_update::run(&version, install_dir)?;
        }
        Command::Mcp {
            root,
            doctor_on_start,
        } => {
            mcp::serve(root.as_deref(), mcp::ServeOptions { doctor_on_start })?;
        }
        Command::Serve { root, host, port } => {
            http::serve(&root, &host, port)?;
        }
        Command::Outline { path, root, all } => {
            let mut index = snapshot::load_fresh(&root)?;
            let path = freshness::require_indexed(&mut index, &path)?;
            let output = symbols::render_outline(&index, &path, all);
            let details = CallDetails {
                file: Some(&path),
                ..CallDetails::default()
            };
            emit(
                &index,
                "outline",
                Baseline::FullFile(&path),
                details,
                output,
            );
        }
        Command::Symbol { name, root, limit } => {
            let index = snapshot::load_fresh(&root)?;
            let output = symbols::render_symbols(&index, &name, limit);
            let baseline = Baseline::Grep {
                query: &name,
                glob: None,
                whole_word: true,
            };
            emit(&index, "symbol", baseline, CallDetails::default(), output);
        }
        Command::Deps { path, root } => {
            let mut index = snapshot::load_fresh(&root)?;
            let path = freshness::require_indexed(&mut index, &path)?;
            let output = deps::render_deps(&index, &path);
            let details = CallDetails {
                file: Some(&path),
                ..CallDetails::default()
            };
            emit(&index, "deps", Baseline::FullFile(&path), details, output);
        }
        Command::Rdeps { path, root } => {
            let mut index = snapshot::load_fresh(&root)?;
            let path = freshness::require_indexed(&mut index, &path)?;
            let output = deps::render_reverse_deps(&index, &path);
            let details = CallDetails {
                file: Some(&path),
                ..CallDetails::default()
            };
            let baseline = Baseline::Grep {
                query: metrics::module_name(&path),
                glob: None,
                whole_word: true,
            };
            emit(&index, "rdeps", baseline, details, output);
        }
        Command::Bench {
            root,
            query,
            symbol,
            limit,
            json,
        } => {
            bench::run(&root, &query, &symbol, limit, json)?;
        }
        Command::Edit {
            path,
            root,
            op,
            start,
            end,
            content,
            hash,
        } => {
            let result = edit::apply(&root, &path, op, start, end, content.as_deref(), &hash)?;
            println!("path: {}", result.path);
            println!("hash: {}", result.hash);
            println!("lines: {}", result.lines);
        }
        Command::Init { target, root, pin } => {
            init::enable(target, &root, pin)?;
        }
        Command::Enable { target, root, pin } => {
            init::enable(target, &root, pin)?;
        }
        Command::Disable { target } => {
            init::disable(target)?;
        }
        Command::McpStatus { target } => {
            init::status(target)?;
        }
        Command::Watch {
            root,
            poll,
            interval_ms,
        } => {
            watcher::watch(&root, poll, interval_ms)?;
        }
        Command::Changes { root } => {
            watcher::print_changes(&root)?;
        }
        Command::Hot { root, limit } => {
            watcher::print_hot(&root, limit)?;
        }
    }

    Ok(())
}
