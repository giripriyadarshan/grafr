use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::disambiguated_qualified_symbol;
use tree_sitter::{Language, Node, Parser, Query};

use crate::contracts::{
    extract_embedded_sql_contracts, first_quoted_literal, normalize_http_route_template,
    normalize_rpc_or_topic_key,
};
use crate::languages::queries::{
    BundledQueryIndex, apply_custom_scm_queries, bundled_python_query, collect_bundled_query_index,
};
use crate::languages::{
    blake3_digest, byte_span_to_lines, clean_python_docstring, extract_leading_doc_comment,
    extract_module_doc_comment, find_next_top_level_decl_offset, node_text,
    normalize_code_fragment, source_line_count,
};
use crate::model::{
    ContractPolarity, ContractRecord, EntityKind, ExtractedEntity, ExtractedFile, FileKind,
    RawImport, RawReference, RoleSignal, Visibility,
};

struct PyEntityItem {
    entity: ExtractedEntity,
    span: (usize, usize),
    is_overload: bool,
}

pub fn extract_python(repo_rel_path: &str, source: &str) -> ExtractedFile {
    extract_python_with_queries(repo_rel_path, source, &[])
}

pub fn extract_python_with_queries(
    repo_rel_path: &str,
    source: &str,
    custom_queries: &[Query],
) -> ExtractedFile {
    let lang: Language = tree_sitter_python::LANGUAGE.into();
    let mut parser = Parser::new();
    let _ = parser.set_language(&lang);

    let Some(tree) = parser.parse(source, None) else {
        return ExtractedFile {
            repo_rel_path: repo_rel_path.to_string(),
            kind: FileKind::Python,
            has_parse_error: true,
            module_signature: format!("module {repo_rel_path}"),
            module_body_digest: blake3_digest(""),
            module_doc_summary: extract_module_doc_comment(source, FileKind::Python),
            line_count: source_line_count(source),
            imports: Vec::new(),
            entities: Vec::new(),
            manifest: None,
        };
    };

    let root = tree.root_node();
    let has_parse_error = root.has_error();
    let query_index = collect_bundled_query_index(bundled_python_query(), root, source);
    let mut imports = Vec::new();
    let mut items = Vec::new();
    collect_python_items(
        root,
        source,
        0,
        None,
        &query_index,
        &mut imports,
        &mut items,
    );
    if has_parse_error {
        resync_python_errored_siblings(root, source, 0, &lang, &mut imports, &mut items);
    }
    let (mut entities, spans) = finalize_python_entities(items);
    for (ent, span) in entities.iter_mut().zip(spans.iter().copied()) {
        let (start_line, end_line) = byte_span_to_lines(source, span);
        ent.start_line = start_line;
        ent.end_line = end_line;
        if ent.doc_summary.is_none() {
            ent.doc_summary = extract_leading_doc_comment(source, span.0, FileKind::Python);
        }
    }
    apply_custom_scm_queries(custom_queries, root, source, &spans, &mut entities);

    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::Python,
        has_parse_error,
        module_signature: format!("module {repo_rel_path}"),
        module_body_digest: blake3_digest(&normalize_code_fragment(source, FileKind::Python)),
        module_doc_summary: extract_module_doc_comment(source, FileKind::Python),
        line_count: source_line_count(source),
        imports,
        entities,
        manifest: None,
    }
}

