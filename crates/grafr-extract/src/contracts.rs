use crate::languages::sql::clean_sql_table_identifier;
use crate::model::{ContractPolarity, ContractRecord};

/// Normalizes an HTTP route string or template literal (e.g. `/api/orders/:id`,
/// `/api/orders/${id}`, `/api/orders/{order_id}`, `/api/orders/<int:id>`) into a
/// canonical path without scheme/prefix (`/api/orders/{}`).
pub fn normalize_http_route_path(raw: &str) -> Option<String> {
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

    Some(format!("/{}", norm_segments.join("/")))
}

/// Normalizes an HTTP route string or template literal into `http:/api/orders/{}`.
pub fn normalize_http_route_template(raw: &str) -> Option<String> {
    normalize_http_route_path(raw).map(|path| format!("http:{path}"))
}

/// Normalizes an HTTP verb string into an uppercase canonical method (`GET`, `POST`, `PUT`,
/// `DELETE`, `PATCH`, `HEAD`, `OPTIONS`), returning `None` for method-agnostic verbs (`all`,
/// `any`, `route`, `request`).
pub fn normalize_http_method(raw: &str) -> Option<String> {
    let upper = unquote_any(raw).trim().to_ascii_uppercase();
    match upper.as_str() {
        "GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "HEAD" | "OPTIONS" => Some(upper),
        _ => None,
    }
}

/// Constructs a method-aware HTTP `ContractRecord` (`http:<METHOD>:<route>` when `method` is
/// known, or `http:<route>` when method-agnostic).
pub fn make_http_contract(
    method: Option<&str>,
    raw_route: &str,
    polarity: ContractPolarity,
) -> Option<ContractRecord> {
    let norm_path = normalize_http_route_path(raw_route)?;
    let http_method = method.and_then(normalize_http_method);
    let key = match &http_method {
        Some(m) => format!("http:{m}:{norm_path}"),
        None => format!("http:{norm_path}"),
    };
    Some(ContractRecord {
        key,
        polarity,
        http_method,
    })
}

/// Splits an HTTP contract key (`http:POST:/api/v1/orders` or `http:/api/v1/orders`) into
/// `(Option<method>, route_path)`.
pub fn parse_http_contract_key(key: &str) -> Option<(Option<&str>, &str)> {
    let rest = key.strip_prefix("http:")?;
    if rest.starts_with('/') {
        return Some((None, rest));
    }
    let (method, path) = rest.split_once(':')?;
    if path.starts_with('/') && !method.is_empty() {
        Some((Some(method), path))
    } else {
        None
    }
}

/// Returns `true` when two HTTP contract endpoints on the same normalized route path match.
/// Exact method match is enforced when both sides specify a method; a method-agnostic side
/// (`None`) matches any method on the same route path.
pub fn http_contract_parts_match(
    consumer_method: Option<&str>,
    provider_method: Option<&str>,
) -> bool {
    match (consumer_method, provider_method) {
        (Some(c), Some(p)) => c.eq_ignore_ascii_case(p),
        (None, _) | (_, None) => true,
    }
}

/// Composes a router mount prefix (e.g. `"/api/v1"`) with a route suffix (e.g. `"/orders/:id"`
/// or `""` or `"/"`).
pub fn compose_http_route(prefix: &str, suffix: &str) -> String {
    let p = unquote_any(prefix).trim().trim_end_matches('/');
    let s = unquote_any(suffix).trim();

    if p.is_empty() || p == "/" {
        if s.is_empty() || s == "/" {
            return "/".to_string();
        }
        return if s.starts_with('/') {
            s.to_string()
        } else {
            format!("/{s}")
        };
    }

    let norm_p = if p.starts_with('/') {
        p.to_string()
    } else {
        format!("/{p}")
    };
    let trimmed_s = s.trim_start_matches('/');
    if trimmed_s.is_empty() {
        norm_p
    } else {
        format!("{norm_p}/{trimmed_s}")
    }
}

/// Detects an explicit `method: 'POST'` / `method: "DELETE"` option inside JS/TS `fetch(url, opts)`
/// argument text.
pub fn extract_fetch_method_from_args(args_text: &str) -> Option<String> {
    let lower = args_text.to_ascii_lowercase();
    let idx = lower.find("method")?;
    let after = &args_text[idx + "method".len()..];
    let colon_after = after.trim_start().strip_prefix(':')?;
    let lit = first_quoted_literal(colon_after)?;
    normalize_http_method(&lit)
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
                        http_method: None,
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
                        http_method: None,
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
                        http_method: None,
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
                        http_method: None,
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
