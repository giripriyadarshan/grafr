use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::disambiguated_qualified_symbol;
use tree_sitter::{Language, Node, Parser, Query};

use crate::contracts::{
    extract_embedded_sql_contracts, first_quoted_literal, normalize_http_route_template,
    normalize_rpc_or_topic_key,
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
    RawImport, RawReference, RoleSignal, Visibility,
};

#[derive(Default)]
struct RustCollectAcc {
    route_handlers: BTreeMap<String, Vec<String>>,
    imports: Vec<RawImport>,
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
    let lang: Language = tree_sitter_rust::LANGUAGE.into();
    let mut parser = Parser::new();
    let _ = parser.set_language(&lang);

    let Some(tree) = parser.parse(source, None) else {
        return ExtractedFile {
            repo_rel_path: repo_rel_path.to_string(),
            kind: FileKind::Rust,
            has_parse_error: true,
            module_signature: format!("module {repo_rel_path}"),
            module_body_digest: blake3_digest(""),
            module_doc_summary: extract_module_doc_comment(source, FileKind::Rust),
            line_count: source_line_count(source),
            imports: Vec::new(),
            entities: Vec::new(),
            manifest: None,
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
        &mut pending_attrs,
        &query_index,
        &mut acc,
    );
    if has_parse_error {
        resync_rust_errored_siblings(root, source, 0, &lang, &mut acc);
    }

    let RustCollectAcc {
        route_handlers,
        imports,
        items,
    } = acc;
    let (mut entities, spans) = finalize_rust_entities(items);

    for ent in &mut entities {
        if matches!(ent.kind, EntityKind::Callable | EntityKind::Endpoint) {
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
                for route_key in matched_routes {
                    let rec = ContractRecord {
                        key: route_key,
                        polarity: ContractPolarity::Provider,
                    };
                    if !ent.contracts.contains(&rec) {
                        ent.contracts.push(rec);
                    }
                }
            }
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
        module_signature: format!("module {repo_rel_path}"),
        module_body_digest: blake3_digest(&normalize_code_fragment(source, FileKind::Rust)),
        module_doc_summary: extract_module_doc_comment(source, FileKind::Rust),
        line_count: source_line_count(source),
        imports,
        entities,
        manifest: None,
    }
}

fn collect_rust_items<'tree>(
    parent: Node<'tree>,
    source: &str,
    base_offset: usize,
    scope_prefix: &str,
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
                    if let Some(arg) = child.child_by_field_name("argument") {
                        parse_rust_use_tree(node_text(arg, source), "", &mut acc.imports);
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
                            },
                            &mut acc.route_handlers,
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
                    let impl_trait = child
                        .child_by_field_name("trait")
                        .map(|t| normalize_code_fragment(node_text(t, source), FileKind::Rust));
                    let type_opt = qmatch
                        .sub_capture("impl_type")
                        .or_else(|| child.child_by_field_name("type"));
                    if let Some(type_node) = type_opt {
                        let impl_type = clean_rust_type_name(node_text(type_node, source));
                        let impl_generics = collect_generic_type_params(child, source);
                        if !impl_type.is_empty()
                            && let Some(body) = child.child_by_field_name("body")
                        {
                            let impl_scope = qualify(scope_prefix, &impl_type);
                            let mut body_cursor = body.walk();
                            let mut member_attrs = Vec::new();
                            for member in body.children(&mut body_cursor) {
                                if member.kind() == "attribute_item" {
                                    member_attrs.push(node_text(member, source).trim().to_string());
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
                                        },
                                        &mut acc.route_handlers,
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
                                            impl_trait: impl_trait.clone(),
                                        });
                                    }
                                } else if !member.kind().contains("comment") {
                                    member_attrs.clear();
                                }
                            }
                        }
                    }
                }
                "module" => {
                    pending_attrs.clear();
                    let name_opt = qmatch
                        .sub_capture("mod_name")
                        .or_else(|| child.child_by_field_name("name"));
                    if let Some(name_node) = name_opt {
                        let mod_name = node_text(name_node, source).trim();
                        if !mod_name.is_empty() {
                            if let Some(body) = child.child_by_field_name("body") {
                                let next_scope = qualify(scope_prefix, mod_name);
                                let mut mod_attrs = Vec::new();
                                collect_rust_items(
                                    body,
                                    source,
                                    base_offset,
                                    &next_scope,
                                    &mut mod_attrs,
                                    query_index,
                                    acc,
                                );
                            } else if scope_prefix.is_empty() {
                                acc.imports.push(RawImport {
                                    module_spec: format!("self::{mod_name}"),
                                    relative_level: 0,
                                    imported_symbol: None,
                                    local_alias: mod_name.to_string(),
                                });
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
                &mut err_attrs,
                query_index,
                acc,
            );
        } else if !child.kind().contains("comment") {
            pending_attrs.clear();
        }
    }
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

fn collect_rust_trait_methods<'tree>(
    body: Node<'tree>,
    source: &str,
    base_offset: usize,
    trait_qualified: &str,
    trait_vis: Visibility,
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
                    },
                    &mut acc.route_handlers,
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
}

