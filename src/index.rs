use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::deps::{self, FileDeps};
use crate::embedded;
use crate::pathing::canonical_utf8;
use crate::resolve;
use crate::scanner;
use crate::search;
use crate::symbols::{self, Symbol};

pub type FileId = u32;
pub type SymbolId = u32;
/// Repository-relative paths are equal regardless of `/` vs `\` separators, so
/// `model/gpt.py` finds a file indexed on Windows as `model\gpt.py`.
pub fn same_path(a: &Utf8Path, b: &Utf8Path) -> bool {
    a == b
        || (a.as_str().len() == b.as_str().len()
            && a.as_str()
                .bytes()
                .zip(b.as_str().bytes())
                .all(|(x, y)| x == y || (matches!(x, b'/' | b'\\') && matches!(y, b'/' | b'\\'))))
}

// Increment when persisted indexing semantics change, even if the layout does not.
pub const INDEX_VERSION: u32 = 12;

#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectIndex {
    pub version: u32,
    pub indexed_config: Config,
    pub root: Utf8PathBuf,
    pub files: Vec<FileEntry>,
    pub words: BTreeMap<String, Vec<FileId>>,
    pub trigrams: BTreeMap<String, Vec<FileId>>,
    #[serde(default)]
    pub symbols: Vec<Symbol>,
    #[serde(default)]
    pub symbols_by_name: BTreeMap<String, Vec<SymbolId>>,
    #[serde(default)]
    pub deps: Vec<FileDeps>,
    #[serde(default)]
    pub deps_forward: BTreeMap<FileId, Vec<FileId>>,
    #[serde(default)]
    pub deps_reverse: BTreeMap<FileId, Vec<FileId>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FileEntry {
    pub id: FileId,
    pub path: Utf8PathBuf,
    pub bytes: u64,
    pub lines: u32,
    pub line_offsets: Vec<u64>,
    pub mtime_ms: u64,
    pub hash: String,
    /// When this content was read into the index.
    #[serde(default)]
    pub indexed_at_ms: u64,
}

struct IndexedFile {
    entry: FileEntry,
    words: BTreeSet<String>,
    trigrams: BTreeSet<String>,
    symbols: Vec<Symbol>,
    deps: Option<FileDeps>,
}

impl ProjectIndex {
    pub fn build(root: &Path) -> Result<Self> {
        let root = canonical_utf8(root)?;
        let config = Config::load(root.as_std_path())?;
        let mut files = Vec::new();
        let mut words: BTreeMap<String, BTreeSet<FileId>> = BTreeMap::new();
        let mut trigrams: BTreeMap<String, BTreeSet<FileId>> = BTreeMap::new();
        let mut symbol_list = Vec::new();
        let mut deps_list = Vec::new();

        let indexed = scanner::source_files(root.as_std_path(), &config)?
            .into_par_iter()
            .enumerate()
            .map(|(id, path)| index_source_file(&root, id as FileId, &path))
            .collect::<Result<Vec<_>>>()?;

        for indexed in indexed.into_iter().flatten() {
            let id = indexed.entry.id;
            for word in indexed.words {
                words.entry(word).or_default().insert(id);
            }
            for trigram in indexed.trigrams {
                trigrams.entry(trigram).or_default().insert(id);
            }
            symbol_list.extend(indexed.symbols);
            if let Some(deps) = indexed.deps {
                deps_list.push(deps);
            }
            files.push(indexed.entry);
        }

        files.sort_by(|a, b| a.path.cmp(&b.path));
        deps::resolve_relative_ts_js_imports(&mut deps_list, &files);
        deps::resolve_python_imports(&mut deps_list, &files);
        resolve::resolve_ts_aliases(&mut deps_list, &files, &root);
        resolve::resolve_rust_imports(&mut deps_list, &files, &root);
        resolve::resolve_component_uses(&mut deps_list, &files);
        let (deps_forward, deps_reverse) = deps::build_graph(&deps_list);
        let symbols_by_name = index_symbols_by_name(&symbol_list);
        Ok(Self {
            version: INDEX_VERSION,
            indexed_config: config,
            root,
            files,
            words: flatten(words),
            trigrams: flatten(trigrams),
            symbols: symbol_list,
            symbols_by_name,
            deps: deps_list,
            deps_forward,
            deps_reverse,
        })
    }

