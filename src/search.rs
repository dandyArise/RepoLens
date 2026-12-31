use std::collections::BTreeSet;
use std::fs;

use anyhow::Result;
use rayon::prelude::*;
use serde::Serialize;

use crate::index::{FileEntry, FileId, ProjectIndex};
use crate::pathing::safe_join;
use crate::{config::Config, security};

#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    pub path: String,
    pub line: usize,
    pub text: String,
    /// Set when the line does not simply contain the query.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched: Option<Match>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Match {
    /// The name of the file contains the query, its content does not.
    FileName,
    /// Nothing contains the query; its words appear here.
    Approximate,
}

/// Longest line text returned for a hit; longer lines are clipped around the match.
const MAX_HIT_CHARS: usize = 240;

#[derive(Debug, Clone, Default)]
pub struct SearchOptions {
    /// Only search paths matching this glob (e.g. `*.py`, `src/**/*.rs`).
    pub glob: Option<String>,
    /// Index order and full lines, with no ranking or clipping (byte-exact with rg).
    pub raw: bool,
}

/// The text printed by `repolens search`, and whether its hits are approximate.
pub fn render_search(
    index: &ProjectIndex,
    query: &str,
    limit: usize,
    options: &SearchOptions,
) -> Result<(String, bool)> {
    let mut output = String::new();
    let hits = search_hits_impl(index, query, limit, false, options)?;
    for hit in &hits {
        output.push_str(&format!("{}:{}: {}\n", hit.path, hit.line, hit.text));
    }
    let approximate = hits
        .iter()
        .any(|hit| hit.matched == Some(Match::Approximate));
    Ok((output, approximate))
}

pub fn search_hits(index: &ProjectIndex, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    search_hits_impl(index, query, limit, false, &SearchOptions::default())
}

// Persistent servers amortize worker-pool startup over requests. One-shot CLI
// searches stay sequential rather than paying that startup cost every time.
#[cfg(test)]
pub fn search_hits_parallel(
    index: &ProjectIndex,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    search_hits_parallel_with(index, query, limit, &SearchOptions::default())
}

pub fn search_hits_parallel_with(
    index: &ProjectIndex,
    query: &str,
    limit: usize,
    options: &SearchOptions,
) -> Result<Vec<SearchHit>> {
    search_hits_impl(index, query, limit, true, options)
}

/// Source code first, then docs/config, then data dumps; stable within a tier.
fn file_tier(path: &str) -> u8 {
    let ext = path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "json" | "jsonl" | "csv" | "tsv" | "lock" | "svg" | "xml" | "txt" | "log" => 2,
        "md" | "mdx" | "rst" | "toml" | "yaml" | "yml" | "ini" | "cfg" | "html" | "css" => 1,
        _ => 0,
    }
}

fn clip_line(line: &str, needle: &str) -> String {
    let line = line.trim();
    if line.chars().count() <= MAX_HIT_CHARS {
        return line.to_string();
    }
    let lower = line.to_lowercase();
    // Byte offsets of `lower` only map onto `line` when lowercasing kept lengths.
    let at = if lower.len() == line.len() {
        lower.find(needle).unwrap_or(0)
    } else {
        0
    };
    let mut start = at.saturating_sub(MAX_HIT_CHARS / 3);
    while !line.is_char_boundary(start) {
        start -= 1;
    }
    let body: String = line[start..].chars().take(MAX_HIT_CHARS).collect();
    let prefix = if start > 0 { "…" } else { "" };
    let suffix = if start + body.len() < line.len() {
        "…"
    } else {
        ""
    };
    format!("{prefix}{body}{suffix}")
}