fn extract_rust_function(
    node: Node<'_>,
    name_node_opt: Option<Node<'_>>,
    source: &str,
    ctx: &RustFnContext<'_>,
    route_handlers: &mut BTreeMap<String, Vec<String>>,
) -> Option<ExtractedEntity> {
    let RustFnContext {
        scope_prefix,
        enclosing_type,
        default_vis,
        attrs,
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
            if let Some(lit) = first_quoted_literal(attr)
                && let Some(route_key) = normalize_http_route_template(&lit)
            {
                contracts.push(ContractRecord {
                    key: route_key,
                    polarity: ContractPolarity::Provider,
                });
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
        let mut scan = RustBodyScan {
            generics: &generics,
            route_handlers,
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
    route_handlers: &'a mut BTreeMap<String, Vec<String>>,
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
                    let val_txt = node_text(val, source).trim();
                    if let Some((ty_part, _)) = val_txt.split_once("::new(") {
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
        "call_expression" => {
            if let Some(func) = node.child_by_field_name("function") {
                extract_rust_callee(func, source, scan.role_signals, scan.references);
                let args_opt = node.child_by_field_name("arguments");
                // Detect Axum-style `.route("/api/...", get(handler_fn))` registrations
                if func.kind() == "field_expression"
                    && let Some(field) = func.child_by_field_name("field")
                {
                    let method_name = node_text(field, source).trim();
                    if method_name == "route"
                        && let Some(args) = args_opt
                    {
                        let route_key = first_quoted_literal(node_text(args, source))
                            .and_then(|lit| normalize_http_route_template(&lit));
                        let mut handlers = BTreeSet::new();
                        collect_axum_route_handlers(args, source, &mut handlers);
                        for h in handlers {
                            let entry = scan.route_handlers.entry(h).or_default();
                            if let Some(ref rk) = route_key
                                && !entry.contains(rk)
                            {
                                entry.push(rk.clone());
                            }
                        }
                    } else if let Some(args) = args_opt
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
                            });
                        } else if matches!(method_name, "call" | "invoke" | "unary")
                            && let Some(rpc_key) = normalize_rpc_or_topic_key(&lit)
                        {
                            scan.contracts.push(ContractRecord {
                                key: rpc_key,
                                polarity: ContractPolarity::Consumer,
                            });
                        } else if matches!(
                            method_name,
                            "get" | "post" | "put" | "delete" | "patch" | "request"
                        ) && let Some(http_key) = normalize_http_route_template(&lit)
                        {
                            scan.contracts.push(ContractRecord {
                                key: http_key,
                                polarity: ContractPolarity::Consumer,
                            });
                        }
                    }
                } else if func.kind() == "scoped_identifier"
                    && node_text(func, source).starts_with("reqwest::")
                    && let Some(args) = args_opt
                    && let Some(lit) = first_quoted_literal(node_text(args, source))
                    && let Some(http_key) = normalize_http_route_template(&lit)
                {
                    scan.contracts.push(ContractRecord {
                        key: http_key,
                        polarity: ContractPolarity::Consumer,
                    });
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

fn collect_axum_route_handlers(
    args: Node<'_>,
    source: &str,
    route_handlers: &mut BTreeSet<String>,
) {
    let mut cursor = args.walk();
    for child in args.children(&mut cursor) {
        match child.kind() {
            "call_expression" => {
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
                                route_handlers.insert(name.to_string());
                            }
                        } else {
                            collect_axum_route_handlers(h, source, route_handlers);
                        }
                    }
                }
                if let Some(fn_node) = child.child_by_field_name("function") {
                    collect_axum_route_handlers(fn_node, source, route_handlers);
                }
            }
            _ => {
                collect_axum_route_handlers(child, source, route_handlers);
            }
        }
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
                collect_rust_items(sub_root, suffix, next_base, "", &mut attrs, &sub_index, acc);
                if sub_root.has_error() {
                    resync_rust_errored_siblings(sub_root, suffix, next_base, lang, acc);
                }
            }
        }
    }
}
