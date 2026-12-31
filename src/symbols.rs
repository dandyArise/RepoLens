use anyhow::{Context, Result};
use camino::Utf8PathBuf;
use serde::{Deserialize, Serialize};
use tree_sitter::{Node, Parser};

use crate::index::{FileId, ProjectIndex};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    pub file_id: FileId,
    pub path: Utf8PathBuf,
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    #[serde(default)]
    pub signature_end_line: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Function,
    Method,
    Class,
    Struct,
    Enum,
    Interface,
    Trait,
    Impl,
    Type,
    Const,
    Module,
    Variable,
    Key,
    /// A component defined by a whole file, such as a `.vue` file.
    Component,
    /// A part of a file written in its own language: script, template, style.
    Section,
    /// A component or an identified element used in markup.
    Element,
}

impl SymbolKind {
    /// Sections and elements belong to the outline of their file only.
    pub fn is_definition(&self) -> bool {
        !matches!(self, Self::Section | Self::Element)
    }
}

pub fn extract_rust_symbols(
    file_id: FileId,
    path: &Utf8PathBuf,
    text: &str,
) -> Result<Vec<Symbol>> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .context("failed to load Rust tree-sitter grammar")?;
    let tree = parser
        .parse(text, None)
        .ok_or_else(|| anyhow::anyhow!("failed to parse Rust file"))?;

    let mut symbols = Vec::new();
    walk_rust(
        tree.root_node(),
        text.as_bytes(),
        file_id,
        path,
        false,
        &mut symbols,
    );
    Ok(symbols)
}

pub fn extract_javascript_symbols(
    file_id: FileId,
    path: &Utf8PathBuf,
    text: &str,
) -> Result<Vec<Symbol>> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_javascript::LANGUAGE.into())
        .context("failed to load JavaScript tree-sitter grammar")?;
    extract_ts_like_symbols(file_id, path, text, parser)
}

pub fn extract_typescript_symbols(
    file_id: FileId,
    path: &Utf8PathBuf,
    text: &str,
    tsx: bool,
) -> Result<Vec<Symbol>> {
    let mut parser = Parser::new();
    let language = if tsx {
        tree_sitter_typescript::LANGUAGE_TSX
    } else {
        tree_sitter_typescript::LANGUAGE_TYPESCRIPT
    };
    parser
        .set_language(&language.into())
        .context("failed to load TypeScript tree-sitter grammar")?;
    extract_ts_like_symbols(file_id, path, text, parser)
}

pub fn extract_python_symbols(
    file_id: FileId,
    path: &Utf8PathBuf,
    text: &str,
) -> Result<Vec<Symbol>> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .context("failed to load Python tree-sitter grammar")?;
    let tree = parser
        .parse(text, None)
        .ok_or_else(|| anyhow::anyhow!("failed to parse Python file"))?;

    let mut symbols = Vec::new();
    walk_python(
        tree.root_node(),
        text.as_bytes(),
        file_id,
        path,
        false,
        &mut symbols,
    );
    Ok(symbols)
}

pub fn extract_go_symbols(file_id: FileId, path: &Utf8PathBuf, text: &str) -> Result<Vec<Symbol>> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_go::LANGUAGE.into())
        .context("failed to load Go tree-sitter grammar")?;
    let tree = parser
        .parse(text, None)
        .ok_or_else(|| anyhow::anyhow!("failed to parse Go file"))?;

    let mut symbols = Vec::new();
    walk_go(
        tree.root_node(),
        text.as_bytes(),
        file_id,
        path,
        &mut symbols,
    );
    Ok(symbols)
}

pub fn extract_php_symbols(file_id: FileId, path: &Utf8PathBuf, text: &str) -> Result<Vec<Symbol>> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_php::LANGUAGE_PHP.into())
        .context("failed to load PHP tree-sitter grammar")?;
    let tree = parser
        .parse(text, None)
        .ok_or_else(|| anyhow::anyhow!("failed to parse PHP file"))?;

    let mut symbols = Vec::new();
    walk_php(
        tree.root_node(),
        text.as_bytes(),
        file_id,
        path,
        &mut symbols,
    );
    Ok(symbols)
}

pub fn extract_java_symbols(
    file_id: FileId,
    path: &Utf8PathBuf,
    text: &str,
) -> Result<Vec<Symbol>> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_java::LANGUAGE.into())
        .context("failed to load Java tree-sitter grammar")?;
    extract_generic_symbols(file_id, path, text, parser, java_symbol_from_node)
}

