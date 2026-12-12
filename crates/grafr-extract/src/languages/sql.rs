use std::collections::BTreeSet;

use tree_sitter::{Language, Parser, Query, QueryCursor, StreamingIterator};

use crate::languages::queries::{apply_custom_scm_queries, bundled_sql_query};
use crate::languages::{blake3_digest, normalize_code_fragment};
use crate::model::{
    ContractPolarity, ContractRecord, EntityKind, ExtractedEntity, ExtractedFile, FileKind,
    Visibility,
};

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

    let mut ts_tables = BTreeSet::new();
    let parsed_tree = parser.parse(source, None);
    let has_parse_error = match parsed_tree.as_ref() {
        Some(tree) => {
            let query = bundled_sql_query();
            let capture_names = query.capture_names();
            let mut cursor = QueryCursor::new();
            let mut matches = cursor.matches(query, tree.root_node(), source.as_bytes());
            while let Some(m) = matches.next() {
                for cap in m.captures() {
                    if capture_names[cap.index as usize] == "tbl"
                        && let Ok(txt) = cap.node.utf8_text(source.as_bytes())
                        && let Some(clean) = clean_sql_table_identifier(txt)
                    {
                        ts_tables.insert(clean);
                    }
                }
            }
            tree.root_node().has_error()
        }
        None => true,
    };

    let normalized_file = normalize_code_fragment(source, FileKind::Sql);
    let mut entities = extract_sql_datastores(source);
    for tbl in ts_tables {
        if !entities.iter().any(|e| e.qualified_name == tbl) {
            let sig = format!("CREATE TABLE {tbl}");
            entities.push(ExtractedEntity {
                qualified_name: tbl.clone(),
                short_name: tbl.clone(),
                enclosing_type: None,
                kind: EntityKind::DataStore,
                visibility: Visibility::Public,
                body_digest: blake3_digest(&sig),
                signature: sig,
                references: Vec::new(),
                local_var_types: Vec::new(),
                role_signals: Vec::new(),
                contracts: vec![ContractRecord {
                    key: format!("sql:{tbl}"),
                    polarity: ContractPolarity::Provider,
                }],
            });
        }
    }

    if let Some(ref tree) = parsed_tree
        && !custom_queries.is_empty()
    {
        let spans = vec![(0, source.len()); entities.len()];
        apply_custom_scm_queries(custom_queries, tree.root_node(), source, &spans, &mut entities);
    }

    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::Sql,
        has_parse_error,
        module_signature: format!("module {repo_rel_path}"),
        module_body_digest: blake3_digest(&normalized_file),
        imports: Vec::new(),
        entities,
        manifest: None,
    }
}

fn extract_sql_datastores(source: &str) -> Vec<ExtractedEntity> {
    let mut out = Vec::new();
    let cleaned = normalize_code_fragment(source, FileKind::Sql);

    for stmt in cleaned.split(';') {
        let trimmed = stmt.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(table_name) = parse_ddl_datastore_name(trimmed) {
            let contract_key = format!("sql:{table_name}");
            out.push(ExtractedEntity {
                qualified_name: table_name.clone(),
                short_name: table_name,
                enclosing_type: None,
                kind: EntityKind::DataStore,
                visibility: Visibility::Public,
                signature: trimmed.to_string(),
                body_digest: blake3_digest(trimmed),
                references: Vec::new(),
                local_var_types: Vec::new(),
                role_signals: Vec::new(),
                contracts: vec![ContractRecord {
                    key: contract_key,
                    polarity: ContractPolarity::Provider,
                }],
            });
        }
    }

    out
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
