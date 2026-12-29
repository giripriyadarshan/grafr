use std::collections::BTreeSet;
use std::sync::OnceLock;

use tree_sitter::{Language, Node, Parser, Query};

use crate::contracts::{
    compose_http_route, extract_embedded_sql_contracts, first_quoted_literal, make_http_contract,
    normalize_http_method, normalize_rpc_or_topic_key, unquote_any,
};
use crate::languages::queries::{
    BundledQueryIndex, apply_custom_scm_queries, collect_bundled_query_index,
};
use crate::languages::{
    blake3_digest, byte_span_to_lines, clean_doc_summary, node_text, normalize_code_fragment,
    source_line_count,
};
use crate::model::{
    ContractPolarity, ContractRecord, EntityKind, ExtractedEntity, ExtractedFile, FileKind,
    InheritanceKind, ManifestInfo, RawImport, RawInheritance, RawReference, RoleSignal, Visibility,
};

const PHP_SCM: &str = include_str!("../../queries/php.scm");

pub fn bundled_php_query() -> &'static Query {
    static QUERY: OnceLock<Query> = OnceLock::new();
    QUERY.get_or_init(|| {
        let lang: Language = tree_sitter_php::LANGUAGE_PHP.into();
        Query::new(&lang, PHP_SCM).expect("valid bundled queries/php.scm")
    })
}

#[derive(Default)]
struct PhpCollectAcc {
    imports: Vec<RawImport>,
    items: Vec<PhpEntityItem>,
    top_level_refs: Vec<RawReference>,
    active_namespace: String,
}

struct PhpEntityItem {
    entity: ExtractedEntity,
    span: (usize, usize),
}

/// Public Pass-1 entrypoint for PHP source files.
pub fn extract_php_file(repo_rel_path: &str, source: &str) -> ExtractedFile {
    extract_php_with_queries(repo_rel_path, source, &[])
}

/// Alias matching `extract_<lang>` naming in sibling language modules.
pub fn extract_php(repo_rel_path: &str, source: &str) -> ExtractedFile {
    extract_php_file(repo_rel_path, source)
}

