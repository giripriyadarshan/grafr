use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::disambiguated_qualified_symbol;
use tree_sitter::{Language, Node, Parser, Query};

use crate::contracts::{
    compose_http_route, extract_embedded_sql_contracts, extract_fetch_method_from_args,
    first_quoted_literal, make_http_contract, normalize_http_method, normalize_rpc_or_topic_key,
};
use crate::languages::queries::{
    BundledQueryIndex, apply_custom_scm_queries, bundled_typescript_query,
    collect_bundled_query_index,
};
use crate::languages::{
    blake3_digest, byte_span_to_lines, extract_leading_doc_comment, extract_module_doc_comment,
    find_next_top_level_decl_offset, node_text, normalize_code_fragment, source_line_count,
};
use crate::model::{
    ContractPolarity, ContractRecord, EntityKind, ExtractedEntity, ExtractedFile, FileKind,
    InheritanceKind, RawImport, RawInheritance, RawReExport, RawReference, RoleSignal, RouterMount,
    Visibility,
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
    let is_test_file = crate::walk::is_test_or_fixture_path(repo_rel_path);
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
            is_test_file,
            module_signature: format!("module {repo_rel_path}"),
            module_body_digest: blake3_digest(""),
            module_doc_summary: extract_module_doc_comment(source, kind),
            line_count: source_line_count(source),
            imports: Vec::new(),
            re_exports: Vec::new(),
            inheritances: Vec::new(),
            top_level_references: Vec::new(),
            entities: Vec::new(),
            manifest: None,
            ts_config: None,
            python_all: None,
            router_mounts: Vec::new(),
        };
    };

    let root = tree.root_node();
    let has_parse_error = root.has_error();
    let query_index = collect_bundled_query_index(bundled_typescript_query(kind), root, source);
    let mut imports = Vec::new();
    let mut re_exports = Vec::new();
    let mut items = Vec::new();
    let ctx = TsParseCtx {
        source,
        base_offset: 0,
        kind,
        is_test_file,
        query_index: &query_index,
    };
    collect_ts_items(root, ctx, false, &mut imports, &mut re_exports, &mut items);
    if has_parse_error {
        resync_ts_errored_siblings(
            root,
            source,
            0,
            kind,
            is_test_file,
            &lang,
            &mut imports,
            &mut re_exports,
            &mut items,
        );
    }
    let (mut entities, spans) = finalize_ts_entities(items);

    // Promote Express/Fastify/Hono route callbacks (including nested routers) to Endpoints.
    let (route_handlers, router_mounts) = scan_ts_router_registrations(root, source);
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
                for (method, raw_route) in routes {
                    if let Some(rec) = make_http_contract(
                        method.as_deref(),
                        &raw_route,
                        ContractPolarity::Provider,
                    ) && !ent.contracts.contains(&rec)
                    {
                        ent.contracts.push(rec);
                    }
                }
            }
        }
    }

    // Promote Next.js App Router exported HTTP verb handlers (`app/api/.../route.ts`).
    if let Some(app_route) = derive_nextjs_app_router_path(repo_rel_path) {
        for ent in &mut entities {
            if matches!(ent.kind, EntityKind::Callable | EntityKind::Endpoint)
                && ent.enclosing_type.is_none()
                && ent.visibility == Visibility::Public
                && let Some(method) = normalize_http_method(&ent.short_name)
                && ent.short_name == method
            {
                ent.kind = EntityKind::Endpoint;
                if !ent.role_signals.contains(&RoleSignal::HttpEndpoint) {
                    ent.role_signals.push(RoleSignal::HttpEndpoint);
                }
                if let Some(rec) =
                    make_http_contract(Some(&method), &app_route, ContractPolarity::Provider)
                    && !ent.contracts.contains(&rec)
                {
                    ent.contracts.push(rec);
                }
            }
        }
    }

    for ent in &mut entities {
        ent.contracts.sort();
        ent.contracts.dedup();
    }

    for (ent, span) in entities.iter_mut().zip(spans.iter().copied()) {
        let (start_line, end_line) = byte_span_to_lines(source, span);
        ent.start_line = start_line;
        ent.end_line = end_line;
        ent.doc_summary = extract_leading_doc_comment(source, span.0, kind);
    }
    apply_custom_scm_queries(custom_queries, root, source, &spans, &mut entities);

    // Collect top-level / test-runner expression references in test files so `describe`/`it`/`test`
    // files emit `gr:verifies` edges even when they contain no named test function declarations.
    let mut top_level_references = Vec::new();
    if is_test_file {
        collect_ts_top_level_refs(root, source, &mut top_level_references);
    }

    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind,
        has_parse_error,
        is_test_file,
        module_signature: format!("module {repo_rel_path}"),
        module_body_digest: blake3_digest(&normalize_code_fragment(source, kind)),
        module_doc_summary: extract_module_doc_comment(source, kind),
        line_count: source_line_count(source),
        imports,
        re_exports,
        inheritances: Vec::new(),
        top_level_references,
        entities,
        manifest: None,
        ts_config: None,
        python_all: None,
        router_mounts,
    }
}