    /// When the index last took in a file.
    pub fn indexed_at_ms(&self) -> Option<u64> {
        self.files.iter().map(|file| file.indexed_at_ms).max()
    }

    pub fn file_by_id(&self, id: FileId) -> Option<&FileEntry> {
        self.files.iter().find(|file| file.id == id)
    }

    pub fn file_by_path(&self, path: &Utf8PathBuf) -> Option<&FileEntry> {
        self.files
            .iter()
            .find(|file| file.path == *path)
            .or_else(|| self.files.iter().find(|file| same_path(&file.path, path)))
    }

    pub fn refresh_file(&mut self, path: &Utf8PathBuf) -> Result<()> {
        self.upsert_file(path)
    }

    pub fn upsert_file(&mut self, path: &Utf8PathBuf) -> Result<()> {
        let config = Config::load(self.root.as_std_path())?;
        let full_path = self.root.join(path);
        if !scanner::is_source_file(self.root.as_std_path(), full_path.as_std_path(), &config)? {
            return self.remove_file(path);
        }
        self.update_file_contents(path)
    }

    // Transient analysis for explicitly requested files; callers never save this index.
    pub fn analyze_explicit_file(&mut self, path: &Utf8PathBuf) -> Result<()> {
        let (target, relative) = crate::pathing::resolve_in_root(&self.root, path)?;
        let config = Config::load(self.root.as_std_path())?;
        if !config.allow_sensitive && crate::security::is_sensitive_path(target.as_std_path()) {
            anyhow::bail!("refusing to analyze sensitive path");
        }
        self.update_file_contents(&relative)
    }

    fn update_file_contents(&mut self, path: &Utf8PathBuf) -> Result<()> {
        let full_path = self.root.join(path);
        let id = self
            .file_by_path(path)
            .map(|file| file.id)
            .unwrap_or_else(|| self.files.iter().map(|file| file.id).max().unwrap_or(0) + 1);
        let bytes = match fs::read(&full_path) {
            Ok(bytes) => bytes,
            Err(error) if scanner::is_denied(&error) => {
                scanner::warn_skipped(&format!("{full_path}: {error}"));
                return self.remove_file(path);
            }
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {full_path}"));
            }
        };
        if scanner::looks_binary(&bytes) || scanner::looks_minified(&bytes) {
            return self.remove_file(path);
        }

        let text = String::from_utf8_lossy(&bytes);
        let metadata =
            fs::metadata(&full_path).with_context(|| format!("failed to stat {path}"))?;
        let next_file = FileEntry {
            id,
            path: path.clone(),
            bytes: bytes.len() as u64,
            lines: text.lines().count() as u32,
            line_offsets: line_offsets(&text),
            mtime_ms: mtime_ms(&metadata),
            hash: blake3::hash(&bytes).to_hex().to_string(),
            indexed_at_ms: now_ms(),
        };

        remove_file_id(&mut self.words, id);
        remove_file_id(&mut self.trigrams, id);
        self.symbols.retain(|symbol| symbol.file_id != id);
        self.deps.retain(|deps| deps.file_id != id);

        for word in search::extract_words(&text) {
            push_unique(self.words.entry(word).or_default(), id);
        }
        for trigram in search::extract_trigrams(&text) {
            push_unique(self.trigrams.entry(trigram).or_default(), id);
        }
        self.symbols.extend(extract_symbols(id, path, &text)?);
        if let Some(file_deps) = extract_deps(id, path, &text)? {
            self.deps.push(file_deps);
        }

