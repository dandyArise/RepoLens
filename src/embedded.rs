//! Files that mix several languages: markup holding script, style and template
//! sections (Vue, Svelte, Astro, HTML).
//!
//! One scanner finds the sections and the elements of every such format; a
//! `Host` only describes how a format differs. Scripts are then handed to the
//! ordinary JavaScript/TypeScript extractors with the rest of the file blanked
//! out, so that lines and columns stay those of the file.

use std::collections::BTreeSet;
use std::ops::Range;

use anyhow::Result;
use camino::{Utf8Path, Utf8PathBuf};

use crate::deps::{self, FileDeps, ImportKind, ImportRef};
use crate::index::FileId;
use crate::symbols::{self, Symbol, SymbolKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ScriptLanguage {
    JavaScript,
    TypeScript,
    Tsx,
}

/// How `{` behaves in the markup of a format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Braces {
    /// `{{ expression }}` holds no markup; attributes are always quoted.
    Mustache,
    /// `{expression}` holds no markup.
    Expression,
    /// `{expression}` may hold markup, as in `{items.map(i => <Item />)}`.
    Markup,
}

#[derive(Debug)]
pub struct Host {
    pub language: &'static str,
    extensions: &'static [&'static str],
    /// The file is itself a component, named after the file.
    component: bool,
    /// Every top-level element is a section, whatever its name.
    root_sections: bool,
    /// The file may start with a script between two `---` lines.
    frontmatter: bool,
    braces: Braces,
    script: ScriptLanguage,
}

const HOSTS: &[Host] = &[
    Host {
        language: "Vue",
        extensions: &["vue"],
        component: true,
        root_sections: true,
        frontmatter: false,
        braces: Braces::Mustache,
        script: ScriptLanguage::JavaScript,
    },
    Host {
        language: "Svelte",
        extensions: &["svelte"],
        component: true,
        root_sections: false,
        frontmatter: false,
        braces: Braces::Expression,
        script: ScriptLanguage::JavaScript,
    },
    Host {
        language: "Astro",
        extensions: &["astro"],
        component: true,
        root_sections: false,
        frontmatter: true,
        braces: Braces::Markup,
        script: ScriptLanguage::TypeScript,
    },
    Host {
        language: "HTML",
        extensions: &["html", "htm", "xhtml"],
        component: false,
        root_sections: false,
        frontmatter: false,
        braces: Braces::Mustache,
        script: ScriptLanguage::JavaScript,
    },
];

pub fn host(path: &Utf8Path) -> Option<&'static Host> {
    let extension = path.extension()?;
    HOSTS.iter().find(|host| {
        host.extensions
            .iter()
            .any(|known| known.eq_ignore_ascii_case(extension))
    })
}

/// Extensions an import may leave out when it names a component.
pub fn component_extensions() -> impl Iterator<Item = &'static str> {
    HOSTS
        .iter()
        .filter(|host| host.component)
        .flat_map(|host| host.extensions.iter().copied())
}

/// The component defined by a file: `file-tree.vue` and `FileTree.vue` both
/// define `FileTree`. An `index` file is named after its folder.
pub fn component_name(path: &Utf8Path) -> Option<String> {
    host(path).filter(|host| host.component)?;
    let stem = match path.file_stem()? {
        "index" => path.parent().and_then(Utf8Path::file_name)?,
        stem => stem,
    };
    Some(pascal_case(stem)).filter(|name| !name.is_empty())
}

pub fn pascal_case(name: &str) -> String {
    name.split(|ch: char| !ch.is_alphanumeric())
        .flat_map(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .into_iter()
                .flat_map(char::to_uppercase)
                .chain(chars)
        })
        .collect()
}

