pub mod c_cpp;
pub mod csharp;
pub mod go;
pub mod java;
pub mod kotlin;
pub mod openapi;
pub mod php;
pub mod protobuf;
pub mod python;
pub mod queries;
pub mod ruby;
pub mod rust;
pub mod sql;
pub mod typescript;

use tree_sitter::{Language, Node};

use crate::model::{FileKind, RoleSignal};

/// Returns the bundled `tree-sitter` [`Language`] for source/schema [`FileKind`]s that use a
/// `tree-sitter` grammar, returning `None` for non-AST formats (OpenAPI and manifests/configs).
pub fn tree_sitter_language_for(kind: FileKind) -> Option<Language> {
    match kind {
        FileKind::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
        FileKind::TypeScript => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
        FileKind::Tsx => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
        FileKind::JavaScript => Some(tree_sitter_javascript::LANGUAGE.into()),
        FileKind::Python => Some(tree_sitter_python::LANGUAGE.into()),
        FileKind::Sql => Some(tree_sitter_sequel::LANGUAGE.into()),
        FileKind::Go => Some(tree_sitter_go::LANGUAGE.into()),
        FileKind::Java => Some(tree_sitter_java::LANGUAGE.into()),
        FileKind::Kotlin => Some(tree_sitter_kotlin_ng::LANGUAGE.into()),
        FileKind::CSharp => Some(tree_sitter_c_sharp::LANGUAGE.into()),
        FileKind::Php => Some(tree_sitter_php::LANGUAGE_PHP.into()),
        FileKind::Ruby => Some(tree_sitter_ruby::LANGUAGE.into()),
        FileKind::C => Some(tree_sitter_c::LANGUAGE.into()),
        FileKind::Cpp => Some(tree_sitter_cpp::LANGUAGE.into()),
        FileKind::Protobuf => Some(tree_sitter_proto::LANGUAGE.into()),
        _ => None,
    }
}

pub fn record_messaging_method_signal(member: &str, signals: &mut Vec<RoleSignal>) {
    let signal = match member {
        "publish" | "produce" | "send" | "send_result" | "emit" | "send_task" | "delay"
        | "apply_async" | "sendBatch" => Some(RoleSignal::MessagingPublishCall),
        "subscribe" | "consume" | "poll" | "recv" | "on_message" => {
            Some(RoleSignal::MessagingConsumeCall)
        }
        _ => None,
    };
    if let Some(sig) = signal
        && !signals.contains(&sig)
    {
        signals.push(sig);
    }
}

pub fn blake3_digest(normalized: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grafr:body:v1\0");
    hasher.update(normalized.as_bytes());
    let hex = hasher.finalize().to_hex();
    format!("blake3:{}", &hex[..32])
}

pub fn node_text<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    source.get(node.byte_range()).unwrap_or("")
}

const MAX_DOC_SUMMARY_CHARS: usize = 280;

/// Returns the 1-based line count of `source`, clamped to at least 1.
pub(crate) fn source_line_count(source: &str) -> u32 {
    u32::try_from(source.lines().count().max(1)).unwrap_or(u32::MAX)
}

/// Converts a `(start_byte, end_byte)` span into 1-based inclusive `(start_line, end_line)`.
///
/// Always clamps `start_line >= 1` and `end_line >= start_line`.
pub(crate) fn byte_span_to_lines(source: &str, span: (usize, usize)) -> (u32, u32) {
    let bytes = source.as_bytes();
    let start = span.0.min(bytes.len());
    let mut end = span.1.min(bytes.len()).max(start);
    while end > start && matches!(bytes.get(end - 1), Some(b'\n' | b'\r')) {
        end -= 1;
    }

    let start_line = bytes[..start].iter().filter(|&&b| b == b'\n').count() + 1;
    let end_line = bytes[..end].iter().filter(|&&b| b == b'\n').count() + 1;

    let start_u32 = u32::try_from(start_line).unwrap_or(u32::MAX).max(1);
    let end_u32 = u32::try_from(end_line).unwrap_or(u32::MAX).max(start_u32);
    (start_u32, end_u32)
}