fn search_hits_impl(
    index: &ProjectIndex,
    query: &str,
    limit: usize,
    parallel: bool,
    options: &SearchOptions,
) -> Result<Vec<SearchHit>> {
    let config = Config::load(index.root.as_std_path())?;
    let mut candidates = candidate_files(index, query);
    let mut in_scope = index.files.iter().collect::<Vec<_>>();
    if let Some(glob) = &options.glob {
        let matcher = globset::GlobBuilder::new(glob)
            .case_insensitive(true)
            .build()
            .map_err(|err| anyhow::anyhow!("invalid glob {glob:?}: {err}"))?
            .compile_matcher();
        let file_name_only = !glob.contains('/');
        in_scope.retain(|file| {
            let path = file.path.as_str().replace('\\', "/");
            let name = path.rsplit('/').next().unwrap_or(&path);
            matcher.is_match(&path) || (file_name_only && matcher.is_match(name))
        });
        let ids = in_scope.iter().map(|file| file.id).collect::<BTreeSet<_>>();
        candidates.retain(|id| ids.contains(id));
    }
    if !options.raw {
        candidates.sort_by_key(|&id| {
            index
                .file_by_id(id)
                .map_or(u8::MAX, |file| file_tier(file.path.as_str()))
        });
    }
    let needle = query.to_lowercase();
    let mut hits = Vec::new();
    // Keep short interactive searches lazy. Large result sets can scan files
    // independently, then merge in candidate order to preserve global limits
    // and which errors are observable before that limit is reached.
    let parallel_work = parallel
        && limit >= 1024
        && candidates.len() >= 8
        && candidates
            .iter()
            .filter_map(|&id| index.file_by_id(id))
            .map(|file| file.bytes)
            .sum::<u64>()
            >= 256 * 1024;
    if parallel_work {
        let batches: Vec<_> = candidates
            .par_iter()
            .map(|&id| search_file(index, id, &config, &needle, limit))
            .collect();
        for batch in batches {
            if hits.len() >= limit {
                break;
            }
            hits.extend(batch?.into_iter().take(limit - hits.len()));
        }
    } else {
        for id in candidates {
            if hits.len() >= limit {
                break;
            }
            hits.extend(search_file(
                index,
                id,
                &config,
                &needle,
                limit - hits.len(),
            )?);
        }
    }
    if !options.raw {
        for hit in &mut hits {
            if hit.text.len() > MAX_HIT_CHARS {
                hit.text = clip_line(&hit.text, &needle);
            }
        }
        add_file_names(&mut hits, &in_scope, &needle, limit);
        if hits.is_empty() {
            hits = approximate_hits(index, &in_scope, &config, query, limit)?;
        }
    }
    Ok(hits)
}

/// Most files listed for their name alone.
const MAX_NAME_HITS: usize = 5;
/// Shorter queries are part of too many names.
const MIN_NAME_CHARS: usize = 3;

fn name_hit(file: &FileEntry, matched: Match) -> SearchHit {
    SearchHit {
        path: file.path.to_string(),
        line: 1,
        text: "(file name)".to_owned(),
        matched: Some(matched),
    }
}

/// Puts first the files named after the query that do not contain it, such as
/// a component that never mentions its own name.
fn add_file_names(hits: &mut Vec<SearchHit>, files: &[&FileEntry], needle: &str, limit: usize) {
    let needle = needle.trim();
    if needle.chars().count() < MIN_NAME_CHARS {
        return;
    }
    let known = hits
        .iter()
        .map(|hit| hit.path.clone())
        .collect::<BTreeSet<_>>();
    let mut named = files
        .iter()
        .filter(|file| !known.contains(file.path.as_str()))
        .filter_map(|file| {
            let name = file.path.file_name()?.to_lowercase();
            // Closest name first.
            name.contains(needle)
                .then(|| (name.len(), name_hit(file, Match::FileName)))
        })
        .collect::<Vec<_>>();
    named.sort_by_key(|(length, _)| *length);
    let room = if hits.is_empty() { limit } else { limit / 2 };
    named.truncate(room.min(MAX_NAME_HITS));
    hits.splice(0..0, named.into_iter().map(|(_, hit)| hit));
    hits.truncate(limit);
}

/// The words of an identifier or a sentence, in lowercase: `readDir`,
/// `read_dir` and `read dir` all give `read` and `dir`.
fn split_words(text: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut previous = ' ';
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        let starts_word = ch.is_uppercase()
            && (!previous.is_uppercase() || chars.peek().is_some_and(|next| next.is_lowercase()));
        if !ch.is_alphanumeric() || starts_word {
            words.push(String::new());
        }
        if ch.is_alphanumeric()
            && let Some(word) = words.last_mut()
        {
            word.extend(ch.to_lowercase());
        }
        previous = ch;
    }
    words.retain(|word| !word.is_empty());
    words
}