fn collect_python_items<'tree>(
    parent: Node<'tree>,
    source: &str,
    base_offset: usize,
    class_scope: Option<&str>,
    query_index: &BundledQueryIndex<'_, 'tree>,
    imports: &mut Vec<RawImport>,
    out: &mut Vec<PyEntityItem>,
) {
    let mut cursor = parent.walk();
    for child in parent.children(&mut cursor) {
        if let Some(qmatch) = query_index.match_for_node(child) {
            match qmatch.tag {
                "import" => {
                    parse_python_import_statement(node_text(child, source), imports);
                }
                "import_from" => {
                    parse_python_import_from_statement(node_text(child, source), imports);
                }
                "decorated" => {
                    if let Some(def_node) = child.child_by_field_name("definition") {
                        let def_name = query_index.match_for_node(def_node).and_then(|m| {
                            m.sub_capture("fn_name")
                                .or_else(|| m.sub_capture("class_name"))
                        });
                        extract_python_definition(
                            PyDefInput {
                                def_node,
                                decorated_outer: Some(child),
                                name_node_opt: def_name,
                            },
                            source,
                            base_offset,
                            class_scope,
                            query_index,
                            imports,
                            out,
                        );
                        if def_node.kind() == "function_definition" && def_node.has_error() {
                            let mut sub_cursor = def_node.walk();
                            for sub in def_node.children(&mut sub_cursor) {
                                if sub.has_error() {
                                    collect_python_items(
                                        sub,
                                        source,
                                        base_offset,
                                        class_scope,
                                        query_index,
                                        imports,
                                        out,
                                    );
                                }
                            }
                        }
                    }
                }
                "class_def" | "callable" => {
                    let body_node = child.child_by_field_name("body");
                    if !(child.has_error() && body_node.is_none()) {
                        let name_node = qmatch
                            .sub_capture("fn_name")
                            .or_else(|| qmatch.sub_capture("class_name"));
                        extract_python_definition(
                            PyDefInput {
                                def_node: child,
                                decorated_outer: None,
                                name_node_opt: name_node,
                            },
                            source,
                            base_offset,
                            class_scope,
                            query_index,
                            imports,
                            out,
                        );
                    }
                    if child.kind() == "function_definition" && child.has_error() {
                        let mut sub_cursor = child.walk();
                        for sub in child.children(&mut sub_cursor) {
                            if sub.has_error() {
                                collect_python_items(
                                    sub,
                                    source,
                                    base_offset,
                                    class_scope,
                                    query_index,
                                    imports,
                                    out,
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
        } else if child.has_error() {
            collect_python_items(
                child,
                source,
                base_offset,
                class_scope,
                query_index,
                imports,
                out,
            );
        }
    }
}

fn parse_python_import_statement(raw: &str, imports: &mut Vec<RawImport>) {
    let stripped = raw.trim().strip_prefix("import ").unwrap_or("").trim();
    for part in stripped.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (mod_name, alias) = if let Some((lhs, rhs)) = part.split_once(" as ") {
            (lhs.trim(), rhs.trim())
        } else {
            let top = part.split('.').next().unwrap_or(part).trim();
            (part, top)
        };
        if !mod_name.is_empty() {
            imports.push(RawImport {
                module_spec: mod_name.to_string(),
                relative_level: 0,
                imported_symbol: None,
                local_alias: alias.to_string(),
            });
        }
    }
}

fn parse_python_import_from_statement(raw: &str, imports: &mut Vec<RawImport>) {
    let flat = raw.replace(['(', ')', '\\', '\n'], " ");
    let stripped = flat.trim().strip_prefix("from ").unwrap_or("").trim();
    let Some((from_part, import_part)) = stripped.split_once(" import ") else {
        return;
    };
    let from_part = from_part.trim();
    let relative_level = from_part.chars().take_while(|&c| c == '.').count();
    let module_spec = from_part[relative_level..].trim().to_string();

    for item in import_part.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        if item == "*" {
            imports.push(RawImport {
                module_spec: module_spec.clone(),
                relative_level,
                imported_symbol: Some("*".to_string()),
                local_alias: "*".to_string(),
            });
            continue;
        }
        let (orig, alias) = if let Some((lhs, rhs)) = item.split_once(" as ") {
            (lhs.trim(), rhs.trim())
        } else {
            (item, item)
        };
        imports.push(RawImport {
            module_spec: module_spec.clone(),
            relative_level,
            imported_symbol: Some(orig.to_string()),
            local_alias: alias.to_string(),
        });
    }
}

struct PyDefInput<'tree> {
    def_node: Node<'tree>,
    decorated_outer: Option<Node<'tree>>,
    name_node_opt: Option<Node<'tree>>,
}

fn extract_python_definition<'tree>(
    input: PyDefInput<'tree>,
    source: &str,
    base_offset: usize,
    class_scope: Option<&str>,
    query_index: &BundledQueryIndex<'_, 'tree>,
    imports: &mut Vec<RawImport>,
    out: &mut Vec<PyEntityItem>,
) {
    let PyDefInput {
        def_node,
        decorated_outer,
        name_node_opt,
    } = input;
    let outer = decorated_outer.unwrap_or(def_node);
    match def_node.kind() {
        "class_definition" => {
            let Some(name_node) = name_node_opt.or_else(|| def_node.child_by_field_name("name"))
            else {
                return;
            };
            let class_name = node_text(name_node, source).trim().to_string();
            if class_name.is_empty() {
                return;
            };
            let qualified = match class_scope {
                Some(prefix) => format!("{prefix}::{class_name}"),
                None => class_name.clone(),
            };
            let body_node = def_node.child_by_field_name("body");
            let header_raw = match body_node {
                Some(b) => source.get(outer.start_byte()..b.start_byte()).unwrap_or(""),
                None => node_text(outer, source),
            };
            let sig = normalize_code_fragment(header_raw.trim_end_matches(':'), FileKind::Python);
            let body_norm = body_node
                .map(|b| normalize_code_fragment(node_text(b, source), FileKind::Python))
                .unwrap_or_else(|| sig.clone());

            let mut class_refs = Vec::new();
            if let Some(superclasses) = def_node.child_by_field_name("superclasses") {
                let mut sc_cursor = superclasses.walk();
                for sc in superclasses.children(&mut sc_cursor) {
                    if sc.kind() == "identifier" {
                        let base_cls = node_text(sc, source).trim();
                        if !base_cls.is_empty() && !is_python_builtin(base_cls) {
                            class_refs.push(RawReference::SymbolRef {
                                name: base_cls.to_string(),
                            });
                        }
                    }
                }
            }

            let docstring = extract_python_body_docstring(body_node, source);
            out.push(PyEntityItem {
                entity: ExtractedEntity {
                    qualified_name: qualified.clone(),
                    visibility: python_visibility(&class_name),
                    short_name: class_name,
                    enclosing_type: class_scope.map(ToOwned::to_owned),
                    kind: EntityKind::TypeDefinition,
                    signature: sig,
                    body_digest: blake3_digest(&body_norm),
                    start_line: 1,
                    end_line: 1,
                    doc_summary: docstring,
                    references: class_refs,
                    local_var_types: Vec::new(),
                    role_signals: Vec::new(),
                    contracts: Vec::new(),
                },
                span: (
                    base_offset + outer.start_byte(),
                    base_offset + outer.end_byte(),
                ),
                is_overload: false,
            });

            if let Some(body) = body_node {
                collect_python_items(
                    body,
                    source,
                    base_offset,
                    Some(&qualified),
                    query_index,
                    imports,
                    out,
                );
            }
        }
        "function_definition" => {
            let Some(name_node) = name_node_opt.or_else(|| def_node.child_by_field_name("name"))
            else {
                return;
            };
            let fn_name = node_text(name_node, source).trim().to_string();
            if fn_name.is_empty() || (class_scope.is_some() && fn_name == "__init__") {
                return;
            }
            let qualified = match class_scope {
                Some(prefix) => format!("{prefix}::{fn_name}"),
                None => fn_name.clone(),
            };
            let body_node = def_node.child_by_field_name("body");
            let header_raw = match body_node {
                Some(b) => source.get(outer.start_byte()..b.start_byte()).unwrap_or(""),
                None => node_text(outer, source),
            };
            let sig = normalize_code_fragment(header_raw.trim_end_matches(':'), FileKind::Python);
            let body_norm = body_node
                .map(|b| normalize_code_fragment(node_text(b, source), FileKind::Python))
                .unwrap_or_else(|| sig.clone());

            let mut local_var_types = Vec::new();
            let mut references = Vec::new();
            let mut role_signals = Vec::new();
            let mut contracts = Vec::new();
            let mut is_endpoint = false;
            let mut is_overload = false;
            if let Some(dec) = decorated_outer {
                let mut d_cursor = dec.walk();
                for child in dec.children(&mut d_cursor) {
                    if child.kind() == "decorator" {
                        let dec_txt = node_text(child, source).trim();
                        if is_python_overload_decorator(dec_txt) {
                            is_overload = true;
                        }
                        if is_python_http_decorator(dec_txt) {
                            is_endpoint = true;
                            if !role_signals.contains(&RoleSignal::HttpEndpoint) {
                                role_signals.push(RoleSignal::HttpEndpoint);
                            }
                            if let Some(lit) = first_quoted_literal(dec_txt)
                                && let Some(rk) = normalize_http_route_template(&lit)
                            {
                                contracts.push(ContractRecord {
                                    key: rk,
                                    polarity: ContractPolarity::Provider,
                                });
                            }
                        } else if is_python_rpc_decorator(dec_txt) {
                            if let Some(lit) = first_quoted_literal(dec_txt)
                                && let Some(rk) = normalize_rpc_or_topic_key(&lit)
                            {
                                contracts.push(ContractRecord {
                                    key: rk,
                                    polarity: ContractPolarity::Provider,
                                });
                            }
                        } else if is_python_consumer_decorator(dec_txt) {
                            if !role_signals.contains(&RoleSignal::ConsumerDecorator) {
                                role_signals.push(RoleSignal::ConsumerDecorator);
                            }
                            if let Some(lit) = first_quoted_literal(dec_txt)
                                && let Some(rk) = normalize_rpc_or_topic_key(&lit)
                            {
                                contracts.push(ContractRecord {
                                    key: rk,
                                    polarity: ContractPolarity::Consumer,
                                });
                            }
                        }
                        collect_python_expr_refs(
                            child,
                            source,
                            &mut role_signals,
                            &mut contracts,
                            &mut local_var_types,
                            &mut references,
                        );
                    }
                }
            }
            if let Some(params) = def_node.child_by_field_name("parameters") {
                collect_python_param_types(params, source, &mut local_var_types, &mut references);
                collect_python_expr_refs(
                    params,
                    source,
                    &mut role_signals,
                    &mut contracts,
                    &mut local_var_types,
                    &mut references,
                );
            }
            if let Some(ret) = def_node.child_by_field_name("return_type") {
                let ret_raw = node_text(ret, source).trim_start_matches("->").trim();
                let ty_name = ret_raw.split('[').next().unwrap_or(ret_raw).trim();
                if !ty_name.is_empty() && !is_python_builtin(ty_name) {
                    references.push(RawReference::SymbolRef {
                        name: ty_name.to_string(),
                    });
                }
            }
            if let Some(body) = body_node {
                collect_python_expr_refs(
                    body,
                    source,
                    &mut role_signals,
                    &mut contracts,
                    &mut local_var_types,
                    &mut references,
                );
            }
            contracts.sort();
            contracts.dedup();

            let docstring = extract_python_body_docstring(body_node, source);
            out.push(PyEntityItem {
                entity: ExtractedEntity {
                    qualified_name: qualified,
                    visibility: python_visibility(&fn_name),
                    short_name: fn_name,
                    enclosing_type: class_scope.map(ToOwned::to_owned),
                    kind: if is_endpoint {
                        EntityKind::Endpoint
                    } else {
                        EntityKind::Callable
                    },
                    signature: sig,
                    body_digest: blake3_digest(&body_norm),
                    start_line: 1,
                    end_line: 1,
                    doc_summary: docstring,
                    references,
                    local_var_types,
                    role_signals,
                    contracts,
                },
                span: (
                    base_offset + outer.start_byte(),
                    base_offset + outer.end_byte(),
                ),
                is_overload,
            });
        }
        _ => {}
    }
}

fn collect_python_param_types(
    params: Node<'_>,
    source: &str,
    local_var_types: &mut Vec<(String, String)>,
    references: &mut Vec<RawReference>,
) {
    let mut cursor = params.walk();
    for child in params.children(&mut cursor) {
        if matches!(child.kind(), "typed_parameter" | "typed_default_parameter") {
            let raw = node_text(child, source);
            if let Some((var_part, rest)) = raw.split_once(':') {
                let var_name = var_part.trim();
                let ty_part = rest.split('=').next().unwrap_or(rest).trim();
                let ty_name = ty_part.split('[').next().unwrap_or(ty_part).trim();
                if !var_name.is_empty() && !ty_name.is_empty() && !is_python_builtin(ty_name) {
                    local_var_types.push((var_name.to_string(), ty_name.to_string()));
                    references.push(RawReference::SymbolRef {
                        name: ty_name.to_string(),
                    });
                }
            }
        }
    }
}

fn collect_python_expr_refs(
    node: Node<'_>,
    source: &str,
    role_signals: &mut Vec<RoleSignal>,
    contracts: &mut Vec<ContractRecord>,
    local_var_types: &mut Vec<(String, String)>,
    references: &mut Vec<RawReference>,
) {
    match node.kind() {
        "string" => {
            let raw_lit = node_text(node, source);
            let sql_contracts = extract_embedded_sql_contracts(raw_lit);
            if !sql_contracts.is_empty() {
                if !role_signals.contains(&RoleSignal::EmbeddedSqlQuery) {
                    role_signals.push(RoleSignal::EmbeddedSqlQuery);
                }
                contracts.extend(sql_contracts);
            }
        }
        "assignment" => {
            if let Some(lhs) = node.child_by_field_name("left")
                && let Some(rhs) = node.child_by_field_name("right")
                && lhs.kind() == "identifier"
                && rhs.kind() == "call"
                && let Some(fn_node) = rhs.child_by_field_name("function")
                && fn_node.kind() == "identifier"
            {
                let var_name = node_text(lhs, source).trim();
                let ctor_name = node_text(fn_node, source).trim();
                if !var_name.is_empty()
                    && ctor_name
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_uppercase())
                    && !is_python_builtin(ctor_name)
                {
                    local_var_types.push((var_name.to_string(), ctor_name.to_string()));
                }
            }
        }
        "call" => {
            let args_opt = node.child_by_field_name("arguments");
            if let Some(func) = node.child_by_field_name("function") {
                match func.kind() {
                    "identifier" => {
                        let name = node_text(func, source).trim();
                        if !name.is_empty() && !is_python_builtin(name) {
                            references.push(RawReference::DirectCall {
                                name: name.to_string(),
                            });
                        }
                    }
                    "attribute" => {
                        if let Some(obj) = func.child_by_field_name("object")
                            && let Some(attr) = func.child_by_field_name("attribute")
                        {
                            let obj_raw = node_text(obj, source).trim();
                            let base = if obj_raw == "self" || obj_raw == "cls" {
                                "self"
                            } else {
                                obj_raw
                                    .trim_start_matches("self.")
                                    .split(['.', '(', '['])
                                    .next()
                                    .unwrap_or(obj_raw)
                                    .trim()
                            };
                            let member = node_text(attr, source).trim();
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
                                        || base_lower == "bp";
                                    if !is_router
                                        && matches!(
                                            member,
                                            "get" | "post" | "put" | "delete" | "patch" | "request"
                                        )
                                        && let Some(http_key) = normalize_http_route_template(&lit)
                                    {
                                        contracts.push(ContractRecord {
                                            key: http_key,
                                            polarity: ContractPolarity::Consumer,
                                        });
                                    } else if matches!(member, "call" | "invoke" | "unary" | "rpc")
                                        && let Some(rpc_key) = normalize_rpc_or_topic_key(&lit)
                                    {
                                        contracts.push(ContractRecord {
                                            key: rpc_key,
                                            polarity: ContractPolarity::Consumer,
                                        });
                                    } else if matches!(
                                        member,
                                        "publish" | "produce" | "emit" | "send" | "send_task"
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
        collect_python_expr_refs(
            child,
            source,
            role_signals,
            contracts,
            local_var_types,
            references,
        );
    }
}

fn extract_python_body_docstring(body_node: Option<Node<'_>>, source: &str) -> Option<String> {
    let body = body_node?;
    let mut cursor = body.walk();
    let first = body.named_children(&mut cursor).next()?;
    if first.kind() != "expression_statement" {
        return None;
    }
    let mut stmt_cursor = first.walk();
    let mut children = first.named_children(&mut stmt_cursor);
    let str_node = children.next()?;
    if str_node.kind() != "string" || children.next().is_some() {
        return None;
    }
    clean_python_docstring(node_text(str_node, source))
}

fn is_python_overload_decorator(dec: &str) -> bool {
    let body = dec.trim_start_matches('@').trim();
    let head = body.split('(').next().unwrap_or(body).trim();
    let leaf = head.rsplit('.').next().unwrap_or(head).trim();
    leaf == "overload"
}

fn finalize_python_entities(
    items: Vec<PyEntityItem>,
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

    let mut drop_indices = BTreeSet::new();
    for (base_qname, indices) in groups {
        if indices.len() <= 1 {
            continue;
        }
        let concrete_indices: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&idx| !deduped[idx].is_overload)
            .collect();

        if !concrete_indices.is_empty() {
            // Skip `@overload` stubs when a concrete implementation exists; keep the concrete impl
            // under its canonical qualified name so outbound calls and bodyDigest survive intact.
            for &idx in &indices {
                if deduped[idx].is_overload {
                    drop_indices.insert(idx);
                }
            }
            for &idx in concrete_indices.iter().skip(1) {
                drop_indices.insert(idx);
            }
        } else {
            let mut used_names = BTreeSet::new();
            for (pos, &idx) in indices.iter().enumerate() {
                let pkey = extract_python_sig_param_disambiguator(&deduped[idx].entity.signature);
                let mut candidate = disambiguated_qualified_symbol(&base_qname, Some(&pkey));
                if !used_names.insert(candidate.clone()) {
                    candidate =
                        disambiguated_qualified_symbol(&base_qname, Some(&format!("{pkey}#{pos}")));
                    used_names.insert(candidate.clone());
                }
                deduped[idx].entity.qualified_name = candidate;
            }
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

fn extract_python_sig_param_disambiguator(signature: &str) -> String {
    let Some(def_pos) = signature.find("def ") else {
        return String::new();
    };
    let after_def = &signature[def_pos + 4..];
    let Some(open) = after_def.find('(') else {
        return String::new();
    };
    let rest = &after_def[open + 1..];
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
            '(' | '[' | '{' => p_depth += 1,
            ')' | ']' | '}' => p_depth = p_depth.saturating_sub(1),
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
        .filter(|p| !p.is_empty() && !matches!(*p, "self" | "cls" | "/" | "*"))
        .map(|p| {
            let mut colon_pos = None;
            let mut d = 0usize;
            for (i, c) in p.char_indices() {
                match c {
                    '(' | '[' | '{' => d += 1,
                    ')' | ']' | '}' => d = d.saturating_sub(1),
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

fn is_python_http_decorator(dec: &str) -> bool {
    let body = dec.trim_start_matches('@').trim();
    let call_head = body.split('(').next().unwrap_or(body).trim();
    if matches!(call_head, "api_view" | "route") {
        return true;
    }
    if let Some((_receiver, verb)) = call_head.rsplit_once('.') {
        return matches!(
            verb,
            "get" | "post" | "put" | "delete" | "patch" | "route" | "websocket"
        ) && body.contains('(');
    }
    false
}

fn is_python_rpc_decorator(dec: &str) -> bool {
    let body = dec.trim_start_matches('@').trim();
    let head = body.split('(').next().unwrap_or(body).trim();
    let leaf = head.rsplit('.').next().unwrap_or(head).trim();
    matches!(leaf, "rpc_method" | "grpc_method" | "rpc" | "procedure")
}

fn is_python_consumer_decorator(dec: &str) -> bool {
    let body = dec.trim_start_matches('@').trim();
    let head = body.split('(').next().unwrap_or(body).trim();
    let leaf = head.rsplit('.').next().unwrap_or(head).trim();
    matches!(
        leaf,
        "shared_task" | "task" | "consumer" | "subscriber" | "event_handler" | "on_event"
    )
}

fn is_python_builtin(name: &str) -> bool {
    matches!(
        name,
        "int"
            | "str"
            | "float"
            | "bool"
            | "bytes"
            | "list"
            | "dict"
            | "set"
            | "tuple"
            | "Any"
            | "Optional"
            | "Union"
            | "List"
            | "Dict"
            | "Set"
            | "Tuple"
            | "Callable"
            | "None"
            | "object"
            | "Exception"
            | "ValueError"
            | "TypeError"
            | "RuntimeError"
            | "len"
            | "print"
            | "range"
            | "enumerate"
            | "zip"
            | "isinstance"
            | "super"
    )
}

fn python_visibility(name: &str) -> Visibility {
    if name.starts_with('_') {
        Visibility::Private
    } else {
        Visibility::Public
    }
}

fn resync_python_errored_siblings(
    root: Node<'_>,
    source: &str,
    base_offset: usize,
    lang: &Language,
    imports: &mut Vec<RawImport>,
    entities: &mut Vec<PyEntityItem>,
) {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if !child.has_error() {
            continue;
        }
        let slice = node_text(child, source);
        if let Some(rel_off) = find_next_top_level_decl_offset(slice, FileKind::Python) {
            let suffix = &slice[rel_off..];
            let next_base = base_offset + child.start_byte() + rel_off;
            let mut parser = Parser::new();
            let _ = parser.set_language(lang);
            if let Some(sub_tree) = parser.parse(suffix, None) {
                let sub_root = sub_tree.root_node();
                let sub_index =
                    collect_bundled_query_index(bundled_python_query(), sub_root, suffix);
                collect_python_items(
                    sub_root, suffix, next_base, None, &sub_index, imports, entities,
                );
                if sub_root.has_error() {
                    resync_python_errored_siblings(
                        sub_root, suffix, next_base, lang, imports, entities,
                    );
                }
            }
        }
    }
}