/// Strips language doc-comment delimiters (`///`, `//!`, `/**`, `*/`, leading `*`, `--`, `#`,
/// and triple quotes `"""` / `'''`), extracts the first non-empty paragraph (stopping at blank
/// lines or common doc tags such as `@param` / `# Arguments`), collapses internal whitespace,
/// and truncates safely on a char boundary at 280 chars with `…`.
pub(crate) fn clean_doc_summary(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut is_block_comment = false;
    let inner = if let Some(rest) = trimmed.strip_prefix("/**") {
        is_block_comment = true;
        rest.strip_suffix("*/").unwrap_or(rest)
    } else if let Some(rest) = trimmed.strip_prefix("/*!") {
        is_block_comment = true;
        rest.strip_suffix("*/").unwrap_or(rest)
    } else if let Some(rest) = trimmed.strip_prefix("/*") {
        is_block_comment = true;
        rest.strip_suffix("*/").unwrap_or(rest)
    } else if let Some(rest) = strip_triple_quoted(trimmed) {
        rest
    } else {
        trimmed
    };

    let mut paragraph_lines = Vec::new();
    for raw_line in inner.lines() {
        let mut line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("///") {
            line = rest.trim();
        } else if let Some(rest) = line.strip_prefix("//!") {
            line = rest.trim();
        } else if let Some(rest) = line.strip_prefix("--") {
            line = rest.trim();
        } else if let Some(rest) = line.strip_prefix('#') {
            line = rest.trim();
        } else if is_block_comment {
            if line == "*" {
                line = "";
            } else if let Some(rest) = line.strip_prefix("* ").or_else(|| line.strip_prefix("*\t"))
            {
                line = rest.trim();
            } else if let Some(rest) = line.strip_prefix('*')
                && !rest.starts_with('*')
            {
                line = rest.trim();
            }
        } else if line == "*" {
            line = "";
        } else if let Some(rest) = line.strip_prefix("* ").or_else(|| line.strip_prefix("*\t")) {
            line = rest.trim();
        }

        if line.is_empty() {
            if !paragraph_lines.is_empty() {
                break;
            }
            continue;
        }

        if is_doc_section_stop(line) {
            break;
        }

        paragraph_lines.push(line);
    }

    if paragraph_lines.is_empty() {
        return None;
    }

    let joined = paragraph_lines.join(" ");
    let collapsed = joined.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }

    if collapsed.chars().count() > MAX_DOC_SUMMARY_CHARS {
        let mut truncated: String = collapsed.chars().take(MAX_DOC_SUMMARY_CHARS - 1).collect();
        let trimmed_len = truncated.trim_end().len();
        truncated.truncate(trimmed_len);
        truncated.push('…');
        Some(truncated)
    } else {
        Some(collapsed)
    }
}

fn strip_triple_quoted(s: &str) -> Option<&str> {
    let body = if s.starts_with("r\"\"\"")
        || s.starts_with("R\"\"\"")
        || s.starts_with("u\"\"\"")
        || s.starts_with("U\"\"\"")
        || s.starts_with("r'''")
        || s.starts_with("R'''")
        || s.starts_with("u'''")
        || s.starts_with("U'''")
    {
        &s[1..]
    } else {
        s
    };

    if let Some(rest) = body.strip_prefix("\"\"\"") {
        return Some(rest.strip_suffix("\"\"\"").unwrap_or(rest));
    }
    if let Some(rest) = body.strip_prefix("'''") {
        return Some(rest.strip_suffix("'''").unwrap_or(rest));
    }
    None
}

/// Strips surrounding Python string literal quotes (triple or single quotes with optional
/// `r`/`R`/`u`/`U` prefix) before passing the contents into `clean_doc_summary`.
pub(crate) fn clean_python_docstring(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if strip_triple_quoted(trimmed).is_some() {
        return clean_doc_summary(trimmed);
    }
    let body = trimmed
        .strip_prefix(['r', 'R', 'u', 'U'])
        .filter(|rest| rest.starts_with('"') || rest.starts_with('\''))
        .unwrap_or(trimmed);
    let inner = if let Some(rest) = body.strip_prefix('"') {
        rest.strip_suffix('"')?
    } else {
        let rest = body.strip_prefix('\'')?;
        rest.strip_suffix('\'')?
    };
    clean_doc_summary(inner)
}