        if let Some(file) = self.files.iter_mut().find(|file| file.id == id) {
            *file = next_file;
        } else {
            self.files.push(next_file);
        }
        self.rebuild_derived_indexes();
        Ok(())
    }

    pub fn remove_file(&mut self, path: &Utf8PathBuf) -> Result<()> {
        let Some(file) = self.file_by_path(path) else {
            return Ok(());
        };
        let id = file.id;
        self.files.retain(|file| file.id != id);
        remove_file_id(&mut self.words, id);
        remove_file_id(&mut self.trigrams, id);
        self.symbols.retain(|symbol| symbol.file_id != id);
        self.deps.retain(|deps| deps.file_id != id);
        for deps in &mut self.deps {
            for import in &mut deps.imports {
                if import.resolved_file_id == Some(id) {
                    import.resolved_file_id = None;
                    import.resolved_path = None;
                }
            }
        }
        self.rebuild_derived_indexes();
        Ok(())
    }

    fn rebuild_derived_indexes(&mut self) {
        self.files.sort_by(|a, b| a.path.cmp(&b.path));
        deps::resolve_relative_ts_js_imports(&mut self.deps, &self.files);
        deps::resolve_python_imports(&mut self.deps, &self.files);
        resolve::resolve_ts_aliases(&mut self.deps, &self.files, &self.root);
        resolve::resolve_rust_imports(&mut self.deps, &self.files, &self.root);
        resolve::resolve_component_uses(&mut self.deps, &self.files);
        let (deps_forward, deps_reverse) = deps::build_graph(&self.deps);
        self.deps_forward = deps_forward;
        self.deps_reverse = deps_reverse;
        self.symbols_by_name = index_symbols_by_name(&self.symbols);
    }
}

fn extract_symbols(id: FileId, path: &Utf8PathBuf, text: &str) -> Result<Vec<Symbol>> {
    if let Some(host) = embedded::host(path) {
        return embedded::extract_symbols(id, path, text, host);
    }
    match path.extension() {
        Some("rs") => symbols::extract_rust_symbols(id, path, text),
        Some("js") | Some("mjs") | Some("cjs") => {
            symbols::extract_javascript_symbols(id, path, text)
        }
        Some("ts") | Some("mts") | Some("cts") => {
            symbols::extract_typescript_symbols(id, path, text, false)
        }
        Some("tsx") | Some("jsx") => symbols::extract_typescript_symbols(id, path, text, true),
        Some("py") | Some("pyw") => symbols::extract_python_symbols(id, path, text),
        Some("go") => symbols::extract_go_symbols(id, path, text),
        Some("php") => symbols::extract_php_symbols(id, path, text),
        Some("java") => symbols::extract_java_symbols(id, path, text),
        Some("cs") => symbols::extract_c_sharp_symbols(id, path, text),
        Some("c") | Some("h") => symbols::extract_c_symbols(id, path, text),
        Some("cc") | Some("cpp") | Some("cxx") | Some("hpp") | Some("hh") | Some("hxx") => {
            symbols::extract_cpp_symbols(id, path, text)
        }
        Some("rb") => symbols::extract_ruby_symbols(id, path, text),
        Some("json") => Ok(symbols::extract_json_symbols(id, path, text).unwrap_or_default()),
        Some("toml") => Ok(symbols::extract_toml_symbols(id, path, text).unwrap_or_default()),
        Some("yml") | Some("yaml") => Ok(symbols::extract_yaml_symbols(id, path, text)),
        _ => Ok(Vec::new()),
    }
}

fn index_source_file(root: &Utf8PathBuf, id: FileId, path: &Path) -> Result<Option<IndexedFile>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if scanner::is_denied(&error) => {
            scanner::warn_skipped(&format!("{}: {error}", path.display()));
            return Ok(None);
        }
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", path.display()));
        }
    };
    if scanner::looks_binary(&bytes) || scanner::looks_minified(&bytes) {
        return Ok(None);
    }

    let rel = path
        .strip_prefix(root.as_std_path())
        .with_context(|| format!("file outside root: {}", path.display()))?;
    let Some(rel) = Utf8PathBuf::from_path_buf(rel.to_path_buf()).ok() else {
        return Ok(None);
    };

    let text = String::from_utf8_lossy(&bytes);
    let metadata =
        fs::metadata(path).with_context(|| format!("failed to stat {}", path.display()))?;
    let symbols = extract_symbols(id, &rel, &text)?;
    let deps = extract_deps(id, &rel, &text)?;

    Ok(Some(IndexedFile {
        entry: FileEntry {
            id,
            path: rel,
            bytes: bytes.len() as u64,
            lines: text.lines().count() as u32,
            line_offsets: line_offsets(&text),
            mtime_ms: mtime_ms(&metadata),
            hash: blake3::hash(&bytes).to_hex().to_string(),
            indexed_at_ms: now_ms(),
        },
        words: search::extract_words(&text),
        trigrams: search::extract_trigrams(&text),
        symbols,
        deps,
    }))
}