/// How well `text` holds the words, each one starting a word of the text:
/// `Some(true)` when they follow each other, `None` when one is missing.
fn match_words(text: &str, words: &[String]) -> Option<bool> {
    let found = split_words(text);
    let starts = |(text, word): (&String, &String)| text.starts_with(word.as_str());
    words
        .iter()
        .all(|word| found.iter().any(|text| starts((text, word))))
        .then(|| {
            found
                .windows(words.len())
                .any(|window| window.iter().zip(words).all(starts))
        })
}

/// What comes closest when nothing contains the query: the places holding all
/// of its words, else a few lines with its rarest word.
fn approximate_hits(
    index: &ProjectIndex,
    files: &[&FileEntry],
    config: &Config,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    /// Lines ranked at most; the best ones are kept.
    const MAX_RANKED: usize = 500;
    const MAX_RAREST_HITS: usize = 5;

    let words = split_words(query);
    if words.len() < 2 || limit == 0 {
        return Ok(Vec::new());
    }
    let mut hits = files
        .iter()
        .filter(|file| {
            file.path
                .file_stem()
                .is_some_and(|name| match_words(name, &words).is_some())
        })
        .take(MAX_NAME_HITS)
        .map(|file| name_hit(file, Match::Approximate))
        .collect::<Vec<_>>();

    let mut files_by_word = words
        .iter()
        .map(|word| {
            let ids = candidate_files(index, word)
                .into_iter()
                .collect::<BTreeSet<_>>();
            let mut files = files
                .iter()
                .copied()
                .filter(|file| ids.contains(&file.id))
                .collect::<Vec<_>>();
            files.sort_by_key(|file| file_tier(file.path.as_str()));
            (word, files)
        })
        .collect::<Vec<_>>();
    // Rarest first; of two equally rare words, the longer one says more.
    files_by_word.sort_by_key(|(word, files)| (files.len(), std::cmp::Reverse(word.len())));
    let (first_word, first_files) = &files_by_word[0];
    let mut ranked = Vec::new();
    for file in first_files {
        let everywhere = files_by_word[1..]
            .iter()
            .all(|(_, files)| files.iter().any(|other| other.id == file.id));
        if !everywhere {
            continue;
        }
        for hit in search_file(index, file.id, config, first_word, usize::MAX)? {
            if let Some(adjacent) = match_words(&hit.text, &words) {
                ranked.push((!adjacent, hit));
            }
        }
        if ranked.len() >= MAX_RANKED {
            break;
        }
    }
    ranked.sort_by_key(|(apart, _)| *apart);
    hits.extend(
        ranked
            .into_iter()
            .map(|(_, hit)| (first_word.as_str(), hit))
            .map(approximate),
    );

    if hits.is_empty() {
        let rarest = files_by_word
            .iter()
            .find(|(word, files)| word.chars().count() > MIN_NAME_CHARS && !files.is_empty());
        if let Some((word, files)) = rarest {
            for file in files {
                let room = MAX_RAREST_HITS - hits.len();
                let found = search_file(index, file.id, config, word, room)?;
                hits.extend(found.into_iter().map(|hit| approximate((word, hit))));
                if hits.len() >= MAX_RAREST_HITS {
                    break;
                }
            }
        }
    }
    hits.truncate(limit);
    Ok(hits)
}

fn approximate((word, mut hit): (&str, SearchHit)) -> SearchHit {
    hit.text = clip_line(&hit.text, word);
    hit.matched = Some(Match::Approximate);
    hit
}