/// Pass-1 PHP extractor supporting custom `.grafr/queries/php.scm` overrides.
pub fn extract_php_with_queries(
    repo_rel_path: &str,
    source: &str,
    custom_queries: &[Query],
) -> ExtractedFile {
    let is_test_file = is_php_test_path(repo_rel_path);
    let lang: Language = tree_sitter_php::LANGUAGE_PHP.into();
    let mut parser = Parser::new();
    let _ = parser.set_language(&lang);

    let Some(tree) = parser.parse(source, None) else {
        return ExtractedFile {
            repo_rel_path: repo_rel_path.to_string(),
            kind: FileKind::Php,
            has_parse_error: true,
            is_test_file,
            module_signature: format!("module {repo_rel_path}"),
            module_body_digest: blake3_digest(""),
            module_doc_summary: extract_php_module_doc(source),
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
    let query_index = collect_bundled_query_index(bundled_php_query(), root, source);
    let mut acc = PhpCollectAcc::default();

    collect_php_items(root, source, 0, "", is_test_file, &query_index, &mut acc);

    if has_parse_error {
        resync_php_errored_siblings(root, source, 0, is_test_file, &lang, &mut acc);
    }

    // Scan Laravel routes (`Route::get/post/...`, `Route::prefix(...)->group(...)`)
    scan_laravel_routes(root, source, 0, "", is_test_file, &mut acc);

    let (mut entities, spans) = finalize_php_entities(acc.items);
    for (ent, span) in entities.iter_mut().zip(spans.iter().copied()) {
        let (start_line, end_line) = byte_span_to_lines(source, span);
        ent.start_line = start_line;
        ent.end_line = end_line;
        if ent.doc_summary.is_none() {
            ent.doc_summary = extract_php_doc_summary(source, span.0);
        }
        ent.contracts.sort();
        ent.contracts.dedup();
    }

    apply_custom_scm_queries(custom_queries, root, source, &spans, &mut entities);

    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::Php,
        has_parse_error,
        is_test_file,
        module_signature: format!("module {repo_rel_path}"),
        module_body_digest: blake3_digest(&normalize_code_fragment(source, FileKind::Php)),
        module_doc_summary: extract_php_module_doc(source),
        line_count: source_line_count(source),
        imports: acc.imports,
        re_exports: Vec::new(),
        inheritances: Vec::new(),
        top_level_references: acc.top_level_refs,
        entities,
        manifest: None,
        ts_config: None,
        python_all: None,
        router_mounts: Vec::new(),
    }
}

fn is_php_test_path(repo_rel_path: &str) -> bool {
    crate::walk::is_test_or_fixture_path(repo_rel_path)
}

/// Parses `composer.json` (`require`, `require-dev`, `autoload.psr-4`, `autoload-dev.psr-4`).
pub fn parse_composer_json(source: &str) -> (bool, Option<ManifestInfo>) {
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(source) else {
        return (true, None);
    };

    let package_name = doc
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let mut deps = Vec::new();
    for section in ["require", "require-dev"] {
        if let Some(obj) = doc.get(section).and_then(serde_json::Value::as_object) {
            for pkg in obj.keys() {
                if pkg == "php"
                    || pkg.starts_with("ext-")
                    || pkg.starts_with("lib-")
                    || pkg == "composer-plugin-api"
                    || pkg == "composer-runtime-api"
                {
                    continue;
                }
                deps.push(pkg.clone());
            }
        }
    }
    deps.sort();
    deps.dedup();

    let mut psr4_autoload: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for section in ["autoload", "autoload-dev"] {
        if let Some(psr4) = doc
            .get(section)
            .and_then(|s| s.get("psr-4"))
            .and_then(serde_json::Value::as_object)
        {
            for (ns_prefix, dir_val) in psr4 {
                let entry = psr4_autoload.entry(ns_prefix.clone()).or_default();
                match dir_val {
                    serde_json::Value::String(s) => {
                        let t = s.trim().to_string();
                        if !entry.contains(&t) {
                            entry.push(t);
                        }
                    }
                    serde_json::Value::Array(arr) => {
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                let t = s.trim().to_string();
                                if !entry.contains(&t) {
                                    entry.push(t);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    (
        false,
        Some(ManifestInfo {
            ecosystem: "composer".to_string(),
            package_name,
            external_packages: deps,
            psr4_autoload,
            ..ManifestInfo::default()
        }),
    )
}

#[allow(clippy::too_many_arguments)]
fn collect_php_items<'tree>(
    parent: Node<'tree>,
    source: &str,
    base_offset: usize,
    ns_prefix: &str,
    is_test_file: bool,
    query_index: &BundledQueryIndex<'_, 'tree>,
    acc: &mut PhpCollectAcc,
) {
    let mut active_ns = ns_prefix.to_string();
    let mut cursor = parent.walk();

    for child in parent.children(&mut cursor) {
        if let Some(qmatch) = query_index.match_for_node(child) {
            match qmatch.tag {
                "namespace" => {
                    let ns_name = qmatch
                        .sub_capture("ns_name")
                        .or_else(|| child.child_by_field_name("name"))
                        .map(|n| node_text(n, source).trim().trim_matches('\\').to_string())
                        .unwrap_or_default();
                    if let Some(body) = child.child_by_field_name("body") {
                        collect_php_items(
                            body,
                            source,
                            base_offset,
                            &ns_name,
                            is_test_file,
                            query_index,
                            acc,
                        );
                    } else {
                        active_ns = ns_name.clone();
                        acc.active_namespace = ns_name;
                    }
                    continue;
                }
                "import" => {
                    parse_php_use_declaration(child, source, &mut acc.imports);
                    continue;
                }
                "type_def" => {
                    collect_php_type_def(child, source, base_offset, &active_ns, is_test_file, acc);
                    continue;
                }
                "callable" => {
                    if let Some(item) = extract_php_callable(
                        child,
                        source,
                        base_offset,
                        &active_ns,
                        None,
                        "",
                        &[],
                        is_test_file,
                    ) {
                        acc.items.push(item);
                    }
                    continue;
                }
                _ => {}
            }
        }

        if child.kind() == "expression_statement" {
            let mut sigs = Vec::new();
            let mut contracts = Vec::new();
            let mut vars = Vec::new();
            collect_php_body_refs(
                child,
                source,
                &mut sigs,
                &mut contracts,
                &mut vars,
                &mut acc.top_level_refs,
            );
        }
    }
}

fn collect_php_type_def(
    node: Node<'_>,
    source: &str,
    base_offset: usize,
    ns_prefix: &str,
    is_test_file: bool,
    acc: &mut PhpCollectAcc,
) {
    let Some(name_node) = node.child_by_field_name("name") else {
        return;
    };
    let short_name = node_text(name_node, source).trim().to_string();
    if short_name.is_empty() {
        return;
    }

    let qname = if ns_prefix.is_empty() {
        short_name.clone()
    } else {
        format!("{ns_prefix}\\{short_name}")
    };

    let raw = node_text(node, source);
    let attrs = collect_php_attributes(node, source);
    let is_test_cls = is_test_file || short_name.ends_with("Test") || short_name.ends_with("Tests");

    let mut references = Vec::new();
    let mut inheritances = Vec::new();
    let mut role_signals = Vec::new();
    let contracts = Vec::new();
    let mut class_var_types: Vec<(String, String)> = Vec::new();
    let mut is_eloquent_model = false;

    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        match ch.kind() {
            "base_clause" => {
                let mut bc = ch.walk();
                for base_ch in ch.children(&mut bc) {
                    if !base_ch.is_named() {
                        continue;
                    }
                    let base_name = node_text(base_ch, source).trim().trim_start_matches('\\');
                    if !base_name.is_empty() {
                        let leaf = base_name.rsplit('\\').next().unwrap_or(base_name);
                        if leaf == "Model" || leaf == "Authenticatable" {
                            is_eloquent_model = true;
                        }
                        inheritances.push(RawInheritance {
                            child_qname: qname.clone(),
                            target_name: base_name.to_string(),
                            kind: InheritanceKind::Extends,
                        });
                        references.push(RawReference::SymbolRef {
                            name: base_name.to_string(),
                        });
                    }
                }
            }
            "class_interface_clause" => {
                let mut ic = ch.walk();
                for iface_ch in ch.children(&mut ic) {
                    if !iface_ch.is_named() {
                        continue;
                    }
                    let iface_name = node_text(iface_ch, source).trim().trim_start_matches('\\');
                    if !iface_name.is_empty() {
                        let leaf = iface_name.rsplit('\\').next().unwrap_or(iface_name);
                        if leaf == "ShouldQueue" || leaf == "ShouldDispatchAfterCommit" {
                            role_signals.push(RoleSignal::CustomEventConsumer);
                        }
                        inheritances.push(RawInheritance {
                            child_qname: qname.clone(),
                            target_name: iface_name.to_string(),
                            kind: InheritanceKind::Implements,
                        });
                        references.push(RawReference::SymbolRef {
                            name: iface_name.to_string(),
                        });
                    }
                }
            }
            _ => {}
        }
    }

    // Symfony class-level #[Route('/api/orders')] & Doctrine #[ORM\Table(name: 'orders')]
    let mut class_route_prefix = String::new();
    let mut explicit_table_name: Option<String> = None;
    for attr in &attrs {
        let leaf = attr.name.rsplit('\\').next().unwrap_or(&attr.name);
        if leaf == "Route" {
            if let Some(p) = attr.first_route() {
                class_route_prefix = p;
            }
        } else if leaf == "Table" {
            if let Some(tbl) = attr.named_arg("name").or_else(|| attr.first_positional()) {
                explicit_table_name = Some(tbl);
            }
        } else if leaf == "AsMessageHandler"
            && !role_signals.contains(&RoleSignal::CustomEventConsumer)
        {
            role_signals.push(RoleSignal::CustomEventConsumer);
        }
    }

    if (short_name.ends_with("Repository") || short_name.ends_with("Dao"))
        && !role_signals.contains(&RoleSignal::CustomRepository)
    {
        role_signals.push(RoleSignal::CustomRepository);
    }

    // Scan class body for properties, trait uses, and methods.
    let mut methods: Vec<Node<'_>> = Vec::new();
    if let Some(body) = node.child_by_field_name("body") {
        let mut bc = body.walk();
        for member in body.children(&mut bc) {
            match member.kind() {
                "use_declaration" => {
                    // Trait `use MyTrait;` inside a class
                    let mut uc = member.walk();
                    for u in member.children(&mut uc) {
                        if matches!(u.kind(), "name" | "qualified_name") {
                            let trait_name = node_text(u, source).trim().trim_start_matches('\\');
                            if !trait_name.is_empty() {
                                references.push(RawReference::SymbolRef {
                                    name: trait_name.to_string(),
                                });
                                inheritances.push(RawInheritance {
                                    child_qname: qname.clone(),
                                    target_name: trait_name.to_string(),
                                    kind: InheritanceKind::Implements,
                                });
                            }
                        }
                    }
                }
                "property_declaration" => {
                    let prop_raw = node_text(member, source);
                    if prop_raw.contains("$table")
                        && let Some(tbl) = first_quoted_literal(prop_raw)
                    {
                        explicit_table_name = Some(tbl);
                    }
                    extract_php_property_types(
                        member,
                        source,
                        &mut class_var_types,
                        &mut references,
                    );
                }
                "method_declaration" => {
                    let m_name = member
                        .child_by_field_name("name")
                        .map(|n| node_text(n, source).trim())
                        .unwrap_or("");
                    if m_name == "__construct"
                        && let Some(params) = member.child_by_field_name("parameters")
                    {
                        extract_php_params(params, source, &mut class_var_types, &mut references);
                    }
                    methods.push(member);
                }
                _ => {}
            }
        }
    }

    // Emit DataStore entity for Eloquent Model or Doctrine #[ORM\Table]
    let resolved_table = explicit_table_name.or_else(|| {
        if is_eloquent_model {
            Some(pluralize_snake_case(&short_name))
        } else {
            None
        }
    });
    if let Some(ref tbl) = resolved_table
        && let Some(clean_tbl) = crate::languages::sql::clean_sql_table_identifier(tbl)
    {
        if !role_signals.contains(&RoleSignal::CustomRepository) {
            role_signals.push(RoleSignal::CustomRepository);
        }
        let ds_span = (
            base_offset + node.start_byte(),
            base_offset + node.end_byte(),
        );
        acc.items.push(PhpEntityItem {
            entity: ExtractedEntity {
                qualified_name: format!("table::{clean_tbl}"),
                short_name: clean_tbl.clone(),
                enclosing_type: None,
                kind: EntityKind::DataStore,
                visibility: Visibility::Public,
                signature: format!("CREATE TABLE {clean_tbl}"),
                body_digest: blake3_digest(&clean_tbl),
                start_line: 1,
                end_line: 1,
                doc_summary: None,
                references: Vec::new(),
                local_var_types: Vec::new(),
                role_signals: Vec::new(),
                contracts: vec![ContractRecord {
                    key: format!("sql:{clean_tbl}"),
                    polarity: ContractPolarity::Provider,
                    http_method: None,
                }],
                inheritances: Vec::new(),
                is_test_entity: is_test_cls,
            },
            span: ds_span,
        });
    }

    let sig = php_header_signature(raw);
    let body_digest = blake3_digest(&normalize_code_fragment(raw, FileKind::Php));
    let span = (
        base_offset + node.start_byte(),
        base_offset + node.end_byte(),
    );

    acc.items.push(PhpEntityItem {
        entity: ExtractedEntity {
            qualified_name: qname.clone(),
            short_name: short_name.clone(),
            enclosing_type: None,
            kind: EntityKind::TypeDefinition,
            visibility: Visibility::Public,
            signature: sig,
            body_digest,
            start_line: 1,
            end_line: 1,
            doc_summary: None,
            references,
            local_var_types: class_var_types.clone(),
            role_signals,
            contracts,
            inheritances,
            is_test_entity: is_test_cls,
        },
        span,
    });

    for method in methods {
        if let Some(item) = extract_php_callable(
            method,
            source,
            base_offset,
            ns_prefix,
            Some(&qname),
            &class_route_prefix,
            &class_var_types,
            is_test_cls,
        ) {
            acc.items.push(item);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_php_callable(
    node: Node<'_>,
    source: &str,
    base_offset: usize,
    ns_prefix: &str,
    enclosing_type: Option<&str>,
    class_route_prefix: &str,
    class_var_types: &[(String, String)],
    in_test_class: bool,
) -> Option<PhpEntityItem> {
    let name_node = node.child_by_field_name("name")?;
    let short_name = node_text(name_node, source).trim().to_string();
    if short_name.is_empty() {
        return None;
    }

    let qname = if let Some(enc) = enclosing_type {
        format!("{enc}::{short_name}")
    } else if ns_prefix.is_empty() {
        short_name.clone()
    } else {
        format!("{ns_prefix}\\{short_name}")
    };

    let raw = node_text(node, source);
    let attrs = collect_php_attributes(node, source);
    let vis = php_visibility(node, source);
    let mut local_var_types = class_var_types.to_vec();
    let mut references = Vec::new();
    let mut role_signals = Vec::new();
    let mut contracts = Vec::new();

    if let Some(params) = node.child_by_field_name("parameters") {
        extract_php_params(params, source, &mut local_var_types, &mut references);
    }
    if let Some(ret) = node.child_by_field_name("return_type") {
        collect_php_type_refs(ret, source, &mut references);
    }

    let is_test_method = in_test_class
        || short_name.starts_with("test")
        || attrs.iter().any(|a| {
            let leaf = a.name.rsplit('\\').next().unwrap_or(&a.name);
            leaf == "Test"
        });

    let mut kind = EntityKind::Callable;
    for attr in &attrs {
        let leaf = attr.name.rsplit('\\').next().unwrap_or(&attr.name);
        if leaf == "Route"
            && let Some(route_suffix) = attr.first_route()
        {
            kind = EntityKind::Endpoint;
            if !role_signals.contains(&RoleSignal::HttpEndpoint) {
                role_signals.push(RoleSignal::HttpEndpoint);
            }
            let composed = compose_http_route(class_route_prefix, &route_suffix);
            let methods = attr.methods_list();
            if methods.is_empty() {
                if let Some(rec) = make_http_contract(None, &composed, ContractPolarity::Provider)
                    && !contracts.contains(&rec)
                {
                    contracts.push(rec);
                }
            } else {
                for m in methods {
                    if let Some(rec) =
                        make_http_contract(Some(&m), &composed, ContractPolarity::Provider)
                        && !contracts.contains(&rec)
                    {
                        contracts.push(rec);
                    }
                }
            }
        } else if leaf == "AsMessageHandler"
            && !role_signals.contains(&RoleSignal::CustomEventConsumer)
        {
            role_signals.push(RoleSignal::CustomEventConsumer);
        }
    }

    if let Some(body) = node.child_by_field_name("body") {
        collect_php_body_refs(
            body,
            source,
            &mut role_signals,
            &mut contracts,
            &mut local_var_types,
            &mut references,
        );
    }

    let sig = php_header_signature(raw);
    let body_digest = blake3_digest(&normalize_code_fragment(raw, FileKind::Php));
    let span = (
        base_offset + node.start_byte(),
        base_offset + node.end_byte(),
    );

    Some(PhpEntityItem {
        entity: ExtractedEntity {
            qualified_name: qname,
            short_name,
            enclosing_type: enclosing_type.map(ToOwned::to_owned),
            kind,
            visibility: vis,
            signature: sig,
            body_digest,
            start_line: 1,
            end_line: 1,
            doc_summary: None,
            references,
            local_var_types,
            role_signals,
            contracts,
            inheritances: Vec::new(),
            is_test_entity: is_test_method,
        },
        span,
    })
}

fn collect_php_body_refs(
    node: Node<'_>,
    source: &str,
    role_signals: &mut Vec<RoleSignal>,
    contracts: &mut Vec<ContractRecord>,
    local_var_types: &mut Vec<(String, String)>,
    references: &mut Vec<RawReference>,
) {
    match node.kind() {
        "assignment_expression" => {
            if let Some(lhs) = node.child_by_field_name("left")
                && let Some(rhs) = node.child_by_field_name("right")
                && lhs.kind() == "variable_name"
                && rhs.kind() == "object_creation_expression"
            {
                let vname = node_text(lhs, source).trim().trim_start_matches('$');
                if let Some(ty) = extract_php_new_type(rhs, source) {
                    local_var_types.push((vname.to_string(), ty));
                }
            }
        }
        "object_creation_expression" => {
            if let Some(ty) = extract_php_new_type(node, source) {
                references.push(RawReference::SymbolRef { name: ty.clone() });
                references.push(RawReference::DirectCall { name: ty });
            }
        }
        "function_call_expression" => {
            if let Some(fn_node) = node.child_by_field_name("function") {
                let fn_name = node_text(fn_node, source).trim().trim_start_matches('\\');
                if !fn_name.is_empty() {
                    if matches!(fn_name, "event" | "dispatch" | "broadcast") {
                        if !role_signals.contains(&RoleSignal::MessagingPublishCall) {
                            role_signals.push(RoleSignal::MessagingPublishCall);
                        }
                        if !role_signals.contains(&RoleSignal::CustomEventPublisher) {
                            role_signals.push(RoleSignal::CustomEventPublisher);
                        }
                        if let Some(args) = node.child_by_field_name("arguments")
                            && let Some(ev_name) = extract_php_event_name(args, source)
                            && let Some(rpc_key) =
                                normalize_rpc_or_topic_key(&format!("events.{ev_name}"))
                        {
                            contracts.push(ContractRecord {
                                key: rpc_key,
                                polarity: ContractPolarity::Producer,
                                http_method: None,
                            });
                        }
                    }
                    references.push(RawReference::DirectCall {
                        name: fn_name.to_string(),
                    });
                }
            }
        }
        "member_call_expression" | "nullsafe_member_call_expression" => {
            if let Some(obj) = node.child_by_field_name("object")
                && let Some(mem) = node.child_by_field_name("name")
            {
                let member = node_text(mem, source).trim().to_string();
                let obj_text = node_text(obj, source).trim();
                let base = if obj_text == "$this" {
                    "this".to_string()
                } else if let Some(prop) = obj_text
                    .strip_prefix("$this->")
                    .or_else(|| obj_text.strip_prefix("$this?->"))
                {
                    prop.trim().to_string()
                } else {
                    obj_text.trim_start_matches('$').to_string()
                };

                if matches!(member.as_str(), "save" | "delete" | "update") {
                    if !role_signals.contains(&RoleSignal::CustomRepository) {
                        role_signals.push(RoleSignal::CustomRepository);
                    }
                } else if matches!(member.as_str(), "dispatch" | "publish") {
                    if !role_signals.contains(&RoleSignal::MessagingPublishCall) {
                        role_signals.push(RoleSignal::MessagingPublishCall);
                    }
                    if !role_signals.contains(&RoleSignal::CustomEventPublisher) {
                        role_signals.push(RoleSignal::CustomEventPublisher);
                    }
                }

                if !base.is_empty() && !member.is_empty() {
                    references.push(RawReference::MemberCall {
                        base,
                        member,
                        is_static_path: false,
                    });
                }
            }
        }
        "scoped_call_expression" => {
            if let Some(scope) = node.child_by_field_name("scope")
                && let Some(mem) = node.child_by_field_name("name")
            {
                let base = node_text(scope, source)
                    .trim()
                    .trim_start_matches('\\')
                    .to_string();
                let member = node_text(mem, source).trim().to_string();
                let base_leaf = base.rsplit('\\').next().unwrap_or(&base);

                // Eloquent static DB operations (`Order::create`, `Order::where`, `Order::find`)
                if !matches!(base_leaf, "Route" | "Event" | "Bus" | "DB" | "Http" | "Log") {
                    let pol = match member.as_str() {
                        "create" | "insert" | "updateOrCreate" | "destroy" | "upsert" => {
                            Some(ContractPolarity::Producer)
                        }
                        "where" | "find" | "findOrFail" | "first" | "firstOrFail" | "all"
                        | "get" | "query" => Some(ContractPolarity::Consumer),
                        _ => None,
                    };
                    if let Some(polarity) = pol {
                        if !role_signals.contains(&RoleSignal::CustomRepository) {
                            role_signals.push(RoleSignal::CustomRepository);
                        }
                        contracts.push(ContractRecord {
                            key: format!("sql:{}", pluralize_snake_case(base_leaf)),
                            polarity,
                            http_method: None,
                        });
                    }
                }

                if member == "dispatch" || (base_leaf == "Event" && member == "dispatch") {
                    if !role_signals.contains(&RoleSignal::MessagingPublishCall) {
                        role_signals.push(RoleSignal::MessagingPublishCall);
                    }
                    if !role_signals.contains(&RoleSignal::CustomEventPublisher) {
                        role_signals.push(RoleSignal::CustomEventPublisher);
                    }
                    let ev_name = if base_leaf == "Event" || base_leaf == "Bus" {
                        node.child_by_field_name("arguments")
                            .and_then(|a| extract_php_event_name(a, source))
                            .unwrap_or_else(|| "event".to_string())
                    } else {
                        base_leaf.to_string()
                    };
                    if let Some(rpc_key) = normalize_rpc_or_topic_key(&format!("events.{ev_name}"))
                    {
                        contracts.push(ContractRecord {
                            key: rpc_key,
                            polarity: ContractPolarity::Producer,
                            http_method: None,
                        });
                    }
                } else if base_leaf == "Http"
                    && let Some(http_m) = normalize_http_method(&member)
                    && let Some(args) = node.child_by_field_name("arguments")
                    && let Some(url) = first_quoted_literal(node_text(args, source))
                    && let Some(rec) =
                        make_http_contract(Some(&http_m), &url, ContractPolarity::Consumer)
                {
                    contracts.push(rec);
                }

                if !base.is_empty() && !member.is_empty() {
                    references.push(RawReference::MemberCall {
                        base,
                        member,
                        is_static_path: true,
                    });
                }
            }
        }
        "string" | "encapsed_string" | "heredoc" | "nowdoc" => {
            let text = node_text(node, source);
            for c in extract_embedded_sql_contracts(text) {
                if !role_signals.contains(&RoleSignal::EmbeddedSqlQuery) {
                    role_signals.push(RoleSignal::EmbeddedSqlQuery);
                }
                if !contracts.contains(&c) {
                    contracts.push(c);
                }
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        collect_php_body_refs(
            ch,
            source,
            role_signals,
            contracts,
            local_var_types,
            references,
        );
    }
}

fn scan_laravel_routes(
    node: Node<'_>,
    source: &str,
    base_offset: usize,
    prefix: &str,
    is_test_file: bool,
    acc: &mut PhpCollectAcc,
) {
    // Handle `Route::prefix('/api')->group(function () { ... })`
    if node.kind() == "member_call_expression"
        && let Some(mem) = node.child_by_field_name("name")
        && node_text(mem, source).trim() == "group"
        && let Some(obj) = node.child_by_field_name("object")
    {
        let mut next_prefix = prefix.to_string();
        if let Some(p) = extract_route_prefix_chain(obj, source) {
            next_prefix = compose_http_route(prefix, &p);
        }
        if let Some(args) = node.child_by_field_name("arguments") {
            let mut ac = args.walk();
            for ch in args.children(&mut ac) {
                scan_laravel_routes(ch, source, base_offset, &next_prefix, is_test_file, acc);
            }
        }
        return;
    }

    if node.kind() == "scoped_call_expression"
        && let Some(scope) = node.child_by_field_name("scope")
        && let Some(mem) = node.child_by_field_name("name")
    {
        let scope_txt = node_text(scope, source).trim().trim_start_matches('\\');
        let scope_leaf = scope_txt.rsplit('\\').next().unwrap_or(scope_txt);
        let method_txt = node_text(mem, source).trim();

        if scope_leaf == "Route" {
            if method_txt == "group"
                && let Some(args) = node.child_by_field_name("arguments")
            {
                let mut next_prefix = prefix.to_string();
                let raw_args = node_text(args, source);
                if (raw_args.contains("'prefix'") || raw_args.contains("\"prefix\""))
                    && let Some(after_p) = raw_args.split("prefix").nth(1)
                    && let Some(p) = first_quoted_literal(after_p)
                {
                    next_prefix = compose_http_route(prefix, &p);
                }
                let mut ac = args.walk();
                for ch in args.children(&mut ac) {
                    scan_laravel_routes(ch, source, base_offset, &next_prefix, is_test_file, acc);
                }
                return;
            }

            if let Some(http_m) = normalize_http_method(method_txt)
                && let Some(args) = node.child_by_field_name("arguments")
            {
                let arg_list = collect_php_call_args(args);
                if let Some(first) = arg_list.first()
                    && let Some(route_path) = first_quoted_literal(node_text(*first, source))
                {
                    let full_route = compose_http_route(prefix, &route_path);
                    let mut references = Vec::new();
                    if let Some(second) = arg_list.get(1) {
                        extract_laravel_controller_action(*second, source, &mut references);
                    }
                    if let Some(contract) =
                        make_http_contract(Some(&http_m), &full_route, ContractPolarity::Provider)
                    {
                        let norm_path = crate::contracts::normalize_http_route_path(&full_route)
                            .unwrap_or(full_route.clone());
                        let qname = format!("Route::{http_m} {norm_path}");
                        acc.items.push(PhpEntityItem {
                            entity: ExtractedEntity {
                                qualified_name: qname,
                                short_name: format!("{http_m} {norm_path}"),
                                enclosing_type: None,
                                kind: EntityKind::Endpoint,
                                visibility: Visibility::Public,
                                signature: format!("Route::{}('{}')", method_txt, full_route),
                                body_digest: blake3_digest(node_text(node, source)),
                                start_line: 1,
                                end_line: 1,
                                doc_summary: None,
                                references,
                                local_var_types: Vec::new(),
                                role_signals: vec![RoleSignal::HttpEndpoint],
                                contracts: vec![contract],
                                inheritances: Vec::new(),
                                is_test_entity: is_test_file,
                            },
                            span: (
                                base_offset + node.start_byte(),
                                base_offset + node.end_byte(),
                            ),
                        });
                    }
                }
            }
        }
    }

    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        scan_laravel_routes(ch, source, base_offset, prefix, is_test_file, acc);
    }
}

fn extract_route_prefix_chain(node: Node<'_>, source: &str) -> Option<String> {
    if node.kind() == "scoped_call_expression"
        && let Some(scope) = node.child_by_field_name("scope")
        && let Some(mem) = node.child_by_field_name("name")
    {
        let s = node_text(scope, source).trim().trim_start_matches('\\');
        if s.rsplit('\\').next() == Some("Route")
            && node_text(mem, source).trim() == "prefix"
            && let Some(args) = node.child_by_field_name("arguments")
        {
            return first_quoted_literal(node_text(args, source));
        }
    }
    if node.kind() == "member_call_expression"
        && let Some(obj) = node.child_by_field_name("object")
    {
        return extract_route_prefix_chain(obj, source);
    }
    None
}

fn collect_php_call_args<'tree>(args_node: Node<'tree>) -> Vec<Node<'tree>> {
    let mut out = Vec::new();
    let mut cursor = args_node.walk();
    for ch in args_node.children(&mut cursor) {
        if ch.kind() == "argument" {
            out.push(ch);
        }
    }
    out
}

fn extract_laravel_controller_action(
    arg_node: Node<'_>,
    source: &str,
    references: &mut Vec<RawReference>,
) {
    let raw = node_text(arg_node, source).trim();
    // `[OrderController::class, 'store']`
    if raw.contains("::class")
        && let Some(after_bracket) = raw.split('[').nth(1)
        && let Some((cls_part, action_part)) = after_bracket.split_once(',')
    {
        let cls = cls_part
            .trim()
            .trim_end_matches("::class")
            .trim()
            .trim_start_matches('\\');
        if let Some(action) = first_quoted_literal(action_part)
            && !cls.is_empty()
        {
            references.push(RawReference::MemberCall {
                base: cls.to_string(),
                member: action,
                is_static_path: true,
            });
            return;
        }
    }
    // `'OrderController@store'`
    if let Some(lit) = first_quoted_literal(raw)
        && let Some((cls, action)) = lit.split_once('@')
    {
        references.push(RawReference::MemberCall {
            base: cls.trim().trim_start_matches('\\').to_string(),
            member: action.trim().to_string(),
            is_static_path: true,
        });
    }
}

fn parse_php_use_declaration(node: Node<'_>, source: &str, out: &mut Vec<RawImport>) {
    let mut prefix = String::new();
    let mut group_clauses: Vec<Node<'_>> = Vec::new();
    let mut single_clauses: Vec<Node<'_>> = Vec::new();

    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        match ch.kind() {
            "namespace_name" => {
                prefix = node_text(ch, source).trim().trim_matches('\\').to_string();
            }
            "namespace_use_clause" => {
                single_clauses.push(ch);
            }
            "namespace_use_group" => {
                let mut gc = ch.walk();
                for sub in ch.children(&mut gc) {
                    if sub.kind() == "namespace_use_clause" {
                        group_clauses.push(sub);
                    }
                }
            }
            _ => {}
        }
    }

    for clause in single_clauses {
        if let Some(imp) = parse_php_use_clause(clause, "", source) {
            out.push(imp);
        }
    }
    for clause in group_clauses {
        if let Some(imp) = parse_php_use_clause(clause, &prefix, source) {
            out.push(imp);
        }
    }
}

fn parse_php_use_clause(clause: Node<'_>, prefix: &str, source: &str) -> Option<RawImport> {
    let mut path_str = String::new();
    let mut alias: Option<String> = None;

    let mut cursor = clause.walk();
    let mut seen_as = false;
    for ch in clause.children(&mut cursor) {
        if ch.kind() == "as" || node_text(ch, source).trim() == "as" {
            seen_as = true;
            continue;
        }
        if matches!(ch.kind(), "qualified_name" | "namespace_name" | "name") {
            let txt = node_text(ch, source).trim().trim_matches('\\');
            if seen_as {
                alias = Some(txt.to_string());
            } else if path_str.is_empty() {
                path_str = txt.to_string();
            }
        }
    }

    if path_str.is_empty() {
        let raw = node_text(clause, source).trim();
        let (lhs, rhs) = match raw.split_once(" as ") {
            Some((l, r)) => (l.trim(), Some(r.trim().to_string())),
            None => (raw, None),
        };
        path_str = lhs.trim_matches('\\').to_string();
        if alias.is_none() {
            alias = rhs;
        }
    }

    let full = if prefix.is_empty() {
        path_str
    } else if path_str.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}\\{path_str}")
    };
    if full.is_empty() {
        return None;
    }
    let sym = full.rsplit('\\').next().unwrap_or(&full).to_string();
    let local_alias = alias.unwrap_or_else(|| sym.clone());
    Some(RawImport {
        module_spec: full,
        relative_level: 0,
        imported_symbol: Some(sym),
        local_alias,
    })
}

fn extract_php_property_types(
    node: Node<'_>,
    source: &str,
    var_types: &mut Vec<(String, String)>,
    references: &mut Vec<RawReference>,
) {
    let Some(ty_node) = node.child_by_field_name("type") else {
        return;
    };
    let Some(ty_clean) = clean_php_type_name(node_text(ty_node, source)) else {
        return;
    };
    collect_php_type_refs(ty_node, source, references);

    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        if ch.kind() == "property_element"
            && let Some(name_node) = ch.child_by_field_name("name")
        {
            let pname = node_text(name_node, source)
                .trim()
                .trim_start_matches('$')
                .to_string();
            if !pname.is_empty() {
                var_types.push((pname, ty_clean.clone()));
            }
        }
    }
}

fn extract_php_params(
    params: Node<'_>,
    source: &str,
    var_types: &mut Vec<(String, String)>,
    references: &mut Vec<RawReference>,
) {
    let mut cursor = params.walk();
    for ch in params.children(&mut cursor) {
        if matches!(
            ch.kind(),
            "simple_parameter" | "property_promotion_parameter" | "variadic_parameter"
        ) && let Some(ty_node) = ch.child_by_field_name("type")
            && let Some(name_node) = ch.child_by_field_name("name")
        {
            collect_php_type_refs(ty_node, source, references);
            if let Some(ty_clean) = clean_php_type_name(node_text(ty_node, source)) {
                let pname = node_text(name_node, source)
                    .trim()
                    .trim_start_matches('$')
                    .to_string();
                if !pname.is_empty() {
                    var_types.push((pname, ty_clean));
                }
            }
        }
    }
}

fn collect_php_type_refs(node: Node<'_>, source: &str, references: &mut Vec<RawReference>) {
    let raw = node_text(node, source);
    for part in raw.split(['|', '&']) {
        if let Some(clean) = clean_php_type_name(part) {
            references.push(RawReference::SymbolRef { name: clean });
        }
    }
}

fn clean_php_type_name(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_start_matches('?')
        .trim_start_matches('\\')
        .trim();
    if trimmed.is_empty()
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "int"
                | "float"
                | "string"
                | "bool"
                | "array"
                | "object"
                | "callable"
                | "iterable"
                | "void"
                | "mixed"
                | "never"
                | "null"
                | "false"
                | "true"
                | "self"
                | "static"
                | "parent"
        )
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn extract_php_new_type(node: Node<'_>, source: &str) -> Option<String> {
    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        if matches!(ch.kind(), "name" | "qualified_name") {
            let txt = node_text(ch, source).trim().trim_start_matches('\\');
            if !txt.is_empty() {
                return Some(txt.to_string());
            }
        }
    }
    None
}

fn extract_php_event_name(args: Node<'_>, source: &str) -> Option<String> {
    let raw = node_text(args, source);
    if let Some(after_new) = raw.split("new ").nth(1) {
        let ident: String = after_new
            .trim()
            .trim_start_matches('\\')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '\\'))
            .collect();
        let leaf = ident.rsplit('\\').next().unwrap_or(&ident);
        if !leaf.is_empty() {
            return Some(leaf.to_string());
        }
    }
    first_quoted_literal(raw)
}