fn extract_deps(id: FileId, path: &Utf8PathBuf, text: &str) -> Result<Option<FileDeps>> {
    if let Some(host) = embedded::host(path) {
        return embedded::extract_deps(id, path, text, host).map(Some);
    }
    match path.extension() {
        Some("rs") => deps::extract_rust_deps(id, path, text).map(Some),
        Some("js") | Some("mjs") | Some("cjs") | Some("ts") | Some("mts") | Some("cts")
        | Some("tsx") | Some("jsx") => deps::extract_ts_like_deps(id, path, text).map(Some),
        Some("py") | Some("pyw") => deps::extract_python_deps(id, path, text).map(Some),
        Some("go") => deps::extract_go_deps(id, path, text).map(Some),
        Some("php") => deps::extract_php_deps(id, path, text).map(Some),
        Some("java") => deps::extract_java_deps(id, path, text).map(Some),
        Some("cs") => deps::extract_c_sharp_deps(id, path, text).map(Some),
        Some("c") | Some("h") | Some("cc") | Some("cpp") | Some("cxx") | Some("hpp")
        | Some("hh") | Some("hxx") => deps::extract_c_like_deps(id, path, text).map(Some),
        Some("rb") => deps::extract_ruby_deps(id, path, text).map(Some),
        _ => Ok(None),
    }
}

fn remove_file_id(index: &mut BTreeMap<String, Vec<FileId>>, id: FileId) {
    index.retain(|_, ids| {
        ids.retain(|existing| *existing != id);
        !ids.is_empty()
    });
}

fn push_unique(ids: &mut Vec<FileId>, id: FileId) {
    if !ids.contains(&id) {
        ids.push(id);
        ids.sort_unstable();
    }
}

fn index_symbols_by_name(symbols: &[Symbol]) -> BTreeMap<String, Vec<SymbolId>> {
    let mut index: BTreeMap<String, Vec<SymbolId>> = BTreeMap::new();
    for (id, symbol) in symbols.iter().enumerate() {
        if !symbol.kind.is_definition() {
            continue;
        }
        index
            .entry(symbol.name.to_ascii_lowercase())
            .or_default()
            .push(id as SymbolId);
    }
    index
}

