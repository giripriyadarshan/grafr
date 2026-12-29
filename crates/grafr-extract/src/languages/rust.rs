use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::disambiguated_qualified_symbol;
use tree_sitter::{Language, Node, Parser, Query};

use crate::contracts::{
    compose_http_route, extract_embedded_sql_contracts, first_quoted_literal, make_http_contract,
    normalize_http_method, normalize_rpc_or_topic_key,
};
use crate::languages::queries::{
    BundledQueryIndex, apply_custom_scm_queries, bundled_rust_query, collect_bundled_query_index,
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

#[derive(Default)]
struct RustCollectAcc {
    route_handlers: BTreeMap<String, Vec<(Option<String>, String)>>,
    handler_scope_prefixes: BTreeMap<String, Vec<String>>,
    imports: Vec<RawImport>,
    re_exports: Vec<RawReExport>,
    inheritances: Vec<RawInheritance>,
    router_mounts: Vec<RouterMount>,
    items: Vec<RustEntityItem>,
}

struct RustEntityItem {
    entity: ExtractedEntity,
    span: (usize, usize),
    impl_trait: Option<String>,
}

pub fn extract_rust(repo_rel_path: &str, source: &str) -> ExtractedFile {
    extract_rust_with_queries(repo_rel_path, source, &[])
}

pub fn extract_rust_with_queries(
    repo_rel_path: &str,
    source: &str,
    custom_queries: &[Query],
) -> ExtractedFile {
    let is_test_file = crate::walk::is_test_or_fixture_path(repo_rel_path);
    let lang: Language = tree_sitter_rust::LANGUAGE.into();
    let mut parser = Parser::new();
    let _ = parser.set_language(&lang);

    let Some(tree) = parser.parse(source, None) else {
        return ExtractedFile {
            repo_rel_path: repo_rel_path.to_string(),
            kind: FileKind::Rust,
            has_parse_error: true,
            is_test_file,
            module_signature: format!("module {repo_rel_path}"),
            module_body_digest: blake3_digest(""),
            module_doc_summary: extract_module_doc_comment(source, FileKind::Rust),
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
    let query_index = collect_bundled_query_index(bundled_rust_query(), root, source);
    let mut acc = RustCollectAcc::default();
    let mut pending_attrs: Vec<String> = Vec::new();
    collect_rust_items(
        root,
        source,
        0,
        "",
        is_test_file,
        false,
        0,
        &mut pending_attrs,
        &query_index,
        &mut acc,
    );
    if has_parse_error {
        resync_rust_errored_siblings(root, source, 0, is_test_file, &lang, &mut acc);
    }

    let RustCollectAcc {
        route_handlers,
        handler_scope_prefixes,
        imports,
        re_exports,
        inheritances,
        router_mounts,
        items,
    } = acc;
    let (mut entities, spans) = finalize_rust_entities(items);

    for ent in &mut entities {
        if matches!(ent.kind, EntityKind::Callable | EntityKind::Endpoint) {
            // Apply Actix `web::scope("/api/v1").service(handler)` prefixes onto attribute routes.
            let mut scope_prefixes = Vec::new();
            if let Some(p) = handler_scope_prefixes.get(&ent.qualified_name) {
                scope_prefixes.extend(p.iter().cloned());
            }
            if let Some(p) = handler_scope_prefixes.get(&ent.short_name) {
                scope_prefixes.extend(p.iter().cloned());
            }
            if !scope_prefixes.is_empty() && !ent.contracts.is_empty() {
                let existing = std::mem::take(&mut ent.contracts);
                for c in existing {
                    if let Some((method, path)) = crate::contracts::parse_http_contract_key(&c.key)
                    {
                        for prefix in &scope_prefixes {
                            let composed = compose_http_route(prefix, path);
                            if let Some(rec) = make_http_contract(method, &composed, c.polarity)
                                && !ent.contracts.contains(&rec)
                            {
                                ent.contracts.push(rec);
                            }
                        }
                    } else if !ent.contracts.contains(&c) {
                        ent.contracts.push(c);
                    }
                }
            }

            let mut matched_routes = Vec::new();
            if let Some(routes) = route_handlers.get(&ent.qualified_name) {
                matched_routes.extend(routes.iter().cloned());
            }
            if let Some(routes) = route_handlers.get(&ent.short_name) {
                matched_routes.extend(routes.iter().cloned());
            }
            if !matched_routes.is_empty() {
                ent.kind = EntityKind::Endpoint;
                if !ent.role_signals.contains(&RoleSignal::HttpEndpoint) {
                    ent.role_signals.push(RoleSignal::HttpEndpoint);
                }
                for (method, raw_route) in matched_routes {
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
            ent.contracts.sort();
            ent.contracts.dedup();
        }
    }
    for (ent, span) in entities.iter_mut().zip(spans.iter().copied()) {
        let (start_line, end_line) = byte_span_to_lines(source, span);
        ent.start_line = start_line;
        ent.end_line = end_line;
        ent.doc_summary = extract_leading_doc_comment(source, span.0, FileKind::Rust);
    }
    apply_custom_scm_queries(custom_queries, root, source, &spans, &mut entities);

    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::Rust,
        has_parse_error,
        is_test_file,
        module_signature: format!("module {repo_rel_path}"),
        module_body_digest: blake3_digest(&normalize_code_fragment(source, FileKind::Rust)),
        module_doc_summary: extract_module_doc_comment(source, FileKind::Rust),
        line_count: source_line_count(source),
        imports,
        re_exports,
        inheritances,
        top_level_references: Vec::new(),
        entities,
        manifest: None,
        ts_config: None,
        python_all: None,
        router_mounts,
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_rust_items<'tree>(
    parent: Node<'tree>,
    source: &str,
    base_offset: usize,
    scope_prefix: &str,
    is_test_file: bool,
    in_test_mod: bool,
    inline_mod_depth: usize,
    pending_attrs: &mut Vec<String>,
    query_index: &BundledQueryIndex<'_, 'tree>,
    acc: &mut RustCollectAcc,
) {
    let mut cursor = parent.walk();
    for child in parent.children(&mut cursor) {
        if child.kind() == "attribute_item" {
            pending_attrs.push(node_text(child, source).trim().to_string());
            continue;
        }
        if let Some(qmatch) = query_index.match_for_node(child) {
            match qmatch.tag {
                "import" => {
                    pending_attrs.clear();
                    let is_pub = rust_visibility(child, source) == Visibility::Public;
                    if let Some(arg) = child.child_by_field_name("argument") {
                        let mut parsed = Vec::new();
                        parse_rust_use_tree(node_text(arg, source), "", &mut parsed);
                        for mut imp in parsed {
                            if inline_mod_depth > 0 {
                                if imp.module_spec == "super" {
                                    imp.module_spec = "__self_file__".to_string();
                                } else if let Some(rest) = imp.module_spec.strip_prefix("super::") {
                                    imp.module_spec = format!("self::{rest}");
                                }
                            }
                            if is_pub {
                                if imp.imported_symbol.as_deref() == Some("*") {
                                    acc.re_exports.push(RawReExport {
                                        source_module_spec: imp.module_spec.clone(),
                                        relative_level: 0,
                                        exported_symbol: None,
                                        alias: None,
                                        is_wildcard: true,
                                    });
                                } else if let Some(ref sym) = imp.imported_symbol {
                                    acc.re_exports.push(RawReExport {
                                        source_module_spec: imp.module_spec.clone(),
                                        relative_level: 0,
                                        exported_symbol: Some(sym.clone()),
                                        alias: Some(imp.local_alias.clone()),
                                        is_wildcard: false,
                                    });
                                } else {
                                    acc.re_exports.push(RawReExport {
                                        source_module_spec: imp.module_spec.clone(),
                                        relative_level: 0,
                                        exported_symbol: Some("*".to_string()),
                                        alias: Some(imp.local_alias.clone()),
                                        is_wildcard: false,
                                    });
                                }
                            }
                            acc.imports.push(imp);
                        }
                    }
                }
                "type_def" => {
                    pending_attrs.clear();
                    let name_opt = qmatch
                        .sub_capture("type_name")
                        .or_else(|| child.child_by_field_name("name"));
                    if let Some(name_node) = name_opt {
                        let short_name = node_text(name_node, source).trim().to_string();
                        if short_name.is_empty() {
                            continue;
                        }
                        let qualified_name = qualify(scope_prefix, &short_name);
                        let visibility = rust_visibility(child, source);
                        let full_norm =
                            normalize_code_fragment(node_text(child, source), FileKind::Rust);
                        let body_norm = child
                            .child_by_field_name("body")
                            .map(|b| normalize_code_fragment(node_text(b, source), FileKind::Rust))
                            .unwrap_or_else(|| full_norm.clone());

                        let generics = collect_generic_type_params(child, source);
                        let mut refs = Vec::new();
                        collect_rust_type_refs(child, source, &generics, &short_name, &mut refs);

                        let mut type_inheritances = Vec::new();
                        if child.kind() == "trait_item" {
                            collect_rust_trait_supertraits(
                                child,
                                source,
                                &qualified_name,
                                &generics,
                                &mut type_inheritances,
                            );
                        }

                        acc.items.push(RustEntityItem {
                            entity: ExtractedEntity {
                                qualified_name: qualified_name.clone(),
                                short_name,
                                enclosing_type: None,
                                kind: EntityKind::TypeDefinition,
                                visibility,
                                signature: full_norm,
                                body_digest: blake3_digest(&body_norm),
                                start_line: 1,
                                end_line: 1,
                                doc_summary: None,
                                references: refs,
                                local_var_types: Vec::new(),
                                role_signals: Vec::new(),
                                contracts: Vec::new(),
                                inheritances: type_inheritances,
                                is_test_entity: is_test_file || in_test_mod,
                            },
                            span: (
                                base_offset + child.start_byte(),
                                base_offset + child.end_byte(),
                            ),
                            impl_trait: None,
                        });

                        if child.kind() == "trait_item"
                            && let Some(body) = child.child_by_field_name("body")
                        {
                            collect_rust_trait_methods(
                                body,
                                source,
                                base_offset,
                                &qualified_name,
                                visibility,
                                is_test_file || in_test_mod,
                                query_index,
                                acc,
                            );
                        }
                    }
                }
                "callable" => {
                    let attrs = std::mem::take(pending_attrs);
                    let body_node = child.child_by_field_name("body");
                    let name_opt = qmatch
                        .sub_capture("fn_name")
                        .or_else(|| child.child_by_field_name("name"));
                    if !(child.has_error() && body_node.is_none())
                        && let Some(entity) = extract_rust_function(
                            child,
                            name_opt,
                            source,
                            &RustFnContext {
                                scope_prefix,
                                enclosing_type: None,
                                default_vis: None,
                                attrs: &attrs,
                                is_test_entity: is_test_file
                                    || in_test_mod
                                    || has_rust_test_attr(&attrs),
                            },
                            &mut acc.route_handlers,
                            &mut acc.handler_scope_prefixes,
                            &mut acc.router_mounts,
                        )
                    {
                        acc.items.push(RustEntityItem {
                            entity,
                            span: (
                                base_offset + child.start_byte(),
                                base_offset + child.end_byte(),
                            ),
                            impl_trait: None,
                        });
                    }
                    if child.has_error() {
                        let mut sub_cursor = child.walk();
                        for sub in child.children(&mut sub_cursor) {
                            if sub.has_error() {
                                let mut sub_attrs = Vec::new();
                                collect_rust_items(
                                    sub,
                                    source,
                                    base_offset,
                                    scope_prefix,
                                    is_test_file,
                                    in_test_mod,
                                    inline_mod_depth,
                                    &mut sub_attrs,
                                    query_index,
                                    acc,
                                );
                            }
                        }
                    }
                }
                "impl_block" => {
                    pending_attrs.clear();
                    let impl_trait_raw = child
                        .child_by_field_name("trait")
                        .map(|t| clean_rust_path_preserving_scope(node_text(t, source)));
                    let impl_trait_norm = child
                        .child_by_field_name("trait")
                        .map(|t| normalize_code_fragment(node_text(t, source), FileKind::Rust));
                    let type_opt = qmatch
                        .sub_capture("impl_type")
                        .or_else(|| child.child_by_field_name("type"));
                    if let Some(type_node) = type_opt {
                        let impl_type = clean_rust_type_name(node_text(type_node, source));
                        let impl_generics = collect_generic_type_params(child, source);
                        if !impl_type.is_empty() {
                            if let Some(ref trait_path) = impl_trait_raw
                                && !trait_path.is_empty()
                                && !impl_generics.contains(trait_path)
                            {
                                acc.inheritances.push(RawInheritance {
                                    child_qname: qualify(scope_prefix, &impl_type),
                                    target_name: trait_path.clone(),
                                    kind: InheritanceKind::Implements,
                                });
                            }
                            if let Some(body) = child.child_by_field_name("body") {
                                let impl_scope = qualify(scope_prefix, &impl_type);
                                let mut body_cursor = body.walk();
                                let mut member_attrs = Vec::new();
                                for member in body.children(&mut body_cursor) {
                                    if member.kind() == "attribute_item" {
                                        member_attrs
                                            .push(node_text(member, source).trim().to_string());
                                        continue;
                                    }
                                    if let Some(m_match) = query_index.match_for_node(member)
                                        && m_match.tag == "callable"
                                    {
                                        let attrs = std::mem::take(&mut member_attrs);
                                        let name_opt = m_match
                                            .sub_capture("fn_name")
                                            .or_else(|| member.child_by_field_name("name"));
                                        if let Some(mut entity) = extract_rust_function(
                                            member,
                                            name_opt,
                                            source,
                                            &RustFnContext {
                                                scope_prefix: &impl_scope,
                                                enclosing_type: Some(&impl_type),
                                                default_vis: None,
                                                attrs: &attrs,
                                                is_test_entity: is_test_file
                                                    || in_test_mod
                                                    || has_rust_test_attr(&attrs),
                                            },
                                            &mut acc.route_handlers,
                                            &mut acc.handler_scope_prefixes,
                                            &mut acc.router_mounts,
                                        ) {
                                            entity
                                                .local_var_types
                                                .retain(|(_, ty)| !impl_generics.contains(ty));
                                            acc.items.push(RustEntityItem {
                                                entity,
                                                span: (
                                                    base_offset + member.start_byte(),
                                                    base_offset + member.end_byte(),
                                                ),
                                                impl_trait: impl_trait_norm.clone(),
                                            });
                                        }
                                    } else if !member.kind().contains("comment") {
                                        member_attrs.clear();
                                    }
                                }
                            }
                        }
                    }
                }
                "module" => {
                    let mod_attrs = std::mem::take(pending_attrs);
                    let is_cfg_test = mod_attrs
                        .iter()
                        .any(|a| a.contains("cfg") && a.contains("test"));
                    let name_opt = qmatch
                        .sub_capture("mod_name")
                        .or_else(|| child.child_by_field_name("name"));
                    if let Some(name_node) = name_opt {
                        let mod_name = node_text(name_node, source).trim();
                        if !mod_name.is_empty() {
                            if let Some(body) = child.child_by_field_name("body") {
                                let next_scope = qualify(scope_prefix, mod_name);
                                let mut inner_attrs = Vec::new();
                                collect_rust_items(
                                    body,
                                    source,
                                    base_offset,
                                    &next_scope,
                                    is_test_file,
                                    in_test_mod || is_cfg_test,
                                    inline_mod_depth + 1,
                                    &mut inner_attrs,
                                    query_index,
                                    acc,
                                );
                            } else if scope_prefix.is_empty() {
                                let is_pub_mod =
                                    rust_visibility(child, source) == Visibility::Public;
                                acc.imports.push(RawImport {
                                    module_spec: format!("self::{mod_name}"),
                                    relative_level: 0,
                                    imported_symbol: None,
                                    local_alias: mod_name.to_string(),
                                });
                                if is_pub_mod {
                                    acc.re_exports.push(RawReExport {
                                        source_module_spec: format!("self::{mod_name}"),
                                        relative_level: 0,
                                        exported_symbol: Some("*".to_string()),
                                        alias: Some(mod_name.to_string()),
                                        is_wildcard: false,
                                    });
                                }
                            }
                        }
                    }
                }
                _ => {
                    pending_attrs.clear();
                }
            }
        } else if child.has_error() {
            pending_attrs.clear();
            let mut err_attrs = Vec::new();
            collect_rust_items(
                child,
                source,
                base_offset,
                scope_prefix,
                is_test_file,
                in_test_mod,
                inline_mod_depth,
                &mut err_attrs,
                query_index,
                acc,
            );
        } else if !child.kind().contains("comment") {
            pending_attrs.clear();
        }
    }
}

fn has_rust_test_attr(attrs: &[String]) -> bool {
    attrs.iter().any(|attr| {
        let inner = attr
            .trim()
            .trim_start_matches("#[")
            .trim_end_matches(']')
            .trim();
        let head = inner.split('(').next().unwrap_or(inner).trim();
        let leaf = head.rsplit("::").next().unwrap_or(head).trim();
        matches!(leaf, "test" | "rstest" | "bench")
    })
}

fn collect_rust_trait_supertraits(
    trait_node: Node<'_>,
    source: &str,
    trait_qname: &str,
    generics: &BTreeSet<String>,
    out: &mut Vec<RawInheritance>,
) {
    let mut cursor = trait_node.walk();
    for child in trait_node.children(&mut cursor) {
        if child.kind() == "trait_bounds" {
            let mut b_cursor = child.walk();
            for bound in child.children(&mut b_cursor) {
                if matches!(
                    bound.kind(),
                    "type_identifier" | "scoped_type_identifier" | "generic_type"
                ) {
                    let target = clean_rust_path_preserving_scope(node_text(bound, source));
                    if !target.is_empty()
                        && target != trait_qname
                        && !generics.contains(&target)
                        && !is_rust_primitive(&target)
                        && !matches!(
                            target.as_str(),
                            "Send" | "Sync" | "Sized" | "Unpin" | "Copy" | "Clone" | "Debug"
                        )
                    {
                        out.push(RawInheritance {
                            child_qname: trait_qname.to_string(),
                            target_name: target,
                            kind: InheritanceKind::Extends,
                        });
                    }
                }
            }
        }
    }
}

fn clean_rust_path_preserving_scope(raw_type: &str) -> String {
    let without_generics = raw_type.split('<').next().unwrap_or(raw_type).trim();
    without_generics
        .trim_start_matches('&')
        .trim_start_matches("mut ")
        .trim_start_matches("dyn ")
        .trim_start_matches("impl ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("")
}

fn parse_rust_use_tree(raw: &str, prefix: &str, out: &mut Vec<RawImport>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }

    if let Some(brace_start) = trimmed.find('{')
        && let Some(brace_end) = trimmed.rfind('}')
        && brace_end > brace_start
    {
        let head = trimmed[..brace_start].trim().trim_end_matches("::");
        let next_prefix = if prefix.is_empty() {
            head.to_string()
        } else if head.is_empty() {
            prefix.to_string()
        } else {
            format!("{prefix}::{head}")
        };
        let inner = &trimmed[brace_start + 1..brace_end];
        for part in split_top_level_commas(inner) {
            parse_rust_use_tree(part, &next_prefix, out);
        }
        return;
    }

    let (path_part, alias_opt) = if let Some((lhs, rhs)) = trimmed.split_once(" as ") {
        (lhs.trim(), Some(rhs.trim()))
    } else {
        (trimmed, None)
    };

    let full_path = if prefix.is_empty() {
        path_part.to_string()
    } else if path_part == "self" {
        prefix.to_string()
    } else {
        format!("{prefix}::{path_part}")
    };

    let full_path = full_path.trim_start_matches("::").trim();
    if full_path.is_empty() {
        return;
    }

    if let Some(mod_path) = full_path.strip_suffix("::*") {
        out.push(RawImport {
            module_spec: mod_path.to_string(),
            relative_level: 0,
            imported_symbol: Some("*".to_string()),
            local_alias: "*".to_string(),
        });
        return;
    }

    if let Some((mod_part, sym_part)) = full_path.rsplit_once("::") {
        let local_alias = alias_opt.unwrap_or(sym_part).to_string();
        if local_alias != "_" {
            out.push(RawImport {
                module_spec: mod_part.to_string(),
                relative_level: 0,
                imported_symbol: Some(sym_part.to_string()),
                local_alias,
            });
        }
    } else {
        let local_alias = alias_opt.unwrap_or(full_path).to_string();
        if local_alias != "_" {
            out.push(RawImport {
                module_spec: full_path.to_string(),
                relative_level: 0,
                imported_symbol: None,
                local_alias,
            });
        }
    }
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if start <= s.len() {
        parts.push(&s[start..]);
    }
    parts
}

#[allow(clippy::too_many_arguments)]
fn collect_rust_trait_methods<'tree>(
    body: Node<'tree>,
    source: &str,
    base_offset: usize,
    trait_qualified: &str,
    trait_vis: Visibility,
    is_test_entity: bool,
    query_index: &BundledQueryIndex<'_, 'tree>,
    acc: &mut RustCollectAcc,
) {
    let mut cursor = body.walk();
    for member in body.children(&mut cursor) {
        let Some(qmatch) = query_index.match_for_node(member) else {
            continue;
        };
        match qmatch.tag {
            "callable" => {
                let name_opt = qmatch
                    .sub_capture("fn_name")
                    .or_else(|| member.child_by_field_name("name"));
                if let Some(entity) = extract_rust_function(
                    member,
                    name_opt,
                    source,
                    &RustFnContext {
                        scope_prefix: trait_qualified,
                        enclosing_type: Some(trait_qualified),
                        default_vis: Some(trait_vis),
                        attrs: &[],
                        is_test_entity,
                    },
                    &mut acc.route_handlers,
                    &mut acc.handler_scope_prefixes,
                    &mut acc.router_mounts,
                ) {
                    acc.items.push(RustEntityItem {
                        entity,
                        span: (
                            base_offset + member.start_byte(),
                            base_offset + member.end_byte(),
                        ),
                        impl_trait: None,
                    });
                }
            }
            "callable_sig" => {
                let name_opt = qmatch
                    .sub_capture("fn_name")
                    .or_else(|| member.child_by_field_name("name"));
                if let Some(name_node) = name_opt {
                    let short_name = node_text(name_node, source).trim().to_string();
                    if !short_name.is_empty() {
                        let sig = normalize_code_fragment(
                            node_text(member, source).trim_end_matches(';'),
                            FileKind::Rust,
                        );
                        acc.items.push(RustEntityItem {
                            entity: ExtractedEntity {
                                qualified_name: qualify(trait_qualified, &short_name),
                                short_name,
                                enclosing_type: Some(trait_qualified.to_string()),
                                kind: EntityKind::Callable,
                                visibility: trait_vis,
                                body_digest: blake3_digest(&sig),
                                start_line: 1,
                                end_line: 1,
                                doc_summary: None,
                                signature: sig,
                                references: Vec::new(),
                                local_var_types: Vec::new(),
                                role_signals: Vec::new(),
                                contracts: Vec::new(),
                                inheritances: Vec::new(),
                                is_test_entity,
                            },
                            span: (
                                base_offset + member.start_byte(),
                                base_offset + member.end_byte(),
                            ),
                            impl_trait: None,
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

struct RustFnContext<'a> {
    scope_prefix: &'a str,
    enclosing_type: Option<&'a str>,
    default_vis: Option<Visibility>,
    attrs: &'a [String],
    is_test_entity: bool,
}

#[allow(clippy::too_many_arguments)]
fn extract_rust_function(
    node: Node<'_>,
    name_node_opt: Option<Node<'_>>,
    source: &str,
    ctx: &RustFnContext<'_>,
    route_handlers: &mut BTreeMap<String, Vec<(Option<String>, String)>>,
    handler_scope_prefixes: &mut BTreeMap<String, Vec<String>>,
    router_mounts: &mut Vec<RouterMount>,
) -> Option<ExtractedEntity> {
    let RustFnContext {
        scope_prefix,
        enclosing_type,
        default_vis,
        attrs,
        is_test_entity,
    } = *ctx;
    let name_node = name_node_opt.or_else(|| node.child_by_field_name("name"))?;
    let short_name = node_text(name_node, source).trim().to_string();
    if short_name.is_empty() {
        return None;
    }

    let visibility = default_vis.unwrap_or_else(|| rust_visibility(node, source));
    let body_node = node.child_by_field_name("body");
    let header_raw = match body_node {
        Some(b) => source.get(node.start_byte()..b.start_byte()).unwrap_or(""),
        None => node_text(node, source),
    };
    let signature = normalize_code_fragment(header_raw, FileKind::Rust);
    let body_norm = body_node
        .map(|b| normalize_code_fragment(node_text(b, source), FileKind::Rust))
        .unwrap_or_else(|| signature.clone());

    let generics = collect_generic_type_params(node, source);
    let mut local_var_types = Vec::new();
    let mut references = Vec::new();
    let mut role_signals = Vec::new();
    let mut contracts = Vec::new();

    let mut is_attr_endpoint = false;
    for attr in attrs {
        if is_rust_http_route_attr(attr) {
            is_attr_endpoint = true;
            if !role_signals.contains(&RoleSignal::HttpEndpoint) {
                role_signals.push(RoleSignal::HttpEndpoint);
            }
            let method = extract_rust_attr_http_method(attr);
            if let Some(lit) = first_quoted_literal(attr)
                && let Some(rec) =
                    make_http_contract(method.as_deref(), &lit, ContractPolarity::Provider)
            {
                contracts.push(rec);
            }
        }
    }

    if let Some(params) = node.child_by_field_name("parameters") {
        collect_rust_param_types(
            params,
            source,
            &generics,
            &mut local_var_types,
            &mut references,
        );
    }
    if let Some(ret) = node.child_by_field_name("return_type") {
        collect_rust_type_refs(ret, source, &generics, &short_name, &mut references);
    }
    if let Some(body) = body_node {
        let mut local_router_prefixes = BTreeMap::new();
        collect_rust_local_router_prefixes(
            body,
            source,
            "",
            &mut local_router_prefixes,
            router_mounts,
        );
        scan_rust_router_tree(
            body,
            source,
            "",
            &local_router_prefixes,
            route_handlers,
            handler_scope_prefixes,
        );

        let mut scan = RustBodyScan {
            generics: &generics,
            role_signals: &mut role_signals,
            contracts: &mut contracts,
            local_var_types: &mut local_var_types,
            references: &mut references,
        };
        collect_rust_body_refs(body, source, &mut scan);
    }
    contracts.sort();
    contracts.dedup();

    Some(ExtractedEntity {
        qualified_name: qualify(scope_prefix, &short_name),
        short_name,
        enclosing_type: enclosing_type.map(ToOwned::to_owned),
        kind: if is_attr_endpoint {
            EntityKind::Endpoint
        } else {
            EntityKind::Callable
        },
        visibility,
        signature,
        body_digest: blake3_digest(&body_norm),
        start_line: 1,
        end_line: 1,
        doc_summary: None,
        references,
        local_var_types,
        role_signals,
        contracts,
        inheritances: Vec::new(),
        is_test_entity,
    })
}

fn is_rust_http_route_attr(attr: &str) -> bool {
    let inner = attr
        .trim()
        .trim_start_matches("#[")
        .trim_end_matches(']')
        .trim();
    let head = inner.split('(').next().unwrap_or(inner).trim();
    let verb = head.rsplit("::").next().unwrap_or(head).trim();
    matches!(
        verb,
        "get" | "post" | "put" | "delete" | "patch" | "head" | "options" | "route"
    ) && inner.contains('"')
}

fn extract_rust_attr_http_method(attr: &str) -> Option<String> {
    let inner = attr
        .trim()
        .trim_start_matches("#[")
        .trim_end_matches(']')
        .trim();
    let head = inner.split('(').next().unwrap_or(inner).trim();
    let verb = head.rsplit("::").next().unwrap_or(head).trim();
    if let Some(m) = normalize_http_method(verb) {
        return Some(m);
    }
    if verb == "route"
        && let Some(pos) = inner.find("method")
    {
        let rest = &inner[pos + "method".len()..];
        if let Some(eq_rest) = rest.trim_start().strip_prefix('=')
            && let Some(lit) = first_quoted_literal(eq_rest)
        {
            return normalize_http_method(&lit);
        }
    }
    None
}

fn collect_rust_local_router_prefixes(
    node: Node<'_>,
    source: &str,
    enclosing_prefix: &str,
    local_router_prefixes: &mut BTreeMap<String, String>,
    router_mounts: &mut Vec<RouterMount>,
) {
    if node.kind() == "call_expression"
        && let Some(func) = node.child_by_field_name("function")
        && func.kind() == "field_expression"
        && let Some(field) = func.child_by_field_name("field")
        && node_text(field, source).trim() == "nest"
        && let Some(args) = node.child_by_field_name("arguments")
    {
        let mut arg_cursor = args.walk();
        let arg_nodes: Vec<Node<'_>> = args.named_children(&mut arg_cursor).collect();
        if arg_nodes.len() >= 2
            && let Some(lit) = first_quoted_literal(node_text(arg_nodes[0], source))
        {
            let nested_prefix = compose_http_route(enclosing_prefix, &lit);
            let target_arg = arg_nodes[1];
            match target_arg.kind() {
                "identifier" => {
                    let var = node_text(target_arg, source).trim().to_string();
                    if !var.is_empty() {
                        local_router_prefixes.insert(var.clone(), nested_prefix.clone());
                        router_mounts.push(RouterMount {
                            router_ident: var,
                            prefix: nested_prefix.clone(),
                        });
                    }
                }
                "call_expression" => {
                    if let Some(fn_node) = target_arg.child_by_field_name("function") {
                        let fn_text = node_text(fn_node, source).trim().to_string();
                        if !fn_text.is_empty() && !fn_text.contains("Router::") {
                            router_mounts.push(RouterMount {
                                router_ident: fn_text,
                                prefix: nested_prefix.clone(),
                            });
                        }
                    }
                    collect_rust_local_router_prefixes(
                        target_arg,
                        source,
                        &nested_prefix,
                        local_router_prefixes,
                        router_mounts,
                    );
                }
                _ => {
                    collect_rust_local_router_prefixes(
                        target_arg,
                        source,
                        &nested_prefix,
                        local_router_prefixes,
                        router_mounts,
                    );
                }
            }
            if let Some(recv) = func.child_by_field_name("value") {
                collect_rust_local_router_prefixes(
                    recv,
                    source,
                    enclosing_prefix,
                    local_router_prefixes,
                    router_mounts,
                );
            }
            return;
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_rust_local_router_prefixes(
            child,
            source,
            enclosing_prefix,
            local_router_prefixes,
            router_mounts,
        );
    }
}

fn find_rust_chain_scope_prefix(node: Node<'_>, source: &str) -> String {
    if node.kind() != "call_expression" {
        return String::new();
    }
    let Some(func) = node.child_by_field_name("function") else {
        return String::new();
    };
    match func.kind() {
        "scoped_identifier" | "identifier" => {
            let fn_name = node_text(func, source).trim();
            let leaf = fn_name.rsplit("::").next().unwrap_or(fn_name);
            if leaf == "scope"
                && let Some(args) = node.child_by_field_name("arguments")
                && let Some(lit) = first_quoted_literal(node_text(args, source))
            {
                return lit;
            }
            String::new()
        }
        "field_expression" => {
            let recv_prefix = func
                .child_by_field_name("value")
                .map(|v| find_rust_chain_scope_prefix(v, source))
                .unwrap_or_default();
            let method = func
                .child_by_field_name("field")
                .map(|f| node_text(f, source).trim())
                .unwrap_or("");
            if method == "scope"
                && let Some(args) = node.child_by_field_name("arguments")
                && let Some(lit) = first_quoted_literal(node_text(args, source))
            {
                return compose_http_route(&recv_prefix, &lit);
            }
            recv_prefix
        }
        _ => String::new(),
    }
}

fn scan_rust_router_tree(
    node: Node<'_>,
    source: &str,
    current_prefix: &str,
    local_router_prefixes: &BTreeMap<String, String>,
    route_handlers: &mut BTreeMap<String, Vec<(Option<String>, String)>>,
    handler_scope_prefixes: &mut BTreeMap<String, Vec<String>>,
) {
    if node.kind() == "let_declaration"
        && let Some(pat) = node.child_by_field_name("pattern")
        && let Some(val) = node.child_by_field_name("value")
    {
        let var_name = node_text(pat, source).trim_start_matches("mut ").trim();
        let next_prefix = local_router_prefixes
            .get(var_name)
            .map(|p| compose_http_route(current_prefix, p))
            .unwrap_or_else(|| current_prefix.to_string());
        scan_rust_router_tree(
            val,
            source,
            &next_prefix,
            local_router_prefixes,
            route_handlers,
            handler_scope_prefixes,
        );
        return;
    }

    if node.kind() == "call_expression"
        && let Some(func) = node.child_by_field_name("function")
        && func.kind() == "field_expression"
        && let Some(field) = func.child_by_field_name("field")
    {
        let method_name = node_text(field, source).trim();
        let recv_opt = func.child_by_field_name("value");
        let chain_scope = recv_opt
            .map(|r| find_rust_chain_scope_prefix(r, source))
            .unwrap_or_default();
        let effective_prefix = if chain_scope.is_empty() {
            current_prefix.to_string()
        } else {
            compose_http_route(current_prefix, &chain_scope)
        };

        if method_name == "nest"
            && let Some(args) = node.child_by_field_name("arguments")
        {
            let mut arg_cursor = args.walk();
            let arg_nodes: Vec<Node<'_>> = args.named_children(&mut arg_cursor).collect();
            if arg_nodes.len() >= 2
                && let Some(lit) = first_quoted_literal(node_text(arg_nodes[0], source))
            {
                let nested_prefix = compose_http_route(&effective_prefix, &lit);
                scan_rust_router_tree(
                    arg_nodes[1],
                    source,
                    &nested_prefix,
                    local_router_prefixes,
                    route_handlers,
                    handler_scope_prefixes,
                );
                if let Some(recv) = recv_opt {
                    scan_rust_router_tree(
                        recv,
                        source,
                        current_prefix,
                        local_router_prefixes,
                        route_handlers,
                        handler_scope_prefixes,
                    );
                }
                return;
            }
        } else if method_name == "route"
            && let Some(args) = node.child_by_field_name("arguments")
        {
            let mut arg_cursor = args.walk();
            let arg_nodes: Vec<Node<'_>> = args.named_children(&mut arg_cursor).collect();
            if !arg_nodes.is_empty()
                && let Some(lit) = first_quoted_literal(node_text(arg_nodes[0], source))
            {
                let full_route = compose_http_route(&effective_prefix, &lit);
                let mut method_handlers: Vec<(Option<String>, String)> = Vec::new();
                collect_axum_or_actix_route_handlers(args, source, None, &mut method_handlers);
                for (m, h) in method_handlers {
                    let entry = route_handlers.entry(h).or_default();
                    let pair = (m, full_route.clone());
                    if !entry.contains(&pair) {
                        entry.push(pair);
                    }
                }
            }
        } else if method_name == "service"
            && let Some(args) = node.child_by_field_name("arguments")
        {
            if !effective_prefix.is_empty() {
                let mut arg_cursor = args.walk();
                for arg in args.named_children(&mut arg_cursor) {
                    match arg.kind() {
                        "identifier" | "scoped_identifier" => {
                            let name = node_text(arg, source)
                                .rsplit("::")
                                .next()
                                .unwrap_or("")
                                .trim();
                            if !name.is_empty() {
                                let entry =
                                    handler_scope_prefixes.entry(name.to_string()).or_default();
                                if !entry.contains(&effective_prefix) {
                                    entry.push(effective_prefix.clone());
                                }
                            }
                        }
                        _ => {
                            // e.g. `web::resource("/orders").route(web::get().to(handler))`
                            scan_rust_actix_resource(
                                arg,
                                source,
                                &effective_prefix,
                                route_handlers,
                            );
                            scan_rust_router_tree(
                                arg,
                                source,
                                &effective_prefix,
                                local_router_prefixes,
                                route_handlers,
                                handler_scope_prefixes,
                            );
                        }
                    }
                }
            } else {
                scan_rust_router_tree(
                    args,
                    source,
                    &effective_prefix,
                    local_router_prefixes,
                    route_handlers,
                    handler_scope_prefixes,
                );
            }
        } else if let Some(args) = node.child_by_field_name("arguments") {
            scan_rust_router_tree(
                args,
                source,
                &effective_prefix,
                local_router_prefixes,
                route_handlers,
                handler_scope_prefixes,
            );
        }

        if let Some(recv) = recv_opt {
            scan_rust_router_tree(
                recv,
                source,
                current_prefix,
                local_router_prefixes,
                route_handlers,
                handler_scope_prefixes,
            );
        }
        return;
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        scan_rust_router_tree(
            child,
            source,
            current_prefix,
            local_router_prefixes,
            route_handlers,
            handler_scope_prefixes,
        );
    }
}

fn scan_rust_actix_resource(
    node: Node<'_>,
    source: &str,
    scope_prefix: &str,
    route_handlers: &mut BTreeMap<String, Vec<(Option<String>, String)>>,
) {
    // Walk fluent chain like `web::resource("/orders").route(web::get().to(list_orders))`
    let resource_path = find_actix_resource_path(node, source);
    let full_prefix = if let Some(rp) = resource_path {
        compose_http_route(scope_prefix, &rp)
    } else {
        scope_prefix.to_string()
    };

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "field_expression"
            && let Some(field) = child.child_by_field_name("field")
            && node_text(field, source).trim() == "route"
            && let Some(args) = node.child_by_field_name("arguments")
        {
            let mut method_handlers = Vec::new();
            collect_axum_or_actix_route_handlers(args, source, None, &mut method_handlers);
            for (m, h) in method_handlers {
                let entry = route_handlers.entry(h).or_default();
                let pair = (m, full_prefix.clone());
                if !entry.contains(&pair) {
                    entry.push(pair);
                }
            }
        }
    }
    let mut sub_cursor = node.walk();
    for child in node.children(&mut sub_cursor) {
        if child.kind() == "call_expression" || child.kind() == "field_expression" {
            scan_rust_actix_resource(child, source, scope_prefix, route_handlers);
        }
    }
}

fn find_actix_resource_path(node: Node<'_>, source: &str) -> Option<String> {
    if node.kind() != "call_expression" {
        return None;
    }
    let func = node.child_by_field_name("function")?;
    let fn_txt = node_text(func, source).trim();
    if (fn_txt == "resource" || fn_txt.ends_with("::resource"))
        && let Some(args) = node.child_by_field_name("arguments")
    {
        return first_quoted_literal(node_text(args, source));
    }
    if func.kind() == "field_expression"
        && let Some(recv) = func.child_by_field_name("value")
    {
        return find_actix_resource_path(recv, source);
    }
    None
}

fn collect_axum_or_actix_route_handlers(
    node: Node<'_>,
    source: &str,
    inherited_method: Option<&str>,
    out: &mut Vec<(Option<String>, String)>,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "call_expression" => {
                let fn_node = child.child_by_field_name("function");
                let detected_method = fn_node.and_then(|f| {
                    let raw = node_text(f, source).trim();
                    let verb = if f.kind() == "field_expression" {
                        f.child_by_field_name("field")
                            .map(|fld| node_text(fld, source).trim())
                            .unwrap_or(raw)
                    } else {
                        raw.rsplit("::").next().unwrap_or(raw).trim()
                    };
                    normalize_http_method(verb)
                });
                let next_method = detected_method.as_deref().or(inherited_method);

                // Check Actix `web::get().to(handler_fn)`
                if let Some(f) = fn_node
                    && f.kind() == "field_expression"
                    && let Some(field) = f.child_by_field_name("field")
                    && node_text(field, source).trim() == "to"
                {
                    let recv_method = f
                        .child_by_field_name("value")
                        .and_then(|v| v.child_by_field_name("function"))
                        .and_then(|rf| {
                            let raw = node_text(rf, source).trim();
                            let leaf = raw.rsplit("::").next().unwrap_or(raw).trim();
                            normalize_http_method(leaf)
                        })
                        .or_else(|| next_method.map(ToOwned::to_owned));
                    if let Some(inner_args) = child.child_by_field_name("arguments") {
                        let mut inner_cursor = inner_args.walk();
                        for h in inner_args.children(&mut inner_cursor) {
                            if matches!(h.kind(), "identifier" | "scoped_identifier") {
                                let name = node_text(h, source)
                                    .rsplit("::")
                                    .next()
                                    .unwrap_or("")
                                    .trim();
                                if !name.is_empty() {
                                    out.push((recv_method.clone(), name.to_string()));
                                }
                            }
                        }
                    }
                    continue;
                }

                if let Some(inner_args) = child.child_by_field_name("arguments") {
                    let mut inner_cursor = inner_args.walk();
                    for h in inner_args.children(&mut inner_cursor) {
                        if matches!(h.kind(), "identifier" | "scoped_identifier") {
                            let name = node_text(h, source)
                                .rsplit("::")
                                .next()
                                .unwrap_or("")
                                .trim();
                            if !name.is_empty() {
                                out.push((next_method.map(ToOwned::to_owned), name.to_string()));
                            }
                        } else {
                            collect_axum_or_actix_route_handlers(h, source, next_method, out);
                        }
                    }
                }
                if let Some(f) = fn_node {
                    collect_axum_or_actix_route_handlers(f, source, next_method, out);
                }
            }
            _ => {
                collect_axum_or_actix_route_handlers(child, source, inherited_method, out);
            }
        }
    }
}

fn collect_generic_type_params(node: Node<'_>, source: &str) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    let Some(tp) = node.child_by_field_name("type_parameters") else {
        return set;
    };
    let mut cursor = tp.walk();
    for child in tp.children(&mut cursor) {
        if matches!(
            child.kind(),
            "type_identifier" | "constrained_type_parameter"
        ) {
            let text = node_text(child, source);
            let ident = text.split(':').next().unwrap_or(text).trim();
            if !ident.is_empty() {
                set.insert(ident.to_string());
            }
        }
    }
    set
}

fn collect_rust_param_types(
    params: Node<'_>,
    source: &str,
    generics: &BTreeSet<String>,
    local_var_types: &mut Vec<(String, String)>,
    references: &mut Vec<RawReference>,
) {
    let mut cursor = params.walk();
    for child in params.children(&mut cursor) {
        if child.kind() == "parameter" {
            collect_rust_type_refs(child, source, generics, "", references);
            if let Some(pat) = child.child_by_field_name("pattern")
                && let Some(ty) = child.child_by_field_name("type")
            {
                let var_name = node_text(pat, source).trim_start_matches("mut ").trim();
                let ty_name = clean_rust_type_name(node_text(ty, source));
                if !var_name.is_empty()
                    && !ty_name.is_empty()
                    && !generics.contains(&ty_name)
                    && !is_rust_primitive(&ty_name)
                {
                    local_var_types.push((var_name.to_string(), ty_name));
                }
            }
        }
    }
}

fn collect_rust_type_refs(
    node: Node<'_>,
    source: &str,
    generics: &BTreeSet<String>,
    self_name: &str,
    references: &mut Vec<RawReference>,
) {
    if node.kind() == "type_identifier" {
        let name = node_text(node, source).trim();
        if !name.is_empty()
            && name != self_name
            && name != "Self"
            && !generics.contains(name)
            && !is_rust_primitive(name)
        {
            references.push(RawReference::SymbolRef {
                name: name.to_string(),
            });
        }
    } else if node.kind() == "scoped_type_identifier" {
        let raw = node_text(node, source).trim();
        if let Some((base, member)) = raw.rsplit_once("::") {
            let base_top = base.split("::").next().unwrap_or(base).trim();
            if !base_top.is_empty() && !is_rust_primitive(member) {
                references.push(RawReference::QualifiedTypeRef {
                    base: base_top.to_string(),
                    member: member.trim().to_string(),
                });
            }
        }
        return;
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_rust_type_refs(child, source, generics, self_name, references);
    }
}

struct RustBodyScan<'a> {
    generics: &'a BTreeSet<String>,
    role_signals: &'a mut Vec<RoleSignal>,
    contracts: &'a mut Vec<ContractRecord>,
    local_var_types: &'a mut Vec<(String, String)>,
    references: &'a mut Vec<RawReference>,
}

fn collect_rust_body_refs(node: Node<'_>, source: &str, scan: &mut RustBodyScan<'_>) {
    match node.kind() {
        "string_literal" | "raw_string_literal" => {
            let raw_lit = node_text(node, source);
            let sql_contracts = extract_embedded_sql_contracts(raw_lit);
            if !sql_contracts.is_empty() {
                if !scan.role_signals.contains(&RoleSignal::EmbeddedSqlQuery) {
                    scan.role_signals.push(RoleSignal::EmbeddedSqlQuery);
                }
                scan.contracts.extend(sql_contracts);
            }
        }
        "let_declaration" => {
            if let Some(pat) = node.child_by_field_name("pattern") {
                let var_name = node_text(pat, source).trim_start_matches("mut ").trim();
                if let Some(ty) = node.child_by_field_name("type") {
                    let ty_name = clean_rust_type_name(node_text(ty, source));
                    if !var_name.is_empty()
                        && !ty_name.is_empty()
                        && !scan.generics.contains(&ty_name)
                        && !is_rust_primitive(&ty_name)
                    {
                        scan.local_var_types.push((var_name.to_string(), ty_name));
                    }
                } else if let Some(val) = node.child_by_field_name("value") {
                    if val.kind() == "struct_expression"
                        && let Some(name_node) = val.child_by_field_name("name")
                    {
                        let ty_name = clean_rust_type_name(node_text(name_node, source));
                        if !var_name.is_empty()
                            && !ty_name.is_empty()
                            && !scan.generics.contains(&ty_name)
                            && !is_rust_primitive(&ty_name)
                        {
                            scan.local_var_types.push((var_name.to_string(), ty_name));
                        }
                    } else if val.kind() == "identifier" {
                        let val_ident = node_text(val, source).trim();
                        if !var_name.is_empty()
                            && val_ident
                                .chars()
                                .next()
                                .is_some_and(|c| c.is_ascii_uppercase())
                            && !scan.generics.contains(val_ident)
                            && !is_rust_primitive(val_ident)
                        {
                            scan.local_var_types
                                .push((var_name.to_string(), val_ident.to_string()));
                            scan.references.push(RawReference::SymbolRef {
                                name: val_ident.to_string(),
                            });
                        }
                    } else {
                        let val_txt = node_text(val, source).trim();
                        if let Some((ty_part, _)) = val_txt
                            .split_once("::new(")
                            .or_else(|| val_txt.split_once("::default("))
                        {
                            let ty_name = clean_rust_type_name(ty_part);
                            if !var_name.is_empty()
                                && !ty_name.is_empty()
                                && !scan.generics.contains(&ty_name)
                                && !is_rust_primitive(&ty_name)
                            {
                                scan.local_var_types.push((var_name.to_string(), ty_name));
                            }
                        }
                    }
                }
            }
        }
        "call_expression" => {
            if let Some(func) = node.child_by_field_name("function") {
                extract_rust_callee(func, source, scan.role_signals, scan.references);
                let args_opt = node.child_by_field_name("arguments");
                if func.kind() == "field_expression"
                    && let Some(field) = func.child_by_field_name("field")
                {
                    let method_name = node_text(field, source).trim();
                    if method_name != "route"
                        && method_name != "nest"
                        && method_name != "scope"
                        && let Some(args) = args_opt
                        && let Some(lit) = first_quoted_literal(node_text(args, source))
                    {
                        if matches!(
                            method_name,
                            "publish" | "produce" | "send" | "emit" | "send_result"
                        ) && let Some(rpc_key) = normalize_rpc_or_topic_key(&lit)
                        {
                            scan.contracts.push(ContractRecord {
                                key: rpc_key,
                                polarity: ContractPolarity::Producer,
                                http_method: None,
                            });
                        } else if matches!(method_name, "call" | "invoke" | "unary")
                            && let Some(rpc_key) = normalize_rpc_or_topic_key(&lit)
                        {
                            scan.contracts.push(ContractRecord {
                                key: rpc_key,
                                polarity: ContractPolarity::Consumer,
                                http_method: None,
                            });
                        } else if matches!(
                            method_name,
                            "get" | "post" | "put" | "delete" | "patch" | "request"
                        ) && let Some(rec) = make_http_contract(
                            normalize_http_method(method_name).as_deref(),
                            &lit,
                            ContractPolarity::Consumer,
                        ) {
                            scan.contracts.push(rec);
                        }
                    }
                } else if func.kind() == "scoped_identifier"
                    && node_text(func, source).starts_with("reqwest::")
                    && let Some(args) = args_opt
                    && let Some(lit) = first_quoted_literal(node_text(args, source))
                {
                    let fn_leaf = node_text(func, source).rsplit("::").next().unwrap_or("");
                    if let Some(rec) = make_http_contract(
                        normalize_http_method(fn_leaf).as_deref(),
                        &lit,
                        ContractPolarity::Consumer,
                    ) {
                        scan.contracts.push(rec);
                    }
                }
            }
        }
        "macro_invocation" => {
            if let Some(mac) = node.child_by_field_name("macro") {
                let raw = node_text(mac, source).trim();
                if let Some((base, member)) = raw.rsplit_once("::") {
                    let base_top = base.split("::").next().unwrap_or(base).trim();
                    scan.references.push(RawReference::MemberCall {
                        base: base_top.to_string(),
                        member: member.trim().to_string(),
                        is_static_path: true,
                    });
                } else if !raw.is_empty() {
                    scan.references.push(RawReference::DirectCall {
                        name: raw.to_string(),
                    });
                }
            }
            let mut m_cursor = node.walk();
            for child in node.children(&mut m_cursor) {
                if child.kind() == "token_tree" {
                    collect_rust_macro_token_tree_refs(child, source, scan);
                }
            }
        }
        "struct_expression" => {
            if let Some(name_node) = node.child_by_field_name("name") {
                let ty_name = clean_rust_type_name(node_text(name_node, source));
                if !ty_name.is_empty()
                    && !scan.generics.contains(&ty_name)
                    && !is_rust_primitive(&ty_name)
                {
                    scan.references
                        .push(RawReference::SymbolRef { name: ty_name });
                }
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_rust_body_refs(child, source, scan);
    }
}

fn collect_rust_macro_token_tree_refs(tree: Node<'_>, source: &str, scan: &mut RustBodyScan<'_>) {
    let mut cursor = tree.walk();
    let children: Vec<Node<'_>> = tree.children(&mut cursor).collect();
    let mut i = 0;
    while i < children.len() {
        let cur = children[i];
        if cur.kind() == "token_tree" {
            collect_rust_macro_token_tree_refs(cur, source, scan);
            i += 1;
            continue;
        }
        if cur.kind() == "identifier" {
            let ident = node_text(cur, source).trim();
            if i + 3 < children.len()
                && node_text(children[i + 1], source).trim() == "."
                && children[i + 2].kind() == "identifier"
                && children[i + 3].kind() == "token_tree"
                && node_text(children[i + 3], source).starts_with('(')
            {
                let member = node_text(children[i + 2], source).trim();
                scan.references.push(RawReference::MemberCall {
                    base: ident.to_string(),
                    member: member.to_string(),
                    is_static_path: false,
                });
            } else if i + 3 < children.len()
                && node_text(children[i + 1], source).trim() == "::"
                && children[i + 2].kind() == "identifier"
                && children[i + 3].kind() == "token_tree"
                && node_text(children[i + 3], source).starts_with('(')
            {
                let member = node_text(children[i + 2], source).trim();
                scan.references.push(RawReference::MemberCall {
                    base: ident.to_string(),
                    member: member.to_string(),
                    is_static_path: true,
                });
            } else if i + 1 < children.len()
                && children[i + 1].kind() == "token_tree"
                && node_text(children[i + 1], source).starts_with('(')
            {
                scan.references.push(RawReference::DirectCall {
                    name: ident.to_string(),
                });
            }
        }
        i += 1;
    }
}

fn extract_rust_callee(
    func: Node<'_>,
    source: &str,
    role_signals: &mut Vec<RoleSignal>,
    references: &mut Vec<RawReference>,
) {
    let target = if func.kind() == "generic_function" {
        func.child_by_field_name("function").unwrap_or(func)
    } else {
        func
    };

    match target.kind() {
        "identifier" => {
            let name = node_text(target, source).trim();
            if !name.is_empty() {
                references.push(RawReference::DirectCall {
                    name: name.to_string(),
                });
            }
        }
        "scoped_identifier" => {
            let raw = node_text(target, source).trim();
            if let Some((path, name)) = raw.rsplit_once("::") {
                let clean_path = path.split('<').next().unwrap_or(path).trim();
                let last_qual = clean_path.rsplit("::").next().unwrap_or(clean_path).trim();
                let first_qual = clean_path.split("::").next().unwrap_or(clean_path).trim();
                if !last_qual.is_empty() && !name.trim().is_empty() {
                    references.push(RawReference::MemberCall {
                        base: last_qual.to_string(),
                        member: name.trim().to_string(),
                        is_static_path: true,
                    });
                    if first_qual != last_qual && !first_qual.is_empty() {
                        references.push(RawReference::MemberCall {
                            base: first_qual.to_string(),
                            member: name.trim().to_string(),
                            is_static_path: true,
                        });
                    }
                }
            }
        }
        "field_expression" => {
            if let Some(val) = target.child_by_field_name("value")
                && let Some(field) = target.child_by_field_name("field")
            {
                let base_raw = node_text(val, source).trim();
                let base = base_raw
                    .trim_start_matches("self.")
                    .split(['(', '[', '.'])
                    .next()
                    .unwrap_or(base_raw)
                    .trim();
                let receiver = if base_raw == "self" { "self" } else { base };
                let member = node_text(field, source).trim();
                if !member.is_empty() {
                    crate::languages::record_messaging_method_signal(member, role_signals);
                    references.push(RawReference::MemberCall {
                        base: receiver.to_string(),
                        member: member.to_string(),
                        is_static_path: false,
                    });
                }
            }
        }
        _ => {}
    }
}

fn is_rust_primitive(name: &str) -> bool {
    matches!(
        name,
        "bool"
            | "char"
            | "str"
            | "String"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "f32"
            | "f64"
            | "Option"
            | "Result"
            | "Vec"
            | "Box"
            | "Arc"
            | "Rc"
            | "Ok"
            | "Err"
            | "Some"
            | "None"
    )
}

fn rust_visibility(node: Node<'_>, source: &str) -> Visibility {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "visibility_modifier" {
            let text = node_text(child, source).trim();
            if text == "pub" || text.starts_with("pub(") {
                return Visibility::Public;
            }
        }
    }
    Visibility::Private
}

fn clean_rust_type_name(raw_type: &str) -> String {
    let without_generics = raw_type.split('<').next().unwrap_or(raw_type).trim();
    let without_refs = without_generics
        .trim_start_matches('&')
        .trim_start_matches("mut ")
        .trim_start_matches("dyn ")
        .trim_start_matches("impl ")
        .trim();
    without_refs
        .rsplit("::")
        .next()
        .unwrap_or(without_refs)
        .trim()
        .to_string()
}

fn qualify(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}::{name}")
    }
}

fn finalize_rust_entities(
    items: Vec<RustEntityItem>,
) -> (Vec<ExtractedEntity>, Vec<(usize, usize)>) {
    let mut exact_seen = BTreeSet::new();
    let mut deduped = Vec::with_capacity(items.len());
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

    for (base_qname, indices) in groups {
        if indices.len() <= 1 {
            continue;
        }
        let param_keys: Vec<String> = indices
            .iter()
            .map(|&idx| extract_rust_sig_param_disambiguator(&deduped[idx].entity.signature))
            .collect();
        let params_unique = {
            let set: BTreeSet<&str> = param_keys.iter().map(String::as_str).collect();
            set.len() == param_keys.len()
        };

        let mut used_names = BTreeSet::new();
        for (pos, &idx) in indices.iter().enumerate() {
            let disambig = if params_unique {
                param_keys[pos].clone()
            } else if let Some(ref trait_name) = deduped[idx].impl_trait {
                let p = &param_keys[pos];
                if p.is_empty() || p == "void" {
                    trait_name.replace(' ', "")
                } else {
                    format!("{}:{p}", trait_name.replace(' ', ""))
                }
            } else {
                param_keys[pos].clone()
            };

            let mut candidate = disambiguated_qualified_symbol(&base_qname, Some(&disambig));
            if !used_names.insert(candidate.clone()) {
                candidate =
                    disambiguated_qualified_symbol(&base_qname, Some(&format!("{disambig}#{pos}")));
                used_names.insert(candidate.clone());
            }
            deduped[idx].entity.qualified_name = candidate;
        }
    }

    let mut entities = Vec::with_capacity(deduped.len());
    let mut spans = Vec::with_capacity(deduped.len());
    for item in deduped {
        spans.push(item.span);
        entities.push(item.entity);
    }
    (entities, spans)
}

fn extract_rust_sig_param_disambiguator(signature: &str) -> String {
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
        .filter(|p| !p.is_empty() && !matches!(*p, "self" | "&self" | "&mut self" | "mut self"))
        .map(|p| {
            let ty = p.split_once(':').map(|(_, t)| t).unwrap_or(p).trim();
            ty.chars().filter(|c| !c.is_whitespace()).collect()
        })
        .collect();

    if types.is_empty() {
        "void".to_string()
    } else {
        types.join(",")
    }
}

fn resync_rust_errored_siblings(
    root: Node<'_>,
    source: &str,
    base_offset: usize,
    is_test_file: bool,
    lang: &Language,
    acc: &mut RustCollectAcc,
) {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if !child.has_error() {
            continue;
        }
        let slice = node_text(child, source);
        if let Some(rel_off) = find_next_top_level_decl_offset(slice, FileKind::Rust) {
            let suffix = &slice[rel_off..];
            let next_base = base_offset + child.start_byte() + rel_off;
            let mut parser = Parser::new();
            let _ = parser.set_language(lang);
            if let Some(sub_tree) = parser.parse(suffix, None) {
                let sub_root = sub_tree.root_node();
                let sub_index = collect_bundled_query_index(bundled_rust_query(), sub_root, suffix);
                let mut attrs = Vec::new();
                collect_rust_items(
                    sub_root,
                    suffix,
                    next_base,
                    "",
                    is_test_file,
                    false,
                    0,
                    &mut attrs,
                    &sub_index,
                    acc,
                );
                if sub_root.has_error() {
                    resync_rust_errored_siblings(
                        sub_root,
                        suffix,
                        next_base,
                        is_test_file,
                        lang,
                        acc,
                    );
                }
            }
        }
    }
}
