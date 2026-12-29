use std::collections::BTreeSet;

use tree_sitter::{Language, Node, Parser, Query};

use crate::contracts::extract_embedded_sql_contracts;
use crate::languages::queries::{
    apply_custom_scm_queries, bundled_sql_query, collect_bundled_query_index,
};
use crate::languages::{
    blake3_digest, byte_span_to_lines, extract_leading_doc_comment, extract_module_doc_comment,
    node_text, normalize_code_fragment, source_line_count,
};
use crate::model::{
    ContractPolarity, ContractRecord, EntityKind, ExtractedEntity, ExtractedFile, FileKind,
    Visibility,
};

struct SqlEntityItem {
    entity: ExtractedEntity,
    span: (usize, usize),
}

pub fn extract_sql(repo_rel_path: &str, source: &str) -> ExtractedFile {
    extract_sql_with_queries(repo_rel_path, source, &[])
}

pub fn extract_sql_with_queries(
    repo_rel_path: &str,
    source: &str,
    custom_queries: &[Query],
) -> ExtractedFile {
    let lang: Language = tree_sitter_sequel::LANGUAGE.into();
    let mut parser = Parser::new();
    let _ = parser.set_language(&lang);

    let parsed_tree = parser.parse(source, None);
    let has_parse_error = parsed_tree
        .as_ref()
        .is_none_or(|tree| tree.root_node().has_error());

    let mut items: Vec<SqlEntityItem> = Vec::new();
    let mut seen_datastores: BTreeSet<String> = BTreeSet::new();
    let mut used_names: BTreeSet<String> = BTreeSet::new();

    if let Some(ref tree) = parsed_tree {
        let query_index =
            collect_bundled_query_index(bundled_sql_query(), tree.root_node(), source);

        let mut ddl_entries: Vec<((usize, usize), String)> = Vec::new();
        for m in query_index.matches_with_tag("ddl") {
            if let Some(tbl_node) = m.sub_capture("tbl")
                && let Some(clean) = clean_sql_table_identifier(node_text(tbl_node, source))
            {
                ddl_entries.push(((m.start_byte, m.end_byte), clean));
            }
        }

        let mut top_statements: Vec<_> = query_index
            .matches_with_tag("statement")
            .filter(|m| is_top_level_sql_statement(m.node))
            .collect();
        top_statements.sort_by_key(|m| (m.start_byte, m.end_byte));

        for stmt in top_statements {
            let span = (stmt.start_byte, stmt.end_byte);
            let raw_stmt = source.get(span.0..span.1).unwrap_or("");
            let norm_stmt = normalize_code_fragment(raw_stmt, FileKind::Sql);
            if norm_stmt.is_empty() {
                continue;
            }

            let ddl_name = parse_ddl_datastore_name(&norm_stmt).or_else(|| {
                ddl_entries
                    .iter()
                    .find(|((ds, de), _)| span.0 <= *ds && *de <= span.1)
                    .map(|(_, name)| name.clone())
            });

            if let Some(table_name) = ddl_name {
                if seen_datastores.insert(table_name.clone()) {
                    used_names.insert(table_name.clone());
                    items.push(build_datastore_item(table_name, norm_stmt, span));
                }
            } else if is_standalone_sql_dml(&norm_stmt) {
                items.push(build_dml_callable_item(norm_stmt, span, &mut used_names));
            }
        }

        // Preserve any `@ddl` capture not covered by a top-level `statement` node (e.g. inside ERROR).
        for ((ds, de), table_name) in ddl_entries {
            if seen_datastores.insert(table_name.clone()) {
                used_names.insert(table_name.clone());
                let raw_ddl = source.get(ds..de).unwrap_or("");
                let norm = normalize_code_fragment(raw_ddl, FileKind::Sql);
                let sig = if norm.is_empty() {
                    format!("CREATE TABLE {table_name}")
                } else {
                    norm
                };
                items.push(build_datastore_item(table_name, sig, (ds, de)));
            }
        }
    }

    // Fallback byte-span scan for statements that failed AST `statement` recovery or when parser failed.
    for (raw_start, raw_end) in scan_sql_statement_byte_spans(source) {
        if items
            .iter()
            .any(|item| item.span.0 < raw_end && raw_start < item.span.1)
        {
            continue;
        }
        let raw_slice = source.get(raw_start..raw_end).unwrap_or("");
        let norm_stmt = normalize_code_fragment(raw_slice, FileKind::Sql);
        if norm_stmt.is_empty() {
            continue;
        }
        if let Some(table_name) = parse_ddl_datastore_name(&norm_stmt) {
            if seen_datastores.insert(table_name.clone()) {
                used_names.insert(table_name.clone());
                items.push(build_datastore_item(
                    table_name,
                    norm_stmt,
                    (raw_start, raw_end),
                ));
            }
        } else if is_standalone_sql_dml(&norm_stmt) {
            items.push(build_dml_callable_item(
                norm_stmt,
                (raw_start, raw_end),
                &mut used_names,
            ));
        }
    }

    items.sort_by_key(|item| item.span);
    let mut spans = Vec::with_capacity(items.len());
    let mut entities = Vec::with_capacity(items.len());
    for mut item in items {
        let (start_line, end_line) = byte_span_to_lines(source, item.span);
        item.entity.start_line = start_line;
        item.entity.end_line = end_line;
        item.entity.doc_summary = extract_leading_doc_comment(source, item.span.0, FileKind::Sql);
        spans.push(item.span);
        entities.push(item.entity);
    }

    if let Some(ref tree) = parsed_tree
        && !custom_queries.is_empty()
    {
        apply_custom_scm_queries(
            custom_queries,
            tree.root_node(),
            source,
            &spans,
            &mut entities,
        );
    }

    let normalized_file = normalize_code_fragment(source, FileKind::Sql);
    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::Sql,
        has_parse_error,
        is_test_file: crate::walk::is_test_or_fixture_path(repo_rel_path),
        module_signature: format!("module {repo_rel_path}"),
        module_body_digest: blake3_digest(&normalized_file),
        module_doc_summary: extract_module_doc_comment(source, FileKind::Sql),
        line_count: source_line_count(source),
        imports: Vec::new(),
        re_exports: Vec::new(),
        inheritances: Vec::new(),
        top_level_references: Vec::new(),
        entities,
        manifest: None,
        ts_config: None,
        python_all: None,
        router_mounts: Vec::new(),
    }
}

