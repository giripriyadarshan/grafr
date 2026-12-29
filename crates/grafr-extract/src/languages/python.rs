use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::disambiguated_qualified_symbol;
use tree_sitter::{Language, Node, Parser, Query};

use crate::contracts::{
    compose_http_route, extract_embedded_sql_contracts, first_quoted_literal, make_http_contract,
    normalize_http_method, normalize_rpc_or_topic_key,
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
    InheritanceKind, RawImport, RawInheritance, RawReExport, RawReference, RoleSignal, RouterMount,
    Visibility,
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
    let is_test_file = crate::walk::is_test_or_fixture_path(repo_rel_path);
    let is_init_py = repo_rel_path == "__init__.py" || repo_rel_path.ends_with("/__init__.py");
    let lang: Language = tree_sitter_python::LANGUAGE.into();
    let mut parser = Parser::new();
    let _ = parser.set_language(&lang);

    let Some(tree) = parser.parse(source, None) else {
        return ExtractedFile {
            repo_rel_path: repo_rel_path.to_string(),
            kind: FileKind::Python,
            has_parse_error: true,
            is_test_file,
            module_signature: format!("module {repo_rel_path}"),
            module_body_digest: blake3_digest(""),
            module_doc_summary: extract_module_doc_comment(source, FileKind::Python),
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
    let query_index = collect_bundled_query_index(bundled_python_query(), root, source);
    let (router_prefixes, router_mounts) = scan_python_routers(root, source);
    let python_all = extract_python_dunder_all(root, source);

    let mut imports = Vec::new();
    let mut items = Vec::new();
    let py_ctx = PyParseCtx {
        source,
        base_offset: 0,
        is_test_file,
        router_prefixes: &router_prefixes,
        query_index: &query_index,
    };
    collect_python_items(root, py_ctx, None, &mut imports, &mut items);
    if has_parse_error {
        resync_python_errored_siblings(
            root,
            source,
            0,
            is_test_file,
            &router_prefixes,
            &lang,
            &mut imports,
            &mut items,
        );
    }

    let mut re_exports = Vec::new();
    if is_init_py || python_all.is_some() {
        for imp in &imports {
            if imp.relative_level == 0 && imp.imported_symbol.is_none() {
                continue;
            }
            if imp.imported_symbol.as_deref() == Some("*") {
                re_exports.push(RawReExport {
                    source_module_spec: imp.module_spec.clone(),
                    relative_level: imp.relative_level,
                    exported_symbol: None,
                    alias: None,
                    is_wildcard: true,
                });
            } else if let Some(ref sym) = imp.imported_symbol {
                let included = python_all
                    .as_ref()
                    .is_none_or(|all| all.iter().any(|a| a == &imp.local_alias || a == sym));
                if included || is_init_py {
                    re_exports.push(RawReExport {
                        source_module_spec: imp.module_spec.clone(),
                        relative_level: imp.relative_level,
                        exported_symbol: Some(sym.clone()),
                        alias: Some(imp.local_alias.clone()),
                        is_wildcard: false,
                    });
                }
            } else if is_init_py && !imp.local_alias.is_empty() {
                re_exports.push(RawReExport {
                    source_module_spec: imp.module_spec.clone(),
                    relative_level: imp.relative_level,
                    exported_symbol: Some("*".to_string()),
                    alias: Some(imp.local_alias.clone()),
                    is_wildcard: false,
                });
            }
        }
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
        is_test_file,
        module_signature: format!("module {repo_rel_path}"),
        module_body_digest: blake3_digest(&normalize_code_fragment(source, FileKind::Python)),
        module_doc_summary: extract_module_doc_comment(source, FileKind::Python),
        line_count: source_line_count(source),
        imports,
        re_exports,
        inheritances: Vec::new(),
        top_level_references: Vec::new(),
        entities,
        manifest: None,
        ts_config: None,
        python_all,
        router_mounts,
    }
}

#[derive(Clone, Copy)]
struct PyParseCtx<'a, 'q, 'tree> {
    source: &'a str,
    base_offset: usize,
    is_test_file: bool,
    router_prefixes: &'a BTreeMap<String, String>,
    query_index: &'a BundledQueryIndex<'q, 'tree>,
}

fn scan_python_routers(
    root: Node<'_>,
    source: &str,
) -> (BTreeMap<String, String>, Vec<RouterMount>) {
    let mut own_prefixes: BTreeMap<String, String> = BTreeMap::new();
    let mut mounts: Vec<(String, String, String)> = Vec::new();
    collect_python_router_defs(root, source, &mut own_prefixes, &mut mounts);

    let mut effective = own_prefixes.clone();
    for _ in 0..4 {
        let mut changed = false;
        for (parent_var, child_var, mount_prefix) in &mounts {
            let parent_base = effective.get(parent_var).map(String::as_str).unwrap_or("");
            let child_own = own_prefixes
                .get(child_var)
                .map(String::as_str)
                .unwrap_or("");
            let combined =
                compose_http_route(&compose_http_route(parent_base, mount_prefix), child_own);
            let entry = effective.entry(child_var.clone()).or_default();
            if *entry != combined && (!combined.is_empty() && combined != "/") {
                *entry = combined;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let router_mounts = mounts
        .into_iter()
        .map(|(parent_var, child_var, mount_prefix)| {
            let parent_base = effective.get(&parent_var).map(String::as_str).unwrap_or("");
            let full_prefix = compose_http_route(parent_base, &mount_prefix);
            RouterMount {
                router_ident: child_var,
                prefix: full_prefix,
            }
        })
        .collect();

    (effective, router_mounts)
}

fn collect_python_router_defs(
    node: Node<'_>,
    source: &str,
    own_prefixes: &mut BTreeMap<String, String>,
    mounts: &mut Vec<(String, String, String)>,
) {
    match node.kind() {
        "assignment" => {
            if let Some(lhs) = node.child_by_field_name("left")
                && let Some(rhs) = node.child_by_field_name("right")
                && lhs.kind() == "identifier"
                && rhs.kind() == "call"
                && let Some(fn_node) = rhs.child_by_field_name("function")
            {
                let var_name = node_text(lhs, source).trim();
                let fn_name = node_text(fn_node, source).trim();
                let fn_leaf = fn_name.rsplit('.').next().unwrap_or(fn_name);
                if matches!(fn_leaf, "APIRouter" | "Blueprint")
                    && let Some(args) = rhs.child_by_field_name("arguments")
                    && let Some(prefix) =
                        extract_python_kwarg_literal(args, source, &["prefix", "url_prefix"])
                {
                    own_prefixes.insert(var_name.to_string(), prefix);
                }
            }
        }
        "call" => {
            if let Some(func) = node.child_by_field_name("function")
                && func.kind() == "attribute"
                && let Some(obj) = func.child_by_field_name("object")
                && let Some(attr) = func.child_by_field_name("attribute")
            {
                let parent_var = node_text(obj, source).trim();
                let method = node_text(attr, source).trim();
                if matches!(method, "include_router" | "register_blueprint")
                    && let Some(args) = node.child_by_field_name("arguments")
                {
                    let mut child_var: Option<String> = None;
                    let mut a_cursor = args.walk();
                    for arg in args.named_children(&mut a_cursor) {
                        if matches!(arg.kind(), "identifier" | "attribute") && child_var.is_none() {
                            child_var = Some(node_text(arg, source).trim().to_string());
                        }
                    }
                    let prefix =
                        extract_python_kwarg_literal(args, source, &["prefix", "url_prefix"])
                            .unwrap_or_default();
                    if let Some(cv) = child_var {
                        mounts.push((parent_var.to_string(), cv, prefix));
                    }
                }
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_python_router_defs(child, source, own_prefixes, mounts);
    }
}

fn extract_python_kwarg_literal(args: Node<'_>, source: &str, keys: &[&str]) -> Option<String> {
    let mut cursor = args.walk();
    for child in args.named_children(&mut cursor) {
        if child.kind() == "keyword_argument"
            && let Some(name_node) = child.child_by_field_name("name")
            && let Some(val_node) = child.child_by_field_name("value")
        {
            let name = node_text(name_node, source).trim();
            if keys.contains(&name) {
                return first_quoted_literal(node_text(val_node, source));
            }
        }
    }
    None
}

fn extract_python_dunder_all(root: Node<'_>, source: &str) -> Option<Vec<String>> {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        let assign = if child.kind() == "expression_statement" {
            let mut c2 = child.walk();
            child
                .named_children(&mut c2)
                .find(|n| n.kind() == "assignment")
        } else if child.kind() == "assignment" {
            Some(child)
        } else {
            None
        };
        if let Some(a) = assign
            && let Some(lhs) = a.child_by_field_name("left")
            && node_text(lhs, source).trim() == "__all__"
            && let Some(rhs) = a.child_by_field_name("right")
            && matches!(rhs.kind(), "list" | "tuple" | "set")
        {
            let mut items = Vec::new();
            let mut el_cursor = rhs.walk();
            for el in rhs.named_children(&mut el_cursor) {
                if el.kind() == "string"
                    && let Some(lit) = first_quoted_literal(node_text(el, source))
                {
                    items.push(lit);
                }
            }
            return Some(items);
        }
    }
    None
}

fn collect_python_items<'tree>(
    parent: Node<'tree>,
    ctx: PyParseCtx<'_, '_, 'tree>,
    class_scope: Option<&str>,
    imports: &mut Vec<RawImport>,
    out: &mut Vec<PyEntityItem>,
) {
    let PyParseCtx {
        source,
        query_index,
        ..
    } = ctx;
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
                            ctx,
                            class_scope,
                            imports,
                            out,
                        );
                        if def_node.kind() == "function_definition" && def_node.has_error() {
                            let mut sub_cursor = def_node.walk();
                            for sub in def_node.children(&mut sub_cursor) {
                                if sub.has_error() {
                                    collect_python_items(sub, ctx, class_scope, imports, out);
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
                            ctx,
                            class_scope,
                            imports,
                            out,
                        );
                    }
                    if child.kind() == "function_definition" && child.has_error() {
                        let mut sub_cursor = child.walk();
                        for sub in child.children(&mut sub_cursor) {
                            if sub.has_error() {
                                collect_python_items(sub, ctx, class_scope, imports, out);
                            }
                        }
                    }
                }
                _ => {}
            }
        } else if child.has_error() {
            collect_python_items(child, ctx, class_scope, imports, out);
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
    ctx: PyParseCtx<'_, '_, 'tree>,
    class_scope: Option<&str>,
    imports: &mut Vec<RawImport>,
    out: &mut Vec<PyEntityItem>,
) {
    let PyParseCtx {
        source,
        base_offset,
        is_test_file,
        router_prefixes,
        ..
    } = ctx;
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
            let mut inheritances = Vec::new();
            if let Some(superclasses) = def_node.child_by_field_name("superclasses") {
                let mut sc_cursor = superclasses.walk();
                for sc in superclasses.named_children(&mut sc_cursor) {
                    match sc.kind() {
                        "identifier" => {
                            let base_cls = node_text(sc, source).trim();
                            if !base_cls.is_empty() && !is_python_builtin(base_cls) {
                                class_refs.push(RawReference::SymbolRef {
                                    name: base_cls.to_string(),
                                });
                                inheritances.push(RawInheritance {
                                    child_qname: qualified.clone(),
                                    target_name: base_cls.to_string(),
                                    kind: InheritanceKind::Extends,
                                });
                            }
                        }
                        "attribute" => {
                            let full = node_text(sc, source).trim();
                            if let Some((base, member)) = full.rsplit_once('.')
                                && !base.is_empty()
                                && !member.is_empty()
                            {
                                class_refs.push(RawReference::QualifiedTypeRef {
                                    base: base.to_string(),
                                    member: member.to_string(),
                                });
                                inheritances.push(RawInheritance {
                                    child_qname: qualified.clone(),
                                    target_name: full.to_string(),
                                    kind: InheritanceKind::Extends,
                                });
                            }
                        }
                        "subscript" => {
                            if let Some(val) = sc.child_by_field_name("value") {
                                let base_cls = node_text(val, source).trim();
                                if !base_cls.is_empty()
                                    && base_cls != "Generic"
                                    && !is_python_builtin(base_cls)
                                {
                                    inheritances.push(RawInheritance {
                                        child_qname: qualified.clone(),
                                        target_name: base_cls.to_string(),
                                        kind: InheritanceKind::Extends,
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }

            let is_test_cls = is_test_file || class_name.starts_with("Test");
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
                    inheritances,
                    is_test_entity: is_test_cls,
                },
                span: (
                    base_offset + outer.start_byte(),
                    base_offset + outer.end_byte(),
                ),
                is_overload: false,
            });

            if let Some(body) = body_node {
                collect_python_items(body, ctx, Some(&qualified), imports, out);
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
                            if let Some(lit) = first_quoted_literal(dec_txt) {
                                let receiver = extract_python_decorator_receiver(dec_txt);
                                let prefix = receiver
                                    .as_deref()
                                    .and_then(|r| router_prefixes.get(r))
                                    .map(String::as_str)
                                    .unwrap_or("");
                                let full_route = compose_http_route(prefix, &lit);
                                let methods = extract_python_decorator_methods(dec_txt);
                                if methods.is_empty() {
                                    if let Some(rec) = make_http_contract(
                                        None,
                                        &full_route,
                                        ContractPolarity::Provider,
                                    ) {
                                        contracts.push(rec);
                                    }
                                } else {
                                    for m in methods {
                                        if let Some(rec) = make_http_contract(
                                            Some(&m),
                                            &full_route,
                                            ContractPolarity::Provider,
                                        ) {
                                            contracts.push(rec);
                                        }
                                    }
                                }
                            }
                        } else if is_python_rpc_decorator(dec_txt) {
                            if let Some(lit) = first_quoted_literal(dec_txt)
                                && let Some(rk) = normalize_rpc_or_topic_key(&lit)
                            {
                                contracts.push(ContractRecord {
                                    key: rk,
                                    polarity: ContractPolarity::Provider,
                                    http_method: None,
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
                                    http_method: None,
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

            let is_test_fn = is_test_file
                || fn_name.starts_with("test_")
                || class_scope.is_some_and(|c| c.starts_with("Test"));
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
                    inheritances: Vec::new(),
                    is_test_entity: is_test_fn,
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

fn extract_python_decorator_receiver(dec: &str) -> Option<String> {
    let body = dec.trim_start_matches('@').trim();
    let call_head = body.split('(').next().unwrap_or(body).trim();
    let (receiver, _) = call_head.rsplit_once('.')?;
    Some(receiver.trim().to_string())
}

fn extract_python_decorator_methods(dec: &str) -> Vec<String> {
    let body = dec.trim_start_matches('@').trim();
    let call_head = body.split('(').next().unwrap_or(body).trim();
    if let Some((_, verb)) = call_head.rsplit_once('.')
        && let Some(m) = normalize_http_method(verb)
    {
        return vec![m];
    }
    if let Some(pos) = body.find("methods") {
        let after = &body[pos + "methods".len()..];
        if let Some(eq_pos) = after.find('=')
            && let Some(open) = after[eq_pos..].find(['[', '('])
        {
            let slice = &after[eq_pos + open + 1..];
            let close = slice.find([']', ')']).unwrap_or(slice.len());
            let mut out = Vec::new();
            for item in slice[..close].split(',') {
                if let Some(m) = normalize_http_method(item)
                    && !out.contains(&m)
                {
                    out.push(m);
                }
            }
            return out;
        }
    }
    Vec::new()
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
                                        && let Some(rec) = make_http_contract(
                                            normalize_http_method(member).as_deref(),
                                            &lit,
                                            ContractPolarity::Consumer,
                                        )
                                    {
                                        contracts.push(rec);
                                    } else if matches!(member, "call" | "invoke" | "unary" | "rpc")
                                        && let Some(rpc_key) = normalize_rpc_or_topic_key(&lit)
                                    {
                                        contracts.push(ContractRecord {
                                            key: rpc_key,
                                            polarity: ContractPolarity::Consumer,
                                            http_method: None,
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
                                            http_method: None,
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

#[allow(clippy::too_many_arguments)]
fn resync_python_errored_siblings(
    root: Node<'_>,
    source: &str,
    base_offset: usize,
    is_test_file: bool,
    router_prefixes: &BTreeMap<String, String>,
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
                let sub_ctx = PyParseCtx {
                    source: suffix,
                    base_offset: next_base,
                    is_test_file,
                    router_prefixes,
                    query_index: &sub_index,
                };
                collect_python_items(sub_root, sub_ctx, None, imports, entities);
                if sub_root.has_error() {
                    resync_python_errored_siblings(
                        sub_root,
                        suffix,
                        next_base,
                        is_test_file,
                        router_prefixes,
                        lang,
                        imports,
                        entities,
                    );
                }
            }
        }
    }
}