struct PhpAttr {
    name: String,
    raw_params: String,
}

impl PhpAttr {
    fn first_positional(&self) -> Option<String> {
        first_quoted_literal(&self.raw_params)
    }

    fn named_arg(&self, key: &str) -> Option<String> {
        let pattern = format!("{key}:");
        let after = self.raw_params.split(&pattern).nth(1)?;
        first_quoted_literal(after)
    }

    fn first_route(&self) -> Option<String> {
        self.named_arg("path").or_else(|| {
            let first_part = self
                .raw_params
                .split(',')
                .next()
                .unwrap_or(&self.raw_params);
            if !first_part.contains(':') {
                first_quoted_literal(first_part)
            } else {
                None
            }
        })
    }

    fn methods_list(&self) -> Vec<String> {
        let mut out = Vec::new();
        let Some(after) = self.raw_params.split("methods:").nth(1) else {
            return out;
        };
        let slice = after.split(')').next().unwrap_or(after);
        let bracketed = if let Some(s) = slice.split('[').nth(1) {
            s.split(']').next().unwrap_or(s)
        } else {
            slice
        };
        for part in bracketed.split(',') {
            let lit = unquote_any(part);
            if let Some(m) = normalize_http_method(lit) {
                out.push(m);
            }
        }
        out
    }
}