fn is_top_level_sql_statement(mut node: Node<'_>) -> bool {
    while let Some(parent) = node.parent() {
        if matches!(
            parent.kind(),
            "statement" | "create_table" | "create_view" | "create_materialized_view"
        ) {
            return false;
        }
        node = parent;
    }
    true
}

fn build_datastore_item(
    table_name: String,
    signature: String,
    span: (usize, usize),
) -> SqlEntityItem {
    let contract_key = format!("sql:{table_name}");
    SqlEntityItem {
        entity: ExtractedEntity {
            qualified_name: table_name.clone(),
            short_name: table_name,
            enclosing_type: None,
            kind: EntityKind::DataStore,
            visibility: Visibility::Public,
            body_digest: blake3_digest(&signature),
            start_line: 1,
            end_line: 1,
            doc_summary: None,
            signature,
            references: Vec::new(),
            local_var_types: Vec::new(),
            role_signals: Vec::new(),
            contracts: vec![ContractRecord {
                key: contract_key,
                polarity: ContractPolarity::Provider,
                http_method: None,
            }],
            inheritances: Vec::new(),
            is_test_entity: false,
        },
        span,
    }
}

fn build_dml_callable_item(
    norm_stmt: String,
    span: (usize, usize),
    used_names: &mut BTreeSet<String>,
) -> SqlEntityItem {
    let contracts = extract_embedded_sql_contracts(&norm_stmt);
    let qname = derive_sql_query_name(&norm_stmt, &contracts, used_names);
    SqlEntityItem {
        entity: ExtractedEntity {
            qualified_name: qname.clone(),
            short_name: qname,
            enclosing_type: None,
            kind: EntityKind::Callable,
            visibility: Visibility::Public,
            body_digest: blake3_digest(&norm_stmt),
            start_line: 1,
            end_line: 1,
            doc_summary: None,
            signature: norm_stmt,
            references: Vec::new(),
            local_var_types: Vec::new(),
            role_signals: Vec::new(),
            contracts,
            inheritances: Vec::new(),
            is_test_entity: false,
        },
        span,
    }
}

fn is_standalone_sql_dml(norm_stmt: &str) -> bool {
    let first_tok = norm_stmt
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    matches!(
        first_tok.as_str(),
        "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "WITH"
    )
}