fn derive_nextjs_app_router_path(repo_rel_path: &str) -> Option<String> {
    let norm = repo_rel_path.replace('\\', "/");
    let segments: Vec<&str> = norm
        .trim_start_matches('/')
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    let last = *segments.last()?;
    if !matches!(
        last,
        "route.ts" | "route.tsx" | "route.js" | "route.jsx" | "route.mjs"
    ) {
        return None;
    }
    let app_idx = segments.iter().position(|&s| s == "app")?;
    let route_segments = &segments[app_idx + 1..segments.len() - 1];
    let mut parts = Vec::new();
    for seg in route_segments {
        // Skip Next.js route groups `(marketing)` and private folders `_lib`.
        if (seg.starts_with('(') && seg.ends_with(')')) || seg.starts_with('_') {
            continue;
        }
        if seg.starts_with('[') && seg.ends_with(']') {
            parts.push("{}".to_string());
        } else {
            parts.push((*seg).to_string());
        }
    }
    if parts.is_empty() {
        Some("/".to_string())
    } else {
        Some(format!("/{}", parts.join("/")))
    }
}

fn collect_ts_top_level_refs(node: Node<'_>, source: &str, out: &mut Vec<RawReference>) {
    let mut dummy_signals = Vec::new();
    let mut dummy_contracts = Vec::new();
    let mut dummy_vars = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "expression_statement" {
            collect_ts_body_refs(
                child,
                source,
                &mut dummy_signals,
                &mut dummy_contracts,
                &mut dummy_vars,
                out,
            );
        }
    }
}

#[derive(Clone, Copy)]
struct TsParseCtx<'a, 'q, 'tree> {
    source: &'a str,
    base_offset: usize,
    kind: FileKind,
    is_test_file: bool,
    query_index: &'a BundledQueryIndex<'q, 'tree>,
}