fn collect_php_attributes(node: Node<'_>, source: &str) -> Vec<PhpAttr> {
    let mut out = Vec::new();
    let attrs_field = node.child_by_field_name("attributes");
    let mut nodes = Vec::new();
    if let Some(a) = attrs_field {
        nodes.push(a);
    }
    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        if ch.kind() == "attribute_list" {
            nodes.push(ch);
        }
    }
    for list_node in nodes {
        collect_attrs_recursive(list_node, source, &mut out);
    }
    out
}

fn collect_attrs_recursive(node: Node<'_>, source: &str, out: &mut Vec<PhpAttr>) {
    if node.kind() == "attribute" {
        let mut name = String::new();
        let mut cursor = node.walk();
        for ch in node.children(&mut cursor) {
            if matches!(ch.kind(), "name" | "qualified_name") && name.is_empty() {
                name = node_text(ch, source)
                    .trim()
                    .trim_start_matches('\\')
                    .to_string();
            }
        }
        let raw_params = node
            .child_by_field_name("parameters")
            .map(|p| node_text(p, source).to_string())
            .unwrap_or_default();
        if !name.is_empty() {
            out.push(PhpAttr { name, raw_params });
        }
        return;
    }
    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        collect_attrs_recursive(ch, source, out);
    }
}

