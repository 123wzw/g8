use std::path::Path;
use tree_sitter::{Language, Node, Parser, Query, QueryCursor};
use tracing::{debug, info};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FileChange {
    pub filename: String,
    pub content: String,
    pub added_lines: Vec<usize>,
    pub language: String,
}

impl FileChange {
    pub fn change_weight(&self) -> usize {
        let added = self.added_lines.len();
        let content_lines = self.content.lines().count();
        let language_weight = if self.language == "unknown" { 1 } else { 3 };
        added * 2 + content_lines.saturating_sub(added) + language_weight
    }
}

pub fn rank_files_by_significance(files: &mut [FileChange], top_n: usize) -> (Vec<FileChange>, Vec<FileChange>) {
    files.sort_by(|a, b| b.change_weight().cmp(&a.change_weight()));
    let split_at = top_n.min(files.len());
    let llm_files = files[..split_at].to_vec();
    let rule_only_files = files[split_at..].to_vec();
    info!(
        "Ranked {} files: top {} for LLM, {} for rules-only",
        files.len().max(split_at),
        llm_files.len(),
        rule_only_files.len()
    );
    (llm_files, rule_only_files)
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct CodeContext {
    pub name: String,
    pub kind: String,
    pub start_line: usize,
    pub end_line: usize,
    pub source: String,
}

pub fn parse_diff(diff: &str) -> Vec<FileChange> {
    let mut files = Vec::new();
    let mut current_file: Option<FileChange> = None;
    let mut current_content = String::new();
    let mut added_lines = Vec::new();
    let mut line_number = 0usize;

    for line in diff.lines() {
        if line.starts_with("diff --git") {
            if let Some(mut f) = current_file.take() {
                f.content = current_content;
                f.added_lines = added_lines;
                files.push(f);
            }
            line_number = 0;
            current_content = String::new();
            added_lines = Vec::new();
        } else if line.starts_with("+++ b/") || line.starts_with("--- a/") {
            if line.starts_with("+++ b/") {
                let filename = line.trim_start_matches("+++ b/").to_string();
                let lang = detect_language(&filename);
                current_file = Some(FileChange {
                    filename,
                    content: String::new(),
                    added_lines: Vec::new(),
                    language: lang,
                });
            }
        } else if line.starts_with("@@") {
            if let Some(captures) = regex_captures(line) {
                line_number = captures;
            }
        } else if line.starts_with('+') && !line.starts_with("+++") {
            line_number += 1;
            added_lines.push(line_number);
            current_content.push_str(line.trim_start_matches('+'));
            current_content.push('\n');
        } else if line.starts_with('-') {
        } else {
            line_number += 1;
            if !line.is_empty() {
                current_content.push_str(line);
                current_content.push('\n');
            }
        }
    }

    if let Some(mut f) = current_file.take() {
        f.content = current_content;
        f.added_lines = added_lines;
        files.push(f);
    }

    files
}

fn regex_captures(line: &str) -> Option<usize> {
    let re = regex::Regex::new(r"@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@").ok()?;
    let caps = re.captures(line)?;
    caps[1].parse().ok()
}

fn detect_language(filename: &str) -> String {
    match Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
    {
        "rs" => "rust",
        "py" => "python",
        "js" | "jsx" | "mjs" => "javascript",
        "ts" | "tsx" => "typescript",
        "go" => "go",
        "java" => "java",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" => "cpp",
        _ => "unknown",
    }
    .to_string()
}

fn get_language(lang: &str) -> Option<Language> {
    match lang {
        "rust" => Some(tree_sitter_rust::LANGUAGE.into()),
        "python" => Some(tree_sitter_python::LANGUAGE.into()),
        "javascript" => Some(tree_sitter_javascript::LANGUAGE.into()),
        "go" => Some(tree_sitter_go::LANGUAGE.into()),
        _ => None,
    }
}

pub fn extract_contexts(filename: &str, content: &str) -> Vec<CodeContext> {
    let lang_str = detect_language(filename);
    let language = match get_language(&lang_str) {
        Some(l) => l,
        None => return Vec::new(),
    };

    let mut parser = Parser::new();
    parser.set_language(&language).ok();

    let tree = match parser.parse(content, None) {
        Some(t) => t,
        None => return Vec::new(),
    };

    let mut contexts = Vec::new();
    let root = tree.root_node();
    collect_contexts(&root, content, &mut contexts);
    contexts
}

fn collect_contexts<'a>(node: &Node<'a>, source: &str, contexts: &mut Vec<CodeContext>) {
    let kind = node.kind();

    if is_context_node(kind) {
        let name = get_node_name(node, source);
        let start_line = node.start_position().row + 1;
        let end_line = node.end_position().row + 1;
        let node_source = source[node.byte_range()].to_string();

        contexts.push(CodeContext {
            name,
            kind: kind.to_string(),
            start_line,
            end_line,
            source: node_source,
        });
    }

    for i in 0..node.child_count() {
        if let Some(child) = node.child(i) {
            collect_contexts(&child, source, contexts);
        }
    }
}

fn is_context_node(kind: &str) -> bool {
    matches!(
        kind,
        "function_definition"
            | "function_item"
            | "function_declaration"
            | "method_definition"
            | "method_declaration"
            | "class_definition"
            | "class_declaration"
            | "impl_item"
            | "struct_item"
            | "enum_item"
            | "trait_item"
            | "interface_declaration"
            | "type_declaration"
            | "variable_declaration"
            | "let_statement"
            | "assignment"
            | "const_item"
            | "static_item"
    )
}

fn get_node_name<'a>(node: &Node<'a>, source: &str) -> String {
    let kind = node.kind();

    match kind {
        "function_item" | "function_definition" | "function_declaration" => {
            find_child_by_type(node, "identifier", source)
                .or_else(|| find_child_by_type(node, "name", source))
        }
        "method_definition" | "method_declaration" => {
            find_child_by_type(node, "property_identifier", source)
                .or_else(|| find_child_by_type(node, "identifier", source))
        }
        "class_definition" | "class_declaration" => {
            find_child_by_type(node, "identifier", source)
                .or_else(|| find_child_by_type(node, "name", source))
        }
        "struct_item" | "enum_item" | "trait_item" => {
            find_child_by_type(node, "type_identifier", source)
        }
        "impl_item" => find_child_by_type(node, "type_identifier", source),
        "const_item" | "static_item" => {
            find_child_by_type(node, "identifier", source)
        }
        "variable_declaration" | "let_statement" => {
            find_child_by_type(node, "identifier", source)
        }
        _ => None,
    }
    .unwrap_or_else(|| format!("<anonymous_{}>", kind))
}

fn find_child_by_type<'a>(node: &Node<'a>, target_type: &str, source: &str) -> Option<String> {
    for i in 0..node.child_count() {
        let child = node.child(i)?;
        if child.kind() == target_type {
            return Some(source[child.byte_range()].to_string());
        }
        if let Some(result) = find_child_by_type(&child, target_type, source) {
            return Some(result);
        }
    }
    None
}

pub fn query_ast_patterns(content: &str, language: &str, pattern: &str) -> Vec<CodeContext> {
    debug!("Querying AST for language: {}, pattern length: {}", language, pattern.len());
    Vec::new()
}

fn source_name(node: &Node, source: &str) -> String {
    for i in 0..node.child_count() {
        let child = node.child(i).unwrap();
        if child.kind() == "identifier"
            || child.kind() == "type_identifier"
            || child.kind() == "name"
            || child.kind() == "property_identifier"
        {
            return source[child.byte_range()].to_string();
        }
    }
    node.kind().to_string()
}