pub fn extract_symbols(
    file_id: FileId,
    path: &Utf8PathBuf,
    text: &str,
    host: &Host,
) -> Result<Vec<Symbol>> {
    let document = Document::parse(text, host);
    let lines = Lines::new(text);
    let symbol = |name: String, kind: SymbolKind, range: Range<usize>| {
        let (line, column) = lines.position(range.start);
        Symbol {
            name,
            kind,
            file_id,
            path: path.clone(),
            line,
            column,
            end_line: lines
                .position(range.end.saturating_sub(1).max(range.start))
                .0,
            signature_end_line: None,
        }
    };

    let mut found = Vec::new();
    if let Some(name) = component_name(path) {
        found.push(symbol(
            name,
            SymbolKind::Component,
            0..text.trim_end().len(),
        ));
    }
    for section in &document.sections {
        found.push(symbol(
            section.label.clone(),
            SymbolKind::Section,
            section.range.clone(),
        ));
    }
    // One entry per name: an outline shows what a template is made of.
    let mut seen = BTreeSet::new();
    for element in &document.elements {
        let name = match element.id {
            Some(id) => format!("{}#{id}", element.name),
            None => element.name.to_owned(),
        };
        if seen.insert(name.clone()) {
            found.push(symbol(name, SymbolKind::Element, element.range.clone()));
        }
    }
    for (language, script) in document.scripts(text) {
        found.extend(match language {
            ScriptLanguage::JavaScript => {
                symbols::extract_javascript_symbols(file_id, path, &script)?
            }
            ScriptLanguage::TypeScript => {
                symbols::extract_typescript_symbols(file_id, path, &script, false)?
            }
            ScriptLanguage::Tsx => {
                symbols::extract_typescript_symbols(file_id, path, &script, true)?
            }
        });
    }
    found.sort_by_key(|symbol| (symbol.line, symbol.column));
    Ok(found)
}

pub fn extract_deps(
    file_id: FileId,
    path: &Utf8PathBuf,
    text: &str,
    host: &Host,
) -> Result<FileDeps> {
    let document = Document::parse(text, host);
    let lines = Lines::new(text);
    let import = |module: String, offset: usize, kind: ImportKind| ImportRef {
        module,
        line: lines.position(offset).0,
        kind,
        resolved_path: None,
        resolved_file_id: None,
    };

    let mut imports = Vec::new();
    let mut script_names = BTreeSet::new();
    for (language, script) in document.scripts(text) {
        let tsx = language != ScriptLanguage::TypeScript;
        imports.extend(deps::extract_ts_like_imports(&script, tsx)?);
        script_names.extend(
            script
                .split(|ch: char| !(ch == '_' || ch == '$' || ch.is_alphanumeric()))
                .filter(|word| !word.is_empty())
                .map(str::to_owned),
        );
    }
    for section in &document.sections {
        if let Some(module) = section.source.and_then(local_source) {
            imports.push(import(
                module,
                section.range.start,
                ImportKind::MarkupSource,
            ));
        }
    }
    if host.component {
        // A component used without being imported is registered elsewhere, by
        // hand or by the framework. The file itself may also be recursive.
        let own = component_name(path);
        let mut seen = BTreeSet::new();
        for element in document.elements.iter().filter(|e| is_component(e.name)) {
            let name = pascal_case(element.name);
            if element.name.contains('.')
                || script_names.contains(&name)
                || own.as_ref() == Some(&name)
                || !seen.insert(name.clone())
            {
                continue;
            }
            imports.push(import(name, element.range.start, ImportKind::ComponentUse));
        }
    }
    imports.sort_by_key(|import| import.line);
    Ok(FileDeps {
        file_id,
        path: path.clone(),
        imports,
    })
}

/// `src` of a script or style, as a specifier relative to the file. A leading
/// `/` is kept: it starts at the web root. Other sites are not dependencies.
fn local_source(source: &str) -> Option<String> {
    let source = source.trim();
    let external = source.starts_with("//")
        || source.contains([':', '{', '<'])
        || source.starts_with('#')
        || source.is_empty();
    if external {
        None
    } else if source.starts_with(['/', '.', '@', '~']) {
        Some(source.to_owned())
    } else {
        Some(format!("./{source}"))
    }
}

/// Components start with a capital or hold a hyphen, unlike native elements.
fn is_component(name: &str) -> bool {
    const NATIVE: &[&str] = &[
        "annotation-xml",
        "color-profile",
        "font-face",
        "font-face-src",
        "font-face-uri",
        "font-face-format",
        "font-face-name",
        "missing-glyph",
    ];
    name.starts_with(|ch: char| ch.is_ascii_uppercase())
        || (name.contains('-') && !NATIVE.contains(&name))
}

struct Lines(Vec<usize>);

impl Lines {
    fn new(text: &str) -> Self {
        let starts = text
            .bytes()
            .enumerate()
            .filter(|(_, byte)| *byte == b'\n')
            .map(|(at, _)| at + 1);
        Self(std::iter::once(0).chain(starts).collect())
    }

    /// 1-based line and column of a byte offset.
    fn position(&self, offset: usize) -> (usize, usize) {
        let line = self.0.partition_point(|start| *start <= offset);
        (line, offset - self.0[line - 1] + 1)
    }
}

