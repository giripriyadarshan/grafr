use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::disambiguated_qualified_symbol;
use tree_sitter::{Language, Node, Parser, Query};

use crate::contracts::{
    extract_embedded_sql_contracts, first_quoted_literal, normalize_http_route_template,
    normalize_rpc_or_topic_key,
};
use crate::languages::queries::{
    BundledQueryIndex, apply_custom_scm_queries, bundled_typescript_query,
    collect_bundled_query_index,
};
use crate::languages::{
    blake3_digest, find_next_top_level_decl_offset, node_text, normalize_code_fragment,
};
use crate::model::{
    ContractPolarity, ContractRecord, EntityKind, ExtractedEntity, ExtractedFile, FileKind,
    RawImport, RawReference, RoleSignal, Visibility,
};

struct TsEntityItem {
    entity: ExtractedEntity,
    span: (usize, usize),
    has_body: bool,
}

pub fn extract_ts_or_js(repo_rel_path: &str, kind: FileKind, source: &str) -> ExtractedFile {
    extract_ts_or_js_with_queries(repo_rel_path, kind, source, &[])
}

pub fn extract_ts_or_js_with_queries(
    repo_rel_path: &str,
    kind: FileKind,
    source: &str,
    custom_queries: &[Query],
) -> ExtractedFile {
    let lang: Language = match kind {
        FileKind::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        FileKind::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        FileKind::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        _ => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
    };

    let mut parser = Parser::new();
    let _ = parser.set_language(&lang);

    let Some(tree) = parser.parse(source, None) else {
        return ExtractedFile {
            repo_rel_path: repo_rel_path.to_string(),
            kind,
            has_parse_error: true,
            module_signature: format!("module {repo_rel_path}"),
            module_body_digest: blake3_digest(""),
            imports: Vec::new(),
            entities: Vec::new(),
            manifest: None,
        };
    };

    let root = tree.root_node();
    let has_parse_error = root.has_error();
    let query_index = collect_bundled_query_index(bundled_typescript_query(kind), root, source);
    let mut imports = Vec::new();
    let mut items = Vec::new();
    collect_ts_items(
        root,
        source,
        0,
        kind,
        false,
        &query_index,
        &mut imports,
        &mut items,
    );
    if has_parse_error {
        resync_ts_errored_siblings(root, source, 0, kind, &lang, &mut imports, &mut items);
    }
    let (mut entities, spans) = finalize_ts_entities(items);

    // Promote Express/Fastify/Hono route callbacks (`app.get('/path', handlerFn)`) to Endpoints
    let route_handlers = scan_ts_router_registrations(root, source);
    for ent in &mut entities {
        if matches!(ent.kind, EntityKind::Callable | EntityKind::Endpoint) {
            let mut routes = Vec::new();
            if let Some(r) = route_handlers.get(&ent.qualified_name) {
                routes.extend(r.iter().cloned());
            }
            if let Some(r) = route_handlers.get(&ent.short_name) {
                routes.extend(r.iter().cloned());
            }
            if !routes.is_empty() {
                ent.kind = EntityKind::Endpoint;
                if !ent.role_signals.contains(&RoleSignal::HttpEndpoint) {
                    ent.role_signals.push(RoleSignal::HttpEndpoint);
                }
                for rk in routes {
                    let rec = ContractRecord {
                        key: rk,
                        polarity: ContractPolarity::Provider,
                    };
                    if !ent.contracts.contains(&rec) {
                        ent.contracts.push(rec);
                    }
                }
            }
        }
    }
    apply_custom_scm_queries(custom_queries, root, source, &spans, &mut entities);

    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind,
        has_parse_error,
        module_signature: format!("module {repo_rel_path}"),
        module_body_digest: blake3_digest(&normalize_code_fragment(source, kind)),
        imports,
        entities,
        manifest: None,
    }
}

