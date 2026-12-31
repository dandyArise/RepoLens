//! Resolves imports that need project knowledge to indexed files: TypeScript
//! path aliases (`tsconfig.json`) and Rust module paths (`crate::`, `super::`,
//! `mod x;`, workspace crates).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use camino::{Utf8Path, Utf8PathBuf};
use serde_json::Value;

use crate::deps::{
    FileDeps, ImportKind, is_relative_specifier, normalize_relative_path, ts_js_candidates,
    without_query,
};
use crate::embedded;
use crate::index::{FileEntry, FileId};

type ByPath = BTreeMap<Utf8PathBuf, FileId>;

fn by_path(files: &[FileEntry]) -> ByPath {
    files
        .iter()
        .map(|file| (file.path.clone(), file.id))
        .collect()
}

fn parent(path: &Utf8Path) -> &Utf8Path {
    path.parent().unwrap_or_else(|| Utf8Path::new(""))
}

// ---- TypeScript / JavaScript path aliases ----

#[derive(Debug, Default, Clone)]
struct TsConfig {
    base_url: Option<Utf8PathBuf>,
    /// Folder of the config that defines `paths`; used when there is no `baseUrl`.
    paths_dir: Utf8PathBuf,
    paths: Vec<(String, Vec<String>)>,
}

/// Resolves non-relative specifiers through `paths` and `baseUrl` of the
/// nearest `tsconfig.json` (or `jsconfig.json`), `extends` included.
pub fn resolve_ts_aliases(deps: &mut [FileDeps], files: &[FileEntry], root: &Utf8Path) {
    let by_path = by_path(files);
    let mut configs: BTreeMap<Utf8PathBuf, TsConfig> = BTreeMap::new();
    for name in ["jsconfig.json", "tsconfig.json"] {
        for path in by_path.keys().filter(|path| path.file_name() == Some(name)) {
            configs.insert(
                parent(path).to_path_buf(),
                load_ts_config(root, path, &by_path, 0),
            );
        }
    }

    for file_deps in deps {
        let config = file_deps
            .path
            .ancestors()
            .skip(1)
            .find_map(|dir| configs.get(dir));
        let prefer_javascript = matches!(
            file_deps.path.extension(),
            Some("js" | "jsx" | "mjs" | "cjs")
        );
        for import in &mut file_deps.imports {
            if !import.kind.is_module_specifier()
                || is_relative_specifier(&import.module)
                || (import.kind == ImportKind::MarkupSource && import.module.starts_with('/'))
            {
                continue;
            }
            let hit = config.and_then(|config| {
                alias_targets(config, without_query(&import.module))
                    .iter()
                    .filter_map(|target| normalize_relative_path(target))
                    .flat_map(|target| ts_js_candidates(&target, prefer_javascript))
                    .find_map(|path| by_path.get(&path).map(|id| (path, *id)))
            });
            import.resolved_file_id = hit.as_ref().map(|(_, id)| *id);
            import.resolved_path = hit.map(|(path, _)| path);
        }
    }
}

fn alias_targets(config: &TsConfig, module: &str) -> Vec<Utf8PathBuf> {
    // An exact pattern wins, then the longest prefix before `*`.
    let best = config
        .paths
        .iter()
        .filter_map(|(pattern, targets)| match pattern.split_once('*') {
            None => (pattern == module).then_some((usize::MAX, "", targets)),
            Some((prefix, suffix)) => module
                .strip_prefix(prefix)
                .and_then(|rest| rest.strip_suffix(suffix))
                .map(|matched| (prefix.len(), matched, targets)),
        })
        .max_by_key(|(rank, _, _)| *rank);
    let dir = config.base_url.as_ref().unwrap_or(&config.paths_dir);
    let mut targets = Vec::new();
    if let Some((_, matched, patterns)) = best {
        targets.extend(
            patterns
                .iter()
                .map(|target| dir.join(target.replacen('*', matched, 1))),
        );
    }
    if let Some(base_url) = &config.base_url {
        targets.push(base_url.join(module));
    }
    targets
}

/// Only indexed config files are read, so ignore and sensitive rules apply.
fn load_ts_config(root: &Utf8Path, path: &Utf8Path, by_path: &ByPath, depth: usize) -> TsConfig {
    let Some(value) = fs::read_to_string(root.join(path))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&strip_jsonc(&text)).ok())
    else {
        return TsConfig::default();
    };
    let dir = parent(path);
    let extended = match value.get("extends") {
        Some(Value::String(one)) => vec![one.as_str()],
        Some(Value::Array(many)) => many.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let mut config = TsConfig::default();
    // The depth limit also stops configs extending each other in a loop.
    if depth < 8 {
        for specifier in extended.into_iter().filter(|s| is_relative_specifier(s)) {
            let target = [specifier.to_owned(), format!("{specifier}.json")]
                .iter()
                .filter_map(|candidate| normalize_relative_path(&dir.join(candidate)))
                .find(|candidate| by_path.contains_key(candidate));
            if let Some(target) = target {
                let base = load_ts_config(root, &target, by_path, depth + 1);
                if base.base_url.is_some() {
                    config.base_url = base.base_url;
                }
                if !base.paths.is_empty() {
                    config.paths = base.paths;
                    config.paths_dir = base.paths_dir;
                }
            }
        }
    }
    let options = value.get("compilerOptions");
    if let Some(base_url) = options
        .and_then(|options| options.get("baseUrl"))
        .and_then(Value::as_str)
    {
        config.base_url = Some(dir.join(base_url));
    }
    if let Some(paths) = options
        .and_then(|options| options.get("paths"))
        .and_then(Value::as_object)
    {
        config.paths_dir = dir.to_path_buf();
        config.paths = paths
            .iter()
            .map(|(pattern, targets)| {
                let targets = targets
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                (pattern.clone(), targets)
            })
            .collect();
    }
    config
}