#[derive(Debug)]
struct Section<'a> {
    label: String,
    /// From the opening tag to the end of the closing one.
    range: Range<usize>,
    script: Option<(ScriptLanguage, Range<usize>)>,
    source: Option<&'a str>,
}

/// An element worth listing: a component, or an element with a fixed `id`.
#[derive(Debug)]
struct Element<'a> {
    name: &'a str,
    id: Option<&'a str>,
    range: Range<usize>,
}

#[derive(Debug, Default)]
struct Document<'a> {
    sections: Vec<Section<'a>>,
    elements: Vec<Element<'a>>,
}

impl<'a> Document<'a> {
    fn parse(text: &'a str, host: &Host) -> Self {
        let mut document = Self::default();
        let bytes = text.as_bytes();
        let mut at = 0;
        // Root section being read, with its number of nested same-name tags.
        let mut open: Option<(usize, &str, usize)> = None;

        if host.frontmatter
            && let Some((body, end)) = frontmatter(text)
        {
            document.sections.push(Section {
                label: "---".to_owned(),
                range: body.start.saturating_sub(4)..end,
                script: Some((host.script, body)),
                source: None,
            });
            at = end;
        }

        while let Some(found) = bytes[at..]
            .iter()
            .position(|byte| matches!(byte, b'<' | b'{'))
        {
            at += found;
            let rest = &text[at..];
            if rest.starts_with('{') {
                at = match host.braces {
                    Braces::Mustache if rest.starts_with("{{") => {
                        rest.find("}}").map_or(at + 2, |end| at + end + 2)
                    }
                    Braces::Expression => skip_braces(bytes, at).unwrap_or(at + 1),
                    _ => at + 1,
                };
                continue;
            }
            if rest.starts_with("<!--") {
                at = rest.find("-->").map_or(text.len(), |end| at + end + 3);
                continue;
            }
            if let Some(closing) = rest.strip_prefix("</") {
                let name = &closing[..name_length(closing)];
                let end = rest.find('>').map_or(text.len(), |end| at + end + 1);
                if let Some((section, tag, depth)) = &mut open
                    && *tag == name
                {
                    if *depth == 0 {
                        document.sections[*section].range.end = end;
                        open = None;
                    } else {
                        *depth -= 1;
                    }
                }
                at = end;
                continue;
            }
            // `Array<Item>` in an expression is a type, not an element.
            let generic = host.braces == Braces::Markup
                && at > 0
                && (bytes[at - 1] == b'_' || bytes[at - 1].is_ascii_alphanumeric());
            let Some(tag) = Tag::parse(text, at, host).filter(|_| !generic) else {
                at += 1;
                continue;
            };
            at = tag.range.end;

            let code =
                tag.name.eq_ignore_ascii_case("script") || tag.name.eq_ignore_ascii_case("style");
            let root = host.root_sections && open.is_none();
            if !code && !root {
                if let Some((_, name, depth)) = &mut open
                    && *name == tag.name
                    && !tag.self_closing
                {
                    *depth += 1;
                }
                let id = tag
                    .attribute("id")
                    .filter(|id| !id.is_empty() && !id.contains(['{', ' ']));
                if id.is_some() || is_component(tag.name) {
                    document.elements.push(Element {
                        name: tag.name,
                        id,
                        range: tag.range,
                    });
                }
                continue;
            }

            let markup = root
                && tag.name == "template"
                && matches!(tag.attribute("lang"), None | Some("html"));
            let body = tag.range.end;
            let mut section = Section {
                label: label(&text[tag.range.clone()]),
                range: tag.range.clone(),
                script: None,
                source: tag.attribute("src"),
            };
            if tag.self_closing {
                // Nothing inside.
            } else if markup {
                section.range.end = text.trim_end().len().max(body);
                open = Some((document.sections.len(), tag.name, 0));
            } else {
                let close = find_closing(text, body, tag.name).unwrap_or(text.len());
                at = text[close..]
                    .find('>')
                    .map_or(text.len(), |end| close + end + 1);
                section.range.end = at;
                if tag.name.eq_ignore_ascii_case("script") {
                    section.script = tag.script_language(host).map(|lang| (lang, body..close));
                }
            }
            document.sections.push(section);
        }
        document
    }