fn collect_ts_items<'tree>(
    parent: Node<'tree>,
    source: &str,
    base_offset: usize,
    kind: FileKind,
    exported: bool,
    query_index: &BundledQueryIndex<'_, 'tree>,
    imports: &mut Vec<RawImport>,
    out: &mut Vec<TsEntityItem>,
) {
    let mut cursor = parent.walk();
    for child in parent.children(&mut cursor) {
        if let Some(qmatch) = query_index.match_for_node(child) {
            match qmatch.tag {
                "import" => {
                    parse_ts_import_statement(
                        child,
                        qmatch.sub_capture("import_source"),
                        source,
                        imports,
                    );
                }
                "export" => {
                    if child.child_by_field_name("source").is_some() {
                        parse_ts_reexport_statement(child, source, imports);
                    } else {
                        collect_ts_items(
                            child,
                            source,
                            base_offset,
                            kind,
                            true,
                            query_index,
                            imports,
                            out,
                        );
                    }
                }
                "type_def" => {
                    let name_opt = qmatch
                        .sub_capture("type_name")
                        .or_else(|| child.child_by_field_name("name"));
                    if let Some(name_node) = name_opt {
                        let short_name = node_text(name_node, source).trim().to_string();
                        if !short_name.is_empty() {
                            let sig = normalize_code_fragment(node_text(child, source), kind);
                            let body_norm = child
                                .child_by_field_name("body")
                                .or_else(|| child.child_by_field_name("value"))
                                .map(|b| normalize_code_fragment(node_text(b, source), kind))
                                .unwrap_or_else(|| sig.clone());
                            let mut refs = Vec::new();
                            collect_ts_type_refs(child, source, &short_name, &mut refs);
                            out.push(TsEntityItem {
                                entity: ExtractedEntity {
                                    qualified_name: short_name.clone(),
                                    short_name,
                                    enclosing_type: None,
                                    kind: EntityKind::TypeDefinition,
                                    visibility: if exported {
                                        Visibility::Public
                                    } else {
                                        Visibility::Private
                                    },
                                    signature: sig,
                                    body_digest: blake3_digest(&body_norm),
                                    references: refs,
                                    local_var_types: Vec::new(),
                                    role_signals: Vec::new(),
                                    contracts: Vec::new(),
                                },
                                span: (
                                    base_offset + child.start_byte(),
                                    base_offset + child.end_byte(),
                                ),
                                has_body: true,
                            });
                        }
                    }
                }
                "class_def" => {
                    let name_opt = qmatch
                        .sub_capture("class_name")
                        .or_else(|| child.child_by_field_name("name"));
                    if let Some(name_node) = name_opt {
                        let class_name = node_text(name_node, source).trim().to_string();
                        if !class_name.is_empty() {
                            let body_node = child.child_by_field_name("body");
                            let header_raw = match body_node {
                                Some(b) => source.get(child.start_byte()..b.start_byte()).unwrap_or(""),
                                None => node_text(child, source),
                            };
                            let sig = normalize_code_fragment(header_raw, kind);
                            let body_norm = body_node
                                .map(|b| normalize_code_fragment(node_text(b, source), kind))
                                .unwrap_or_else(|| sig.clone());
                            let class_vis = if exported {
                                Visibility::Public
                            } else {
                                Visibility::Private
                            };
                            let mut class_refs = Vec::new();
                            collect_ts_type_refs(child, source, &class_name, &mut class_refs);
                            out.push(TsEntityItem {
                                entity: ExtractedEntity {
                                    qualified_name: class_name.clone(),
                                    short_name: class_name.clone(),
                                    enclosing_type: None,
                                    kind: EntityKind::TypeDefinition,
                                    visibility: class_vis,
                                    signature: sig,
                                    body_digest: blake3_digest(&body_norm),
                                    references: class_refs,
                                    local_var_types: Vec::new(),
                                    role_signals: Vec::new(),
                                    contracts: Vec::new(),
                                },
                                span: (
                                    base_offset + child.start_byte(),
                                    base_offset + child.end_byte(),
                                ),
                                has_body: true,
                            });

                            if let Some(body) = body_node {
                                collect_ts_class_methods(
                                    body,
                                    source,
                                    base_offset,
                                    kind,
                                    &class_name,
                                    class_vis,
                                    query_index,
                                    out,
                                );
                            }
                        }
                    }
                }
                "callable" | "callable_sig" => {
                    let body_node = child.child_by_field_name("body");
                    let is_sig_only =
                        qmatch.tag == "callable_sig" || child.kind() == "function_signature";
                    let name_opt = qmatch
                        .sub_capture("fn_name")
                        .or_else(|| child.child_by_field_name("name"));
                    if !(child.has_error() && body_node.is_none() && !is_sig_only)
                        && let Some(name_node) = name_opt
                    {
                        let short_name = node_text(name_node, source).trim().to_string();
                        if !short_name.is_empty() {
                            let header_raw = match body_node {
                                Some(b) => source.get(child.start_byte()..b.start_byte()).unwrap_or(""),
                                None => node_text(child, source),
                            };
                            let sig = normalize_code_fragment(header_raw, kind);
                            let body_norm = body_node
                                .map(|b| normalize_code_fragment(node_text(b, source), kind))
                                .unwrap_or_else(|| sig.clone());

                            let mut local_var_types = Vec::new();
                            let mut references = Vec::new();
                            let mut role_signals = Vec::new();
                            let mut contracts = Vec::new();
                            collect_ts_callable_refs(
                                child,
                                source,
                                &mut role_signals,
                                &mut contracts,
                                &mut local_var_types,
                                &mut references,
                            );
                            contracts.sort();
                            contracts.dedup();

                            out.push(TsEntityItem {
                                entity: ExtractedEntity {
                                    qualified_name: short_name.clone(),
                                    short_name,
                                    enclosing_type: None,
                                    kind: EntityKind::Callable,
                                    visibility: if exported {
                                        Visibility::Public
                                    } else {
                                        Visibility::Private
                                    },
                                    signature: sig,
                                    body_digest: blake3_digest(&body_norm),
                                    references,
                                    local_var_types,
                                    role_signals,
                                    contracts,
                                },
                                span: (
                                    base_offset + child.start_byte(),
                                    base_offset + child.end_byte(),
                                ),
                                has_body: body_node.is_some(),
                            });
                        }
                    }
                    if child.has_error() {
                        recover_ts_errored_subtree(
                            child,
                            source,
                            base_offset,
                            kind,
                            query_index,
                            imports,
                            out,
                        );
                    }
                }
                "var_decl" => {
                    collect_ts_variable_callables_and_requires(
                        child,
                        source,
                        base_offset,
                        kind,
                        exported,
                        imports,
                        out,
                    );
                    if child.has_error() {
                        recover_ts_errored_subtree(
                            child,
                            source,
                            base_offset,
                            kind,
                            query_index,
                            imports,
                            out,
                        );
                    }
                }
                _ => {}
            }
        } else if child.has_error() {
            recover_ts_errored_subtree(
                child,
                source,
                base_offset,
                kind,
                query_index,
                imports,
                out,
            );
        }
    }
}