fn collect_ts_items<'tree>(
    parent: Node<'tree>,
    ctx: TsParseCtx<'_, '_, 'tree>,
    exported: bool,
    imports: &mut Vec<RawImport>,
    re_exports: &mut Vec<RawReExport>,
    out: &mut Vec<TsEntityItem>,
) {
    let TsParseCtx {
        source,
        base_offset,
        kind,
        is_test_file,
        query_index,
    } = ctx;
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
                        parse_ts_reexport_statement(child, source, imports, re_exports);
                    } else {
                        // Also handle `import { X } from './y'; export { X, X as Y };`
                        parse_ts_local_reexport_clause(child, source, imports, re_exports);
                        collect_ts_items(child, ctx, true, imports, re_exports, out);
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
                            let mut inheritances = Vec::new();
                            if child.kind() == "interface_declaration" {
                                collect_ts_interface_extends(
                                    child,
                                    source,
                                    &short_name,
                                    &mut inheritances,
                                );
                            }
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
                                    start_line: 1,
                                    end_line: 1,
                                    doc_summary: None,
                                    references: refs,
                                    local_var_types: Vec::new(),
                                    role_signals: Vec::new(),
                                    contracts: Vec::new(),
                                    inheritances,
                                    is_test_entity: is_test_file,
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
                                Some(b) => {
                                    source.get(child.start_byte()..b.start_byte()).unwrap_or("")
                                }
                                None => node_text(child, source),
                            };
                            let controller_prefix = extract_ts_controller_prefix(child, source);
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
                            let mut inheritances = Vec::new();
                            collect_ts_class_heritage(
                                child,
                                source,
                                &class_name,
                                &mut inheritances,
                            );
                            out.push(TsEntityItem {
                                entity: ExtractedEntity {
                                    qualified_name: class_name.clone(),
                                    short_name: class_name.clone(),
                                    enclosing_type: None,
                                    kind: EntityKind::TypeDefinition,
                                    visibility: class_vis,
                                    signature: sig,
                                    body_digest: blake3_digest(&body_norm),
                                    start_line: 1,
                                    end_line: 1,
                                    doc_summary: None,
                                    references: class_refs,
                                    local_var_types: Vec::new(),
                                    role_signals: Vec::new(),
                                    contracts: Vec::new(),
                                    inheritances,
                                    is_test_entity: is_test_file,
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
                                    ctx,
                                    &class_name,
                                    class_vis,
                                    controller_prefix.as_deref(),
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
                                Some(b) => {
                                    source.get(child.start_byte()..b.start_byte()).unwrap_or("")
                                }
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
                                    start_line: 1,
                                    end_line: 1,
                                    doc_summary: None,
                                    references,
                                    local_var_types,
                                    role_signals,
                                    contracts,
                                    inheritances: Vec::new(),
                                    is_test_entity: is_test_file,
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
                        recover_ts_errored_subtree(child, ctx, imports, re_exports, out);
                    }
                }
                "var_decl" => {
                    collect_ts_variable_callables_and_requires(
                        child,
                        source,
                        base_offset,
                        kind,
                        exported,
                        is_test_file,
                        imports,
                        out,
                    );
                    if child.has_error() {
                        recover_ts_errored_subtree(child, ctx, imports, re_exports, out);
                    }
                }
                _ => {}
            }
        } else if child.has_error() {
            recover_ts_errored_subtree(child, ctx, imports, re_exports, out);
        }
    }
}

fn collect_ts_class_heritage(
    class_node: Node<'_>,
    source: &str,
    class_name: &str,
    out: &mut Vec<RawInheritance>,
) {
    let mut cursor = class_node.walk();
    for child in class_node.children(&mut cursor) {
        if child.kind() == "class_heritage" {
            let mut h_cursor = child.walk();
            for clause in child.children(&mut h_cursor) {
                match clause.kind() {
                    "extends_clause" => {
                        collect_ts_heritage_targets(
                            clause,
                            source,
                            class_name,
                            InheritanceKind::Extends,
                            out,
                        );
                    }
                    "implements_clause" => {
                        collect_ts_heritage_targets(
                            clause,
                            source,
                            class_name,
                            InheritanceKind::Implements,
                            out,
                        );
                    }
                    _ => {}
                }
            }
        }
    }
}

fn collect_ts_interface_extends(
    iface_node: Node<'_>,
    source: &str,
    iface_name: &str,
    out: &mut Vec<RawInheritance>,
) {
    let mut cursor = iface_node.walk();
    for child in iface_node.children(&mut cursor) {
        if child.kind() == "extends_type_clause" {
            collect_ts_heritage_targets(child, source, iface_name, InheritanceKind::Extends, out);
        }
    }
}

fn collect_ts_heritage_targets(
    clause: Node<'_>,
    source: &str,
    child_name: &str,
    kind: InheritanceKind,
    out: &mut Vec<RawInheritance>,
) {
    let mut cursor = clause.walk();
    for child in clause.named_children(&mut cursor) {
        let target = match child.kind() {
            "identifier" | "type_identifier" => node_text(child, source).trim().to_string(),
            "generic_type" => child
                .child_by_field_name("name")
                .map(|n| node_text(n, source).trim().to_string())
                .unwrap_or_else(|| clean_ts_type_name(node_text(child, source))),
            "member_expression" | "nested_type_identifier" => {
                clean_ts_type_name(node_text(child, source))
            }
            _ => continue,
        };
        if !target.is_empty() && target != child_name && !is_ts_builtin_type(&target) {
            out.push(RawInheritance {
                child_qname: child_name.to_string(),
                target_name: target,
                kind,
            });
        }
    }
}

