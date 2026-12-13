//! Per-call usage metrics: what RepoLens returned versus a realistic
//! "without RepoLens" baseline. All numbers are estimates (tokens = bytes / 4).

use camino::Utf8Path;

use crate::index::ProjectIndex;
use crate::pathing::resolve_in_root;
use crate::search;
use crate::usage::{self, UsageInput};

/// What an agent would have received for the same question without RepoLens.
#[derive(Debug, Clone, Copy)]
pub enum Baseline<'a> {
    /// Reading the whole file (read, outline, deps).
    FullFile(&'a Utf8Path),
    /// Output of an equivalent `rg -n` (or `rg -nw`) over the project.
    Grep {
        query: &'a str,
        glob: Option<&'a str>,
        whole_word: bool,
    },
    /// Listing every project file (`rg --files`).
    FileList,
    /// Nothing comparable (status, snapshot, changes, edit, switch): counted, no savings.
    None,
}

impl Baseline<'_> {
    pub fn label(&self) -> &'static str {
        match self {
            Self::FullFile(_) => "full_file",
            Self::Grep { .. } => "grep_equivalent",
            Self::FileList => "file_list",
            Self::None => "none",
        }
    }
}

/// Bytes of the baseline for this call. Falls back to `bytes_out` (no
/// savings) when the baseline cannot be measured.
pub fn baseline_bytes(index: &ProjectIndex, baseline: &Baseline<'_>, bytes_out: usize) -> usize {
    match baseline {
        Baseline::FullFile(path) => full_file_bytes(index, path).unwrap_or(bytes_out),
        Baseline::Grep {
            query,
            glob,
            whole_word,
        } => search::grep_equivalent_bytes(index, query, *glob, *whole_word),
        Baseline::FileList => index
            .files
            .iter()
            .map(|file| file.path.as_str().len() + 1)
            .sum(),
        Baseline::None => bytes_out,
    }
}

fn full_file_bytes(index: &ProjectIndex, path: &Utf8Path) -> Option<usize> {
    if let Some(file) = index.file_by_path(&path.to_path_buf()) {
        return usize::try_from(file.bytes).ok();
    }
    let (target, _) = resolve_in_root(&index.root, path).ok()?;
    usize::try_from(std::fs::metadata(target).ok()?.len()).ok()
}

/// Optional details recorded alongside a call.
#[derive(Debug, Default, Clone, Copy)]
pub struct CallDetails<'a> {
    pub file: Option<&'a Utf8Path>,
    pub level: Option<&'a str>,
    pub savings_source: Option<&'a str>,
}

/// Appends one usage event for `tool` (without the `repolens_` prefix).
pub fn record(
    index: &ProjectIndex,
    mode: &str,
    tool: &str,
    baseline: Baseline<'_>,
    bytes_out: usize,
    details: CallDetails<'_>,
) {
    if !usage::usage_enabled() {
        return;
    }
    let tool = tool.strip_prefix("repolens_").unwrap_or(tool);
    let bytes_raw = baseline_bytes(index, &baseline, bytes_out);
    usage::log_usage(
        &index.root,
        UsageInput {
            cmd: tool,
            mode,
            file: details.file,
            level: details.level,
            parser: None,
            fallback: None,
            savings_source: Some(details.savings_source.unwrap_or(baseline.label())),
            baseline: Some(baseline.label()),
            bytes_raw,
            bytes_out,
        },
    );
}

/// File stem used to model `rdeps` as a grep for the module name.
pub fn module_name(path: &Utf8Path) -> &str {
    let stem = path.file_stem().unwrap_or(path.as_str());
    match stem {
        "mod" | "index" | "__init__" | "lib" | "main" => {
            path.parent().and_then(Utf8Path::file_name).unwrap_or(stem)
        }
        _ => stem,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use camino::Utf8Path;

    use super::{Baseline, baseline_bytes, module_name};
    use crate::index::ProjectIndex;

    #[test]
    fn baselines_model_whole_files_grep_output_and_file_lists() {
        let dir = tempfile::tempdir().unwrap();
        let body = format!(
            "fn alpha() {{}}\n{}fn beta() {{ alpha(); }}\n",
            "// pad\n".repeat(100)
        );
        fs::write(dir.path().join("a.rs"), &body).unwrap();
        fs::write(dir.path().join("b.rs"), "fn alphabet() {}\n").unwrap();
        let index = ProjectIndex::build(dir.path()).unwrap();

        let file = baseline_bytes(&index, &Baseline::FullFile(Utf8Path::new("a.rs")), 1);
        assert_eq!(file, body.len());

        let grep = |whole_word| {
            baseline_bytes(
                &index,
                &Baseline::Grep {
                    query: "alpha",
                    glob: None,
                    whole_word,
                },
                0,
            )
        };
        // rg -n alpha: "a.rs:1:fn alpha() {}", "a.rs:102:fn beta() { alpha(); }", "b.rs:1:fn alphabet() {}"
        let expected_all = "a.rs:1:fn alpha() {}\n".len()
            + "a.rs:102:fn beta() { alpha(); }\n".len()
            + "b.rs:1:fn alphabet() {}\n".len();
        assert_eq!(grep(false), expected_all);
        assert_eq!(grep(true), expected_all - "b.rs:1:fn alphabet() {}\n".len());

        assert_eq!(
            baseline_bytes(&index, &Baseline::FileList, 0),
            "a.rs\n".len() + "b.rs\n".len()
        );
        assert_eq!(baseline_bytes(&index, &Baseline::None, 77), 77);
        assert_eq!(
            baseline_bytes(&index, &Baseline::FullFile(Utf8Path::new("missing.rs")), 9),
            9
        );
    }

    #[test]
    fn module_names_skip_generic_file_stems() {
        assert_eq!(module_name(Utf8Path::new("src/usage.rs")), "usage");
        assert_eq!(module_name(Utf8Path::new("src/net/mod.rs")), "net");
        assert_eq!(module_name(Utf8Path::new("pkg/__init__.py")), "pkg");
    }
}