fn is_doc_section_stop(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    const TAG_PREFIXES: &[&str] = &[
        "@param",
        "@returns",
        "@return",
        "@throws",
        "@example",
        "@see",
        "@deprecated",
        "@remarks",
        "@since",
        "@default",
        "@type",
        "@typedef",
        "@property",
        "@callback",
        "@template",
    ];
    if TAG_PREFIXES.iter().any(|tag| {
        lower.strip_prefix(tag).is_some_and(|rest| {
            rest.is_empty()
                || rest.starts_with(char::is_whitespace)
                || rest.starts_with([':', '{', '['])
        })
    }) {
        return true;
    }

    const HEADING_PREFIXES: &[&str] = &[
        "# arguments",
        "# errors",
        "# panics",
        "# safety",
        "# returns",
        "# examples",
        "# example",
        "# raises",
        "# notes",
    ];
    if HEADING_PREFIXES.iter().any(|h| {
        lower
            .strip_prefix(h)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    }) {
        return true;
    }

    matches!(
        lower.as_str(),
        "args:" | "arguments:" | "returns:" | "raises:" | "yields:" | "attributes:" | "examples:"
    )
}

/// Scans lines immediately preceding `start_byte` for a language-appropriate leading doc comment,
/// skipping Rust `#[...]` attributes and Python / TS / JS `@decorator` lines between the comment
/// and declaration.
pub(crate) fn extract_leading_doc_comment(
    source: &str,
    start_byte: usize,
    kind: FileKind,
) -> Option<String> {
    let prefix = source.get(..start_byte.min(source.len()))?;
    let nl = prefix.rfind('\n')?;
    let lines: Vec<&str> = prefix[..nl].split('\n').collect();
    if lines.is_empty() {
        return None;
    }

    let mut idx = lines.len();
    match kind {
        FileKind::Rust => {
            // Skip attributes between the declaration and its doc comment.
            while idx > 0 {
                let t = lines[idx - 1].trim();
                if t.starts_with("#[") {
                    idx -= 1;
                    continue;
                }
                if t.ends_with(']')
                    && let Some(attr_start) = find_rust_attr_block_start(&lines[..idx])
                {
                    idx = attr_start;
                    continue;
                }
                break;
            }
            if idx == 0 {
                return None;
            }

            let last = lines[idx - 1].trim();
            if last.starts_with("///") && !last.starts_with("////") {
                let mut collected = Vec::new();
                while idx > 0 {
                    let t = lines[idx - 1].trim();
                    if t.starts_with("///") && !t.starts_with("////") {
                        collected.push(t);
                        idx -= 1;
                    } else if t.starts_with("#[") {
                        idx -= 1;
                    } else if t.ends_with(']')
                        && let Some(attr_start) = find_rust_attr_block_start(&lines[..idx])
                    {
                        idx = attr_start;
                    } else {
                        break;
                    }
                }
                collected.reverse();
                return clean_doc_summary(&collected.join("\n"));
            }

            if last.ends_with("*/") {
                let block = collect_block_doc_comment_upward(&lines[..idx])?;
                return clean_doc_summary(&block);
            }
            None
        }
        FileKind::TypeScript | FileKind::Tsx | FileKind::JavaScript => {
            while idx > 0 && lines[idx - 1].trim().starts_with('@') {
                idx -= 1;
            }
            if idx == 0 {
                return None;
            }
            if lines[idx - 1].trim().ends_with("*/") {
                let block = collect_block_doc_comment_upward(&lines[..idx])?;
                return clean_doc_summary(&block);
            }
            None
        }
        FileKind::Python => {
            while idx > 0 && lines[idx - 1].trim().starts_with('@') {
                idx -= 1;
            }
            if idx == 0 {
                return None;
            }
            let mut collected = Vec::new();
            while idx > 0 {
                let t = lines[idx - 1].trim();
                if t.starts_with('#') && !t.starts_with("#!") {
                    collected.push(t);
                    idx -= 1;
                } else {
                    break;
                }
            }
            if collected.is_empty() {
                return None;
            }
            collected.reverse();
            clean_doc_summary(&collected.join("\n"))
        }
        FileKind::Sql => {
            let mut collected = Vec::new();
            while idx > 0 {
                let t = lines[idx - 1].trim();
                if t.starts_with("--") {
                    collected.push(t);
                    idx -= 1;
                } else {
                    break;
                }
            }
            if collected.is_empty() {
                return None;
            }
            collected.reverse();
            clean_doc_summary(&collected.join("\n"))
        }
        _ => None,
    }
}