fn recover_ts_errored_subtree<'tree>(
    node: Node<'tree>,
    source: &str,
    base_offset: usize,
    kind: FileKind,
    query_index: &BundledQueryIndex<'_, 'tree>,
    imports: &mut Vec<RawImport>,
    out: &mut Vec<TsEntityItem>,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(qmatch) = query_index.match_for_node(child) {
            match qmatch.tag {
                "export" => {
                    collect_ts_items(
                        child,
                        source,
                        base_offset,
                        kind,
                        true,
                        query_index,
                        imports,
                        out,
                    );
                    continue;
                }
                "class_def" | "type_def" | "callable" | "callable_sig" => {
                    collect_ts_items(
                        node,
                        source,
                        base_offset,
                        kind,
                        false,
                        query_index,
                        imports,
                        out,
                    );
                    return;
                }
                _ => {}
            }
        }
        match child.kind() {
            "ERROR"
            | "statement_block"
            | "formal_parameters"
            | "object"
            | "expression_statement"
            | "parenthesized_expression" => {
                recover_ts_errored_subtree(
                    child,
                    source,
                    base_offset,
                    kind,
                    query_index,
                    imports,
                    out,
                );
            }
            _ if child.has_error() => {
                recover_ts_errored_subtree(
                    child,
                    source,
                    base_offset,
                    kind,
                    query_index,
                    imports,
                    out,
                );
            }
            _ => {}
        }
    }
}

fn finalize_ts_entities(items: Vec<TsEntityItem>) -> (Vec<ExtractedEntity>, Vec<(usize, usize)>) {
    let mut exact_seen = BTreeSet::new();
    let mut deduped: Vec<TsEntityItem> = Vec::with_capacity(items.len());
    for item in items {
        let key = (
            item.entity.qualified_name.clone(),
            item.entity.signature.clone(),
            item.entity.body_digest.clone(),
        );
        if exact_seen.insert(key) {
            deduped.push(item);
        }
    }

    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, item) in deduped.iter().enumerate() {
        groups
            .entry(item.entity.qualified_name.clone())
            .or_default()
            .push(idx);
    }

    let mut drop_indices = BTreeSet::new();
    for (base_qname, indices) in groups {
        if indices.len() <= 1 {
            continue;
        }
        let param_keys: Vec<String> = indices
            .iter()
            .map(|&idx| extract_ts_sig_param_disambiguator(&deduped[idx].entity.signature))
            .collect();

        // If a bodyless overload signature has identical parameter types to a concrete
        // body-bearing implementation, keep the concrete implementation and drop the stub.
        let mut surviving = Vec::new();
        for (pos, &idx) in indices.iter().enumerate() {
            let matches_concrete = !deduped[idx].has_body
                && indices.iter().enumerate().any(|(other_pos, &other_idx)| {
                    other_pos != pos
                        && deduped[other_idx].has_body
                        && param_keys[other_pos] == param_keys[pos]
                });
            if matches_concrete {
                drop_indices.insert(idx);
            } else {
                surviving.push((idx, param_keys[pos].clone()));
            }
        }

        if surviving.len() <= 1 {
            continue;
        }

        let mut used_names = BTreeSet::new();
        for (pos, (idx, pkey)) in surviving.into_iter().enumerate() {
            let mut candidate = disambiguated_qualified_symbol(&base_qname, Some(&pkey));
            if !used_names.insert(candidate.clone()) {
                candidate =
                    disambiguated_qualified_symbol(&base_qname, Some(&format!("{pkey}#{pos}")));
                used_names.insert(candidate.clone());
            }
            deduped[idx].entity.qualified_name = candidate;
        }
    }

    let mut entities = Vec::with_capacity(deduped.len());
    let mut spans = Vec::with_capacity(deduped.len());
    for (idx, item) in deduped.into_iter().enumerate() {
        if !drop_indices.contains(&idx) {
            spans.push(item.span);
            entities.push(item.entity);
        }
    }
    (entities, spans)
}