fn search_file(
    index: &ProjectIndex,
    id: FileId,
    config: &Config,
    needle: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let mut hits = Vec::new();
    let Some(file) = index.file_by_id(id) else {
        return Ok(hits);
    };
    let full_path = safe_join(&index.root, &file.path)?;
    if !config.allow_sensitive && security::is_sensitive_path(full_path.as_std_path()) {
        return Ok(hits);
    }
    let Ok(content) = fs::read_to_string(&full_path) else {
        return Ok(hits);
    };
    let mut scratch = String::new();
    for (line_no, line) in content.lines().enumerate() {
        let matches = if line.is_ascii() {
            scratch.clear();
            scratch.push_str(line);
            scratch.make_ascii_lowercase();
            scratch.contains(needle)
        } else {
            // Preserve Rust's Unicode lowercase semantics, including
            // context-sensitive mappings and length-changing mappings.
            line.to_lowercase().contains(needle)
        };
        if matches {
            hits.push(SearchHit {
                path: file.path.to_string(),
                line: line_no + 1,
                text: line.trim().to_string(),
                matched: None,
            });
            if hits.len() >= limit {
                break;
            }
        }
    }
    Ok(hits)
}

/// Most matching lines counted when modeling a plain grep baseline.
const GREP_BASELINE_MAX_LINES: usize = 100_000;

/// Size of what `rg -n <query>` (or `rg -nw` when `whole_word`) would print
/// over the indexed files: every matching line, unranked and unclipped, as
/// `path:line:text`. Lines are trimmed, so the estimate is conservative.
pub fn grep_equivalent_bytes(
    index: &ProjectIndex,
    query: &str,
    glob: Option<&str>,
    whole_word: bool,
) -> usize {
    if query.is_empty() {
        return 0;
    }
    let options = SearchOptions {
        glob: glob.map(str::to_owned),
        raw: true,
    };
    let needle = query.to_lowercase();
    search_hits_impl(index, query, GREP_BASELINE_MAX_LINES, false, &options)
        .unwrap_or_default()
        .into_iter()
        .filter(|hit| !whole_word || contains_whole_word(&hit.text.to_lowercase(), &needle))
        .map(|hit| hit.path.len() + hit.line.to_string().len() + hit.text.len() + 3)
        .sum()
}