fn find_rust_attr_block_start(lines: &[&str]) -> Option<usize> {
    let mut i = lines.len();
    let mut bracket_depth = 0isize;
    while i > 0 {
        i -= 1;
        let t = lines[i].trim();
        if t.is_empty() {
            return None;
        }
        for ch in t.chars().rev() {
            match ch {
                ']' => bracket_depth += 1,
                '[' => bracket_depth -= 1,
                _ => {}
            }
        }
        if t.starts_with("#[") && bracket_depth <= 0 {
            return Some(i);
        }
    }
    None
}

fn collect_block_doc_comment_upward(lines: &[&str]) -> Option<String> {
    let mut collected = Vec::new();
    let mut idx = lines.len();
    while idx > 0 {
        idx -= 1;
        let t = lines[idx].trim();
        collected.push(t);
        if t.starts_with("/**") {
            if t == "/**/" {
                return None;
            }
            collected.reverse();
            return Some(collected.join("\n"));
        }
        if t.starts_with("/*") {
            return None;
        }
    }
    None
}

/// Extracts a module-level doc comment from the top of `source` for supported languages.
pub(crate) fn extract_module_doc_comment(source: &str, kind: FileKind) -> Option<String> {
    match kind {
        FileKind::Rust => {
            let mut started = false;
            let mut collected = Vec::new();
            for line in source.lines() {
                let t = line.trim();
                if !started {
                    if t.is_empty() {
                        continue;
                    }
                    if t.starts_with("//!") {
                        started = true;
                        collected.push(t);
                    } else if t.starts_with("/*!") {
                        let block = extract_leading_block_comment(source, "/*!")?;
                        return clean_doc_summary(&block);
                    } else {
                        return None;
                    }
                } else if t.starts_with("//!") {
                    collected.push(t);
                } else {
                    break;
                }
            }
            if collected.is_empty() {
                None
            } else {
                clean_doc_summary(&collected.join("\n"))
            }
        }
        FileKind::TypeScript | FileKind::Tsx | FileKind::JavaScript => {
            let mut rest = source;
            if rest.starts_with("#!") {
                let nl = rest.find('\n')?;
                rest = &rest[nl + 1..];
            }
            let trimmed = rest.trim_start();
            if !trimmed.starts_with("/**") || trimmed.starts_with("/**/") {
                return None;
            }
            let block = extract_leading_block_comment(trimmed, "/**")?;
            clean_doc_summary(&block)
        }
        FileKind::Python => extract_python_module_docstring(source),
        FileKind::Sql => {
            let mut started = false;
            let mut collected = Vec::new();
            for line in source.lines() {
                let t = line.trim();
                if !started {
                    if t.is_empty() {
                        continue;
                    }
                    if t.starts_with("--") {
                        started = true;
                        collected.push(t);
                    } else {
                        return None;
                    }
                } else if t.starts_with("--") {
                    collected.push(t);
                } else {
                    break;
                }
            }
            if collected.is_empty() {
                None
            } else {
                clean_doc_summary(&collected.join("\n"))
            }
        }
        _ => None,
    }
}

fn extract_leading_block_comment(source: &str, opener: &str) -> Option<String> {
    let trimmed = source.trim_start();
    if !trimmed.starts_with(opener) {
        return None;
    }
    let after_open = &trimmed[opener.len()..];
    let close_offset = after_open.find("*/")?;
    let end = opener.len() + close_offset + 2;
    Some(trimmed[..end].to_string())
}

fn extract_python_module_docstring(source: &str) -> Option<String> {
    let mut rest = source;
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t', '\r', '\n']);
        if trimmed.starts_with('#') {
            let nl = trimmed.find('\n')?;
            rest = &trimmed[nl + 1..];
            continue;
        }
        rest = trimmed;
        break;
    }

    let lit_body = rest
        .strip_prefix(['r', 'R', 'u', 'U'])
        .filter(|s| s.starts_with('"') || s.starts_with('\''))
        .unwrap_or(rest);

    let (delim, is_triple) = if lit_body.starts_with("\"\"\"") {
        ("\"\"\"", true)
    } else if lit_body.starts_with("'''") {
        ("'''", true)
    } else if lit_body.starts_with('"') {
        ("\"", false)
    } else if lit_body.starts_with('\'') {
        ("'", false)
    } else {
        return None;
    };

    let bytes = lit_body.as_bytes();
    let mut i = delim.len();
    let mut close_end = None;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let ch_len = lit_body[i + 1..].chars().next().map_or(1, char::len_utf8);
            i += 1 + ch_len;
            continue;
        }
        if !is_triple && bytes[i] == b'\n' {
            return None;
        }
        if lit_body[i..].starts_with(delim) {
            close_end = Some(i + delim.len());
            break;
        }
        let ch_len = lit_body[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }

    let end = close_end?;
    let trailing_line = lit_body[end..].lines().next().unwrap_or("").trim();
    if !trailing_line.is_empty() && !trailing_line.starts_with('#') {
        return None;
    }

    let prefix_len = rest.len() - lit_body.len();
    clean_python_docstring(&rest[..prefix_len + end])
}