pub fn extract_c_sharp_symbols(
    file_id: FileId,
    path: &Utf8PathBuf,
    text: &str,
) -> Result<Vec<Symbol>> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_c_sharp::LANGUAGE.into())
        .context("failed to load C# tree-sitter grammar")?;
    extract_generic_symbols(file_id, path, text, parser, c_sharp_symbol_from_node)
}

pub fn extract_c_symbols(file_id: FileId, path: &Utf8PathBuf, text: &str) -> Result<Vec<Symbol>> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_c::LANGUAGE.into())
        .context("failed to load C tree-sitter grammar")?;
    extract_generic_symbols(file_id, path, text, parser, c_cpp_symbol_from_node)
}

pub fn extract_cpp_symbols(file_id: FileId, path: &Utf8PathBuf, text: &str) -> Result<Vec<Symbol>> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_cpp::LANGUAGE.into())
        .context("failed to load C++ tree-sitter grammar")?;
    extract_generic_symbols(file_id, path, text, parser, c_cpp_symbol_from_node)
}

pub fn extract_ruby_symbols(
    file_id: FileId,
    path: &Utf8PathBuf,
    text: &str,
) -> Result<Vec<Symbol>> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_ruby::LANGUAGE.into())
        .context("failed to load Ruby tree-sitter grammar")?;
    extract_generic_symbols(file_id, path, text, parser, ruby_symbol_from_node)
}

pub fn extract_json_symbols(
    file_id: FileId,
    path: &Utf8PathBuf,
    text: &str,
) -> Result<Vec<Symbol>> {
    let _: serde_json::Value = serde_json::from_str(text).context("failed to parse JSON")?;
    let mut symbols = Vec::new();
    let mut cursor = 0;
    collect_json_keys(file_id, path, "", text, &mut cursor, &mut symbols)?;
    Ok(symbols)
}

pub fn extract_toml_symbols(
    file_id: FileId,
    path: &Utf8PathBuf,
    text: &str,
) -> Result<Vec<Symbol>> {
    let document = toml_edit::Document::parse(text).context("failed to parse TOML")?;
    let mut symbols = Vec::new();
    collect_toml_keys(file_id, path, "", document.as_table(), text, &mut symbols);
    Ok(symbols)
}

pub fn extract_yaml_symbols(file_id: FileId, path: &Utf8PathBuf, text: &str) -> Vec<Symbol> {
    text.lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') || !trimmed.contains(':') {
                return None;
            }
            let key = trimmed.split_once(':')?.0.trim();
            if key.is_empty() || key.starts_with('-') {
                return None;
            }
            Some(Symbol {
                name: key.to_string(),
                kind: SymbolKind::Key,
                file_id,
                path: path.clone(),
                line: idx + 1,
                column: line.len() - trimmed.len() + 1,
                end_line: idx + 1,
                signature_end_line: None,
            })
        })
        .collect()
}

fn extract_ts_like_symbols(
    file_id: FileId,
    path: &Utf8PathBuf,
    text: &str,
    mut parser: Parser,
) -> Result<Vec<Symbol>> {
    let tree = parser
        .parse(text, None)
        .ok_or_else(|| anyhow::anyhow!("failed to parse JS/TS file"))?;

    let mut symbols = Vec::new();
    walk_ts_like(
        tree.root_node(),
        text.as_bytes(),
        file_id,
        path,
        false,
        &mut symbols,
    );
    Ok(symbols)
}

/// The outline shown by default: nested variables (locals inside functions or
/// methods) are noise. They are recognized by their indentation, compared with
/// the least indented symbol of the section when a file has sections.
pub fn visible_outline(index: &ProjectIndex, path: &Utf8PathBuf, all: bool) -> Vec<Symbol> {
    let mut symbols = outline(index, path);
    if all {
        return symbols;
    }
    let sections = symbols
        .iter()
        .filter(|section| section.kind == SymbolKind::Section)
        .map(|section| {
            let lines = section.line..=section.end_line;
            let top_level = symbols
                .iter()
                .filter(|symbol| symbol.kind.is_definition() && lines.contains(&symbol.line))
                .filter(|symbol| symbol.kind != SymbolKind::Component)
                .map(|symbol| symbol.column)
                .min()
                .unwrap_or(1);
            (lines, top_level)
        })
        .collect::<Vec<_>>();
    symbols.retain(|symbol| {
        symbol.kind != SymbolKind::Variable
            || symbol.column
                <= sections
                    .iter()
                    .find(|(lines, _)| lines.contains(&symbol.line))
                    .map_or(1, |(_, top_level)| *top_level)
    });
    symbols
}