    /// The scripts of each language, as one text of the same shape as the file:
    /// everything else is replaced by blanks.
    fn scripts(&self, text: &str) -> Vec<(ScriptLanguage, String)> {
        let scripts = || self.sections.iter().filter_map(|s| s.script.as_ref());
        let languages = scripts().map(|(lang, _)| *lang).collect::<BTreeSet<_>>();
        languages
            .into_iter()
            .map(|language| {
                let mut masked = text
                    .bytes()
                    .map(|byte| match byte {
                        b'\n' | b'\r' => byte,
                        _ => b' ',
                    })
                    .collect::<Vec<_>>();
                for (_, range) in scripts().filter(|(lang, _)| *lang == language) {
                    masked[range.clone()].copy_from_slice(&text.as_bytes()[range.clone()]);
                    // Two scripts are never one statement.
                    if let Some(next @ b' ') = masked.get_mut(range.end) {
                        *next = b';';
                    }
                }
                (language, String::from_utf8_lossy(&masked).into_owned())
            })
            .collect()
    }
}

struct Tag<'a> {
    name: &'a str,
    attributes: Vec<(&'a str, Option<&'a str>)>,
    range: Range<usize>,
    self_closing: bool,
}

impl<'a> Tag<'a> {
    /// The opening tag starting at `start`, if there is one.
    fn parse(text: &'a str, start: usize, host: &Host) -> Option<Self> {
        let bytes = text.as_bytes();
        if !bytes.get(start + 1)?.is_ascii_alphabetic() {
            return None;
        }
        let name = &text[start + 1..start + 1 + name_length(&text[start + 1..])];
        let mut at = start + 1 + name.len();
        let mut attributes = Vec::new();
        let expressions = host.braces != Braces::Mustache;
        loop {
            match *bytes.get(at)? {
                b'>' => {
                    return Some(Self {
                        name,
                        attributes,
                        range: start..at + 1,
                        self_closing: bytes[at - 1] == b'/',
                    });
                }
                byte if byte.is_ascii_whitespace() || byte == b'/' => at += 1,
                b'{' if expressions => at = skip_braces(bytes, at)?,
                _ => {
                    let from = at;
                    // The first byte always belongs to the name: this advances.
                    at += 1;
                    while !matches!(bytes.get(at)?, b'=' | b'>' | b'/')
                        && !bytes[at].is_ascii_whitespace()
                    {
                        at += 1;
                    }
                    let key = text.get(from..at)?;
                    let mut next = at;
                    while bytes.get(next)?.is_ascii_whitespace() {
                        next += 1;
                    }
                    if bytes[next] != b'=' {
                        attributes.push((key, None));
                        continue;
                    }
                    at = next + 1;
                    while bytes.get(at)?.is_ascii_whitespace() {
                        at += 1;
                    }
                    let value = match bytes[at] {
                        quote @ (b'"' | b'\'' | b'`') => {
                            let from = at + 1;
                            at = from + bytes[from..].iter().position(|byte| *byte == quote)?;
                            at += 1;
                            text.get(from..at - 1)?
                        }
                        b'{' if expressions => {
                            let from = at;
                            at = skip_braces(bytes, at)?;
                            text.get(from..at)?
                        }
                        _ => {
                            let from = at;
                            while !bytes.get(at)?.is_ascii_whitespace() && bytes[at] != b'>' {
                                at += 1;
                            }
                            text.get(from..at)?
                        }
                    };
                    attributes.push((key, Some(value)));
                }
            }
        }
    }

    fn attribute(&self, name: &str) -> Option<&'a str> {
        self.attributes
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .and_then(|(_, value)| *value)
    }

    /// `None` for data (`application/json`) and languages without a parser.
    fn script_language(&self, host: &Host) -> Option<ScriptLanguage> {
        if let Some(lang) = self.attribute("lang") {
            return match lang.to_ascii_lowercase().as_str() {
                "ts" | "typescript" => Some(ScriptLanguage::TypeScript),
                "tsx" => Some(ScriptLanguage::Tsx),
                "js" | "jsx" | "javascript" => Some(ScriptLanguage::JavaScript),
                _ => None,
            };
        }
        match self
            .attribute("type")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "" | "module" => Some(host.script),
            "text/typescript" | "application/typescript" => Some(ScriptLanguage::TypeScript),
            "text/babel" | "text/jsx" => Some(ScriptLanguage::JavaScript),
            kind if kind.contains("javascript") || kind.contains("ecmascript") => {
                Some(ScriptLanguage::JavaScript)
            }
            _ => None,
        }
    }
}