fn extract_ts_sig_param_disambiguator(signature: &str) -> String {
    let Some(open) = signature.find('(') else {
        return String::new();
    };
    let rest = &signature[open + 1..];
    let mut depth = 1usize;
    let mut close_rel = None;
    for (idx, ch) in rest.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close_rel = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = close_rel else {
        return String::new();
    };
    let inner = rest[..close].trim();
    if inner.is_empty() {
        return "void".to_string();
    }

    let mut params = Vec::new();
    let mut start = 0usize;
    let mut p_depth = 0usize;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '(' | '<' | '[' | '{' => p_depth += 1,
            ')' | '>' | ']' | '}' => p_depth = p_depth.saturating_sub(1),
            ',' if p_depth == 0 => {
                params.push(inner[start..idx].trim());
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < inner.len() {
        params.push(inner[start..].trim());
    }

    let types: Vec<String> = params
        .into_iter()
        .filter(|p| !p.is_empty())
        .map(|p| {
            // Split top-level `:` (ignoring `:` nested inside `{...}` or object literal defaults)
            let mut colon_pos = None;
            let mut d = 0usize;
            for (i, c) in p.char_indices() {
                match c {
                    '(' | '<' | '[' | '{' => d += 1,
                    ')' | '>' | ']' | '}' => d = d.saturating_sub(1),
                    ':' if d == 0 => {
                        colon_pos = Some(i);
                        break;
                    }
                    _ => {}
                }
            }
            let ty = match colon_pos {
                Some(i) => {
                    let after_colon = &p[i + 1..];
                    after_colon
                        .split('=')
                        .next()
                        .unwrap_or(after_colon)
                        .trim()
                }
                None => "any",
            };
            let cleaned: String = ty.chars().filter(|c| !c.is_whitespace()).collect();
            if cleaned.is_empty() {
                "any".to_string()
            } else {
                cleaned
            }
        })
        .collect();

    if types.is_empty() {
        "void".to_string()
    } else {
        types.join(",")
    }
}

fn resync_ts_errored_siblings(
    root: Node<'_>,
    source: &str,
    base_offset: usize,
    kind: FileKind,
    lang: &Language,
    imports: &mut Vec<RawImport>,
    entities: &mut Vec<TsEntityItem>,
) {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if !child.has_error() {
            continue;
        }
        let slice = node_text(child, source);
        if let Some(rel_off) = find_next_top_level_decl_offset(slice, kind) {
            let suffix = &slice[rel_off..];
            let next_base = base_offset + child.start_byte() + rel_off;
            let mut parser = Parser::new();
            let _ = parser.set_language(lang);
            if let Some(sub_tree) = parser.parse(suffix, None) {
                let sub_root = sub_tree.root_node();
                let sub_index =
                    collect_bundled_query_index(bundled_typescript_query(kind), sub_root, suffix);
                collect_ts_items(
                    sub_root,
                    suffix,
                    next_base,
                    kind,
                    false,
                    &sub_index,
                    imports,
                    entities,
                );
                if sub_root.has_error() {
                    resync_ts_errored_siblings(
                        sub_root,
                        suffix,
                        next_base,
                        kind,
                        lang,
                        imports,
                        entities,
                    );
                }
            }
        }
    }
}

fn parse_ts_import_statement(
    node: Node<'_>,
    source_cap: Option<Node<'_>>,
    source: &str,
    imports: &mut Vec<RawImport>,
) {
    let Some(src_node) = source_cap.or_else(|| node.child_by_field_name("source")) else {
        return;
    };
    let module_spec = unquote_string(node_text(src_node, source));
    if module_spec.is_empty() {
        return;
    }

    let before_from = source
        .get(node.start_byte()..src_node.start_byte())
        .unwrap_or("")
        .trim();
    // Strip leading `import` and optional `type`
    let clause = before_from
        .strip_prefix("import")
        .unwrap_or(before_from)
        .trim();
    let clause = clause.strip_prefix("type ").unwrap_or(clause).trim();
    let clause = clause.strip_suffix("from").unwrap_or(clause).trim();

    if clause.is_empty() {
        // Side-effect import: `import './setup'`
        imports.push(RawImport {
            module_spec: module_spec.clone(),
            relative_level: 0,
            imported_symbol: None,
            local_alias: String::new(),
        });
        return;
    }

    parse_ts_import_clause(clause, &module_spec, imports);
}