fn symbol_line(symbol: &Symbol) -> String {
    format!(
        "{}:{}:{} {:?} {}\n",
        symbol.path, symbol.line, symbol.column, symbol.kind, symbol.name
    )
}

/// The text printed by `repolens outline`.
pub fn render_outline(index: &ProjectIndex, path: &Utf8PathBuf, all: bool) -> String {
    visible_outline(index, path, all)
        .iter()
        .map(symbol_line)
        .collect()
}

/// The text printed by `repolens symbol`.
pub fn render_symbols(index: &ProjectIndex, name: &str, limit: usize) -> String {
    find(index, name, limit).iter().map(symbol_line).collect()
}

pub fn outline(index: &ProjectIndex, path: &Utf8PathBuf) -> Vec<Symbol> {
    index
        .symbols
        .iter()
        .filter(|symbol| crate::index::same_path(&symbol.path, path))
        .cloned()
        .collect()
}

pub fn find(index: &ProjectIndex, name: &str, limit: usize) -> Vec<Symbol> {
    let needle = name.to_ascii_lowercase();
    if let Some(ids) = index.symbols_by_name.get(&needle) {
        return ids
            .iter()
            .take(limit)
            .filter_map(|id| index.symbols.get(*id as usize))
            .cloned()
            .collect();
    }

    index
        .symbols
        .iter()
        .filter(|symbol| symbol.kind.is_definition())
        .filter(|symbol| symbol.name.to_ascii_lowercase().contains(&needle))
        .take(limit)
        .cloned()
        .collect()
}

fn walk_rust(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
    in_impl: bool,
    symbols: &mut Vec<Symbol>,
) {
    if let Some(symbol) = symbol_from_node(node, source, file_id, path, in_impl) {
        symbols.push(symbol);
    }

    let next_in_impl = in_impl || node.kind() == "impl_item";
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_rust(child, source, file_id, path, next_in_impl, symbols);
    }
}

fn walk_ts_like(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
    in_class: bool,
    symbols: &mut Vec<Symbol>,
) {
    if matches!(node.kind(), "lexical_declaration" | "variable_declaration") {
        if !in_class {
            symbols.extend(variable_symbols(node, source, file_id, path));
        }
    } else if let Some(symbol) = ts_like_symbol_from_node(node, source, file_id, path) {
        symbols.push(symbol);
    }

    let next_in_class = in_class || node.kind() == "class_body";
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_ts_like(child, source, file_id, path, next_in_class, symbols);
    }
}

fn walk_python(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
    in_class: bool,
    symbols: &mut Vec<Symbol>,
) {
    if let Some(symbol) = python_symbol_from_node(node, source, file_id, path, in_class) {
        symbols.push(symbol);
    }

    let next_in_class = in_class || node.kind() == "class_definition";
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_python(child, source, file_id, path, next_in_class, symbols);
    }
}

fn walk_go(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
    symbols: &mut Vec<Symbol>,
) {
    if let Some(symbol) = go_symbol_from_node(node, source, file_id, path) {
        symbols.push(symbol);
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_go(child, source, file_id, path, symbols);
    }
}

fn walk_php(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
    symbols: &mut Vec<Symbol>,
) {
    if let Some(symbol) = php_symbol_from_node(node, source, file_id, path) {
        symbols.push(symbol);
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_php(child, source, file_id, path, symbols);
    }
}

fn extract_generic_symbols(
    file_id: FileId,
    path: &Utf8PathBuf,
    text: &str,
    mut parser: Parser,
    symbol_fn: fn(Node, &[u8], FileId, &Utf8PathBuf) -> Option<Symbol>,
) -> Result<Vec<Symbol>> {
    let tree = parser
        .parse(text, None)
        .ok_or_else(|| anyhow::anyhow!("failed to parse file"))?;
    let mut symbols = Vec::new();
    walk_generic(
        tree.root_node(),
        text.as_bytes(),
        file_id,
        path,
        &mut symbols,
        symbol_fn,
    );
    Ok(symbols)
}

fn walk_generic(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
    symbols: &mut Vec<Symbol>,
    symbol_fn: fn(Node, &[u8], FileId, &Utf8PathBuf) -> Option<Symbol>,
) {
    if let Some(symbol) = symbol_fn(node, source, file_id, path) {
        symbols.push(symbol);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_generic(child, source, file_id, path, symbols, symbol_fn);
    }
}