fn php_visibility(node: Node<'_>, source: &str) -> Visibility {
    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        if ch.kind() == "visibility_modifier" {
            let txt = node_text(ch, source).trim();
            if txt == "public" {
                return Visibility::Public;
            }
            return Visibility::Private;
        }
    }
    Visibility::Public
}

fn php_header_signature(raw: &str) -> String {
    let before_brace = raw.split('{').next().unwrap_or(raw);
    normalize_code_fragment(before_brace, FileKind::Php)
}

fn pluralize_snake_case(pascal: &str) -> String {
    let mut snake = String::new();
    for (idx, ch) in pascal.chars().enumerate() {
        if ch.is_uppercase() {
            if idx > 0 {
                snake.push('_');
            }
            snake.push(ch.to_ascii_lowercase());
        } else {
            snake.push(ch);
        }
    }
    if snake.ends_with('s') {
        snake
    } else if let Some(stem) = snake.strip_suffix('y') {
        format!("{stem}ies")
    } else {
        format!("{snake}s")
    }
}

fn finalize_php_entities(items: Vec<PhpEntityItem>) -> (Vec<ExtractedEntity>, Vec<(usize, usize)>) {
    let mut seen = BTreeSet::new();
    let mut entities = Vec::with_capacity(items.len());
    let mut spans = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(item.entity.qualified_name.clone()) {
            entities.push(item.entity);
            spans.push(item.span);
        }
    }
    (entities, spans)
}