fn parse_ts_reexport_statement(node: Node<'_>, source: &str, imports: &mut Vec<RawImport>) {
    let Some(src_node) = node.child_by_field_name("source") else {
        return;
    };
    let module_spec = unquote_string(node_text(src_node, source));
    if module_spec.is_empty() {
        return;
    }
    let before_from = source
        .get(node.start_byte()..src_node.start_byte())
        .unwrap_or("")
        .trim();
    let clause = before_from
        .strip_prefix("export")
        .unwrap_or(before_from)
        .trim();
    let clause = clause.strip_prefix("type ").unwrap_or(clause).trim();
    let clause = clause.strip_suffix("from").unwrap_or(clause).trim();
    parse_ts_import_clause(clause, &module_spec, imports);
}

fn parse_ts_import_clause(clause: &str, module_spec: &str, imports: &mut Vec<RawImport>) {
    if let Some(brace_start) = clause.find('{')
        && let Some(brace_end) = clause.rfind('}')
        && brace_end > brace_start
    {
        let head = clause[..brace_start].trim().trim_end_matches(',').trim();
        if !head.is_empty() {
            parse_ts_import_clause(head, module_spec, imports);
        }
        let inner = &clause[brace_start + 1..brace_end];
        for item in inner.split(',') {
            let item = item.trim().strip_prefix("type ").unwrap_or(item.trim()).trim();
            if item.is_empty() {
                continue;
            }
            let (orig, alias) = if let Some((lhs, rhs)) = item.split_once(" as ") {
                (lhs.trim(), rhs.trim())
            } else {
                (item, item)
            };
            imports.push(RawImport {
                module_spec: module_spec.to_string(),
                relative_level: 0,
                imported_symbol: Some(orig.to_string()),
                local_alias: alias.to_string(),
            });
        }
        return;
    }

    if let Some(ns_alias) = clause.strip_prefix('*') {
        let alias = ns_alias
            .trim()
            .strip_prefix("as ")
            .unwrap_or("")
            .trim()
            .to_string();
        imports.push(RawImport {
            module_spec: module_spec.to_string(),
            relative_level: 0,
            imported_symbol: Some("*".to_string()),
            local_alias: alias,
        });
        return;
    }

    let default_alias = clause.trim_matches(',').trim();
    if !default_alias.is_empty() {
        imports.push(RawImport {
            module_spec: module_spec.to_string(),
            relative_level: 0,
            imported_symbol: None,
            local_alias: default_alias.to_string(),
        });
    }
}

fn collect_ts_class_methods<'tree>(
    body: Node<'tree>,
    source: &str,
    base_offset: usize,
    kind: FileKind,
    class_name: &str,
    class_vis: Visibility,
    query_index: &BundledQueryIndex<'_, 'tree>,
    out: &mut Vec<TsEntityItem>,
) {
    let mut cursor = body.walk();
    for member in body.children(&mut cursor) {
        if let Some(qmatch) = query_index.match_for_node(member)
            && matches!(qmatch.tag, "method" | "method_sig")
            && let Some(name_node) = qmatch
                .sub_capture("method_name")
                .or_else(|| member.child_by_field_name("name"))
        {
            let method_name = node_text(name_node, source).trim().to_string();
            if method_name.is_empty() || method_name == "constructor" {
                continue;
            }
            let raw_member = node_text(member, source);
            let is_private =
                method_name.starts_with('#') || raw_member.trim_start().starts_with("private ");
            let vis = if is_private {
                Visibility::Private
            } else {
                class_vis
            };

            let body_node = member.child_by_field_name("body");
            let header_raw = match body_node {
                Some(b) => source.get(member.start_byte()..b.start_byte()).unwrap_or(""),
                None => raw_member,
            };
            let sig = normalize_code_fragment(header_raw, kind);
            let body_norm = body_node
                .map(|b| normalize_code_fragment(node_text(b, source), kind))
                .unwrap_or_else(|| sig.clone());

            let mut local_var_types = Vec::new();
            let mut references = Vec::new();
            let mut role_signals = Vec::new();
            let mut contracts = Vec::new();
            let is_decorator_endpoint = has_ts_http_decorator(raw_member);
            if is_decorator_endpoint {
                role_signals.push(RoleSignal::HttpEndpoint);
                if let Some(lit) = first_quoted_literal(raw_member)
                    && let Some(rk) = normalize_http_route_template(&lit)
                {
                    contracts.push(ContractRecord {
                        key: rk,
                        polarity: ContractPolarity::Provider,
                    });
                }
            }
            if has_ts_consumer_decorator(raw_member) {
                role_signals.push(RoleSignal::ConsumerDecorator);
                if let Some(lit) = first_quoted_literal(raw_member)
                    && let Some(rk) = normalize_rpc_or_topic_key(&lit)
                {
                    contracts.push(ContractRecord {
                        key: rk,
                        polarity: ContractPolarity::Consumer,
                    });
                }
            }
            collect_ts_callable_refs(
                member,
                source,
                &mut role_signals,
                &mut contracts,
                &mut local_var_types,
                &mut references,
            );
            contracts.sort();
            contracts.dedup();

            out.push(TsEntityItem {
                entity: ExtractedEntity {
                    qualified_name: format!("{class_name}::{method_name}"),
                    short_name: method_name,
                    enclosing_type: Some(class_name.to_string()),
                    kind: if is_decorator_endpoint {
                        EntityKind::Endpoint
                    } else {
                        EntityKind::Callable
                    },
                    visibility: vis,
                    signature: sig,
                    body_digest: blake3_digest(&body_norm),
                    references,
                    local_var_types,
                    role_signals,
                    contracts,
                },
                span: (
                    base_offset + member.start_byte(),
                    base_offset + member.end_byte(),
                ),
                has_body: body_node.is_some(),
            });
        }
    }
}