fn name_length(text: &str) -> usize {
    text.bytes()
        .take_while(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':')
        })
        .count()
}

/// The script between the two `---` lines opening a file, and the end of the
/// second one.
fn frontmatter(text: &str) -> Option<(Range<usize>, usize)> {
    let start = text.len()
        - text
            .trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n'])
            .len();
    let first = text[start..].split_inclusive('\n').next()?;
    if first.trim_end() != "---" {
        return None;
    }
    let body = start + first.len();
    let mut at = body;
    for line in text[body..].split_inclusive('\n') {
        if line.trim() == "---" {
            return Some((body..at, at + line.trim_end().len()));
        }
        at += line.len();
    }
    None
}

/// Offset of `</name`, in any case, from `from` on.
fn find_closing(text: &str, from: usize, name: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = from;
    while let Some(found) = text[at..].find("</") {
        let start = at + found;
        let after = start + 2 + name.len();
        if bytes
            .get(start + 2..after)
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(name.as_bytes()))
            && !bytes
                .get(after)
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        {
            return Some(start);
        }
        at = start + 2;
    }
    None
}

/// End of the `{ ... }` starting at `start`, ignoring braces in strings and
/// comments.
fn skip_braces(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0;
    let mut at = start;
    while let Some(byte) = bytes.get(at) {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                at += 2;
                while !bytes.get(at..at + 2)?.eq(b"*/") {
                    at += 1;
                }
                at += 1;
            }
            quote @ (b'"' | b'\'' | b'`') => {
                let mut end = at + 1;
                while let Some(byte) = bytes.get(end) {
                    if byte == quote {
                        at = end;
                        break;
                    }
                    // A lone apostrophe is text, not a string.
                    if *byte == b'\n' && *quote != b'`' {
                        break;
                    }
                    end += if *byte == b'\\' { 2 } else { 1 };
                }
            }
            _ => {}
        }
        at += 1;
    }
    None
}

/// The opening tag on one line, clipped.
fn label(tag: &str) -> String {
    const MAX_CHARS: usize = 80;
    let line = tag.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= MAX_CHARS {
        return line;
    }
    line.chars().take(MAX_CHARS).chain(['…']).collect()
}

#[cfg(test)]
mod tests {
    use camino::Utf8PathBuf;

    use super::{extract_deps, extract_symbols, host, pascal_case};
    use crate::deps::ImportKind;
    use crate::symbols::{Symbol, SymbolKind};

    fn symbols(path: &str, text: &str) -> Vec<Symbol> {
        let path = Utf8PathBuf::from(path);
        extract_symbols(0, &path, text, host(&path).unwrap()).unwrap()
    }

    fn lines(path: &str, text: &str) -> Vec<String> {
        symbols(path, text)
            .iter()
            .map(|s| format!("{}-{} {:?} {}", s.line, s.end_line, s.kind, s.name))
            .collect()
    }

    fn imports(path: &str, text: &str) -> Vec<(usize, ImportKind, String)> {
        let path = Utf8PathBuf::from(path);
        extract_deps(0, &path, text, host(&path).unwrap())
            .unwrap()
            .imports
            .into_iter()
            .map(|import| (import.line, import.kind, import.module))
            .collect()
    }

    const VUE: &str = "<!-- <script>const no = 1</script> -->\n\
<script lang=\"ts\">\nexport interface Row { id: number }\n</script>\n\
<script setup lang=\"ts\">\n\
import Icon from './Icon.vue'\n\
const é = '</div>', count = ref<number>(0)\n\
function toggle() { const local = 1 }\n\
</script>\n\
\n\
<template>\n\
  <p :class=\"a > b ? 'x' : 'y'\">{{ a <b }}</p>\n\
  <template v-if=\"ok\"><Icon /></template>\n\
  <file-tree\n    @open=\"toggle\" /><Icon />\n\
  <input id=\"name\"><input :id=\"dynamic\">\n\
</template>\n\
\n\
<i18n lang=\"json\">{\"a\": \"<Fake/>\"}</i18n>\n\
<style scoped>\n.a > .b {}\n</style>\n";