fn resync_php_errored_siblings(
    root: Node<'_>,
    source: &str,
    base_offset: usize,
    is_test_file: bool,
    lang: &Language,
    acc: &mut PhpCollectAcc,
) {
    resync_php_node(root, source, base_offset, is_test_file, lang, acc, 0);
}

fn resync_php_node(
    parent: Node<'_>,
    source: &str,
    base_offset: usize,
    is_test_file: bool,
    lang: &Language,
    acc: &mut PhpCollectAcc,
    depth: usize,
) {
    if depth > 16 {
        return;
    }
    let mut cursor = parent.walk();
    for child in parent.children(&mut cursor) {
        if !child.has_error() {
            continue;
        }
        if child.kind() == "namespace_definition"
            && let Some(body) = child.child_by_field_name("body")
        {
            resync_php_node(
                body,
                source,
                base_offset,
                is_test_file,
                lang,
                acc,
                depth + 1,
            );
            continue;
        }
        let slice = node_text(child, source);
        if let Some(rel_off) = find_next_php_decl_offset(slice) {
            let sub_tail = &slice[rel_off..];
            let next_base = base_offset + child.start_byte() + rel_off;
            let prefixed = format!("<?php\n{sub_tail}");
            let mut parser = Parser::new();
            let _ = parser.set_language(lang);
            if let Some(sub_tree) = parser.parse(&prefixed, None) {
                let sub_root = sub_tree.root_node();
                let sub_query =
                    collect_bundled_query_index(bundled_php_query(), sub_root, &prefixed);
                let ns = acc.active_namespace.clone();
                let mut sub_acc = PhpCollectAcc {
                    active_namespace: ns.clone(),
                    ..PhpCollectAcc::default()
                };
                collect_php_items(
                    sub_root,
                    &prefixed,
                    0,
                    &ns,
                    is_test_file,
                    &sub_query,
                    &mut sub_acc,
                );
                let prefix_len = "<?php\n".len();
                for mut item in sub_acc.items {
                    item.span.0 = next_base + item.span.0.saturating_sub(prefix_len);
                    item.span.1 = next_base + item.span.1.saturating_sub(prefix_len);
                    acc.items.push(item);
                }
                acc.imports.extend(sub_acc.imports);
                acc.top_level_refs.extend(sub_acc.top_level_refs);
                if sub_root.has_error() {
                    resync_php_node(
                        sub_root,
                        &prefixed,
                        next_base.saturating_sub(prefix_len),
                        is_test_file,
                        lang,
                        acc,
                        depth + 1,
                    );
                }
            }
        }
    }
}