fn flatten(index: BTreeMap<String, BTreeSet<FileId>>) -> BTreeMap<String, Vec<FileId>> {
    index
        .into_iter()
        .map(|(key, ids)| (key, ids.into_iter().collect()))
        .collect()
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

pub fn mtime_ms(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn line_offsets(text: &str) -> Vec<u64> {
    let mut offsets = vec![0];
    for (idx, byte) in text.bytes().enumerate() {
        if byte == b'\n' && idx + 1 < text.len() {
            offsets.push((idx + 1) as u64);
        }
    }
    offsets
}

#[cfg(test)]
mod tests {
    #[test]
    fn components_of_every_framework_are_linked() {
        let temp = tempfile::tempdir().unwrap();
        let files = [
            (
                "web/App.vue",
                "<script setup lang=\"ts\">\nimport Tree from './ui/Tree.vue'\nimport { a } from './types'\n</script>\n<template><Tree/><side-bar/><Twin/></template>\n",
            ),
            ("web/ui/Tree.vue", "<script src=\"./tree.ts\"></script>\n"),
            ("web/ui/tree.ts", "export const a = 1\n"),
            ("web/ui/SideBar.vue", "<template/>\n"),
            ("web/one/Twin.vue", "<template/>\n"),
            ("web/two/Twin.vue", "<template/>\n"),
            ("web/types.ts", "export const a = 1\n"),
            (
                "web/View.tsx",
                "import { a } from './types.js'\nimport Panel from './Panel'\n",
            ),
            ("web/Panel.svelte", "<p/>\n"),
            (
                "web/index.html",
                "<script type=\"module\" src=\"/View.tsx\"></script>\n",
            ),
            ("backend/api/__init__.py", ""),
            ("backend/api/app.py", "from core.errors import Failure\n"),
            ("backend/core/errors.py", "class Failure: pass\n"),
        ];
        write_project(temp.path(), &files);
        let index = ProjectIndex::build(temp.path()).unwrap();
        for (path, expected) in [
            ("web/ui/Tree.vue", vec!["web/App.vue"]),
            ("web/ui/tree.ts", vec!["web/ui/Tree.vue"]),
            ("web/ui/SideBar.vue", vec!["web/App.vue"]),
            // Two files of that name: no guess.
            ("web/one/Twin.vue", vec![]),
            ("web/types.ts", vec!["web/App.vue", "web/View.tsx"]),
            ("web/Panel.svelte", vec!["web/View.tsx"]),
            ("web/View.tsx", vec!["web/index.html"]),
            ("backend/core/errors.py", vec!["backend/api/app.py"]),
        ] {
            assert_eq!(importers_of(&index, path), expected, "{path}");
        }
    }

    #[test]
    fn explicit_file_analysis_rejects_sensitive_and_outside_paths() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("credentials.rs"), "fn secret() {}\n").unwrap();
        std::fs::write(outside.path().join("outside.rs"), "fn outside() {}\n").unwrap();
        let mut index = ProjectIndex::build(temp.path()).unwrap();
        assert!(
            index
                .analyze_explicit_file(&"credentials.rs".into())
                .is_err()
        );
        let outside_path =
            camino::Utf8PathBuf::from_path_buf(outside.path().join("outside.rs")).unwrap();
        assert!(index.analyze_explicit_file(&outside_path).is_err());
        assert!(index.files.is_empty());
    }
    use std::fs;

    use camino::Utf8PathBuf;

    use crate::symbols::{Symbol, SymbolKind};

    use super::{ProjectIndex, index_symbols_by_name, line_offsets};

    #[test]
    fn records_line_offsets() {
        assert_eq!(line_offsets("a\nbc\n"), vec![0, 2]);
        assert_eq!(line_offsets("abc"), vec![0]);
    }

    #[test]
    fn indexes_symbols_by_normalized_name() {
        let symbols = vec![Symbol {
            name: "ProjectIndex".to_string(),
            kind: SymbolKind::Struct,
            file_id: 0,
            path: Utf8PathBuf::from("src/index.rs"),
            line: 1,
            column: 1,
            end_line: 1,
            signature_end_line: None,
        }];

        let index = index_symbols_by_name(&symbols);
        assert_eq!(index.get("projectindex").unwrap(), &vec![0]);
    }

    #[test]
    fn indexes_rust_fixture_symbols_and_deps() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("src")).unwrap();
        fs::write(
            temp.path().join("src").join("main.rs"),
            "mod scanner;\nuse crate::scanner::Scanner;\nfn main() {}\n",
        )
        .unwrap();
        fs::write(
            temp.path().join("src").join("scanner.rs"),
            "pub struct Scanner;\n",
        )
        .unwrap();

        let index = ProjectIndex::build(temp.path()).unwrap();

        assert!(index.files.iter().any(|file| file.path == "src/main.rs"));
        assert!(index.symbols.iter().any(|symbol| symbol.name == "main"));
        assert!(
            index
                .deps
                .iter()
                .flat_map(|deps| deps.imports.iter())
                .any(|import| import.module == "scanner")
        );
    }

    #[test]
    fn indexes_typescript_fixture_relative_deps() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("src")).unwrap();
        fs::create_dir(temp.path().join("src").join("utils")).unwrap();
        fs::write(
            temp.path().join("src").join("app.ts"),
            "import { helper } from './utils';\nexport function app() { return helper(); }\n",
        )
        .unwrap();
        fs::write(
            temp.path().join("src").join("utils").join("index.ts"),
            "export function helper() { return 1; }\n",
        )
        .unwrap();

        let index = ProjectIndex::build(temp.path()).unwrap();
        let app = index
            .file_by_path(&Utf8PathBuf::from("src/app.ts"))
            .unwrap()
            .id;
        let util = index
            .file_by_path(&Utf8PathBuf::from("src/utils/index.ts"))
            .unwrap()
            .id;

        assert_eq!(index.deps_forward.get(&app), Some(&vec![util]));
        assert_eq!(index.deps_reverse.get(&util), Some(&vec![app]));
    }

    /// Importers of `target` once a project made of `files` is indexed.
    fn importers(files: &[(&str, &str)], target: &str) -> Vec<String> {
        let temp = tempfile::tempdir().unwrap();
        write_project(temp.path(), files);
        importers_of(&ProjectIndex::build(temp.path()).unwrap(), target)
    }

    fn write_project(root: &std::path::Path, files: &[(&str, &str)]) {
        for (path, text) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    fn importers_of(index: &ProjectIndex, target: &str) -> Vec<String> {
        let mut paths = crate::deps::reverse_deps_for_file(index, &Utf8PathBuf::from(target))
            .into_iter()
            .map(|path| path.as_str().replace('\\', "/"))
            .collect::<Vec<_>>();
        paths.sort();
        paths
    }

    #[test]
    fn rdeps_follow_tsconfig_path_aliases() {
        let files = [
            (
                "tsconfig.json",
                "{\n  // aliases\n  \"compilerOptions\": { /* app */ \"paths\": { \"@/*\": [\"./src/*\"], },\n  },\n}\n",
            ),
            ("src/lib/site.ts", "export const site = 1;\n"),
            ("src/ui/index.tsx", "export const Ui = 1;\n"),
            (
                "src/app/page.tsx",
                "import { site } from \"@/lib/site\";\nimport { Ui } from '@/ui';\nimport x from '@scope/lib/site';\n",
            ),
            (
                "tests/site.test.ts",
                "import { site } from '../src/lib/site';\n",
            ),
        ];
        assert_eq!(
            importers(&files, "src/lib/site.ts"),
            ["src/app/page.tsx", "tests/site.test.ts"]
        );
        assert_eq!(importers(&files, "src/ui/index.tsx"), ["src/app/page.tsx"]);
    }

    #[test]
    fn ts_aliases_use_the_nearest_config_its_parents_and_base_url() {
        let files = [
            (
                "tsconfig.base.json",
                r##"{"compilerOptions": {"baseUrl": "packages", "paths": {"#shared/*": ["missing/*", "shared/src/*"], "#one": ["shared/src/one.ts"]}}}"##,
            ),
            (
                "packages/web/tsconfig.json",
                r#"{"extends": "../../tsconfig.base"}"#,
            ),
            (
                "packages/api/tsconfig.json",
                r##"{"extends": "../../tsconfig.base.json", "compilerOptions": {"paths": {"#shared/*": ["./api/local/*"]}}}"##,
            ),
            ("packages/shared/src/one.ts", "export const one = 1;\n"),
            ("packages/shared/src/two.ts", "export const two = 1;\n"),
            ("packages/api/local/two.ts", "export const two = 2;\n"),
            (
                "packages/web/a.ts",
                "import '#one';\nimport '#shared/two';\n",
            ),
            ("packages/web/b.ts", "import 'shared/src/two';\n"),
            ("packages/api/a.ts", "import '#shared/two';\n"),
        ];
        assert_eq!(
            importers(&files, "packages/shared/src/one.ts"),
            ["packages/web/a.ts"]
        );
        assert_eq!(
            importers(&files, "packages/shared/src/two.ts"),
            ["packages/web/a.ts", "packages/web/b.ts"]
        );
        assert_eq!(
            importers(&files, "packages/api/local/two.ts"),
            ["packages/api/a.ts"]
        );
    }

    #[test]
    fn editing_tsconfig_updates_alias_rdeps() {
        let temp = tempfile::tempdir().unwrap();
        write_project(
            temp.path(),
            &[
                ("tsconfig.json", "{}"),
                ("src/a.ts", "export const a = 1;\n"),
                ("main.ts", "import { a } from '~/a';\n"),
            ],
        );
        let mut index = ProjectIndex::build(temp.path()).unwrap();
        assert!(importers_of(&index, "src/a.ts").is_empty());
        let config = r#"{"compilerOptions": {"paths": {"~/*": ["src/*"]}}}"#;
        fs::write(temp.path().join("tsconfig.json"), config).unwrap();
        index.upsert_file(&"tsconfig.json".into()).unwrap();
        assert_eq!(importers_of(&index, "src/a.ts"), ["main.ts"]);
    }

    #[test]
    fn rdeps_follow_rust_crate_super_and_mod_paths() {
        let files = [
            ("Cargo.toml", "[package]\nname = \"my-app\"\n"),
            ("src/main.rs", "mod usage;\nmod net;\nfn main() {}\n"),
            (
                "src/usage.rs",
                "pub struct Input;\n#[cfg(test)]\nmod tests { use super::*; }\n",
            ),
            ("src/net/mod.rs", "pub mod http;\npub mod tcp;\n"),
            (
                "src/net/http.rs",
                "use std::fmt;\nuse crate::{net::tcp::{self, Conn as C}, usage::Input};\n",
            ),
            (
                "src/net/tcp.rs",
                "pub struct Conn;\nfn f() { crate::usage::log(); super::http::g(); }\n",
            ),
        ];
        assert_eq!(
            importers(&files, "src/usage.rs"),
            ["src/main.rs", "src/net/http.rs", "src/net/tcp.rs"]
        );
        assert_eq!(
            importers(&files, "src/net/tcp.rs"),
            ["src/net/http.rs", "src/net/mod.rs"]
        );
        assert_eq!(
            importers(&files, "src/net/http.rs"),
            ["src/net/mod.rs", "src/net/tcp.rs"]
        );
        assert_eq!(importers(&files, "src/net/mod.rs"), ["src/main.rs"]);
    }

    #[test]
    fn rdeps_follow_rust_imports_between_workspace_crates_and_tests() {
        let files = [
            ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n"),
            (
                "crates/uci-core/Cargo.toml",
                "[package]\nname = \"uci-core\"\n",
            ),
            (
                "crates/uci-core/src/lib.rs",
                "pub mod host;\npub struct Root;\n",
            ),
            ("crates/uci-core/src/host.rs", "pub struct Host;\n"),
            (
                "crates/uci-core/tests/host.rs",
                "mod common;\nuse uci_core::host::Host;\n",
            ),
            ("crates/uci-core/tests/common/mod.rs", "pub fn setup() {}\n"),
            ("crates/cli/Cargo.toml", "[package]\nname = \"cli\"\n"),
            (
                "crates/cli/src/main.rs",
                "use uci_core::{Root, host::Host};\nuse serde::Serialize;\n",
            ),
        ];
        assert_eq!(
            importers(&files, "crates/uci-core/src/host.rs"),
            [
                "crates/cli/src/main.rs",
                "crates/uci-core/src/lib.rs",
                "crates/uci-core/tests/host.rs"
            ]
        );
        assert_eq!(
            importers(&files, "crates/uci-core/src/lib.rs"),
            ["crates/cli/src/main.rs"]
        );
        assert_eq!(
            importers(&files, "crates/uci-core/tests/common/mod.rs"),
            ["crates/uci-core/tests/host.rs"]
        );
    }

    #[test]
    fn inline_rust_modules_are_not_mistaken_for_files() {
        let files = [
            ("src/lib.rs", "mod a;\nmod tests { use super::a::A; }\n"),
            (
                "src/a.rs",
                "pub struct A;\nmod b { use super::A; use super::super::c; }\n",
            ),
            ("src/c.rs", "\n"),
            ("src/tests.rs", "\n"),
        ];
        assert_eq!(importers(&files, "src/a.rs"), ["src/lib.rs"]);
        assert_eq!(importers(&files, "src/c.rs"), ["src/a.rs"]);
        assert!(importers(&files, "src/tests.rs").is_empty());
    }

    #[test]
    fn unreadable_folders_and_files_do_not_block_indexing() {
        let temp = tempfile::tempdir().unwrap();
        write_project(
            temp.path(),
            &[
                ("main.rs", "fn main() {}\n"),
                ("locked/hidden.rs", "fn hidden() {}\n"),
                ("secret.rs", "fn secret() {}\n"),
            ],
        );
        let folder = crate::scanner::test_support::deny(&temp.path().join("locked"));
        let file = crate::scanner::test_support::deny(&temp.path().join("secret.rs"));
        if fs::read_dir(temp.path().join("locked")).is_ok() {
            // Root, or a Windows shell holding the backup privilege, reads everything.
            return;
        }
        let built = ProjectIndex::build(temp.path());
        let refreshed = built.as_ref().ok().map(|index| {
            let mut copy = ProjectIndex::build(index.root.as_std_path()).unwrap();
            crate::watcher::LiveWatcher::new(&index.root).refresh(&mut copy)
        });
        drop((folder, file));

        let index = built.unwrap();
        assert_eq!(index.files.len(), 1);
        assert_eq!(index.files[0].path, "main.rs");
        refreshed.unwrap().unwrap();
    }

    #[test]
    fn tolerates_invalid_config_files_during_indexing() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("package.json"), "{ invalid json\n").unwrap();
        fs::write(temp.path().join("bad.toml"), "[package\nname = 'x'\n").unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();

        let index = ProjectIndex::build(temp.path()).unwrap();

        assert!(
            index
                .file_by_path(&Utf8PathBuf::from("package.json"))
                .is_some()
        );
        assert!(index.file_by_path(&Utf8PathBuf::from("bad.toml")).is_some());
        assert!(index.symbols.iter().any(|symbol| symbol.name == "main"));
    }

    #[test]
    fn refreshes_one_file_indexes() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("main.rs"), "fn old_name() {}\n").unwrap();
        fs::write(temp.path().join("other.rs"), "fn untouched() {}\n").unwrap();
        let mut index = ProjectIndex::build(temp.path()).unwrap();
        let main_id = index
            .file_by_path(&Utf8PathBuf::from("main.rs"))
            .unwrap()
            .id;

        fs::write(temp.path().join("main.rs"), "fn new_name() {}\n").unwrap();
        index.refresh_file(&Utf8PathBuf::from("main.rs")).unwrap();

        assert_eq!(
            index
                .file_by_path(&Utf8PathBuf::from("main.rs"))
                .unwrap()
                .id,
            main_id
        );
        assert!(index.symbols.iter().any(|symbol| symbol.name == "new_name"));
        assert!(!index.symbols.iter().any(|symbol| symbol.name == "old_name"));
        assert!(index.words.contains_key("new_name"));
        assert!(!index.words.contains_key("old_name"));
        assert!(
            index
                .symbols
                .iter()
                .any(|symbol| symbol.name == "untouched")
        );
    }

    #[test]
    fn upserts_and_removes_files_incrementally() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        let mut index = ProjectIndex::build(temp.path()).unwrap();

        fs::write(temp.path().join("new.rs"), "fn added() {}\n").unwrap();
        index.upsert_file(&Utf8PathBuf::from("new.rs")).unwrap();

        assert!(index.file_by_path(&Utf8PathBuf::from("new.rs")).is_some());
        assert!(index.symbols.iter().any(|symbol| symbol.name == "added"));

        index.remove_file(&Utf8PathBuf::from("new.rs")).unwrap();

        assert!(index.file_by_path(&Utf8PathBuf::from("new.rs")).is_none());
        assert!(!index.symbols.iter().any(|symbol| symbol.name == "added"));
    }
}