fn extract_ts_controller_prefix(class_node: Node<'_>, source: &str) -> Option<String> {
    let mut cursor = class_node.walk();
    for child in class_node.children(&mut cursor) {
        if child.kind() == "decorator" {
            let txt = node_text(child, source);
            if txt.contains("@Controller(") {
                return first_quoted_literal(txt);
            }
        }
    }
    None
}

fn recover_ts_errored_subtree<'tree>(
    node: Node<'tree>,
    ctx: TsParseCtx<'_, '_, 'tree>,
    imports: &mut Vec<RawImport>,
    re_exports: &mut Vec<RawReExport>,
    out: &mut Vec<TsEntityItem>,
) {
    let TsParseCtx { query_index, .. } = ctx;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(qmatch) = query_index.match_for_node(child) {
            match qmatch.tag {
                "export" => {
                    collect_ts_items(child, ctx, true, imports, re_exports, out);
                    continue;
                }
                "class_def" | "type_def" | "callable" | "callable_sig" => {
                    collect_ts_items(node, ctx, false, imports, re_exports, out);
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
                recover_ts_errored_subtree(child, ctx, imports, re_exports, out);
            }
            _ if child.has_error() => {
                recover_ts_errored_subtree(child, ctx, imports, re_exports, out);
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
                    after_colon.split('=').next().unwrap_or(after_colon).trim()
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

#[allow(clippy::too_many_arguments)]
fn resync_ts_errored_siblings(
    root: Node<'_>,
    source: &str,
    base_offset: usize,
    kind: FileKind,
    is_test_file: bool,
    lang: &Language,
    imports: &mut Vec<RawImport>,
    re_exports: &mut Vec<RawReExport>,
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
                let sub_ctx = TsParseCtx {
                    source: suffix,
                    base_offset: next_base,
                    kind,
                    is_test_file,
                    query_index: &sub_index,
                };
                collect_ts_items(sub_root, sub_ctx, false, imports, re_exports, entities);
                if sub_root.has_error() {
                    resync_ts_errored_siblings(
                        sub_root,
                        suffix,
                        next_base,
                        kind,
                        is_test_file,
                        lang,
                        imports,
                        re_exports,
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
    let clause = before_from
        .strip_prefix("import")
        .unwrap_or(before_from)
        .trim();
    let clause = clause.strip_prefix("type ").unwrap_or(clause).trim();
    let clause = clause.strip_suffix("from").unwrap_or(clause).trim();

    if clause.is_empty() {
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

fn parse_ts_reexport_statement(
    node: Node<'_>,
    source: &str,
    imports: &mut Vec<RawImport>,
    re_exports: &mut Vec<RawReExport>,
) {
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

    let start_idx = imports.len();
    parse_ts_import_clause(clause, &module_spec, imports);
    for imp in &imports[start_idx..] {
        if imp.imported_symbol.as_deref() == Some("*") && imp.local_alias.is_empty() {
            re_exports.push(RawReExport {
                source_module_spec: imp.module_spec.clone(),
                relative_level: 0,
                exported_symbol: None,
                alias: None,
                is_wildcard: true,
            });
        } else if imp.imported_symbol.as_deref() == Some("*") {
            re_exports.push(RawReExport {
                source_module_spec: imp.module_spec.clone(),
                relative_level: 0,
                exported_symbol: Some("*".to_string()),
                alias: Some(imp.local_alias.clone()),
                is_wildcard: false,
            });
        } else if let Some(ref sym) = imp.imported_symbol {
            re_exports.push(RawReExport {
                source_module_spec: imp.module_spec.clone(),
                relative_level: 0,
                exported_symbol: Some(sym.clone()),
                alias: Some(imp.local_alias.clone()),
                is_wildcard: false,
            });
        }
    }
}

fn parse_ts_local_reexport_clause(
    node: Node<'_>,
    source: &str,
    imports: &[RawImport],
    re_exports: &mut Vec<RawReExport>,
) {
    let raw = node_text(node, source).trim();
    let body = raw
        .strip_prefix("export")
        .unwrap_or(raw)
        .trim()
        .trim_end_matches(';')
        .trim();
    let body = body.strip_prefix("type ").unwrap_or(body).trim();
    if !(body.starts_with('{') && body.ends_with('}')) {
        return;
    }
    let inner = &body[1..body.len() - 1];
    for item in inner.split(',') {
        let item = item
            .trim()
            .strip_prefix("type ")
            .unwrap_or(item.trim())
            .trim();
        if item.is_empty() {
            continue;
        }
        let (orig, alias) = if let Some((lhs, rhs)) = item.split_once(" as ") {
            (lhs.trim(), rhs.trim())
        } else {
            (item, item)
        };
        if let Some(imp) = imports.iter().find(|i| i.local_alias == orig) {
            re_exports.push(RawReExport {
                source_module_spec: imp.module_spec.clone(),
                relative_level: 0,
                exported_symbol: imp
                    .imported_symbol
                    .clone()
                    .or_else(|| Some(orig.to_string())),
                alias: Some(alias.to_string()),
                is_wildcard: false,
            });
        }
    }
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
            let item = item
                .trim()
                .strip_prefix("type ")
                .unwrap_or(item.trim())
                .trim();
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
    ctx: TsParseCtx<'_, '_, 'tree>,
    class_name: &str,
    class_vis: Visibility,
    controller_prefix: Option<&str>,
    out: &mut Vec<TsEntityItem>,
) {
    let TsParseCtx {
        source,
        base_offset,
        kind,
        is_test_file,
        query_index,
    } = ctx;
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
                Some(b) => source
                    .get(member.start_byte()..b.start_byte())
                    .unwrap_or(""),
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
            let http_dec = extract_ts_http_decorator(raw_member);
            let is_decorator_endpoint = http_dec.is_some();
            if let Some((method_opt, route_opt)) = http_dec {
                role_signals.push(RoleSignal::HttpEndpoint);
                let raw_route = route_opt.as_deref().unwrap_or("/");
                let full_route = match controller_prefix {
                    Some(prefix) => compose_http_route(prefix, raw_route),
                    None => raw_route.to_string(),
                };
                if let Some(rec) = make_http_contract(
                    method_opt.as_deref(),
                    &full_route,
                    ContractPolarity::Provider,
                ) {
                    contracts.push(rec);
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
                        http_method: None,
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
                    start_line: 1,
                    end_line: 1,
                    doc_summary: None,
                    references,
                    local_var_types,
                    role_signals,
                    contracts,
                    inheritances: Vec::new(),
                    is_test_entity: is_test_file,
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

#[allow(clippy::too_many_arguments)]
fn collect_ts_variable_callables_and_requires(
    decl_node: Node<'_>,
    source: &str,
    base_offset: usize,
    kind: FileKind,
    exported: bool,
    is_test_file: bool,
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
                start_line: 1,
                end_line: 1,
                doc_summary: None,
                references,
                local_var_types,
                role_signals,
                contracts,
                inheritances: Vec::new(),
                is_test_entity: is_test_file,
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
                            {
                                let args_txt = node_text(args, source);
                                if let Some(lit) = first_quoted_literal(args_txt) {
                                    let method = extract_fetch_method_from_args(args_txt);
                                    if let Some(rec) = make_http_contract(
                                        method.as_deref(),
                                        &lit,
                                        ContractPolarity::Consumer,
                                    ) {
                                        contracts.push(rec);
                                    }
                                }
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
                                if let Some(args) = args_opt {
                                    let args_txt = node_text(args, source);
                                    if let Some(lit) = first_quoted_literal(args_txt) {
                                        let base_lower = base.to_ascii_lowercase();
                                        let is_router = base_lower == "app"
                                            || base_lower.contains("router")
                                            || base_lower == "server"
                                            || base_lower == "fastify"
                                            || base_lower == "hono";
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
                                        {
                                            let method = if member == "fetch" {
                                                extract_fetch_method_from_args(args_txt)
                                            } else {
                                                normalize_http_method(member)
                                            };
                                            if let Some(rec) = make_http_contract(
                                                method.as_deref(),
                                                &lit,
                                                ContractPolarity::Consumer,
                                            ) {
                                                contracts.push(rec);
                                            }
                                        } else if matches!(
                                            member,
                                            "call" | "invoke" | "unary" | "rpc"
                                        ) && let Some(rpc_key) =
                                            normalize_rpc_or_topic_key(&lit)
                                        {
                                            contracts.push(ContractRecord {
                                                key: rpc_key,
                                                polarity: ContractPolarity::Consumer,
                                                http_method: None,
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
                                                http_method: None,
                                            });
                                        }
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

fn extract_ts_http_decorator(raw: &str) -> Option<(Option<String>, Option<String>)> {
    for (prefix, verb) in [
        ("@Get(", Some("GET")),
        ("@Post(", Some("POST")),
        ("@Put(", Some("PUT")),
        ("@Delete(", Some("DELETE")),
        ("@Patch(", Some("PATCH")),
        ("@All(", None),
    ] {
        if let Some(idx) = raw.find(prefix) {
            let after = &raw[idx..];
            let end = after.find(')').unwrap_or(after.len());
            let route = first_quoted_literal(&after[..end]);
            return Some((verb.map(ToOwned::to_owned), route));
        }
    }
    None
}

fn has_ts_consumer_decorator(raw: &str) -> bool {
    for prefix in [
        "@EventPattern(",
        "@MessagePattern(",
        "@Consumer(",
        "@OnEvent(",
    ] {
        if raw.contains(prefix) {
            return true;
        }
    }
    false
}

type TsRouterMap = BTreeMap<String, Vec<(Option<String>, String)>>;

fn scan_ts_router_registrations(root: Node<'_>, source: &str) -> (TsRouterMap, Vec<RouterMount>) {
    let mut raw_mounts: Vec<(String, String, String)> = Vec::new();
    collect_ts_router_mounts(root, source, &mut raw_mounts);

    // Resolve intra-file nested router prefix chains (`app.use('/api/v1', api); api.use('/orders', orders)`).
    let mut router_prefixes: BTreeMap<String, String> = BTreeMap::new();
    for (parent_var, target_var, prefix) in &raw_mounts {
        if parent_var == "app" || parent_var == "server" || parent_var == "fastify" {
            router_prefixes.insert(target_var.clone(), prefix.clone());
        }
    }
    for _ in 0..4 {
        let mut changed = false;
        for (parent_var, target_var, prefix) in &raw_mounts {
            let base = router_prefixes.get(parent_var).cloned().unwrap_or_default();
            let composed = compose_http_route(&base, prefix);
            let entry = router_prefixes.entry(target_var.clone()).or_default();
            if *entry != composed && (!base.is_empty() || entry.is_empty()) {
                *entry = composed;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let router_mounts: Vec<RouterMount> = raw_mounts
        .into_iter()
        .map(|(parent_var, target_var, prefix)| {
            let full_prefix = router_prefixes
                .get(&target_var)
                .cloned()
                .unwrap_or_else(|| {
                    let base = router_prefixes
                        .get(&parent_var)
                        .map(String::as_str)
                        .unwrap_or("");
                    compose_http_route(base, &prefix)
                });
            RouterMount {
                router_ident: target_var,
                prefix: full_prefix,
            }
        })
        .collect();

    let mut handlers = BTreeMap::new();
    scan_ts_router_node(root, source, &router_prefixes, &mut handlers);
    (handlers, router_mounts)
}

fn collect_ts_router_mounts(
    node: Node<'_>,
    source: &str,
    mounts: &mut Vec<(String, String, String)>,
) {
    if node.kind() == "call_expression"
        && let Some(func) = node.child_by_field_name("function")
        && func.kind() == "member_expression"
        && let Some(obj) = func.child_by_field_name("object")
        && let Some(prop) = func.child_by_field_name("property")
    {
        let parent_var = node_text(obj, source).trim().to_string();
        let method = node_text(prop, source).trim();
        if let Some(args) = node.child_by_field_name("arguments") {
            let mut arg_cursor = args.walk();
            let arg_nodes: Vec<Node<'_>> = args.named_children(&mut arg_cursor).collect();
            if matches!(method, "use" | "route") && arg_nodes.len() >= 2 {
                if let Some(prefix) = first_quoted_literal(node_text(arg_nodes[0], source)) {
                    for target_arg in &arg_nodes[1..] {
                        if target_arg.kind() == "identifier" {
                            let target_var = node_text(*target_arg, source).trim().to_string();
                            if !target_var.is_empty() {
                                mounts.push((parent_var.clone(), target_var, prefix.clone()));
                            }
                        }
                    }
                }
            } else if method == "register"
                && arg_nodes.len() >= 2
                && arg_nodes[0].kind() == "identifier"
            {
                let opts_txt = node_text(arg_nodes[1], source);
                if opts_txt.contains("prefix")
                    && let Some(prefix) = first_quoted_literal(opts_txt)
                {
                    let target_var = node_text(arg_nodes[0], source).trim().to_string();
                    if !target_var.is_empty() {
                        mounts.push((parent_var, target_var, prefix));
                    }
                }
            }
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_ts_router_mounts(child, source, mounts);
    }
}

fn scan_ts_router_node(
    node: Node<'_>,
    source: &str,
    router_prefixes: &BTreeMap<String, String>,
    handlers: &mut TsRouterMap,
) {
    if node.kind() == "call_expression"
        && let Some(func) = node.child_by_field_name("function")
        && func.kind() == "member_expression"
        && let Some(obj) = func.child_by_field_name("object")
        && let Some(prop) = func.child_by_field_name("property")
    {
        let obj_raw = node_text(obj, source).trim();
        let obj_name = obj_raw.to_ascii_lowercase();
        let verb = node_text(prop, source).trim();

        // Handle chained `router.route('/orders/:id').get(getOrder).post(createOrder)`
        if let Some((chain_router, chain_route)) = find_ts_chained_route_path(obj, source)
            && matches!(verb, "get" | "post" | "put" | "delete" | "patch" | "all")
            && let Some(args) = node.child_by_field_name("arguments")
        {
            let prefix = router_prefixes
                .get(&chain_router)
                .map(String::as_str)
                .unwrap_or("");
            let full_route = compose_http_route(prefix, &chain_route);
            let method = normalize_http_method(verb);
            record_ts_handler_args(args, source, method, &full_route, handlers);
        } else if (obj_name == "app"
            || obj_name.contains("router")
            || obj_name == "server"
            || obj_name == "fastify"
            || obj_name == "hono"
            || router_prefixes.contains_key(obj_raw))
            && matches!(verb, "get" | "post" | "put" | "delete" | "patch" | "all")
            && let Some(args) = node.child_by_field_name("arguments")
        {
            let prefix = router_prefixes
                .get(obj_raw)
                .map(String::as_str)
                .unwrap_or("");
            if let Some(lit) = first_quoted_literal(node_text(args, source)) {
                let full_route = compose_http_route(prefix, &lit);
                let method = normalize_http_method(verb);
                record_ts_handler_args(args, source, method, &full_route, handlers);
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        scan_ts_router_node(child, source, router_prefixes, handlers);
    }
}

fn find_ts_chained_route_path(node: Node<'_>, source: &str) -> Option<(String, String)> {
    if node.kind() != "call_expression" {
        return None;
    }
    let func = node.child_by_field_name("function")?;
    if func.kind() != "member_expression" {
        return None;
    }
    let obj = func.child_by_field_name("object")?;
    let prop = func.child_by_field_name("property")?;
    if node_text(prop, source).trim() == "route"
        && let Some(args) = node.child_by_field_name("arguments")
        && let Some(lit) = first_quoted_literal(node_text(args, source))
    {
        return Some((node_text(obj, source).trim().to_string(), lit));
    }
    find_ts_chained_route_path(obj, source)
}

fn record_ts_handler_args(
    args: Node<'_>,
    source: &str,
    method: Option<String>,
    full_route: &str,
    handlers: &mut TsRouterMap,
) {
    let mut cursor = args.walk();
    for arg in args.children(&mut cursor) {
        if arg.kind() == "identifier" {
            let entry = handlers
                .entry(node_text(arg, source).trim().to_string())
                .or_default();
            let pair = (method.clone(), full_route.to_string());
            if !entry.contains(&pair) {
                entry.push(pair);
            }
        }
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