/// Finds the byte offset within `errored_slice` of the next column-0 top-level declaration
/// after the opening errored line, enabling `tree-sitter` to re-synchronize past unbalanced
/// delimiters (`(`, `{`, `[`) in WIP files without losing valid sibling declarations.
pub fn find_next_top_level_decl_offset(errored_slice: &str, kind: FileKind) -> Option<usize> {
    let prefixes: &[&str] = match kind {
        FileKind::Rust => &[
            "pub ",
            "pub(",
            "fn ",
            "async fn ",
            "struct ",
            "enum ",
            "trait ",
            "type ",
            "impl ",
            "impl<",
            "mod ",
            "use ",
            "#[",
        ],
        FileKind::TypeScript | FileKind::Tsx | FileKind::JavaScript => &[
            "export ",
            "import ",
            "function ",
            "async function ",
            "class ",
            "abstract class ",
            "interface ",
            "type ",
            "enum ",
            "const ",
            "let ",
            "@",
        ],
        FileKind::Python => &["def ", "async def ", "class ", "@", "import ", "from "],
        _ => return None,
    };

    let mut offset = 0usize;
    for (line_idx, line) in errored_slice.split_inclusive('\n').enumerate() {
        if line_idx > 0 && prefixes.iter().any(|p| line.starts_with(p)) {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

/// Strips line/block comments while preserving quoted string literals and collapses
/// consecutive whitespace into single spaces for deterministic signature and body normalization.
pub fn normalize_code_fragment(raw: &str, kind: FileKind) -> String {
    let stripped = strip_comments(raw, kind);
    let mut out = String::with_capacity(stripped.len());
    let mut pending_space = false;
    for ch in stripped.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

fn strip_comments(raw: &str, kind: FileKind) -> String {
    let hash_comments = matches!(
        kind,
        FileKind::Python
            | FileKind::Ruby
            | FileKind::Php
            | FileKind::CargoToml
            | FileKind::PyprojectToml
            | FileKind::PnpmWorkspace
            | FileKind::CMakeLists
    );
    let slash_comments = matches!(
        kind,
        FileKind::Rust
            | FileKind::TypeScript
            | FileKind::Tsx
            | FileKind::JavaScript
            | FileKind::Go
            | FileKind::Java
            | FileKind::Kotlin
            | FileKind::CSharp
            | FileKind::Php
            | FileKind::C
            | FileKind::Cpp
            | FileKind::Protobuf
    );
    let sql_comments = matches!(kind, FileKind::Sql);

    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];

        // Python triple-quoted strings (preserve docstrings/literals intact or skip carefully)
        if hash_comments
            && i + 2 < bytes.len()
            && ((b == b'"' && bytes[i + 1] == b'"' && bytes[i + 2] == b'"')
                || (b == b'\'' && bytes[i + 1] == b'\'' && bytes[i + 2] == b'\''))
        {
            let quote = b;
            out.push(quote as char);
            out.push(quote as char);
            out.push(quote as char);
            i += 3;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    if bytes[i].is_ascii() && bytes[i + 1].is_ascii() {
                        out.push(bytes[i] as char);
                        out.push(bytes[i + 1] as char);
                        i += 2;
                    } else {
                        let ch = raw[i..].chars().next().unwrap_or(' ');
                        out.push(ch);
                        i += ch.len_utf8();
                        if i < bytes.len() {
                            let next_ch = raw[i..].chars().next().unwrap_or(' ');
                            out.push(next_ch);
                            i += next_ch.len_utf8();
                        }
                    }
                    continue;
                }
                if i + 2 < bytes.len()
                    && bytes[i] == quote
                    && bytes[i + 1] == quote
                    && bytes[i + 2] == quote
                {
                    out.push(quote as char);
                    out.push(quote as char);
                    out.push(quote as char);
                    i += 3;
                    break;
                }
                if bytes[i].is_ascii() {
                    out.push(bytes[i] as char);
                    i += 1;
                } else {
                    let ch = raw[i..].chars().next().unwrap_or(' ');
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
            continue;
        }

        // Standard single/double/backtick quoted strings
        if matches!(b, b'"' | b'\'' | b'`') {
            // Note: Rust lifetimes `'a` are not string literals!
            if kind == FileKind::Rust && b == b'\'' && !is_rust_char_literal(raw, bytes, i) {
                out.push('\'');
                i += 1;
                continue;
            }
            let quote = b;
            out.push(quote as char);
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    if bytes[i].is_ascii() && bytes[i + 1].is_ascii() {
                        out.push(bytes[i] as char);
                        out.push(bytes[i + 1] as char);
                        i += 2;
                    } else {
                        let ch = raw[i..].chars().next().unwrap_or(' ');
                        out.push(ch);
                        i += ch.len_utf8();
                        if i < bytes.len() {
                            let next_ch = raw[i..].chars().next().unwrap_or(' ');
                            out.push(next_ch);
                            i += next_ch.len_utf8();
                        }
                    }
                    continue;
                }
                if bytes[i].is_ascii() {
                    let cur = bytes[i];
                    out.push(cur as char);
                    i += 1;
                    if cur == quote {
                        break;
                    }
                } else {
                    let ch = raw[i..].chars().next().unwrap_or(' ');
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
            continue;
        }

        if slash_comments && i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push(' ');
            continue;
        }

        if (slash_comments || sql_comments)
            && i + 1 < bytes.len()
            && b == b'/'
            && bytes[i + 1] == b'*'
        {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
            continue;
        }

        if hash_comments && b == b'#' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push(' ');
            continue;
        }

        if sql_comments && i + 1 < bytes.len() && b == b'-' && bytes[i + 1] == b'-' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push(' ');
            continue;
        }

        if b.is_ascii() {
            out.push(b as char);
            i += 1;
        } else {
            let ch = raw[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }

    out
}

fn is_rust_char_literal(raw: &str, bytes: &[u8], quote_idx: usize) -> bool {
    if quote_idx + 2 >= bytes.len() {
        return false;
    }
    if bytes[quote_idx + 1] == b'\\' {
        // Escaped char literal like '\n' or '\x7f'
        let limit = (quote_idx + 8).min(bytes.len());
        return bytes[quote_idx + 2..limit].contains(&b'\'');
    }
    if bytes[quote_idx + 1].is_ascii() {
        return bytes[quote_idx + 2] == b'\'';
    }
    // Single multi-byte UTF-8 char followed immediately by closing `'`
    let mut chars = raw[quote_idx + 1..].chars();
    let _first = chars.next();
    chars.next() == Some('\'')
}

#[cfg(test)]
mod tests {
    use super::*;
    use tree_sitter::Parser;

    #[test]
    fn wave3_tree_sitter_grammars_load_with_tree_sitter_027() {
        let samples = [
            (FileKind::Go, "package main\nfunc main() {}\n"),
            (FileKind::Java, "package acme; public class App {}\n"),
            (FileKind::Kotlin, "package acme\nclass App\n"),
            (FileKind::CSharp, "namespace Acme { public class App {} }\n"),
            (FileKind::Php, "<?php\nclass App {}\n"),
            (FileKind::Ruby, "class App\nend\n"),
            (FileKind::C, "int main(void) { return 0; }\n"),
            (FileKind::Cpp, "namespace acme { class App {}; }\n"),
            (FileKind::Protobuf, "syntax = \"proto3\"; message Ping {}\n"),
        ];

        for (kind, src) in samples {
            let lang = tree_sitter_language_for(kind).expect("grammar language");
            let mut parser = Parser::new();
            parser
                .set_language(&lang)
                .expect("set tree-sitter language");
            let tree = parser.parse(src, None).expect("parse snippet");
            assert!(
                !tree.root_node().has_error(),
                "unexpected parse error for {kind:?}"
            );
        }
    }
}
