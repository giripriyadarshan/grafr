pub mod python;
pub mod queries;
pub mod rust;
pub mod sql;
pub mod typescript;

use tree_sitter::Node;

use crate::model::{FileKind, RoleSignal};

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

pub fn looks_like_embedded_sql(raw_literal: &str) -> bool {
    let trimmed = raw_literal
        .trim()
        .trim_start_matches(['r', 'b', 'f', '#'])
        .trim_matches(['"', '\'', '`', '#'])
        .trim();
    let upper = trimmed.to_ascii_uppercase();
    (upper.starts_with("SELECT ") && upper.contains(" FROM "))
        || upper.starts_with("INSERT INTO ")
        || (upper.starts_with("UPDATE ") && upper.contains(" SET "))
        || upper.starts_with("DELETE FROM ")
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
    let hash_comments = matches!(kind, FileKind::Python | FileKind::CargoToml | FileKind::PyprojectToml);
    let slash_comments = matches!(
        kind,
        FileKind::Rust | FileKind::TypeScript | FileKind::Tsx | FileKind::JavaScript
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
