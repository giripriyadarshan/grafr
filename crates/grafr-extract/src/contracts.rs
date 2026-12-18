use crate::languages::sql::clean_sql_table_identifier;
use crate::model::{ContractPolarity, ContractRecord};

/// Normalizes an HTTP route string or template literal (e.g. `/api/orders/:id`,
/// `/api/orders/${id}`, `/api/orders/{order_id}`, `/api/orders/<int:id>`) into a
/// canonical cross-language key (`http:/api/orders/{}`).
pub fn normalize_http_route_template(raw: &str) -> Option<String> {
    let mut s = unquote_any(raw).trim();
    if s.is_empty() {
        return None;
    }

    if let Some(rest) = s
        .strip_prefix("http://")
        .or_else(|| s.strip_prefix("https://"))
    {
        let slash_pos = rest.find('/')?;
        s = &rest[slash_pos..];
    }

    if !s.starts_with('/') {
        return None;
    }

    // Strip query string or URL fragment
    let path_only = s.split(['?', '#']).next().unwrap_or(s).trim();
    if path_only.is_empty() {
        return None;
    }

    let mut norm_segments = Vec::new();
    for seg in path_only.split('/') {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        if is_route_param_segment(seg) {
            norm_segments.push("{}".to_string());
        } else if seg.contains("${") || (seg.contains('{') && seg.contains('}')) {
            norm_segments.push(replace_inline_placeholders(seg));
        } else {
            // Reject strings with whitespace or invalid URL characters
            if seg.chars().any(char::is_whitespace) {
                return None;
            }
            norm_segments.push(seg.to_ascii_lowercase());
        }
    }

    if norm_segments.is_empty() {
        return None;
    }

    Some(format!("http:/{}", norm_segments.join("/")))
}

fn is_route_param_segment(seg: &str) -> bool {
    seg.starts_with(':')
        || (seg.starts_with('{') && seg.ends_with('}'))
        || (seg.starts_with("${") && seg.ends_with('}'))
        || (seg.starts_with('<') && seg.ends_with('>'))
        || seg == "*"
}

fn replace_inline_placeholders(seg: &str) -> String {
    let mut out = String::new();
    let bytes = seg.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'$' && bytes[i + 1] == b'{' {
            if let Some(rel_end) = seg[i + 2..].find('}') {
                out.push_str("{}");
                i += 2 + rel_end + 1;
                continue;
            }
        } else if bytes[i] == b'{'
            && let Some(rel_end) = seg[i + 1..].find('}')
        {
            out.push_str("{}");
            i += 1 + rel_end + 1;
            continue;
        }
        let ch = seg[i..].chars().next().unwrap_or('_');
        out.push(ch.to_ascii_lowercase());
        i += ch.len_utf8();
    }
    out
}

/// Normalizes an RPC method or event topic/schema identifier (e.g.
/// `FulfillmentService.DispatchShipment`, `OrderService/CreateOrder`, `events.shipment.dispatched`)
/// into `rpc:<canonical_lower>`.
pub fn normalize_rpc_or_topic_key(raw: &str) -> Option<String> {
    let s = unquote_any(raw).trim();
    if s.len() < 3 || s.starts_with('/') || s.contains("://") || s.chars().any(char::is_whitespace)
    {
        return None;
    }
    let unified = s.replace(['/', ':'], ".");
    let trimmed = unified.trim_matches('.');
    if !trimmed.contains('.') {
        return None;
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return None;
    }
    Some(format!("rpc:{}", trimmed.to_ascii_lowercase()))
}

/// Extracts SQL table `ContractRecord`s (`sql:<table>` with `Producer` for DML writes
/// and `Consumer` for `SELECT`/`JOIN` reads) from an embedded SQL string literal.
pub fn extract_embedded_sql_contracts(raw_literal: &str) -> Vec<ContractRecord> {
    let text = unquote_any(raw_literal);
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.len() < 3 {
        return Vec::new();
    }

    let first_upper = tokens[0].to_ascii_uppercase();
    if !matches!(
        first_upper.as_str(),
        "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "WITH"
    ) {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let upper = tokens[i].to_ascii_uppercase();
        match upper.as_str() {
            "INTO" if i > 0 && tokens[i - 1].eq_ignore_ascii_case("INSERT") => {
                if let Some(tok) = tokens.get(i + 1)
                    && let Some(tbl) = clean_sql_table_identifier(tok)
                    && !is_sql_keyword(&tbl)
                {
                    out.push(ContractRecord {
                        key: format!("sql:{tbl}"),
                        polarity: ContractPolarity::Producer,
                    });
                }
            }
            "UPDATE" => {
                if let Some(tok) = tokens.get(i + 1)
                    && tokens
                        .iter()
                        .skip(i + 2)
                        .any(|t| t.eq_ignore_ascii_case("SET"))
                    && let Some(tbl) = clean_sql_table_identifier(tok)
                    && !is_sql_keyword(&tbl)
                {
                    out.push(ContractRecord {
                        key: format!("sql:{tbl}"),
                        polarity: ContractPolarity::Producer,
                    });
                }
            }
            "FROM" => {
                let is_delete = i > 0 && tokens[i - 1].eq_ignore_ascii_case("DELETE");
                if let Some(tok) = tokens.get(i + 1)
                    && let Some(tbl) = clean_sql_table_identifier(tok)
                    && !is_sql_keyword(&tbl)
                {
                    out.push(ContractRecord {
                        key: format!("sql:{tbl}"),
                        polarity: if is_delete {
                            ContractPolarity::Producer
                        } else {
                            ContractPolarity::Consumer
                        },
                    });
                }
            }
            "JOIN" => {
                if let Some(tok) = tokens.get(i + 1)
                    && let Some(tbl) = clean_sql_table_identifier(tok)
                    && !is_sql_keyword(&tbl)
                {
                    out.push(ContractRecord {
                        key: format!("sql:{tbl}"),
                        polarity: ContractPolarity::Consumer,
                    });
                }
            }
            _ => {}
        }
        i += 1;
    }

    out.sort();
    out.dedup();
    out
}

fn is_sql_keyword(ident: &str) -> bool {
    matches!(
        ident,
        "select" | "where" | "values" | "set" | "only" | "lateral" | "unnest" | "dual"
    )
}

pub fn first_quoted_literal(raw: &str) -> Option<String> {
    for quote in ['"', '\'', '`'] {
        if let Some(start) = raw.find(quote)
            && let Some(end_rel) = raw[start + 1..].find(quote)
        {
            return Some(raw[start + 1..start + 1 + end_rel].to_string());
        }
    }
    None
}

pub fn unquote_any(raw: &str) -> &str {
    let s = raw.trim();
    let s = s
        .strip_prefix("r#\"")
        .and_then(|r| r.strip_suffix("\"#"))
        .unwrap_or(s);
    let s = s
        .strip_prefix("r\"")
        .and_then(|r| r.strip_suffix('"'))
        .unwrap_or(s);
    let s = s
        .strip_prefix("f\"")
        .and_then(|r| r.strip_suffix('"'))
        .or_else(|| s.strip_prefix("f'").and_then(|r| r.strip_suffix('\'')))
        .unwrap_or(s);
    s.trim_matches(|c: char| matches!(c, '"' | '\'' | '`'))
}