fn derive_sql_query_name(
    norm_stmt: &str,
    contracts: &[ContractRecord],
    used_names: &mut BTreeSet<String>,
) -> String {
    let verb = norm_stmt
        .split_whitespace()
        .next()
        .unwrap_or("query")
        .to_ascii_lowercase();
    let verb_clean = match verb.as_str() {
        "select" | "insert" | "update" | "delete" | "with" => verb.as_str(),
        _ => "query",
    };

    let primary_table = contracts
        .iter()
        .find(|c| c.polarity == ContractPolarity::Producer)
        .or_else(|| contracts.first())
        .and_then(|c| c.key.strip_prefix("sql:"));

    let base = match primary_table {
        Some(tbl) if !tbl.is_empty() => format!("{verb_clean}_{tbl}"),
        _ => format!("{verb_clean}_query"),
    };

    if used_names.insert(base.clone()) {
        return base;
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{base}_{suffix}");
        if used_names.insert(candidate.clone()) {
            return candidate;
        }
        suffix += 1;
    }
}

fn scan_sql_statement_byte_spans(source: &str) -> Vec<(usize, usize)> {
    let bytes = source.as_bytes();
    let mut spans = Vec::new();
    let mut stmt_start = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if matches!(b, b'\'' | b'"') {
            let quote = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == quote {
                    if i + 1 < bytes.len() && bytes[i + 1] == quote {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && b == b'-' && bytes[i + 1] == b'-' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if b == b';' {
            if let Some(span) = trim_sql_span(source, stmt_start, i) {
                spans.push(span);
            }
            stmt_start = i + 1;
        }
        i += 1;
    }

    if stmt_start < bytes.len()
        && let Some(span) = trim_sql_span(source, stmt_start, bytes.len())
    {
        spans.push(span);
    }
    spans
}

fn trim_sql_span(source: &str, start: usize, end: usize) -> Option<(usize, usize)> {
    let bytes = source.as_bytes();
    let mut s = start;
    while s < end {
        if bytes[s].is_ascii_whitespace() {
            s += 1;
        } else if s + 1 < end && bytes[s] == b'-' && bytes[s + 1] == b'-' {
            s += 2;
            while s < end && bytes[s] != b'\n' {
                s += 1;
            }
        } else if s + 1 < end && bytes[s] == b'/' && bytes[s + 1] == b'*' {
            s += 2;
            while s + 1 < end && !(bytes[s] == b'*' && bytes[s + 1] == b'/') {
                s += 1;
            }
            s = (s + 2).min(end);
        } else {
            break;
        }
    }
    let mut e = end;
    while e > s && bytes[e - 1].is_ascii_whitespace() {
        e -= 1;
    }
    (s < e).then_some((s, e))
}

pub fn parse_ddl_datastore_name(stmt: &str) -> Option<String> {
    let tokens: Vec<&str> = stmt.split_whitespace().collect();
    if tokens.len() < 3 || !tokens[0].eq_ignore_ascii_case("CREATE") {
        return None;
    }

    let mut idx = 1;
    // Skip optional modifiers: OR REPLACE, TEMP, TEMPORARY, UNLOGGED, MATERIALIZED
    while idx < tokens.len() {
        let upper = tokens[idx].to_ascii_uppercase();
        if matches!(
            upper.as_str(),
            "OR" | "REPLACE" | "TEMP" | "TEMPORARY" | "UNLOGGED" | "MATERIALIZED" | "EXTERNAL"
        ) {
            idx += 1;
        } else {
            break;
        }
    }

    if idx >= tokens.len() {
        return None;
    }
    let kind_tok = tokens[idx].to_ascii_uppercase();
    if !matches!(kind_tok.as_str(), "TABLE" | "VIEW") {
        return None;
    }
    idx += 1;

    // Skip optional `IF NOT EXISTS`
    if idx + 2 < tokens.len()
        && tokens[idx].eq_ignore_ascii_case("IF")
        && tokens[idx + 1].eq_ignore_ascii_case("NOT")
        && tokens[idx + 2].eq_ignore_ascii_case("EXISTS")
    {
        idx += 3;
    }

    let raw_ident = *tokens.get(idx)?;
    clean_sql_table_identifier(raw_ident)
}

pub fn clean_sql_table_identifier(raw: &str) -> Option<String> {
    let before_paren = raw.split('(').next().unwrap_or(raw).trim();
    if before_paren.is_empty() {
        return None;
    }
    // Strip schema qualifier (e.g. `public.orders` -> `orders`) and SQL identifier quotes
    let unqualified = before_paren.rsplit('.').next().unwrap_or(before_paren);
    let cleaned = unqualified
        .trim_matches(|c: char| matches!(c, '"' | '`' | '\'' | '[' | ']' | ',' | ';'))
        .to_ascii_lowercase();

    if cleaned.is_empty()
        || !cleaned
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    Some(cleaned)
}