/// Removes comments and trailing commas, which `tsconfig.json` allows. String
/// contents are kept as is: `"@/*"` does not open a comment.
fn strip_jsonc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    let mut in_string = false;
    while let Some(ch) = chars.next() {
        if in_string {
            out.push(ch);
            if ch == '\\' {
                out.extend(chars.next());
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match (ch, chars.peek()) {
            ('/', Some('/')) => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut previous = ' ';
                for next in chars.by_ref() {
                    if previous == '*' && next == '/' {
                        break;
                    }
                    previous = next;
                }
            }
            ('}' | ']', _) => {
                let kept = out.trim_end().len();
                if out[..kept].ends_with(',') {
                    out.truncate(kept - 1);
                }
                out.push(ch);
            }
            _ => {
                in_string = ch == '"';
                out.push(ch);
            }
        }
    }
    out
}

// ---- Components used without an import ----

/// Resolves a component registered globally or by the framework to the file of
/// that name, when the repository has only one.
pub fn resolve_component_uses(deps: &mut [FileDeps], files: &[FileEntry]) {
    let mut components: BTreeMap<String, Option<&FileEntry>> = BTreeMap::new();
    for file in files {
        if let Some(name) = embedded::component_name(&file.path) {
            components
                .entry(name)
                .and_modify(|known| *known = None)
                .or_insert(Some(file));
        }
    }
    for import in deps.iter_mut().flat_map(|file| &mut file.imports) {
        if import.kind == ImportKind::ComponentUse {
            let hit = components.get(&import.module).copied().flatten();
            import.resolved_file_id = hit.map(|file| file.id);
            import.resolved_path = hit.map(|file| file.path.clone());
        }
    }
}

// ---- Rust modules ----

/// A crate target: the folder its modules live in and its root source file.
#[derive(Debug, Clone)]
struct CrateRoot {
    dir: Utf8PathBuf,
    file: Option<Utf8PathBuf>,
}

struct RustProject {
    by_path: ByPath,
    /// Module folders holding a `lib.rs` or `main.rs` (or a custom `[lib] path`).
    roots: BTreeMap<Utf8PathBuf, Utf8PathBuf>,
    /// Folders containing a `Cargo.toml`.
    packages: BTreeSet<Utf8PathBuf>,
    /// Library crates of the repository by import name (`my-lib` is `my_lib`).
    libraries: BTreeMap<String, CrateRoot>,
}

/// Resolves `use` paths, `crate::`/`super::` paths and `mod x;` to the file
/// defining the deepest module of the path. A name declared directly in a crate
/// root resolves to that root file.
pub fn resolve_rust_imports(deps: &mut [FileDeps], files: &[FileEntry], root: &Utf8Path) {
    let is_rust = |kind: &ImportKind| matches!(kind, ImportKind::RustUse | ImportKind::RustMod);
    if !deps
        .iter()
        .any(|file| file.imports.iter().any(|import| is_rust(&import.kind)))
    {
        return;
    }
    let project = RustProject::new(files, root);
    for file_deps in deps {
        if file_deps.path.extension() != Some("rs") {
            continue;
        }
        let (home, own) = project.locate(&file_deps.path);
        for import in &mut file_deps.imports {
            let hit = project
                .resolve(&home, &own, &import.module, &import.kind)
                .and_then(|path| project.by_path.get(&path).map(|id| (path, *id)))
                // `use super::*` in an inline module names the file itself.
                .filter(|(_, id)| *id != file_deps.file_id);
            import.resolved_file_id = hit.as_ref().map(|(_, id)| *id);
            import.resolved_path = hit.map(|(path, _)| path);
        }
    }
}