fn collect_ts_variable_callables_and_requires(
    decl_node: Node<'_>,
    source: &str,
    base_offset: usize,
    kind: FileKind,
    exported: bool,
    imports: &mut Vec<RawImport>,
    out: &mut Vec<TsEntityItem>,
) {
    let mut cursor = decl_node.walk();
    for child in decl_node.children(&mut cursor) {
        if child.kind() != "variable_declarator" {
            continue;
        }
        let Some(name_node) = child.child_by_field_name("name") else {
            continue;
        };
        let Some(value_node) = child.child_by_field_name("value") else {
            continue;
        };

        // Support CommonJS `const pkg = require('pkg')`
        if value_node.kind() == "call_expression"
            && let Some(fn_node) = value_node.child_by_field_name("function")
            && node_text(fn_node, source).trim() == "require"
            && let Some(args_node) = value_node.child_by_field_name("arguments")
        {
            let mod_spec = unquote_string(node_text(args_node, source).trim_matches(['(', ')']));
            let lhs = node_text(name_node, source).trim();
            if !mod_spec.is_empty() && !lhs.starts_with('{') {
                imports.push(RawImport {
                    module_spec: mod_spec,
                    relative_level: 0,
                    imported_symbol: None,
                    local_alias: lhs.to_string(),
                });
            }
            continue;
        }

        if !matches!(
            value_node.kind(),
            "arrow_function" | "function_expression" | "function"
        ) {
            continue;
        }
        let short_name = node_text(name_node, source).trim().to_string();
        if short_name.is_empty() {
            continue;
        }
        let body_node = value_node.child_by_field_name("body");
        let header_raw = match body_node {
            Some(b) => source.get(child.start_byte()..b.start_byte()).unwrap_or(""),
            None => node_text(child, source),
        };
        let sig = normalize_code_fragment(header_raw.trim_end_matches("=>").trim(), kind);
        let body_norm = body_node
            .map(|b| normalize_code_fragment(node_text(b, source), kind))
            .unwrap_or_else(|| sig.clone());

        let mut local_var_types = Vec::new();
        let mut references = Vec::new();
        let mut role_signals = Vec::new();
        let mut contracts = Vec::new();
        collect_ts_callable_refs(
            value_node,
            source,
            &mut role_signals,
            &mut contracts,
            &mut local_var_types,
            &mut references,
        );
        contracts.sort();
        contracts.dedup();

        out.push(TsEntityItem {
            entity: ExtractedEntity {
                qualified_name: short_name.clone(),
                short_name,
                enclosing_type: None,
                kind: EntityKind::Callable,
                visibility: if exported {
                    Visibility::Public
                } else {
                    Visibility::Private
                },
                signature: sig,
                body_digest: blake3_digest(&body_norm),
                references,
                local_var_types,
                role_signals,
                contracts,
            },
            span: (
                base_offset + child.start_byte(),
                base_offset + child.end_byte(),
            ),
            has_body: body_node.is_some(),
        });
    }
}