    #[test]
    fn vue_outline_lists_sections_scripts_and_template_parts() {
        assert_eq!(
            lines("src/user-card.vue", VUE),
            [
                "1-22 Component UserCard",
                "2-4 Section <script lang=\"ts\">",
                "3-3 Interface Row",
                "5-9 Section <script setup lang=\"ts\">",
                "7-7 Variable é",
                "7-7 Variable count",
                "8-8 Function toggle",
                "8-8 Variable local",
                "11-17 Section <template>",
                "13-13 Element Icon",
                "14-15 Element file-tree",
                "16-16 Element input#name",
                "19-19 Section <i18n lang=\"json\">",
                "20-22 Section <style scoped>",
            ]
        );
    }

    #[test]
    fn component_uses_without_import_are_dependencies() {
        assert_eq!(
            imports("src/UserCard.vue", VUE),
            [
                (6, ImportKind::EsImport, "./Icon.vue".to_owned()),
                (14, ImportKind::ComponentUse, "FileTree".to_owned()),
            ]
        );
        // A recursive component does not depend on itself.
        assert_eq!(imports("src/FileTree.vue", VUE).len(), 1);
    }

    #[test]
    fn svelte_expressions_are_not_markup() {
        let text = "<script>\n  export let items = [];\n  import Row from './Row.svelte';\n</script>\n\
{#if a <b && c > d}\n  <Row on:click={() => { if (a <B) { go('}') } }} {...rest} />\n{/if}\n<p>it's</p>\n<style>p {}</style>\n";
        assert_eq!(
            lines("List.svelte", text),
            [
                "1-9 Component List",
                "1-4 Section <script>",
                "2-2 Variable items",
                "6-6 Element Row",
                "9-9 Section <style>",
            ]
        );
        assert_eq!(imports("List.svelte", text).len(), 1);
    }

    #[test]
    fn astro_frontmatter_is_typescript_and_expressions_hold_markup() {
        let text = "---\nimport Card from '../Card.astro';\ninterface Props { title: string }\nconst rows = [] as Array<Props>;\n---\n\
<Layout>\n  {rows.map((row) => <Card {...row} title={`a > b`} />)}\n</Layout>\n<script>\n  const late = 1;\n</script>\n";
        assert_eq!(
            lines("src/pages/index.astro", text),
            [
                "1-11 Component Pages",
                "1-5 Section ---",
                "3-3 Interface Props",
                "4-4 Variable rows",
                "6-6 Element Layout",
                "7-7 Element Card",
                "9-11 Section <script>",
                "10-10 Variable late",
            ]
        );
        assert_eq!(
            imports("src/pages/index.astro", text),
            [
                (2, ImportKind::EsImport, "../Card.astro".to_owned()),
                (6, ImportKind::ComponentUse, "Layout".to_owned()),
            ]
        );
    }

    #[test]
    fn html_scripts_and_sources_are_followed_but_data_is_not() {
        let text = "<!DOCTYPE html>\n<html><head>\n<script type=\"application/json\">{\"a\": 1}</script>\n\
<script type=\"module\" src=\"/src/main.ts\"></script><SCRIPT src='lib/a.js'></SCRIPT>\n\
<script src=\"https://cdn.example/x.js\"></script>\n</head>\n<body>\n<main id=\"app\"></main>\n\
<script>\n  function start() {}\n</script><script>start()</script>\n</body></html>\n";
        assert_eq!(
            imports("web/page.html", text),
            [
                (4, ImportKind::MarkupSource, "/src/main.ts".to_owned()),
                (4, ImportKind::MarkupSource, "./lib/a.js".to_owned()),
            ]
        );
        let found = symbols("web/page.html", text);
        assert!(found.iter().any(|s| s.name == "main#app" && s.line == 8));
        assert!(
            found
                .iter()
                .any(|s| s.name == "start" && (s.line, s.column) == (10, 3))
        );
        assert!(!found.iter().any(|s| s.kind == SymbolKind::Component));
    }

    #[test]
    fn unfinished_files_never_panic() {
        for text in [
            VUE,
            "---\nconst a = 1;\n---\n<A b={`é${{}}`} c='</script>'>{a}</A>",
        ] {
            for (end, _) in text.char_indices() {
                for path in ["a.vue", "a.svelte", "a.astro", "a.html"] {
                    symbols(path, &text[..end]);
                    imports(path, &text[..end]);
                }
            }
        }
    }

    #[test]
    fn component_names_ignore_the_writing_style() {
        assert_eq!(pascal_case("file-tree_branch"), "FileTreeBranch");
        assert_eq!(pascal_case("FileTree"), "FileTree");
        assert_eq!(pascal_case("+page"), "Page");
    }
}