impl RustProject {
    fn new(files: &[FileEntry], root: &Utf8Path) -> Self {
        let by_path = by_path(files);
        let mut roots = BTreeMap::new();
        // `lib.rs` last: it wins in packages having both a library and a binary.
        for name in ["main.rs", "lib.rs"] {
            for path in by_path.keys().filter(|path| path.file_name() == Some(name)) {
                roots.insert(parent(path).to_path_buf(), path.clone());
            }
        }
        let mut packages = BTreeSet::new();
        let mut libraries = BTreeMap::new();
        for manifest in by_path
            .keys()
            .filter(|path| path.file_name() == Some("Cargo.toml"))
        {
            let dir = parent(manifest);
            packages.insert(dir.to_path_buf());
            let Some(manifest) = fs::read_to_string(root.join(manifest))
                .ok()
                .and_then(|text| text.parse::<toml::Table>().ok())
            else {
                continue;
            };
            let text = |table: &str, key: &str| {
                manifest
                    .get(table)
                    .and_then(|table| table.get(key))
                    .and_then(toml::Value::as_str)
            };
            let Some(name) = text("lib", "name").or_else(|| text("package", "name")) else {
                continue;
            };
            let library = dir.join(text("lib", "path").unwrap_or("src/lib.rs"));
            if by_path.contains_key(&library) {
                roots.insert(parent(&library).to_path_buf(), library.clone());
                libraries.insert(
                    name.replace('-', "_"),
                    CrateRoot {
                        dir: parent(&library).to_path_buf(),
                        file: Some(library),
                    },
                );
            }
        }
        Self {
            by_path,
            roots,
            packages,
            libraries,
        }
    }

    /// The crate target containing `path`, and the module path of the file in it.
    fn locate(&self, path: &Utf8Path) -> (CrateRoot, Vec<String>) {
        for dir in path.ancestors().skip(1) {
            let above = parent(dir);
            // Every file directly in these folders is a crate root of its own.
            let separate_targets = match dir.file_name() {
                Some("tests" | "examples" | "benches") => self.packages.contains(above),
                Some("bin") => above.file_name() == Some("src"),
                _ => false,
            };
            let root = self.roots.get(dir);
            if root.is_none() && !separate_targets {
                continue;
            }
            let direct_child = parent(path) == dir;
            let is_root =
                direct_child && (root.is_none() || matches!(path.file_name(), Some("main.rs")));
            if is_root || root.is_some_and(|root| root == path) {
                let home = CrateRoot {
                    dir: dir.to_path_buf(),
                    file: Some(path.to_path_buf()),
                };
                return (home, Vec::new());
            }
            let relative = path.strip_prefix(dir).unwrap_or(path).with_extension("");
            let mut own = relative
                .components()
                .map(|part| part.as_str().to_owned())
                .collect::<Vec<_>>();
            if own.last().is_some_and(|name| name == "mod") {
                own.pop();
            }
            let home = CrateRoot {
                dir: dir.to_path_buf(),
                file: root.cloned(),
            };
            return (home, own);
        }
        // `build.rs` or a loose script.
        let home = CrateRoot {
            dir: parent(path).to_path_buf(),
            file: Some(path.to_path_buf()),
        };
        (home, Vec::new())
    }

    fn resolve(
        &self,
        home: &CrateRoot,
        own: &[String],
        module: &str,
        kind: &ImportKind,
    ) -> Option<Utf8PathBuf> {
        let segments = module
            .trim_start_matches("::")
            .split("::")
            .map(|segment| {
                let segment = segment.trim();
                segment.strip_prefix("r#").unwrap_or(segment)
            })
            .take_while(|segment| {
                !segment.is_empty() && segment.chars().all(|ch| ch == '_' || ch.is_alphanumeric())
            })
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let first = segments.first()?.as_str();

        if *kind == ImportKind::RustMod {
            return self.module_file(&home.dir, &[own, &segments].concat());
        }
        let (base, rest) = match first {
            "crate" => (&own[..0], &segments[1..]),
            "self" => (own, &segments[1..]),
            "super" => {
                let ups = segments.iter().take_while(|name| *name == "super").count();
                (&own[..own.len().checked_sub(ups)?], &segments[ups..])
            }
            _ => {
                let local = [own, &segments[..1]].concat();
                if module.starts_with("::") || self.module_file(&home.dir, &local).is_none() {
                    let library = self.libraries.get(first)?;
                    return self.deepest_module(library, &segments[1..]);
                }
                (own, &segments[..])
            }
        };
        self.deepest_module(home, &[base, rest].concat())
    }

    /// The last segments of a path are usually items, not modules: use the
    /// longest prefix that is a file, else the crate root.
    fn deepest_module(&self, home: &CrateRoot, path: &[String]) -> Option<Utf8PathBuf> {
        (1..=path.len())
            .rev()
            .find_map(|len| self.module_file(&home.dir, &path[..len]))
            .or_else(|| home.file.clone())
    }

    fn module_file(&self, dir: &Utf8Path, path: &[String]) -> Option<Utf8PathBuf> {
        let base = path
            .iter()
            .fold(dir.to_path_buf(), |base, name| base.join(name));
        [Utf8PathBuf::from(format!("{base}.rs")), base.join("mod.rs")]
            .into_iter()
            .find(|candidate| self.by_path.contains_key(candidate))
    }
}

#[cfg(test)]
mod tests {
    use super::strip_jsonc;

    #[test]
    fn jsonc_comments_and_trailing_commas_are_removed_outside_strings() {
        let text = "\u{feff}{ // one\n \"a/*b\": [\"c//d\", \"e\\\"/*\",], /* two, */\n}";
        let value: serde_json::Value = serde_json::from_str(&strip_jsonc(text)).unwrap();
        assert_eq!(value, serde_json::json!({"a/*b": ["c//d", "e\"/*"]}));
    }
}
