use tree_sitter::{Language, Node, Parser, Query};

use crate::contracts::{
    extract_embedded_sql_contracts, first_quoted_literal, normalize_http_route_template,
    normalize_rpc_or_topic_key,
};
use crate::languages::queries::{
    apply_custom_scm_queries, bundled_python_query, run_bundled_query,
};
use crate::languages::{
    blake3_digest, find_next_top_level_decl_offset, node_text, normalize_code_fragment,
};
use crate::model::{
    ContractPolarity, ContractRecord, EntityKind, ExtractedEntity, ExtractedFile, FileKind,
    RawImport, RawReference, RoleSignal, Visibility,
};

struct PyEntityItem {
    entity: ExtractedEntity,
    span: (usize, usize),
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
            imports: Vec::new(),
            entities: Vec::new(),
            manifest: None,
        };
    };

    let root = tree.root_node();
    let has_parse_error = root.has_error();
    let _ = run_bundled_query(bundled_python_query(), root, source);
    let mut imports = Vec::new();
    let mut items = Vec::new();
    collect_python_items(root, source, 0, None, &mut imports, &mut items);
    if has_parse_error {
        resync_python_errored_siblings(root, source, 0, &lang, &mut imports, &mut items);
    }
    let mut seen = std::collections::BTreeSet::new();
    items.retain(|item| seen.insert(item.entity.qualified_name.clone()));

    let mut spans = Vec::with_capacity(items.len());
    let mut entities = Vec::with_capacity(items.len());
    for item in items {
        spans.push(item.span);
        entities.push(item.entity);
    }
    apply_custom_scm_queries(custom_queries, root, source, &spans, &mut entities);

    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::Python,
        has_parse_error,
        module_signature: format!("module {repo_rel_path}"),
        module_body_digest: blake3_digest(&normalize_code_fragment(source, FileKind::Python)),
        imports,
        entities,
        manifest: None,
    }
}

fn collect_python_items(
    parent: Node<'_>,
    source: &str,
    base_offset: usize,
    class_scope: Option<&str>,
    imports: &mut Vec<RawImport>,
    out: &mut Vec<PyEntityItem>,
) {
    let mut cursor = parent.walk();
    for child in parent.children(&mut cursor) {
        match child.kind() {
            "import_statement" => {
                parse_python_import_statement(node_text(child, source), imports);
            }
            "import_from_statement" => {
                parse_python_import_from_statement(node_text(child, source), imports);
            }
            "decorated_definition" => {
                if let Some(def_node) = child.child_by_field_name("definition") {
                    extract_python_definition(
                        def_node,
                        Some(child),
                        source,
                        base_offset,
                        class_scope,
                        imports,
                        out,
                    );
                }
            }
            "class_definition" | "function_definition" => {
                let body_node = child.child_by_field_name("body");
                if !(child.has_error() && body_node.is_none()) {
                    extract_python_definition(
                        child,
                        None,
                        source,
                        base_offset,
                        class_scope,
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
                                imports,
                                out,
                            );
                        }
                    }
                }
            }
            _ if child.has_error() => {
                collect_python_items(child, source, base_offset, class_scope, imports, out);
            }
            _ => {}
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

fn extract_python_definition(
    def_node: Node<'_>,
    decorated_outer: Option<Node<'_>>,
    source: &str,
    base_offset: usize,
    class_scope: Option<&str>,
    imports: &mut Vec<RawImport>,
    out: &mut Vec<PyEntityItem>,
) {
    let outer = decorated_outer.unwrap_or(def_node);
    match def_node.kind() {
        "class_definition" => {
            let Some(name_node) = def_node.child_by_field_name("name") else {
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

            out.push(PyEntityItem {
                entity: ExtractedEntity {
                    qualified_name: qualified.clone(),
                    visibility: python_visibility(&class_name),
                    short_name: class_name,
                    enclosing_type: class_scope.map(ToOwned::to_owned),
                    kind: EntityKind::TypeDefinition,
                    signature: sig,
                    body_digest: blake3_digest(&body_norm),
                    references: class_refs,
                    local_var_types: Vec::new(),
                    role_signals: Vec::new(),
                    contracts: Vec::new(),
                },
                span: (
                    base_offset + outer.start_byte(),
                    base_offset + outer.end_byte(),
                ),
            });

            if let Some(body) = body_node {
                collect_python_items(body, source, base_offset, Some(&qualified), imports, out);
            }
        }
        "function_definition" => {
            let Some(name_node) = def_node.child_by_field_name("name") else {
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
            if let Some(dec) = decorated_outer {
                let mut d_cursor = dec.walk();
                for child in dec.children(&mut d_cursor) {
                    if child.kind() == "decorator" {
                        let dec_txt = node_text(child, source).trim();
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
                    references,
                    local_var_types,
                    role_signals,
                    contracts,
                },
                span: (
                    base_offset + outer.start_byte(),
                    base_offset + outer.end_byte(),
                ),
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
                                            "get"
                                                | "post"
                                                | "put"
                                                | "delete"
                                                | "patch"
                                                | "request"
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
                collect_python_items(sub_root, suffix, next_base, None, imports, entities);
                if sub_root.has_error() {
                    resync_python_errored_siblings(
                        sub_root,
                        suffix,
                        next_base,
                        lang,
                        imports,
                        entities,
                    );
                }
            }
        }
    }
}