fn symbol_from_node(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
    in_impl: bool,
) -> Option<Symbol> {
    let kind = match node.kind() {
        "function_item" => {
            if in_impl {
                SymbolKind::Method
            } else {
                SymbolKind::Function
            }
        }
        "struct_item" => SymbolKind::Struct,
        "enum_item" => SymbolKind::Enum,
        "trait_item" => SymbolKind::Trait,
        "impl_item" => SymbolKind::Impl,
        "type_item" => SymbolKind::Type,
        "const_item" => SymbolKind::Const,
        "mod_item" => SymbolKind::Module,
        _ => return None,
    };

    let name = match kind {
        SymbolKind::Impl => impl_name(node, source)?,
        _ => node
            .child_by_field_name("name")?
            .utf8_text(source)
            .ok()?
            .to_string(),
    };
    let start = node.start_position();
    let end = node.end_position();
    Some(Symbol {
        name,
        kind,
        file_id,
        path: path.clone(),
        line: start.row + 1,
        column: start.column + 1,
        end_line: end.row + 1,
        signature_end_line: signature_end_line(node),
    })
}

fn ts_like_symbol_from_node(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
) -> Option<Symbol> {
    let (kind, name) = match node.kind() {
        "function_declaration" => (
            SymbolKind::Function,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        "method_definition" | "method_signature" => (
            SymbolKind::Method,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        "class_declaration" => (
            SymbolKind::Class,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        "interface_declaration" => (
            SymbolKind::Interface,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        "type_alias_declaration" => (
            SymbolKind::Type,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        _ => return None,
    };

    let start = node.start_position();
    let end = node.end_position();
    Some(Symbol {
        name,
        kind,
        file_id,
        path: path.clone(),
        line: start.row + 1,
        column: start.column + 1,
        end_line: end.row + 1,
        signature_end_line: signature_end_line(node),
    })
}

/// One symbol per declared name. All of them take the column of the statement,
/// `export` included: it tells top-level variables from local ones.
fn variable_symbols(
    declaration: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
) -> Vec<Symbol> {
    let statement = declaration
        .parent()
        .filter(|parent| parent.kind() == "export_statement")
        .unwrap_or(declaration);
    let column = statement.start_position().column + 1;
    let mut cursor = declaration.walk();
    declaration
        .children(&mut cursor)
        .filter(|child| child.kind() == "variable_declarator")
        .filter_map(|declarator| {
            let name = declarator.child_by_field_name("name")?;
            let kind = match declarator.child_by_field_name("value").map(|v| v.kind()) {
                Some("arrow_function" | "function_expression") => SymbolKind::Function,
                Some("class" | "class_declaration") => SymbolKind::Class,
                _ => SymbolKind::Variable,
            };
            Some(Symbol {
                name: name.utf8_text(source).ok()?.to_string(),
                kind,
                file_id,
                path: path.clone(),
                line: declarator.start_position().row + 1,
                column,
                end_line: declarator.end_position().row + 1,
                signature_end_line: None,
            })
        })
        .collect()
}

fn python_symbol_from_node(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
    in_class: bool,
) -> Option<Symbol> {
    let (kind, name) = match node.kind() {
        "function_definition" => (
            if in_class {
                SymbolKind::Method
            } else {
                SymbolKind::Function
            },
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        "class_definition" => (
            SymbolKind::Class,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        "assignment" if !in_class => (
            SymbolKind::Variable,
            node.child_by_field_name("left")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        _ => return None,
    };

    let start = node.start_position();
    let end = node.end_position();
    Some(Symbol {
        name,
        kind,
        file_id,
        path: path.clone(),
        line: start.row + 1,
        column: start.column + 1,
        end_line: end.row + 1,
        signature_end_line: signature_end_line(node),
    })
}

fn go_symbol_from_node(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
) -> Option<Symbol> {
    let (kind, name) = match node.kind() {
        "function_declaration" => (
            SymbolKind::Function,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        "method_declaration" => (
            SymbolKind::Method,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        "type_spec" => (
            SymbolKind::Type,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        "const_spec" => (
            SymbolKind::Const,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        "var_spec" => (
            SymbolKind::Variable,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        _ => return None,
    };

    let start = node.start_position();
    let end = node.end_position();
    Some(Symbol {
        name,
        kind,
        file_id,
        path: path.clone(),
        line: start.row + 1,
        column: start.column + 1,
        end_line: end.row + 1,
        signature_end_line: signature_end_line(node),
    })
}

fn php_symbol_from_node(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
) -> Option<Symbol> {
    let (kind, name) = match node.kind() {
        "function_definition" => (
            SymbolKind::Function,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .trim_start_matches('$')
                .to_string(),
        ),
        "method_declaration" => (
            SymbolKind::Method,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        "class_declaration" => (
            SymbolKind::Class,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        "interface_declaration" => (
            SymbolKind::Interface,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        "trait_declaration" => (
            SymbolKind::Trait,
            node.child_by_field_name("name")?
                .utf8_text(source)
                .ok()?
                .to_string(),
        ),
        _ => return None,
    };

    let start = node.start_position();
    let end = node.end_position();
    Some(Symbol {
        name,
        kind,
        file_id,
        path: path.clone(),
        line: start.row + 1,
        column: start.column + 1,
        end_line: end.row + 1,
        signature_end_line: signature_end_line(node),
    })
}

fn java_symbol_from_node(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
) -> Option<Symbol> {
    let kind = match node.kind() {
        "class_declaration" => SymbolKind::Class,
        "interface_declaration" => SymbolKind::Interface,
        "enum_declaration" => SymbolKind::Enum,
        "method_declaration" | "constructor_declaration" => SymbolKind::Method,
        "field_declaration" => SymbolKind::Variable,
        _ => return None,
    };
    named_symbol(node, source, file_id, path, kind)
}

fn c_sharp_symbol_from_node(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
) -> Option<Symbol> {
    let kind = match node.kind() {
        "class_declaration" => SymbolKind::Class,
        "interface_declaration" => SymbolKind::Interface,
        "enum_declaration" => SymbolKind::Enum,
        "struct_declaration" => SymbolKind::Struct,
        "method_declaration" | "constructor_declaration" => SymbolKind::Method,
        "property_declaration" | "field_declaration" => SymbolKind::Variable,
        _ => return None,
    };
    named_symbol(node, source, file_id, path, kind)
}

fn c_cpp_symbol_from_node(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
) -> Option<Symbol> {
    let kind = match node.kind() {
        "function_definition" => SymbolKind::Function,
        "struct_specifier" => SymbolKind::Struct,
        "class_specifier" => SymbolKind::Class,
        "enum_specifier" => SymbolKind::Enum,
        "type_definition" | "alias_declaration" => SymbolKind::Type,
        _ => return None,
    };
    let name = node
        .child_by_field_name("name")
        .and_then(|name| name.utf8_text(source).ok().map(str::to_string))
        .or_else(|| first_identifier(node, source))?;
    Some(make_symbol(node, file_id, path, kind, name))
}

fn ruby_symbol_from_node(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
) -> Option<Symbol> {
    let kind = match node.kind() {
        "class" => SymbolKind::Class,
        "module" => SymbolKind::Module,
        "method" | "singleton_method" => SymbolKind::Function,
        "assignment" => SymbolKind::Variable,
        _ => return None,
    };
    named_symbol(node, source, file_id, path, kind.clone()).or_else(|| {
        first_identifier(node, source).map(|name| make_symbol(node, file_id, path, kind, name))
    })
}

fn named_symbol(
    node: Node,
    source: &[u8],
    file_id: FileId,
    path: &Utf8PathBuf,
    kind: SymbolKind,
) -> Option<Symbol> {
    let name = node
        .child_by_field_name("name")?
        .utf8_text(source)
        .ok()?
        .trim_start_matches('$')
        .to_string();
    Some(make_symbol(node, file_id, path, kind, name))
}

fn make_symbol(
    node: Node,
    file_id: FileId,
    path: &Utf8PathBuf,
    kind: SymbolKind,
    name: String,
) -> Symbol {
    let start = node.start_position();
    let end = node.end_position();
    Symbol {
        name,
        kind,
        file_id,
        path: path.clone(),
        line: start.row + 1,
        column: start.column + 1,
        end_line: end.row + 1,
        signature_end_line: signature_end_line(node),
    }
}

fn first_identifier(node: Node, source: &[u8]) -> Option<String> {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if matches!(
            child.kind(),
            "identifier" | "type_identifier" | "field_identifier" | "constant"
        ) {
            return child.utf8_text(source).ok().map(str::to_string);
        }
        if let Some(found) = first_identifier(child, source) {
            return Some(found);
        }
    }
    None
}

fn collect_json_keys(
    file_id: FileId,
    path: &Utf8PathBuf,
    prefix: &str,
    text: &str,
    cursor: &mut usize,
    symbols: &mut Vec<Symbol>,
) -> Result<()> {
    skip_json_whitespace(text, cursor);
    if text.as_bytes().get(*cursor) != Some(&b'{') {
        skip_json_value(text, cursor);
        return Ok(());
    }
    *cursor += 1;
    let mut members = std::collections::BTreeMap::new();
    loop {
        skip_json_whitespace(text, cursor);
        if text.as_bytes().get(*cursor) == Some(&b'}') {
            *cursor += 1;
            break;
        }
        let start = *cursor;
        skip_json_string(text, cursor);
        let key: String = serde_json::from_str(&text[start..*cursor])?;
        let name = config_key_name(prefix, &key);
        let mut member_symbols = vec![config_symbol(file_id, path, name.clone(), text, start)];
        skip_json_whitespace(text, cursor);
        *cursor += 1; // The colon is guaranteed by the initial JSON validation.
        collect_json_keys(file_id, path, &name, text, cursor, &mut member_symbols)?;
        // Match serde_json's map ordering and last-value-wins duplicate semantics.
        members.insert(key, member_symbols);
        skip_json_whitespace(text, cursor);
        if text.as_bytes().get(*cursor) == Some(&b',') {
            *cursor += 1;
        }
    }
    symbols.extend(members.into_values().flatten());
    Ok(())
}

fn skip_json_whitespace(text: &str, cursor: &mut usize) {
    while text
        .as_bytes()
        .get(*cursor)
        .is_some_and(u8::is_ascii_whitespace)
    {
        *cursor += 1;
    }
}

// These scanners only run after serde_json has validated the complete document.
// Strings are skipped as tokens so quoted key-like text cannot become a symbol.
fn skip_json_string(text: &str, cursor: &mut usize) {
    *cursor += 1;
    while let Some(byte) = text.as_bytes().get(*cursor) {
        *cursor += 1;
        match byte {
            b'\\' => *cursor += 1,
            b'"' => break,
            _ => {}
        }
    }
}

fn skip_json_value(text: &str, cursor: &mut usize) {
    skip_json_whitespace(text, cursor);
    let mut depth = 0;
    while let Some(byte) = text.as_bytes().get(*cursor) {
        match byte {
            b'"' => {
                skip_json_string(text, cursor);
                if depth == 0 {
                    return;
                }
                continue;
            }
            b'[' | b'{' => depth += 1,
            b']' | b'}' if depth == 0 => return,
            b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    *cursor += 1;
                    return;
                }
            }
            b',' if depth == 0 => return,
            _ => {}
        }
        *cursor += 1;
    }
}

fn collect_toml_keys(
    file_id: FileId,
    path: &Utf8PathBuf,
    prefix: &str,
    table: &dyn toml_edit::TableLike,
    text: &str,
    symbols: &mut Vec<Symbol>,
) {
    for (key, value) in table.iter() {
        let name = config_key_name(prefix, key);
        if let Some(span) = table.key(key).and_then(toml_edit::Key::span) {
            symbols.push(config_symbol(file_id, path, name.clone(), text, span.start));
        }
        if let Some(child) = value.as_table_like() {
            collect_toml_keys(file_id, path, &name, child, text, symbols);
        }
    }
}

fn config_key_name(prefix: &str, key: &str) -> String {
    if prefix.is_empty() {
        key.to_string()
    } else {
        format!("{prefix}.{key}")
    }
}

fn config_symbol(
    file_id: FileId,
    path: &Utf8PathBuf,
    name: String,
    text: &str,
    offset: usize,
) -> Symbol {
    let before = &text[..offset];
    let line = before.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let column = before.rfind('\n').map_or(offset + 1, |last| offset - last);
    Symbol {
        name,
        kind: SymbolKind::Key,
        file_id,
        path: path.clone(),
        line,
        column,
        end_line: line,
        signature_end_line: None,
    }
}

fn signature_end_line(node: Node) -> Option<usize> {
    let function = if node.kind() == "variable_declarator" {
        node.child_by_field_name("value")?
    } else {
        node
    };
    let body = function.child_by_field_name("body")?;
    let row = body.start_position().row;
    Some(
        if matches!(body.kind(), "block" | "body_statement")
            && matches!(
                function.kind(),
                "function_definition" | "method" | "singleton_method"
            )
        {
            row.max(function.start_position().row + 1)
        } else {
            row + 1
        },
    )
}

fn impl_name(node: Node, source: &[u8]) -> Option<String> {
    let mut cursor = node.walk();
    let mut parts = Vec::new();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "type_identifier" | "scoped_type_identifier" | "generic_type" => {
                parts.push(child.utf8_text(source).ok()?.to_string());
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        Some("impl".to_string())
    } else {
        Some(parts.join(" for "))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn exported_variables_are_top_level_and_section_locals_are_not() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.ts"),
            "export const one = 1, two = 2;\nexport const run = () => {\n  const local = 1;\n};\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("b.svelte"),
            "<script>\n  let top = 1;\n  function go() {\n    let local = 1;\n  }\n</script>\n",
        )
        .unwrap();
        let index = crate::index::ProjectIndex::build(dir.path()).unwrap();
        let names = |path: &str, all| {
            super::visible_outline(&index, &path.into(), all)
                .into_iter()
                .map(|symbol| symbol.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("a.ts", false), ["one", "two", "run"]);
        assert_eq!(names("a.ts", true), ["one", "two", "run", "local"]);
        assert_eq!(names("b.svelte", false), ["B", "<script>", "top", "go"]);
        assert_eq!(names("b.svelte", true).len(), 5);
    }

    use camino::Utf8PathBuf;

    use super::{
        SymbolKind, extract_c_sharp_symbols, extract_c_symbols, extract_cpp_symbols,
        extract_go_symbols, extract_java_symbols, extract_json_symbols, extract_php_symbols,
        extract_python_symbols, extract_ruby_symbols, extract_rust_symbols, extract_toml_symbols,
        extract_typescript_symbols, extract_yaml_symbols,
    };

    #[test]
    fn extracts_rust_symbols() {
        let text = r#"
struct User;
enum Mode { A }
trait Run { fn run(&self); }
impl User { fn new() -> Self { User } }
fn main() {}
const X: u8 = 1;
type Id = u64;
mod inner {}
"#;
        let symbols = extract_rust_symbols(0, &Utf8PathBuf::from("main.rs"), text).unwrap();

        assert!(
            symbols
                .iter()
                .any(|s| s.name == "User" && s.kind == SymbolKind::Struct)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "new" && s.kind == SymbolKind::Method)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "main" && s.kind == SymbolKind::Function)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "inner" && s.kind == SymbolKind::Module)
        );
    }

    #[test]
    fn extracts_typescript_symbols() {
        let text = r#"
interface User { id: string }
type Id = string;
class Service { run() {} }
function makeUser() {}
const helper = () => {};
let value = 1;
"#;
        let symbols =
            extract_typescript_symbols(0, &Utf8PathBuf::from("main.ts"), text, false).unwrap();

        assert!(
            symbols
                .iter()
                .any(|s| s.name == "User" && s.kind == SymbolKind::Interface)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "Id" && s.kind == SymbolKind::Type)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "Service" && s.kind == SymbolKind::Class)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "run" && s.kind == SymbolKind::Method)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "makeUser" && s.kind == SymbolKind::Function)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "helper" && s.kind == SymbolKind::Function)
        );
    }

    #[test]
    fn extracts_python_symbols() {
        let text = r#"
VALUE = 1

class Service:
    def run(self):
        pass

def make_user():
    return Service()
"#;
        let symbols = extract_python_symbols(0, &Utf8PathBuf::from("main.py"), text).unwrap();

        assert!(
            symbols
                .iter()
                .any(|s| s.name == "VALUE" && s.kind == SymbolKind::Variable)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "Service" && s.kind == SymbolKind::Class)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "run" && s.kind == SymbolKind::Method)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "make_user" && s.kind == SymbolKind::Function)
        );
    }

    #[test]
    fn extracts_go_symbols() {
        let text = r#"
package main

type User struct {}
const Version = "1"
var Count = 1
func NewUser() User { return User{} }
func (u User) Run() {}
"#;
        let symbols = extract_go_symbols(0, &Utf8PathBuf::from("main.go"), text).unwrap();

        assert!(symbols.iter().any(|s| s.name == "User"));
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "NewUser" && s.kind == SymbolKind::Function)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "Run" && s.kind == SymbolKind::Method)
        );
    }

    #[test]
    fn extracts_php_symbols() {
        let text = r#"
<?php
class Service { public function run() {} }
interface Contract {}
function make_user() {}
"#;
        let symbols = extract_php_symbols(0, &Utf8PathBuf::from("main.php"), text).unwrap();

        assert!(
            symbols
                .iter()
                .any(|s| s.name == "Service" && s.kind == SymbolKind::Class)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "Contract" && s.kind == SymbolKind::Interface)
        );
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "make_user" && s.kind == SymbolKind::Function)
        );
    }

    #[test]
    fn extracts_java_symbols() {
        let text = "package app; import java.util.List; class Service { void run() {} } interface Contract {}";
        let symbols = extract_java_symbols(0, &Utf8PathBuf::from("Service.java"), text).unwrap();
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "Service" && s.kind == SymbolKind::Class)
        );
        assert!(symbols.iter().any(|s| s.name == "run"));
    }

    #[test]
    fn extracts_c_sharp_symbols() {
        let text = "using System; class Service { void Run() {} } interface IRun {}";
        let symbols = extract_c_sharp_symbols(0, &Utf8PathBuf::from("Service.cs"), text).unwrap();
        assert!(
            symbols
                .iter()
                .any(|s| s.name == "Service" && s.kind == SymbolKind::Class)
        );
        assert!(symbols.iter().any(|s| s.name == "Run"));
    }

    #[test]
    fn extracts_c_and_cpp_symbols() {
        let c_symbols = extract_c_symbols(
            0,
            &Utf8PathBuf::from("main.c"),
            "#include <stdio.h>\nstruct User { int id; };\nint run() { return 1; }\n",
        )
        .unwrap();
        let cpp_symbols = extract_cpp_symbols(
            0,
            &Utf8PathBuf::from("main.cpp"),
            "#include <vector>\nclass Service { void run() {} };\nint main() { return 0; }\n",
        )
        .unwrap();
        assert!(c_symbols.iter().any(|s| s.name == "run"));
        assert!(cpp_symbols.iter().any(|s| s.name == "Service"));
    }

    #[test]
    fn extracts_ruby_symbols() {
        let text = "require 'json'\nmodule App\nclass Service\n def run\n end\nend\nend\n";
        let symbols = extract_ruby_symbols(0, &Utf8PathBuf::from("app.rb"), text).unwrap();
        assert!(symbols.iter().any(|s| s.name == "App"));
        assert!(symbols.iter().any(|s| s.name == "Service"));
        assert!(symbols.iter().any(|s| s.name == "run"));
    }

    #[test]
    fn config_symbols_report_source_positions() {
        let json = "{\n  \"message\": \"\\\"name\\\": ignored\",\n  \"nested\": {\n    \"name\": 1,\n    \"escaped\\u0020key\": true\n  },\n  \"name\": 2\n}";
        let symbols = extract_json_symbols(0, &Utf8PathBuf::from("config.json"), json).unwrap();
        for (name, line, column) in [
            ("nested", 3, 3),
            ("nested.name", 4, 5),
            ("nested.escaped key", 5, 5),
            ("name", 7, 3),
        ] {
            let symbol = symbols.iter().find(|symbol| symbol.name == name).unwrap();
            assert_eq!((symbol.line, symbol.column), (line, column), "{name}");
            assert!(symbol.end_line >= symbol.line);
        }

        let toml = "# package.name = fake\n[package]\nname = 'real'\n[package.metadata]\n  \"display name\" = 'App'\ninline = { nested = 1 }\n";
        let symbols = extract_toml_symbols(0, &Utf8PathBuf::from("config.toml"), toml).unwrap();
        for (name, line, column) in [
            ("package", 2, 2),
            ("package.name", 3, 1),
            ("package.metadata", 4, 10),
            ("package.metadata.display name", 5, 3),
            ("package.metadata.inline", 6, 1),
            ("package.metadata.inline.nested", 6, 12),
        ] {
            let symbol = symbols.iter().find(|symbol| symbol.name == name).unwrap();
            assert_eq!((symbol.line, symbol.column), (line, column), "{name}");
        }
    }

    #[test]
    fn extracts_config_symbols() {
        let json = extract_json_symbols(
            0,
            &Utf8PathBuf::from("package.json"),
            r#"{"scripts":{"test":"x"}}"#,
        )
        .unwrap();
        let toml =
            extract_toml_symbols(0, &Utf8PathBuf::from("Cargo.toml"), "[package]\nname='x'\n")
                .unwrap();
        let yaml = extract_yaml_symbols(
            0,
            &Utf8PathBuf::from("config.yml"),
            "name: app\nnested:\n  value: 1\n",
        );
        assert!(json.iter().any(|s| s.name == "scripts.test"));
        assert!(toml.iter().any(|s| s.name == "package.name"));
        assert!(yaml.iter().any(|s| s.name == "name"));
    }
}