fn find_next_php_decl_offset(slice: &str) -> Option<usize> {
    const PREFIXES: &[&str] = &[
        "namespace ",
        "use ",
        "class ",
        "abstract class ",
        "final class ",
        "readonly class ",
        "interface ",
        "trait ",
        "enum ",
        "function ",
        "#[",
    ];
    let mut offset = 0usize;
    for (idx, line) in slice.split_inclusive('\n').enumerate() {
        let trimmed = line.trim_start();
        if idx > 0 && PREFIXES.iter().any(|p| trimmed.starts_with(p)) {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

fn extract_php_doc_summary(source: &str, start_byte: usize) -> Option<String> {
    let prefix = source.get(..start_byte.min(source.len()))?;
    let nl = prefix.rfind('\n')?;
    let lines: Vec<&str> = prefix[..nl].split('\n').collect();
    let mut idx = lines.len();
    while idx > 0 && lines[idx - 1].trim().starts_with("#[") {
        idx -= 1;
    }
    if idx == 0 || !lines[idx - 1].trim().ends_with("*/") {
        return None;
    }
    let mut collected = Vec::new();
    while idx > 0 {
        idx -= 1;
        let t = lines[idx].trim();
        collected.push(t);
        if t.starts_with("/**") {
            if t == "/**/" {
                return None;
            }
            collected.reverse();
            return clean_doc_summary(&collected.join("\n"));
        }
        if t.starts_with("/*") {
            return None;
        }
    }
    None
}

fn extract_php_module_doc(source: &str) -> Option<String> {
    let after_open = source
        .trim_start()
        .strip_prefix("<?php")
        .unwrap_or(source)
        .trim_start();
    if !after_open.starts_with("/**") || after_open.starts_with("/**/") {
        return None;
    }
    let close = after_open.find("*/")?;
    clean_doc_summary(&after_open[..close + 2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_composer_json_with_psr4_and_packages() {
        let composer = r#"
{
  "name": "acme/billing",
  "require": {
    "php": "^8.3",
    "ext-json": "*",
    "laravel/framework": "^11.0",
    "symfony/routing": "^7.0"
  },
  "require-dev": {
    "phpunit/phpunit": "^11.0"
  },
  "autoload": {
    "psr-4": {
      "App\\": "app/"
    }
  },
  "autoload-dev": {
    "psr-4": {
      "Tests\\": "tests/"
    }
  }
}
"#;
        let (err, manifest) = parse_composer_json(composer);
        assert!(!err);
        let m = manifest.expect("composer manifest");
        assert_eq!(m.ecosystem, "composer");
        assert_eq!(m.package_name.as_deref(), Some("acme/billing"));
        assert_eq!(
            m.external_packages,
            vec!["laravel/framework", "phpunit/phpunit", "symfony/routing"]
        );
        assert_eq!(
            m.psr4_autoload.get("App\\"),
            Some(&vec!["app/".to_string()])
        );
        assert_eq!(
            m.psr4_autoload.get("Tests\\"),
            Some(&vec!["tests/".to_string()])
        );
    }

    #[test]
    fn extracts_php_constructor_promotion_symfony_routes_eloquent_and_error_recovery() {
        let src = r#"<?php
namespace App\Http\Controllers;

use App\Billing\LedgerService;
use Symfony\Component\Routing\Annotation\Route;

/**
 * Handles invoice endpoints.
 */
#[Route('/api/invoices')]
class InvoiceController
{
    public function __construct(
        private readonly LedgerService $ledger,
    ) {}

    #[Route('/{id}/record', methods: ['POST'])]
    public function record(string $id): void
    {
        $this->ledger->record($id);
    }
}
"#;
        let extracted = extract_php_file("app/Http/Controllers/InvoiceController.php", src);
        assert!(!extracted.has_parse_error);
        assert_eq!(extracted.imports.len(), 2);

        let cls = extracted
            .entities
            .iter()
            .find(|e| e.short_name == "InvoiceController")
            .expect("InvoiceController");
        assert_eq!(
            cls.qualified_name,
            "App\\Http\\Controllers\\InvoiceController"
        );
        assert_eq!(
            cls.doc_summary.as_deref(),
            Some("Handles invoice endpoints.")
        );
        assert!(
            cls.local_var_types
                .iter()
                .any(|(v, t)| v == "ledger" && t == "LedgerService")
        );

        let record = extracted
            .entities
            .iter()
            .find(|e| e.short_name == "record")
            .expect("record endpoint");
        assert_eq!(record.kind, EntityKind::Endpoint);
        assert!(record.contracts.iter().any(|c| {
            c.key == "http:POST:/api/invoices/{}/record" && c.polarity == ContractPolarity::Provider
        }));
        assert!(record.references.iter().any(|r| matches!(
            r,
            RawReference::MemberCall { base, member, .. } if base == "ledger" && member == "record"
        )));

        let broken_src = r#"<?php
namespace App\Billing;

class Broken {
    public function bad(

class ValidSibling
{
    public function ok(): void {}
}
"#;
        let broken = extract_php_file("app/Billing/Broken.php", broken_src);
        assert!(broken.has_parse_error);
        assert!(
            broken
                .entities
                .iter()
                .any(|e| e.short_name == "ValidSibling"),
            "valid sibling class should be recovered after parse error: {:?}",
            broken
                .entities
                .iter()
                .map(|e| &e.short_name)
                .collect::<Vec<_>>()
        );
    }
}