fn collect_ts_callable_refs(
    node: Node<'_>,
    source: &str,
    role_signals: &mut Vec<RoleSignal>,
    contracts: &mut Vec<ContractRecord>,
    local_var_types: &mut Vec<(String, String)>,
    references: &mut Vec<RawReference>,
) {
    if let Some(params) = node.child_by_field_name("parameters") {
        let mut p_cursor = params.walk();
        for p in params.children(&mut p_cursor) {
            collect_ts_type_refs(p, source, "", references);
            if matches!(p.kind(), "required_parameter" | "optional_parameter")
                && let Some(pat) = p.child_by_field_name("pattern")
                && let Some(ty_ann) = p.child_by_field_name("type")
            {
                let var_name = node_text(pat, source).trim();
                let ty_raw = node_text(ty_ann, source).trim_start_matches(':').trim();
                let ty_name = clean_ts_type_name(ty_raw);
                if !var_name.is_empty() && !ty_name.is_empty() && !is_ts_builtin_type(&ty_name) {
                    local_var_types.push((var_name.to_string(), ty_name));
                }
            }
        }
    }
    if let Some(ret) = node.child_by_field_name("return_type") {
        collect_ts_type_refs(ret, source, "", references);
    }
    if let Some(body) = node.child_by_field_name("body") {
        collect_ts_body_refs(
            body,
            source,
            role_signals,
            contracts,
            local_var_types,
            references,
        );
    }
}