fn contains_whole_word(haystack: &str, needle: &str) -> bool {
    let is_word = |ch: char| ch == '_' || ch.is_alphanumeric();
    haystack.match_indices(needle).any(|(at, _)| {
        let before = haystack[..at].chars().next_back();
        let after = haystack[at + needle.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    })
}

/// The text printed by `repolens word`.
pub fn render_word(index: &ProjectIndex, word: &str, limit: usize) -> String {
    word_paths(index, word, limit)
        .into_iter()
        .map(|path| format!("{path}\n"))
        .collect()
}

pub fn word_paths(index: &ProjectIndex, word: &str, limit: usize) -> Vec<String> {
    let key = normalize_word(word);
    let Some(ids) = index.words.get(&key) else {
        return Vec::new();
    };

    ids.iter()
        .take(limit)
        .filter_map(|id| index.file_by_id(*id))
        .map(|file| file.path.to_string())
        .collect()
}

pub fn extract_words(text: &str) -> BTreeSet<String> {
    text.split(|ch: char| !(ch == '_' || ch.is_ascii_alphanumeric()))
        .filter(|word| word.len() > 1)
        .map(normalize_word)
        .collect()
}

pub fn extract_trigrams(text: &str) -> BTreeSet<String> {
    let lower = text.to_lowercase();
    let bytes = lower.as_bytes();
    if bytes.len() < 3 {
        return BTreeSet::new();
    }

    bytes
        .windows(3)
        .filter(|tri| {
            tri.iter()
                .all(|byte| byte.is_ascii_graphic() || *byte == b' ')
        })
        .map(|tri| String::from_utf8_lossy(tri).into_owned())
        .collect()
}

pub(crate) fn candidate_files(index: &ProjectIndex, query: &str) -> Vec<FileId> {
    let trigrams: Vec<_> = extract_trigrams(query).into_iter().collect();
    if trigrams.is_empty() {
        return index.files.iter().map(|file| file.id).collect();
    }

    if trigrams
        .iter()
        .any(|trigram| !index.trigrams.contains_key(trigram))
    {
        return Vec::new();
    }

    let mut sets = trigrams
        .iter()
        .filter_map(|trigram| index.trigrams.get(trigram))
        .map(|ids| ids.iter().copied().collect::<BTreeSet<_>>());

    let Some(mut acc) = sets.next() else {
        return Vec::new();
    };

    for set in sets {
        acc = acc.intersection(&set).copied().collect();
        if acc.is_empty() {
            break;
        }
    }

    acc.into_iter().collect()
}

fn normalize_word(word: &str) -> String {
    word.to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_and_words_help_when_no_line_contains_the_query() {
        let dir = tempfile::tempdir().unwrap();
        for (path, content) in [
            ("FileTree.vue", "<template><p/></template>\n"),
            (
                "disk.rs",
                "// already a direct call\nfn read_directory() {}\n",
            ),
            ("use.ts", "import FileTree from './FileTree.vue'\n"),
            ("view.md", "The explorer panel\n"),
        ] {
            std::fs::write(dir.path().join(path), content).unwrap();
        }
        let index = ProjectIndex::build(dir.path()).unwrap();
        let found = |query: &str| {
            super::search_hits(&index, query, 20)
                .unwrap()
                .into_iter()
                .map(|hit| (hit.path, hit.line, hit.matched))
                .collect::<Vec<_>>()
        };
        use super::Match::{Approximate, FileName};
        let hit = |path: &str, line, matched| (path.to_owned(), line, matched);
        assert_eq!(
            found("filetree"),
            [
                hit("FileTree.vue", 1, Some(FileName)),
                hit("use.ts", 1, None)
            ]
        );
        assert_eq!(found("readDir"), [hit("disk.rs", 2, Some(Approximate))]);
        assert_eq!(
            found("FileExplorer"),
            [hit("view.md", 1, Some(Approximate))]
        );
        assert_eq!(found("nothing_like_it"), []);
        let raw = super::SearchOptions {
            raw: true,
            ..Default::default()
        };
        assert!(
            super::search_hits_parallel_with(&index, "readDir", 20, &raw)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            super::split_words("parseHTMLTree_v2 été"),
            ["parse", "html", "tree", "v2", "été"]
        );
    }

    use std::collections::BTreeMap;

    use camino::Utf8PathBuf;

    use crate::index::{FileEntry, ProjectIndex};

    use super::{extract_trigrams, extract_words};

    #[test]
    fn optimized_search_matches_serial_reference_with_limits_and_unicode() {
        let dir = tempfile::tempdir().unwrap();
        let content = "  ToRcH DEF sample  \r\n".repeat(1200)
            + "TORCH ΟΣ İ K é 🦀\nfinal torch without newline";
        for i in 0..12 {
            std::fs::write(dir.path().join(format!("file_{i:02}.rs")), &content).unwrap();
        }
        let index = ProjectIndex::build(dir.path()).unwrap();
        // The search must still read current source, not stale cached content.
        std::fs::write(index.root.join(&index.files[0].path), "edited torch\n").unwrap();
        std::fs::remove_file(index.root.join(&index.files[1].path)).unwrap();
        for query in ["torch", "def ", "ΟΣ", "i\u{307}", "k", "", "absent"] {
            for limit in [0, 1, 1023, 1024, usize::MAX] {
                let mut expected = Vec::new();
                for id in super::candidate_files(&index, query) {
                    let file = index.file_by_id(id).unwrap();
                    let Ok(text) = std::fs::read_to_string(index.root.join(&file.path)) else {
                        continue;
                    };
                    for (line, text) in text.lines().enumerate() {
                        if text.to_lowercase().contains(&query.to_lowercase()) {
                            expected.push((
                                file.path.to_string(),
                                line + 1,
                                text.trim().to_owned(),
                            ));
                        }
                    }
                }
                expected.truncate(limit);
                let actual: Vec<_> = super::search_hits_parallel(&index, query, limit)
                    .unwrap()
                    .into_iter()
                    .map(|hit| (hit.path, hit.line, hit.text))
                    .collect();
                assert_eq!(actual, expected, "query={query:?}, limit={limit}");
            }
        }
    }

    #[test]
    fn ranks_code_first_filters_by_glob_and_clips_long_lines() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a_data.json"),
            format!(
                "{{\"k\": \"{} attention {}\"}}\n",
                "x".repeat(500),
                "y".repeat(500)
            ),
        )
        .unwrap();
        std::fs::write(dir.path().join("b_notes.md"), "attention notes\n").unwrap();
        std::fs::write(
            dir.path().join("c_model.py"),
            "def attention():\n    pass\n",
        )
        .unwrap();
        let index = ProjectIndex::build(dir.path()).unwrap();

        let ranked = super::search_hits(&index, "attention", 10).unwrap();
        let paths: Vec<_> = ranked.iter().map(|hit| hit.path.as_str()).collect();
        assert_eq!(paths, vec!["c_model.py", "b_notes.md", "a_data.json"]);
        let clipped = &ranked[2].text;
        assert!(clipped.contains("attention"));
        assert!(clipped.starts_with('…') && clipped.ends_with('…'));
        assert!(clipped.chars().count() <= super::MAX_HIT_CHARS + 2);

        let raw = super::SearchOptions {
            raw: true,
            ..Default::default()
        };
        let raw_hits = super::search_hits_parallel_with(&index, "attention", 10, &raw).unwrap();
        assert_eq!(raw_hits[0].path, "a_data.json");
        assert!(raw_hits[0].text.len() > 1000);

        let py = super::SearchOptions {
            glob: Some("*.py".into()),
            ..Default::default()
        };
        let only_py = super::search_hits_parallel_with(&index, "attention", 10, &py).unwrap();
        assert_eq!(only_py.len(), 1);
        assert_eq!(only_py[0].path, "c_model.py");
    }

    #[test]
    fn extracts_identifier_words() {
        let words = extract_words("fn UserService() { user_id }");
        assert!(words.contains("userservice"));
        assert!(words.contains("user_id"));
    }

    #[test]
    fn extracts_query_trigrams() {
        let trigrams = extract_trigrams("abcd");
        assert!(trigrams.contains("abc"));
        assert!(trigrams.contains("bcd"));
    }

    #[test]
    fn sensitive_search_rechecks_policy_for_stale_indexes() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join(".repolensrc.toml");
        std::fs::write(&config, "allow_sensitive = true\ninclude_hidden = true\n").unwrap();
        std::fs::write(temp.path().join(".env"), "SYNTHETIC_MARKER=example\n").unwrap();
        let index = ProjectIndex::build(temp.path()).unwrap();
        assert_eq!(
            super::search_hits(&index, "SYNTHETIC_MARKER", 10)
                .unwrap()
                .len(),
            1
        );
        std::fs::write(&config, "allow_sensitive = false\ninclude_hidden = true\n").unwrap();
        assert!(
            super::search_hits(&index, "SYNTHETIC_MARKER", 10)
                .unwrap()
                .is_empty()
        );
        std::fs::write(&config, "not valid toml [").unwrap();
        assert!(super::search_hits(&index, "SYNTHETIC_MARKER", 10).is_err());
    }

    #[test]
    fn intersects_trigram_candidates() {
        let mut trigrams = BTreeMap::new();
        trigrams.insert("abc".to_string(), vec![0, 1]);
        trigrams.insert("bcd".to_string(), vec![1]);
        let index = ProjectIndex {
            indexed_config: crate::config::Config::default(),
            version: 2,
            root: Utf8PathBuf::from("."),
            files: vec![file(0, "a.txt"), file(1, "b.txt")],
            words: BTreeMap::new(),
            trigrams,
            symbols: Vec::new(),
            symbols_by_name: BTreeMap::new(),
            deps: Vec::new(),
            deps_forward: BTreeMap::new(),
            deps_reverse: BTreeMap::new(),
        };

        assert_eq!(super::candidate_files(&index, "abcd"), vec![1]);
        assert!(super::candidate_files(&index, "abcde").is_empty());
    }

    fn file(id: u32, path: &str) -> FileEntry {
        FileEntry {
            id,
            path: Utf8PathBuf::from(path),
            bytes: 0,
            lines: 0,
            line_offsets: vec![0],
            mtime_ms: 0,
            hash: String::new(),
            indexed_at_ms: 0,
        }
    }
}