fn collect_ts_type_refs(
    node: Node<'_>,
    source: &str,
    self_name: &str,
    references: &mut Vec<RawReference>,
) {
    if node.kind() == "type_identifier" {
        let name = node_text(node, source).trim();
        if !name.is_empty() && name != self_name && !is_ts_builtin_type(name) {
            references.push(RawReference::SymbolRef {
                name: name.to_string(),
            });
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_ts_type_refs(child, source, self_name, references);
    }
}

fn collect_ts_body_refs(
    node: Node<'_>,
    source: &str,
    role_signals: &mut Vec<RoleSignal>,
    contracts: &mut Vec<ContractRecord>,
    local_var_types: &mut Vec<(String, String)>,
    references: &mut Vec<RawReference>,
) {
    match node.kind() {
        "string" | "template_string" => {
            let raw_lit = node_text(node, source);
            let sql_contracts = extract_embedded_sql_contracts(raw_lit);
            if !sql_contracts.is_empty() {
                if !role_signals.contains(&RoleSignal::EmbeddedSqlQuery) {
                    role_signals.push(RoleSignal::EmbeddedSqlQuery);
                }
                contracts.extend(sql_contracts);
            }
        }
        "variable_declarator" => {
            if let Some(name_node) = node.child_by_field_name("name") {
                let var_name = node_text(name_node, source).trim();
                if let Some(ty_ann) = node.child_by_field_name("type") {
                    let ty_name =
                        clean_ts_type_name(node_text(ty_ann, source).trim_start_matches(':'));
                    if !var_name.is_empty() && !ty_name.is_empty() && !is_ts_builtin_type(&ty_name)
                    {
                        local_var_types.push((var_name.to_string(), ty_name));
                    }
                } else if let Some(val_node) = node.child_by_field_name("value")
                    && val_node.kind() == "new_expression"
                    && let Some(ctor) = val_node.child_by_field_name("constructor")
                {
                    let ty_name = clean_ts_type_name(node_text(ctor, source));
                    if !var_name.is_empty() && !ty_name.is_empty() && !is_ts_builtin_type(&ty_name)
                    {
                        local_var_types.push((var_name.to_string(), ty_name));
                    }
                }
            }
        }
        "new_expression" => {
            if let Some(ctor) = node.child_by_field_name("constructor") {
                let ty_name = clean_ts_type_name(node_text(ctor, source));
                if !ty_name.is_empty() && !is_ts_builtin_type(&ty_name) {
                    references.push(RawReference::SymbolRef { name: ty_name });
                }
            }
        }
        "call_expression" => {
            let args_opt = node.child_by_field_name("arguments");
            if let Some(func) = node.child_by_field_name("function") {
                match func.kind() {
                    "identifier" => {
                        let name = node_text(func, source).trim();
                        if !name.is_empty() && name != "require" {
                            references.push(RawReference::DirectCall {
                                name: name.to_string(),
                            });
                            if name == "fetch"
                                && let Some(args) = args_opt
                                && let Some(lit) = first_quoted_literal(node_text(args, source))
                                && let Some(http_key) = normalize_http_route_template(&lit)
                            {
                                contracts.push(ContractRecord {
                                    key: http_key,
                                    polarity: ContractPolarity::Consumer,
                                });
                            }
                        }
                    }
                    "member_expression" => {
                        if let Some(obj) = func.child_by_field_name("object")
                            && let Some(prop) = func.child_by_field_name("property")
                        {
                            let obj_raw = node_text(obj, source).trim();
                            let base = if obj_raw == "this" {
                                "this"
                            } else {
                                obj_raw
                                    .trim_start_matches("this.")
                                    .split(['.', '(', '['])
                                    .next()
                                    .unwrap_or(obj_raw)
                                    .trim()
                            };
                            let member = node_text(prop, source).trim();
                            if !member.is_empty() {
                                crate::languages::record_messaging_method_signal(
                                    member,
                                    role_signals,
                                );
                                references.push(RawReference::MemberCall {
                                    base: base.to_string(),
                                    member: member.to_string(),
                                    is_static_path: false,
                                });
                                if let Some(args) = args_opt
                                    && let Some(lit) = first_quoted_literal(node_text(args, source))
                                {
                                    let base_lower = base.to_ascii_lowercase();
                                    let is_router = base_lower == "app"
                                        || base_lower.contains("router")
                                        || base_lower == "server";
                                    if !is_router
                                        && matches!(
                                            member,
                                            "get"
                                                | "post"
                                                | "put"
                                                | "delete"
                                                | "patch"
                                                | "request"
                                                | "fetch"
                                        )
                                        && let Some(http_key) = normalize_http_route_template(&lit)
                                    {
                                        contracts.push(ContractRecord {
                                            key: http_key,
                                            polarity: ContractPolarity::Consumer,
                                        });
                                    } else if matches!(
                                        member,
                                        "call" | "invoke" | "unary" | "rpc"
                                    ) && let Some(rpc_key) =
                                        normalize_rpc_or_topic_key(&lit)
                                    {
                                        contracts.push(ContractRecord {
                                            key: rpc_key,
                                            polarity: ContractPolarity::Consumer,
                                        });
                                    } else if matches!(
                                        member,
                                        "publish" | "produce" | "emit" | "send"
                                    ) && let Some(rpc_key) =
                                        normalize_rpc_or_topic_key(&lit)
                                    {
                                        contracts.push(ContractRecord {
                                            key: rpc_key,
                                            polarity: ContractPolarity::Producer,
                                        });
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_ts_body_refs(
            child,
            source,
            role_signals,
            contracts,
            local_var_types,
            references,
        );
    }
}

fn has_ts_http_decorator(raw: &str) -> bool {
    for prefix in ["@Get(", "@Post(", "@Put(", "@Delete(", "@Patch(", "@All("] {
        if raw.contains(prefix) {
            return true;
        }
    }
    false
}

fn has_ts_consumer_decorator(raw: &str) -> bool {
    for prefix in ["@EventPattern(", "@MessagePattern(", "@Consumer(", "@OnEvent("] {
        if raw.contains(prefix) {
            return true;
        }
    }
    false
}

fn scan_ts_router_registrations(
    root: Node<'_>,
    source: &str,
) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut map = std::collections::BTreeMap::new();
    scan_ts_router_node(root, source, &mut map);
    map
}

fn scan_ts_router_node(
    node: Node<'_>,
    source: &str,
    handlers: &mut std::collections::BTreeMap<String, Vec<String>>,
) {
    if node.kind() == "call_expression"
        && let Some(func) = node.child_by_field_name("function")
        && func.kind() == "member_expression"
        && let Some(obj) = func.child_by_field_name("object")
        && let Some(prop) = func.child_by_field_name("property")
    {
        let obj_name = node_text(obj, source).trim().to_ascii_lowercase();
        let verb = node_text(prop, source).trim();
        if (obj_name == "app" || obj_name.contains("router") || obj_name == "server")
            && matches!(verb, "get" | "post" | "put" | "delete" | "patch" | "all")
            && let Some(args) = node.child_by_field_name("arguments")
        {
            let route_key = first_quoted_literal(node_text(args, source))
                .and_then(|lit| normalize_http_route_template(&lit));
            let mut cursor = args.walk();
            for arg in args.children(&mut cursor) {
                if arg.kind() == "identifier" {
                    let entry = handlers
                        .entry(node_text(arg, source).trim().to_string())
                        .or_default();
                    if let Some(ref rk) = route_key
                        && !entry.contains(rk)
                    {
                        entry.push(rk.clone());
                    }
                }
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        scan_ts_router_node(child, source, handlers);
    }
}

fn clean_ts_type_name(raw: &str) -> String {
    raw.split(['<', '|', '&', '['])
        .next()
        .unwrap_or(raw)
        .trim()
        .to_string()
}

fn is_ts_builtin_type(name: &str) -> bool {
    matches!(
        name,
        "any"
            | "unknown"
            | "never"
            | "void"
            | "null"
            | "undefined"
            | "string"
            | "number"
            | "boolean"
            | "bigint"
            | "symbol"
            | "object"
            | "Promise"
            | "Array"
            | "Record"
            | "Partial"
            | "Pick"
            | "Omit"
            | "Map"
            | "Set"
            | "Error"
            | "Date"
    )
}

fn unquote_string(raw: &str) -> String {
    raw.trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`'))
        .trim()
        .to_string()
}
