use std::collections::{BTreeMap, BTreeSet};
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
    InheritanceKind, ManifestInfo, RawImport, RawInheritance, RawReference, RoleSignal,
    RouterMount, Visibility,
};

const GO_SCM: &str = include_str!("../../queries/go.scm");

pub fn bundled_go_query() -> &'static Query {
    static QUERY: OnceLock<Query> = OnceLock::new();
    QUERY.get_or_init(|| {
        let lang: Language = tree_sitter_go::LANGUAGE.into();
        Query::new(&lang, GO_SCM).expect("valid bundled queries/go.scm")
    })
}

struct GoEntityItem {
    entity: ExtractedEntity,
    span: (usize, usize),
}

pub fn extract_go_file(repo_rel_path: &str, source: &str) -> ExtractedFile {
    extract_go_with_queries(repo_rel_path, source, &[])
}

pub fn extract_go_with_queries(
    repo_rel_path: &str,
    source: &str,
    custom_queries: &[Query],
) -> ExtractedFile {
    let is_test_file = crate::walk::is_test_or_fixture_path(repo_rel_path);
    let lang: Language = tree_sitter_go::LANGUAGE.into();
    let mut parser = Parser::new();
    let _ = parser.set_language(&lang);

    let Some(tree) = parser.parse(source, None) else {
        return ExtractedFile {
            repo_rel_path: repo_rel_path.to_string(),
            kind: FileKind::Go,
            has_parse_error: true,
            is_test_file,
            module_signature: format!("module {repo_rel_path}"),
            module_body_digest: blake3_digest(""),
            module_doc_summary: extract_go_module_doc_comment(source),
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
    let query_index = collect_bundled_query_index(bundled_go_query(), root, source);

    let mut package_name: Option<String> = None;
    let mut imports = Vec::new();
    let mut items = Vec::new();
    let mut route_handlers: BTreeMap<String, Vec<(Option<String>, String)>> = BTreeMap::new();
    let mut struct_fields: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

    collect_go_items(
        root,
        source,
        0,
        is_test_file,
        &query_index,
        &mut package_name,
        &mut imports,
        &mut items,
        &mut route_handlers,
        &mut struct_fields,
    );

    if has_parse_error {
        resync_go_errored_siblings(
            root,
            source,
            0,
            is_test_file,
            &lang,
            &mut package_name,
            &mut imports,
            &mut items,
            &mut route_handlers,
            &mut struct_fields,
        );
    }

    // Deduplicate identical entities (from resync overlap)
    let mut seen_keys = BTreeSet::new();
    items.retain(|item| {
        seen_keys.insert((
            item.entity.qualified_name.clone(),
            item.entity.signature.clone(),
            item.entity.body_digest.clone(),
        ))
    });

    // Attach struct field types onto methods of that struct so `s.repo.Find(...)` resolves cleanly.
    // Also promote gRPC server receiver methods when the struct embeds `Unimplemented<Svc>Server`.
    let grpc_server_structs: BTreeMap<String, String> = items
        .iter()
        .filter_map(|item| {
            let svc = item.entity.inheritances.iter().find_map(|inh| {
                let leaf = inh
                    .target_name
                    .rsplit('.')
                    .next()
                    .unwrap_or(&inh.target_name);
                leaf.strip_prefix("Unimplemented")
                    .and_then(|s| s.strip_suffix("Server"))
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            })?;
            Some((item.entity.qualified_name.clone(), svc))
        })
        .collect();

    for item in &mut items {
        if let Some(ref enc) = item.entity.enclosing_type {
            if let Some(fields) = struct_fields.get(enc) {
                for (fname, ftype) in fields {
                    if !item.entity.local_var_types.iter().any(|(k, _)| k == fname) {
                        item.entity
                            .local_var_types
                            .push((fname.clone(), ftype.clone()));
                    }
                }
            }
            if let Some(svc) = grpc_server_structs.get(enc)
                && item.entity.visibility == Visibility::Public
                && let Some(rk) =
                    normalize_rpc_or_topic_key(&format!("{svc}.{}", item.entity.short_name))
            {
                item.entity.kind = EntityKind::Endpoint;
                item.entity.contracts.push(ContractRecord {
                    key: rk,
                    polarity: ContractPolarity::Provider,
                    http_method: None,
                });
            }
        }
    }

    // Promote registered HTTP route handlers (`http.HandleFunc`, `chi`, `gin`, `echo`, `fiber`).
    for item in &mut items {
        if matches!(
            item.entity.kind,
            EntityKind::Callable | EntityKind::Endpoint
        ) {
            let mut matched_routes = Vec::new();
            if let Some(r) = route_handlers.get(&item.entity.qualified_name) {
                matched_routes.extend(r.iter().cloned());
            }
            if let Some(r) = route_handlers.get(&item.entity.short_name) {
                matched_routes.extend(r.iter().cloned());
            }
            if !matched_routes.is_empty() {
                item.entity.kind = EntityKind::Endpoint;
                if !item.entity.role_signals.contains(&RoleSignal::HttpEndpoint) {
                    item.entity.role_signals.push(RoleSignal::HttpEndpoint);
                }
                for (method, raw_route) in matched_routes {
                    if let Some(rec) = make_http_contract(
                        method.as_deref(),
                        &raw_route,
                        ContractPolarity::Provider,
                    ) && !item.entity.contracts.contains(&rec)
                    {
                        item.entity.contracts.push(rec);
                    }
                }
            }
        }
        item.entity.contracts.sort();
        item.entity.contracts.dedup();
    }

    let mut entities = Vec::with_capacity(items.len());
    let mut spans = Vec::with_capacity(items.len());
    for mut item in items {
        let (start_line, end_line) = byte_span_to_lines(source, item.span);
        item.entity.start_line = start_line;
        item.entity.end_line = end_line;
        item.entity.doc_summary = extract_go_leading_doc_comment(source, item.span.0);
        spans.push(item.span);
        entities.push(item.entity);
    }

    apply_custom_scm_queries(custom_queries, root, source, &spans, &mut entities);

    let module_signature = match package_name {
        Some(ref pkg) => format!("package {pkg} ({repo_rel_path})"),
        None => format!("module {repo_rel_path}"),
    };

    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::Go,
        has_parse_error,
        is_test_file,
        module_signature,
        module_body_digest: blake3_digest(&normalize_code_fragment(source, FileKind::Go)),
        module_doc_summary: extract_go_module_doc_comment(source),
        line_count: source_line_count(source),
        imports,
        re_exports: Vec::new(),
        inheritances: Vec::new(),
        top_level_references: Vec::new(),
        entities,
        manifest: None,
        ts_config: None,
        python_all: None,
        router_mounts: Vec::<RouterMount>::new(),
    }
}

pub fn extract_go_package_name(file: &ExtractedFile) -> Option<&str> {
    let rest = file.module_signature.strip_prefix("package ")?;
    let pkg = rest.split_whitespace().next()?;
    (!pkg.is_empty()).then_some(pkg)
}

pub fn parse_go_mod(repo_rel_path: &str, source: &str) -> ExtractedFile {
    let (has_parse_error, manifest) = parse_go_mod_manifest(source);
    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::GoMod,
        has_parse_error,
        is_test_file: false,
        module_signature: format!("manifest {repo_rel_path}"),
        module_body_digest: blake3_digest(source.trim()),
        module_doc_summary: None,
        line_count: source_line_count(source),
        imports: Vec::new(),
        re_exports: Vec::new(),
        inheritances: Vec::new(),
        top_level_references: Vec::new(),
        entities: Vec::new(),
        manifest,
        ts_config: None,
        python_all: None,
        router_mounts: Vec::new(),
    }
}

pub fn parse_go_work(repo_rel_path: &str, source: &str) -> ExtractedFile {
    let (has_parse_error, manifest) = parse_go_work_manifest(source);
    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::GoWork,
        has_parse_error,
        is_test_file: false,
        module_signature: format!("manifest {repo_rel_path}"),
        module_body_digest: blake3_digest(source.trim()),
        module_doc_summary: None,
        line_count: source_line_count(source),
        imports: Vec::new(),
        re_exports: Vec::new(),
        inheritances: Vec::new(),
        top_level_references: Vec::new(),
        entities: Vec::new(),
        manifest,
        ts_config: None,
        python_all: None,
        router_mounts: Vec::new(),
    }
}

pub fn parse_go_mod_manifest(source: &str) -> (bool, Option<ManifestInfo>) {
    let mut module_path: Option<String> = None;
    let mut requires = Vec::new();
    let mut replace_directives = BTreeMap::new();

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Block {
        None,
        Require,
        Replace,
        Exclude,
    }
    let mut block = Block::None;

    for raw_line in source.lines() {
        let line = strip_go_line_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line == ")" {
            block = Block::None;
            continue;
        }

        match block {
            Block::Require => {
                if let Some(pkg) = parse_go_require_tokens(line) {
                    requires.push(pkg);
                }
                continue;
            }
            Block::Replace => {
                if let Some((lhs, rhs)) = parse_go_replace_tokens(line) {
                    replace_directives.insert(lhs, rhs);
                }
                continue;
            }
            Block::Exclude => continue,
            Block::None => {}
        }

        if let Some(rest) = line.strip_prefix("module ") {
            let mod_str = unquote_any(rest.trim()).to_string();
            if !mod_str.is_empty() {
                module_path = Some(mod_str);
            }
        } else if let Some(rest) = line.strip_prefix("require") {
            let rest = rest.trim();
            if rest.starts_with('(') {
                block = Block::Require;
            } else if let Some(pkg) = parse_go_require_tokens(rest) {
                requires.push(pkg);
            }
        } else if let Some(rest) = line.strip_prefix("replace") {
            let rest = rest.trim();
            if rest.starts_with('(') {
                block = Block::Replace;
            } else if let Some((lhs, rhs)) = parse_go_replace_tokens(rest) {
                replace_directives.insert(lhs, rhs);
            }
        } else if line.starts_with("exclude") && line.contains('(') {
            block = Block::Exclude;
        }
    }

    requires.sort();
    requires.dedup();
    let has_err = module_path.is_none();

    (
        has_err,
        Some(ManifestInfo {
            ecosystem: "go".to_string(),
            package_name: module_path,
            external_packages: requires,
            replace_directives,
            ..ManifestInfo::default()
        }),
    )
}

pub fn parse_go_work_manifest(source: &str) -> (bool, Option<ManifestInfo>) {
    let mut workspace_dirs = Vec::new();
    let mut replace_directives = BTreeMap::new();

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Block {
        None,
        Use,
        Replace,
    }
    let mut block = Block::None;

    for raw_line in source.lines() {
        let line = strip_go_line_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line == ")" {
            block = Block::None;
            continue;
        }

        match block {
            Block::Use => {
                let dir = unquote_any(line)
                    .trim_start_matches("./")
                    .trim_end_matches('/');
                if !dir.is_empty() {
                    workspace_dirs.push(dir.to_string());
                }
                continue;
            }
            Block::Replace => {
                if let Some((lhs, rhs)) = parse_go_replace_tokens(line) {
                    replace_directives.insert(lhs, rhs);
                }
                continue;
            }
            Block::None => {}
        }

        if let Some(rest) = line.strip_prefix("use") {
            let rest = rest.trim();
            if rest.starts_with('(') {
                block = Block::Use;
            } else {
                let dir = unquote_any(rest)
                    .trim_start_matches("./")
                    .trim_end_matches('/');
                if !dir.is_empty() {
                    workspace_dirs.push(dir.to_string());
                }
            }
        } else if let Some(rest) = line.strip_prefix("replace") {
            let rest = rest.trim();
            if rest.starts_with('(') {
                block = Block::Replace;
            } else if let Some((lhs, rhs)) = parse_go_replace_tokens(rest) {
                replace_directives.insert(lhs, rhs);
            }
        }
    }

    workspace_dirs.sort();
    workspace_dirs.dedup();

    (
        false,
        Some(ManifestInfo {
            ecosystem: "go".to_string(),
            workspace_dirs,
            replace_directives,
            ..ManifestInfo::default()
        }),
    )
}

fn strip_go_line_comment(line: &str) -> &str {
    match line.find("//") {
        Some(idx) => &line[..idx],
        None => line,
    }
}

fn parse_go_require_tokens(line: &str) -> Option<String> {
    let tok = line.split_whitespace().next()?;
    let cleaned = unquote_any(tok).trim();
    (!cleaned.is_empty()).then(|| cleaned.to_string())
}

fn parse_go_replace_tokens(line: &str) -> Option<(String, String)> {
    let (lhs, rhs) = line.split_once("=>")?;
    let lhs_mod = unquote_any(lhs.split_whitespace().next()?).trim();
    let rhs_target = unquote_any(rhs.split_whitespace().next()?).trim();
    if lhs_mod.is_empty() || rhs_target.is_empty() {
        return None;
    }
    Some((lhs_mod.to_string(), rhs_target.to_string()))
}

#[allow(clippy::too_many_arguments)]
fn collect_go_items<'tree>(
    parent: Node<'tree>,
    source: &str,
    base_offset: usize,
    is_test_file: bool,
    query_index: &BundledQueryIndex<'_, 'tree>,
    package_name: &mut Option<String>,
    imports: &mut Vec<RawImport>,
    items: &mut Vec<GoEntityItem>,
    route_handlers: &mut BTreeMap<String, Vec<(Option<String>, String)>>,
    struct_fields: &mut BTreeMap<String, Vec<(String, String)>>,
) {
    let mut cursor = parent.walk();
    for child in parent.children(&mut cursor) {
        if let Some(qmatch) = query_index.match_for_node(child) {
            match qmatch.tag {
                "package" => {
                    let mut p_cur = child.walk();
                    for sub in child.children(&mut p_cur) {
                        if sub.kind() == "package_identifier" {
                            let pkg = node_text(sub, source).trim();
                            if !pkg.is_empty() {
                                *package_name = Some(pkg.to_string());
                            }
                        }
                    }
                }
                "import" => {
                    collect_go_imports(child, source, imports);
                }
                "type_decl" => {
                    collect_go_type_declaration(
                        child,
                        source,
                        base_offset,
                        is_test_file,
                        items,
                        struct_fields,
                    );
                }
                "callable" => {
                    if let Some(entity) = extract_go_callable(
                        child,
                        qmatch.sub_capture("fn_name"),
                        source,
                        is_test_file,
                        route_handlers,
                    ) {
                        items.push(GoEntityItem {
                            entity,
                            span: (
                                base_offset + child.start_byte(),
                                base_offset + child.end_byte(),
                            ),
                        });
                    }
                }
                _ => {}
            }
        } else if child.has_error() {
            // Try direct node recovery inside errored subtree
            if child.kind() == "function_declaration" || child.kind() == "method_declaration" {
                if let Some(entity) =
                    extract_go_callable(child, None, source, is_test_file, route_handlers)
                {
                    items.push(GoEntityItem {
                        entity,
                        span: (
                            base_offset + child.start_byte(),
                            base_offset + child.end_byte(),
                        ),
                    });
                }
            } else if child.kind() == "type_declaration" {
                collect_go_type_declaration(
                    child,
                    source,
                    base_offset,
                    is_test_file,
                    items,
                    struct_fields,
                );
            }
        }
    }
}

fn collect_go_imports(node: Node<'_>, source: &str, imports: &mut Vec<RawImport>) {
    if node.kind() == "import_spec" {
        let Some(path_node) = node.child_by_field_name("path") else {
            return;
        };
        let module_spec = unquote_any(node_text(path_node, source)).trim().to_string();
        if module_spec.is_empty() {
            return;
        }
        let name_opt = node
            .child_by_field_name("name")
            .map(|n| node_text(n, source).trim().to_string());
        match name_opt.as_deref() {
            Some("_") => {
                // Blank import: still records module dependency without binding an identifier.
                imports.push(RawImport {
                    module_spec,
                    relative_level: 0,
                    imported_symbol: None,
                    local_alias: String::new(),
                });
            }
            Some(".") => {
                imports.push(RawImport {
                    module_spec,
                    relative_level: 0,
                    imported_symbol: Some("*".to_string()),
                    local_alias: "*".to_string(),
                });
            }
            Some(alias) if !alias.is_empty() => {
                imports.push(RawImport {
                    module_spec,
                    relative_level: 0,
                    imported_symbol: None,
                    local_alias: alias.to_string(),
                });
            }
            _ => {
                let default_alias = default_go_import_alias(&module_spec);
                imports.push(RawImport {
                    module_spec,
                    relative_level: 0,
                    imported_symbol: None,
                    local_alias: default_alias,
                });
            }
        }
        return;
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_go_imports(child, source, imports);
    }
}

pub(crate) fn default_go_import_alias(module_spec: &str) -> String {
    let parts: Vec<&str> = module_spec.split('/').filter(|s| !s.is_empty()).collect();
    if let Some(&last) = parts.last() {
        // Handle Go major version suffix `/v2`, `/v5`, etc. (e.g. `github.com/go-chi/chi/v5` -> `chi`).
        let pkg_seg = if let Some(ver) = last.strip_prefix('v')
            && !ver.is_empty()
            && ver.chars().all(|c| c.is_ascii_digit())
            && parts.len() >= 2
        {
            parts[parts.len() - 2]
        } else {
            last
        };
        // Go package identifiers cannot contain `-` or `.`, so common repo suffixes/prefixes
        // like `kafka-go`, `nats.go`, `go-redis`, `yaml.v3` map to their package identifier.
        let normalized = pkg_seg
            .strip_suffix("-go")
            .or_else(|| pkg_seg.strip_suffix(".go"))
            .or_else(|| pkg_seg.strip_prefix("go-"))
            .unwrap_or(pkg_seg);
        let normalized = if let Some((head, tail)) = normalized.rsplit_once('.')
            && let Some(ver) = tail.strip_prefix('v')
            && !ver.is_empty()
            && ver.chars().all(|c| c.is_ascii_digit())
        {
            head
        } else {
            normalized
        };
        if !normalized.is_empty() {
            return normalized.to_string();
        }
        return pkg_seg.to_string();
    }
    module_spec.to_string()
}

fn collect_go_type_declaration(
    type_decl: Node<'_>,
    source: &str,
    base_offset: usize,
    is_test_file: bool,
    items: &mut Vec<GoEntityItem>,
    struct_fields: &mut BTreeMap<String, Vec<(String, String)>>,
) {
    let mut cursor = type_decl.walk();
    for child in type_decl.children(&mut cursor) {
        match child.kind() {
            "type_spec" | "type_alias" => {
                let Some(name_node) = child.child_by_field_name("name") else {
                    continue;
                };
                let short_name = node_text(name_node, source).trim().to_string();
                if short_name.is_empty() {
                    continue;
                }
                let visibility = go_visibility(&short_name);
                let type_node = child.child_by_field_name("type");
                let sig = normalize_code_fragment(node_text(child, source), FileKind::Go);
                let body_norm = type_node
                    .map(|t| normalize_code_fragment(node_text(t, source), FileKind::Go))
                    .unwrap_or_else(|| sig.clone());

                let mut refs = Vec::new();
                let mut inheritances = Vec::new();
                let mut fields_out = Vec::new();

                if let Some(tn) = type_node {
                    collect_go_type_refs(tn, source, &short_name, &mut refs);
                    match tn.kind() {
                        "struct_type" => {
                            collect_go_struct_fields_and_embeds(
                                tn,
                                source,
                                &short_name,
                                &mut fields_out,
                                &mut inheritances,
                                &mut refs,
                            );
                        }
                        "interface_type" => {
                            collect_go_interface_members(
                                tn,
                                source,
                                base_offset,
                                &short_name,
                                visibility,
                                is_test_file,
                                items,
                                &mut inheritances,
                            );
                        }
                        _ => {}
                    }
                }

                if !fields_out.is_empty() {
                    struct_fields.insert(short_name.clone(), fields_out.clone());
                }

                items.push(GoEntityItem {
                    entity: ExtractedEntity {
                        qualified_name: short_name.clone(),
                        short_name,
                        enclosing_type: None,
                        kind: EntityKind::TypeDefinition,
                        visibility,
                        signature: sig,
                        body_digest: blake3_digest(&body_norm),
                        start_line: 1,
                        end_line: 1,
                        doc_summary: None,
                        references: refs,
                        local_var_types: fields_out,
                        role_signals: Vec::new(),
                        contracts: Vec::new(),
                        inheritances,
                        is_test_entity: is_test_file,
                    },
                    span: (
                        base_offset + child.start_byte(),
                        base_offset + child.end_byte(),
                    ),
                });
            }
            _ => {}
        }
    }
}

fn collect_go_struct_fields_and_embeds(
    struct_node: Node<'_>,
    source: &str,
    struct_name: &str,
    fields_out: &mut Vec<(String, String)>,
    inheritances: &mut Vec<RawInheritance>,
    refs: &mut Vec<RawReference>,
) {
    let mut cursor = struct_node.walk();
    for child in struct_node.children(&mut cursor) {
        if child.kind() != "field_declaration_list" {
            continue;
        }
        let mut f_cur = child.walk();
        for field in child.children(&mut f_cur) {
            if field.kind() != "field_declaration" {
                continue;
            }
            let type_node = field.child_by_field_name("type");
            let type_str = type_node
                .map(|t| clean_go_type_name(node_text(t, source)))
                .unwrap_or_default();

            let mut field_names = Vec::new();
            let mut n_cur = field.walk();
            for fc in field.children(&mut n_cur) {
                if fc.kind() == "field_identifier" {
                    let fname = node_text(fc, source).trim().to_string();
                    if !fname.is_empty() {
                        field_names.push(fname);
                    }
                }
            }

            if field_names.is_empty() {
                // Anonymous embedded field -> `gr:extends`!
                if !type_str.is_empty() && type_str != struct_name && !is_go_builtin_type(&type_str)
                {
                    inheritances.push(RawInheritance {
                        child_qname: struct_name.to_string(),
                        target_name: type_str.clone(),
                        kind: InheritanceKind::Extends,
                    });
                    if let Some((pkg, sym)) = type_str.split_once('.') {
                        refs.push(RawReference::QualifiedTypeRef {
                            base: pkg.to_string(),
                            member: sym.to_string(),
                        });
                    } else {
                        refs.push(RawReference::SymbolRef { name: type_str });
                    }
                }
            } else if !type_str.is_empty() {
                for fname in field_names {
                    fields_out.push((fname, type_str.clone()));
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_go_interface_members(
    iface_node: Node<'_>,
    source: &str,
    base_offset: usize,
    iface_name: &str,
    iface_vis: Visibility,
    is_test_file: bool,
    items: &mut Vec<GoEntityItem>,
    inheritances: &mut Vec<RawInheritance>,
) {
    let mut cursor = iface_node.walk();
    for child in iface_node.children(&mut cursor) {
        match child.kind() {
            "method_elem" => {
                let Some(name_node) = child.child_by_field_name("name") else {
                    continue;
                };
                let method_name = node_text(name_node, source).trim().to_string();
                if method_name.is_empty() {
                    continue;
                }
                let sig = normalize_code_fragment(node_text(child, source), FileKind::Go);
                let mut refs = Vec::new();
                collect_go_type_refs(child, source, iface_name, &mut refs);
                let vis = if iface_vis == Visibility::Private {
                    Visibility::Private
                } else {
                    go_visibility(&method_name)
                };
                items.push(GoEntityItem {
                    entity: ExtractedEntity {
                        qualified_name: format!("{iface_name}::{method_name}"),
                        short_name: method_name,
                        enclosing_type: Some(iface_name.to_string()),
                        kind: EntityKind::Callable,
                        visibility: vis,
                        signature: sig.clone(),
                        body_digest: blake3_digest(&sig),
                        start_line: 1,
                        end_line: 1,
                        doc_summary: None,
                        references: refs,
                        local_var_types: Vec::new(),
                        role_signals: Vec::new(),
                        contracts: Vec::new(),
                        inheritances: Vec::new(),
                        is_test_entity: is_test_file,
                    },
                    span: (
                        base_offset + child.start_byte(),
                        base_offset + child.end_byte(),
                    ),
                });
            }
            "type_elem" => {
                let raw = clean_go_type_name(node_text(child, source));
                if !raw.is_empty()
                    && raw != iface_name
                    && !is_go_builtin_type(&raw)
                    && !raw.contains('|')
                    && !raw.contains('~')
                {
                    inheritances.push(RawInheritance {
                        child_qname: iface_name.to_string(),
                        target_name: raw,
                        kind: InheritanceKind::Extends,
                    });
                }
            }
            _ => {}
        }
    }
}

fn extract_go_callable(
    node: Node<'_>,
    name_cap: Option<Node<'_>>,
    source: &str,
    is_test_file: bool,
    route_handlers: &mut BTreeMap<String, Vec<(Option<String>, String)>>,
) -> Option<ExtractedEntity> {
    let body_node = node.child_by_field_name("body");
    if node.has_error() && body_node.is_none() {
        return None;
    }
    let name_node = name_cap.or_else(|| node.child_by_field_name("name"))?;
    let short_name = node_text(name_node, source).trim().to_string();
    if short_name.is_empty() {
        return None;
    }

    let enclosing_type = if node.kind() == "method_declaration" {
        node.child_by_field_name("receiver")
            .and_then(|r| extract_go_receiver_type(r, source))
    } else {
        None
    };

    let qualified_name = match &enclosing_type {
        Some(recv) => format!("{recv}::{short_name}"),
        None => short_name.clone(),
    };

    let visibility = go_visibility(&short_name);
    let header_raw = match body_node {
        Some(b) => source.get(node.start_byte()..b.start_byte()).unwrap_or(""),
        None => node_text(node, source),
    };
    let signature = normalize_code_fragment(header_raw, FileKind::Go);
    let body_norm = body_node
        .map(|b| normalize_code_fragment(node_text(b, source), FileKind::Go))
        .unwrap_or_else(|| signature.clone());

    let mut local_var_types = Vec::new();
    let mut references = Vec::new();
    let mut role_signals = Vec::new();
    let mut contracts = Vec::new();

    if let Some(recv_node) = node.child_by_field_name("receiver") {
        collect_go_param_list_types(recv_node, source, &mut local_var_types, &mut references);
    }
    if let Some(params) = node.child_by_field_name("parameters") {
        collect_go_param_list_types(params, source, &mut local_var_types, &mut references);
    }
    if let Some(result) = node.child_by_field_name("result") {
        collect_go_type_refs(result, source, &short_name, &mut references);
    }

    let mut is_endpoint = false;
    if let Some(body) = body_node {
        let mut group_prefixes = BTreeMap::new();
        scan_go_router_registrations(
            body,
            source,
            "",
            &mut group_prefixes,
            route_handlers,
            &mut contracts,
            &mut role_signals,
            &mut is_endpoint,
        );
        collect_go_body_refs(
            body,
            source,
            &mut local_var_types,
            &mut references,
            &mut role_signals,
            &mut contracts,
        );
    }

    // Emit method-level gRPC client contracts (`rpc:<svc>.<method>`) for typed `*Client` vars.
    let grpc_client_vars: BTreeMap<String, String> = local_var_types
        .iter()
        .filter_map(|(var, ty)| {
            let leaf = ty.rsplit('.').next().unwrap_or(ty);
            let svc = leaf.strip_suffix("Client").filter(|s| !s.is_empty())?;
            Some((var.clone(), svc.to_string()))
        })
        .collect();
    if !grpc_client_vars.is_empty() {
        for r in &references {
            if let RawReference::MemberCall { base, member, .. } = r
                && let Some(svc) = grpc_client_vars.get(base)
                && let Some(rk) = normalize_rpc_or_topic_key(&format!("{svc}.{member}"))
            {
                contracts.push(ContractRecord {
                    key: rk,
                    polarity: ContractPolarity::Consumer,
                    http_method: None,
                });
            }
        }
    }

    contracts.sort();
    contracts.dedup();

    let is_test_fn = is_test_file
        || short_name.starts_with("Test")
        || short_name.starts_with("Benchmark")
        || short_name.starts_with("Fuzz")
        || short_name.starts_with("Example");

    Some(ExtractedEntity {
        qualified_name,
        short_name,
        enclosing_type,
        kind: if is_endpoint {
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
        is_test_entity: is_test_fn,
    })
}

fn extract_go_receiver_type(recv_list: Node<'_>, source: &str) -> Option<String> {
    let mut cursor = recv_list.walk();
    for child in recv_list.children(&mut cursor) {
        if child.kind() == "parameter_declaration"
            && let Some(ty) = child.child_by_field_name("type")
        {
            let cleaned = clean_go_type_name(node_text(ty, source));
            let base = cleaned.rsplit('.').next().unwrap_or(&cleaned).trim();
            if !base.is_empty() {
                return Some(base.to_string());
            }
        }
    }
    None
}

fn collect_go_param_list_types(
    param_list: Node<'_>,
    source: &str,
    local_var_types: &mut Vec<(String, String)>,
    refs: &mut Vec<RawReference>,
) {
    let mut cursor = param_list.walk();
    for child in param_list.children(&mut cursor) {
        if !matches!(
            child.kind(),
            "parameter_declaration" | "variadic_parameter_declaration"
        ) {
            continue;
        }
        let Some(ty_node) = child.child_by_field_name("type") else {
            continue;
        };
        let cleaned_type = clean_go_type_name(node_text(ty_node, source));
        collect_go_type_refs(ty_node, source, "", refs);
        if cleaned_type.is_empty() || is_go_builtin_type(&cleaned_type) {
            continue;
        }
        let mut n_cur = child.walk();
        for sub in child.children(&mut n_cur) {
            if sub.kind() == "identifier" {
                let var = node_text(sub, source).trim();
                if !var.is_empty() && var != "_" {
                    local_var_types.push((var.to_string(), cleaned_type.clone()));
                }
            }
        }
    }
}

fn collect_go_type_refs(
    node: Node<'_>,
    source: &str,
    self_name: &str,
    refs: &mut Vec<RawReference>,
) {
    match node.kind() {
        "qualified_type" => {
            if let (Some(pkg), Some(name)) = (
                node.child_by_field_name("package"),
                node.child_by_field_name("name"),
            ) {
                let b = node_text(pkg, source).trim();
                let m = node_text(name, source).trim();
                if !b.is_empty() && !m.is_empty() {
                    refs.push(RawReference::QualifiedTypeRef {
                        base: b.to_string(),
                        member: m.to_string(),
                    });
                }
            }
            return;
        }
        "type_identifier" => {
            let name = node_text(node, source).trim();
            if !name.is_empty() && name != self_name && !is_go_builtin_type(name) {
                refs.push(RawReference::SymbolRef {
                    name: name.to_string(),
                });
            }
            return;
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_go_type_refs(child, source, self_name, refs);
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_go_router_registrations(
    node: Node<'_>,
    source: &str,
    prefix: &str,
    group_prefixes: &mut BTreeMap<String, String>,
    route_handlers: &mut BTreeMap<String, Vec<(Option<String>, String)>>,
    enclosing_contracts: &mut Vec<ContractRecord>,
    enclosing_signals: &mut Vec<RoleSignal>,
    enclosing_is_endpoint: &mut bool,
) {
    // Handle `v1 := r.Group("/api/v1")` or `api := app.Group("/api")`
    if node.kind() == "short_var_declaration"
        && let (Some(left), Some(right)) = (
            node.child_by_field_name("left"),
            node.child_by_field_name("right"),
        )
    {
        let var_name = node_text(left, source).trim();
        let right_inner = unwrap_go_expr_list(right);
        if let Some(call) = right_inner
            && call.kind() == "call_expression"
            && let Some(func) = call.child_by_field_name("function")
            && func.kind() == "selector_expression"
            && let (Some(recv), Some(field)) = (
                func.child_by_field_name("operand"),
                func.child_by_field_name("field"),
            )
            && node_text(field, source).trim() == "Group"
            && let Some(args) = call.child_by_field_name("arguments")
            && let Some(lit) = first_quoted_literal(node_text(args, source))
        {
            let recv_name = node_text(recv, source).trim();
            let base = group_prefixes
                .get(recv_name)
                .map(String::as_str)
                .unwrap_or(prefix);
            let combined = compose_http_route(base, &lit);
            if !var_name.is_empty() && !var_name.contains(',') {
                group_prefixes.insert(var_name.to_string(), combined);
            }
            return;
        }
    }

    if node.kind() == "call_expression"
        && let Some(func) = node.child_by_field_name("function")
        && func.kind() == "selector_expression"
        && let (Some(recv), Some(field)) = (
            func.child_by_field_name("operand"),
            func.child_by_field_name("field"),
        )
    {
        let recv_text = node_text(recv, source).trim();
        let method_name = node_text(field, source).trim();
        let effective_prefix = group_prefixes
            .get(recv_text)
            .map(String::as_str)
            .unwrap_or(prefix);

        if let Some(args) = node.child_by_field_name("arguments") {
            let arg_nodes = named_arg_children(args);

            // `chi`: `r.Route("/api/v1", func(r chi.Router) { ... })`
            if matches!(method_name, "Route" | "Group")
                && !arg_nodes.is_empty()
                && let Some(lit) = first_quoted_literal(node_text(arg_nodes[0], source))
            {
                let nested_prefix = compose_http_route(effective_prefix, &lit);
                for arg in &arg_nodes[1..] {
                    scan_go_router_registrations(
                        *arg,
                        source,
                        &nested_prefix,
                        group_prefixes,
                        route_handlers,
                        enclosing_contracts,
                        enclosing_signals,
                        enclosing_is_endpoint,
                    );
                }
                return;
            }

            // `net/http`, `chi`, `gin`, `echo`, `fiber` route registrations
            let route_match = match method_name {
                "HandleFunc" | "Handle" | "Any" => {
                    if arg_nodes.len() >= 2 {
                        first_quoted_literal(node_text(arg_nodes[0], source))
                            .map(|r| (None, r, arg_nodes[1]))
                    } else {
                        None
                    }
                }
                "Get" | "GET" | "Post" | "POST" | "Put" | "PUT" | "Delete" | "DELETE" | "Patch"
                | "PATCH" | "Head" | "HEAD" | "Options" | "OPTIONS" => {
                    let is_http_client = recv_text == "http" && arg_nodes.len() == 1;
                    if !is_http_client && arg_nodes.len() >= 2 {
                        first_quoted_literal(node_text(arg_nodes[0], source))
                            .map(|r| (normalize_http_method(method_name), r, arg_nodes[1]))
                    } else {
                        None
                    }
                }
                "Method" | "MethodFunc" | "Add" => {
                    if arg_nodes.len() >= 3 {
                        let m = first_quoted_literal(node_text(arg_nodes[0], source))
                            .and_then(|s| normalize_http_method(&s));
                        first_quoted_literal(node_text(arg_nodes[1], source))
                            .map(|r| (m, r, arg_nodes[2]))
                    } else {
                        None
                    }
                }
                _ => None,
            };

            if let Some((http_method, raw_route, handler_arg)) = route_match {
                let full_route = compose_http_route(effective_prefix, &raw_route);
                if let Some(handler_name) = extract_go_handler_name(handler_arg, source) {
                    route_handlers
                        .entry(handler_name)
                        .or_default()
                        .push((http_method, full_route));
                } else {
                    // Inline anonymous handler or external handler: attach contract to enclosing setup fn.
                    *enclosing_is_endpoint = true;
                    if !enclosing_signals.contains(&RoleSignal::HttpEndpoint) {
                        enclosing_signals.push(RoleSignal::HttpEndpoint);
                    }
                    if let Some(rec) = make_http_contract(
                        http_method.as_deref(),
                        &full_route,
                        ContractPolarity::Provider,
                    ) {
                        enclosing_contracts.push(rec);
                    }
                }
            }
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        scan_go_router_registrations(
            child,
            source,
            prefix,
            group_prefixes,
            route_handlers,
            enclosing_contracts,
            enclosing_signals,
            enclosing_is_endpoint,
        );
    }
}

fn unwrap_go_expr_list(node: Node<'_>) -> Option<Node<'_>> {
    if node.kind() == "expression_list" {
        let mut cursor = node.walk();
        return node.named_children(&mut cursor).next();
    }
    Some(node)
}

fn named_arg_children(args: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = args.walk();
    args.named_children(&mut cursor).collect()
}

fn extract_go_handler_name(node: Node<'_>, source: &str) -> Option<String> {
    match node.kind() {
        "identifier" => {
            let s = node_text(node, source).trim();
            (!s.is_empty()).then(|| s.to_string())
        }
        "selector_expression" => {
            let field = node.child_by_field_name("field")?;
            let fname = node_text(field, source).trim();
            (!fname.is_empty()).then(|| fname.to_string())
        }
        _ => None,
    }
}

fn collect_go_body_refs(
    node: Node<'_>,
    source: &str,
    local_var_types: &mut Vec<(String, String)>,
    refs: &mut Vec<RawReference>,
    role_signals: &mut Vec<RoleSignal>,
    contracts: &mut Vec<ContractRecord>,
) {
    match node.kind() {
        "short_var_declaration" => {
            if let (Some(left), Some(right)) = (
                node.child_by_field_name("left"),
                node.child_by_field_name("right"),
            ) && let Some(rhs) = unwrap_go_expr_list(right)
            {
                let lhs_text = node_text(left, source).trim();
                if !lhs_text.is_empty()
                    && !lhs_text.contains(',')
                    && lhs_text != "_"
                    && let Some(inferred) = infer_go_expr_type(rhs, source)
                {
                    local_var_types.push((lhs_text.to_string(), inferred));
                }
            }
        }
        "var_declaration" => {
            let mut cursor = node.walk();
            for spec in node.children(&mut cursor) {
                if spec.kind() == "var_spec"
                    && let Some(name_node) = spec.child_by_field_name("name")
                    && let Some(ty_node) = spec.child_by_field_name("type")
                {
                    let vname = node_text(name_node, source).trim();
                    let tname = clean_go_type_name(node_text(ty_node, source));
                    if !vname.is_empty() && !tname.is_empty() && !is_go_builtin_type(&tname) {
                        local_var_types.push((vname.to_string(), tname));
                    }
                }
            }
        }
        "interpreted_string_literal" | "raw_string_literal" => {
            let raw = node_text(node, source);
            let sql_contracts = extract_embedded_sql_contracts(raw);
            if !sql_contracts.is_empty() {
                if !role_signals.contains(&RoleSignal::EmbeddedSqlQuery) {
                    role_signals.push(RoleSignal::EmbeddedSqlQuery);
                }
                contracts.extend(sql_contracts);
            }
        }
        "composite_literal" => {
            if let Some(ty) = node.child_by_field_name("type") {
                collect_go_type_refs(ty, source, "", refs);
            }
        }
        "call_expression" => {
            if let Some(func) = node.child_by_field_name("function") {
                let args_opt = node.child_by_field_name("arguments");
                match func.kind() {
                    "identifier" => {
                        let name = node_text(func, source).trim();
                        if !name.is_empty() && !is_go_builtin_func(name) {
                            refs.push(RawReference::DirectCall {
                                name: name.to_string(),
                            });
                        }
                    }
                    "selector_expression" => {
                        if let (Some(base_node), Some(field_node)) = (
                            func.child_by_field_name("operand"),
                            func.child_by_field_name("field"),
                        ) {
                            let member = node_text(field_node, source).trim();
                            let base_raw = node_text(base_node, source).trim();
                            let base_ident = match base_node.kind() {
                                "selector_expression" => base_node
                                    .child_by_field_name("field")
                                    .map(|f| node_text(f, source).trim())
                                    .unwrap_or(base_raw),
                                _ => base_raw,
                            };

                            if !base_ident.is_empty() && !member.is_empty() {
                                refs.push(RawReference::MemberCall {
                                    base: base_ident.to_string(),
                                    member: member.to_string(),
                                    is_static_path: false,
                                });
                            }

                            detect_go_call_contracts(
                                base_raw,
                                member,
                                args_opt,
                                source,
                                role_signals,
                                contracts,
                            );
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
        collect_go_body_refs(
            child,
            source,
            local_var_types,
            refs,
            role_signals,
            contracts,
        );
    }
}

fn infer_go_expr_type(expr: Node<'_>, source: &str) -> Option<String> {
    match expr.kind() {
        "unary_expression" => {
            if let Some(operand) = expr.child_by_field_name("operand") {
                return infer_go_expr_type(operand, source);
            }
            None
        }
        "composite_literal" => expr
            .child_by_field_name("type")
            .map(|t| clean_go_type_name(node_text(t, source)))
            .filter(|s| !s.is_empty()),
        "call_expression" => {
            let func = expr.child_by_field_name("function")?;
            let fn_name = match func.kind() {
                "identifier" => node_text(func, source).trim().to_string(),
                "selector_expression" => {
                    let pkg = func
                        .child_by_field_name("operand")
                        .map(|o| node_text(o, source).trim())
                        .unwrap_or("");
                    let sym = func
                        .child_by_field_name("field")
                        .map(|f| node_text(f, source).trim())
                        .unwrap_or("");
                    if let Some(stripped) = sym.strip_prefix("New")
                        && !stripped.is_empty()
                    {
                        return Some(if pkg.is_empty() {
                            stripped.to_string()
                        } else {
                            format!("{pkg}.{stripped}")
                        });
                    }
                    String::new()
                }
                _ => String::new(),
            };
            fn_name
                .strip_prefix("New")
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        }
        _ => None,
    }
}

fn detect_go_call_contracts(
    base_raw: &str,
    member: &str,
    args_opt: Option<Node<'_>>,
    source: &str,
    role_signals: &mut Vec<RoleSignal>,
    contracts: &mut Vec<ContractRecord>,
) {
    let base_leaf = base_raw.rsplit('.').next().unwrap_or(base_raw).trim();
    let args_text = args_opt.map(|a| node_text(a, source)).unwrap_or("");

    // Outbound HTTP (`http.Get`, `http.Post`, `http.NewRequest("POST", ...)`)
    if base_leaf == "http" {
        match member {
            "Get" | "Head" | "Post" | "PostForm" => {
                if let Some(lit) = first_quoted_literal(args_text) {
                    let method = if member.starts_with("Post") {
                        Some("POST")
                    } else {
                        Some("GET")
                    };
                    if let Some(rec) = make_http_contract(method, &lit, ContractPolarity::Consumer)
                    {
                        contracts.push(rec);
                    }
                }
            }
            "NewRequest" | "NewRequestWithContext" => {
                if let Some(args) = args_opt {
                    let arg_nodes = named_arg_children(args);
                    let offset = usize::from(member == "NewRequestWithContext");
                    if arg_nodes.len() > offset + 1 {
                        let m = first_quoted_literal(node_text(arg_nodes[offset], source));
                        let url = first_quoted_literal(node_text(arg_nodes[offset + 1], source));
                        if let Some(u) = url
                            && let Some(rec) =
                                make_http_contract(m.as_deref(), &u, ContractPolarity::Consumer)
                        {
                            contracts.push(rec);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // gRPC Server registration (`pb.RegisterOrderServiceServer(s, impl)`)
    if let Some(svc) = member
        .strip_prefix("Register")
        .and_then(|s| s.strip_suffix("Server"))
        && !svc.is_empty()
        && let Some(rk) = normalize_rpc_or_topic_key(&format!("{base_leaf}.{svc}"))
    {
        contracts.push(ContractRecord {
            key: rk,
            polarity: ContractPolarity::Provider,
            http_method: None,
        });
    }

    // gRPC Client constructor (`pb.NewOrderServiceClient(conn)`)
    if let Some(svc) = member
        .strip_prefix("New")
        .and_then(|s| s.strip_suffix("Client"))
        && !svc.is_empty()
        && let Some(rk) = normalize_rpc_or_topic_key(&format!("{base_leaf}.{svc}"))
    {
        contracts.push(ContractRecord {
            key: rk,
            polarity: ContractPolarity::Consumer,
            http_method: None,
        });
    }

    // gRPC `conn.Invoke(ctx, "/pkg.Service/Method", ...)` or `NewStream(...)`
    if matches!(member, "Invoke" | "NewStream")
        && let Some(lit) = first_quoted_literal(args_text)
        && let Some(trimmed) = lit.strip_prefix('/')
        && let Some((full_svc, rpc_method)) = trimmed.split_once('/')
        && !full_svc.is_empty()
        && !rpc_method.is_empty()
    {
        if let Some(rk_full) = normalize_rpc_or_topic_key(&format!("{full_svc}.{rpc_method}")) {
            contracts.push(ContractRecord {
                key: rk_full,
                polarity: ContractPolarity::Consumer,
                http_method: None,
            });
        }
        let short_svc = full_svc.rsplit('.').next().unwrap_or(full_svc);
        if let Some(rk_short) = normalize_rpc_or_topic_key(&format!("{short_svc}.{rpc_method}")) {
            contracts.push(ContractRecord {
                key: rk_short,
                polarity: ContractPolarity::Consumer,
                http_method: None,
            });
        }
    }

    // GORM / database helpers (`db.Table("orders").Find(...)` / `.Create(...)`)
    if member == "Table"
        && let Some(tbl) = first_quoted_literal(args_text)
    {
        if !role_signals.contains(&RoleSignal::EmbeddedSqlQuery) {
            role_signals.push(RoleSignal::EmbeddedSqlQuery);
        }
        let lower_tbl = tbl.to_ascii_lowercase();
        let parent_chain = args_opt
            .and_then(|a| a.parent())
            .and_then(|c| c.parent())
            .map(|p| node_text(p, source))
            .unwrap_or("");
        let is_write = parent_chain.contains(".Create(")
            || parent_chain.contains(".Save(")
            || parent_chain.contains(".Update(")
            || parent_chain.contains(".Updates(")
            || parent_chain.contains(".Delete(");
        contracts.push(ContractRecord {
            key: format!("sql:{lower_tbl}"),
            polarity: if is_write {
                ContractPolarity::Producer
            } else {
                ContractPolarity::Consumer
            },
            http_method: None,
        });
    }

    // Messaging (Kafka / NATS / SQS)
    match member {
        "Publish" | "PublishMsg" | "SendMessage" | "WriteMessages" | "Produce" => {
            if !role_signals.contains(&RoleSignal::MessagingPublishCall) {
                role_signals.push(RoleSignal::MessagingPublishCall);
            }
            if let Some(lit) = first_quoted_literal(args_text)
                && let Some(rk) = normalize_rpc_or_topic_key(&lit)
            {
                contracts.push(ContractRecord {
                    key: rk,
                    polarity: ContractPolarity::Producer,
                    http_method: None,
                });
            }
        }
        "Subscribe" | "QueueSubscribe" | "Consume" | "ReceiveMessage" | "ReadMessage" => {
            if !role_signals.contains(&RoleSignal::MessagingConsumeCall) {
                role_signals.push(RoleSignal::MessagingConsumeCall);
            }
            if let Some(lit) = first_quoted_literal(args_text)
                && let Some(rk) = normalize_rpc_or_topic_key(&lit)
            {
                contracts.push(ContractRecord {
                    key: rk,
                    polarity: ContractPolarity::Consumer,
                    http_method: None,
                });
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn resync_go_errored_siblings(
    root: Node<'_>,
    source: &str,
    base_offset: usize,
    is_test_file: bool,
    lang: &Language,
    package_name: &mut Option<String>,
    imports: &mut Vec<RawImport>,
    items: &mut Vec<GoEntityItem>,
    route_handlers: &mut BTreeMap<String, Vec<(Option<String>, String)>>,
    struct_fields: &mut BTreeMap<String, Vec<(String, String)>>,
) {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if !child.has_error() {
            continue;
        }
        let slice = node_text(child, source);
        if let Some(rel_off) = find_next_go_decl_offset(slice) {
            let suffix = &slice[rel_off..];
            let next_base = base_offset + child.start_byte() + rel_off;
            let mut parser = Parser::new();
            let _ = parser.set_language(lang);
            if let Some(sub_tree) = parser.parse(suffix, None) {
                let sub_root = sub_tree.root_node();
                let sub_idx = collect_bundled_query_index(bundled_go_query(), sub_root, suffix);
                collect_go_items(
                    sub_root,
                    suffix,
                    next_base,
                    is_test_file,
                    &sub_idx,
                    package_name,
                    imports,
                    items,
                    route_handlers,
                    struct_fields,
                );
                if sub_root.has_error() {
                    resync_go_errored_siblings(
                        sub_root,
                        suffix,
                        next_base,
                        is_test_file,
                        lang,
                        package_name,
                        imports,
                        items,
                        route_handlers,
                        struct_fields,
                    );
                }
            }
        }
    }
}

fn find_next_go_decl_offset(errored_slice: &str) -> Option<usize> {
    const PREFIXES: &[&str] = &["func ", "type ", "import ", "var ", "const "];
    let mut offset = 0usize;
    for (line_idx, line) in errored_slice.split_inclusive('\n').enumerate() {
        if line_idx > 0 && PREFIXES.iter().any(|p| line.starts_with(p)) {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

fn extract_go_leading_doc_comment(source: &str, start_byte: usize) -> Option<String> {
    let prefix = source.get(..start_byte.min(source.len()))?;
    let nl = prefix.rfind('\n')?;
    let lines: Vec<&str> = prefix[..nl].split('\n').collect();
    if lines.is_empty() {
        return None;
    }

    let mut idx = lines.len();
    let last = lines[idx - 1].trim();
    if last.starts_with("//") {
        let mut collected = Vec::new();
        while idx > 0 {
            let t = lines[idx - 1].trim();
            if t.starts_with("//") {
                let stripped = t.trim_start_matches('/');
                collected.push(format!("///{stripped}"));
                idx -= 1;
            } else {
                break;
            }
        }
        collected.reverse();
        return clean_doc_summary(&collected.join("\n"));
    }

    if last.ends_with("*/") {
        let mut collected = Vec::new();
        while idx > 0 {
            idx -= 1;
            let t = lines[idx].trim();
            collected.push(t);
            if t.starts_with("/*") {
                collected.reverse();
                return clean_doc_summary(&collected.join("\n"));
            }
        }
    }

    None
}

fn extract_go_module_doc_comment(source: &str) -> Option<String> {
    let mut collected = Vec::new();
    for line in source.lines() {
        let t = line.trim();
        if t.is_empty() {
            if collected.is_empty() {
                continue;
            }
            return None;
        }
        if t.starts_with("//") {
            // Skip build tags (`//go:build`, `// +build`)
            if t.starts_with("//go:build") || t.starts_with("// +build") {
                continue;
            }
            collected.push(format!("///{}", t.trim_start_matches('/')));
        } else if t.starts_with("package ") && !collected.is_empty() {
            return clean_doc_summary(&collected.join("\n"));
        } else {
            return None;
        }
    }
    None
}

fn go_visibility(ident: &str) -> Visibility {
    match ident.chars().next() {
        Some(ch) if ch.is_uppercase() => Visibility::Public,
        _ => Visibility::Private,
    }
}

fn clean_go_type_name(raw: &str) -> String {
    let no_generics = raw.split('[').next().unwrap_or(raw).trim();
    no_generics
        .trim_start_matches('*')
        .trim_start_matches("[]")
        .trim()
        .to_string()
}

fn is_go_builtin_type(ty: &str) -> bool {
    matches!(
        ty,
        "bool"
            | "string"
            | "int"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "uint"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "uintptr"
            | "byte"
            | "rune"
            | "float32"
            | "float64"
            | "complex64"
            | "complex128"
            | "error"
            | "any"
    )
}

fn is_go_builtin_func(name: &str) -> bool {
    matches!(
        name,
        "append"
            | "cap"
            | "clear"
            | "close"
            | "complex"
            | "copy"
            | "delete"
            | "imag"
            | "len"
            | "make"
            | "max"
            | "min"
            | "new"
            | "panic"
            | "print"
            | "println"
            | "real"
            | "recover"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_go_mod_and_go_work_manifests() {
        let mod_file = parse_go_mod(
            "go.mod",
            r#"
module example.com/acme/orders

go 1.23

require (
    github.com/go-chi/chi/v5 v5.0.12
    github.com/jackc/pgx/v5 v5.6.0 // indirect
)

replace example.com/acme/shared => ../shared
"#,
        );
        let m = mod_file.manifest.expect("go.mod manifest");
        assert_eq!(m.ecosystem, "go");
        assert_eq!(m.package_name.as_deref(), Some("example.com/acme/orders"));
        assert_eq!(
            m.external_packages,
            vec![
                "github.com/go-chi/chi/v5".to_string(),
                "github.com/jackc/pgx/v5".to_string()
            ]
        );
        assert_eq!(
            m.replace_directives
                .get("example.com/acme/shared")
                .map(String::as_str),
            Some("../shared")
        );

        let work_file = parse_go_work(
            "go.work",
            r#"
go 1.23

use (
    ./services/orders
    ./libs/shared
)
"#,
        );
        let wm = work_file.manifest.expect("go.work manifest");
        assert_eq!(
            wm.workspace_dirs,
            vec!["libs/shared".to_string(), "services/orders".to_string()]
        );
    }

    #[test]
    fn extracts_go_types_methods_routes_sql_tests_and_parse_errors() {
        let src = r#"
// Package orders implements order processing.
package orders

import (
    "database/sql"
    _ "github.com/lib/pq"
    "github.com/go-chi/chi/v5"
)

type OrderStore interface {
    LoadOrder(id string) error
}

type BaseService struct{}

// OrderHandler handles HTTP requests for orders.
type OrderHandler struct {
    BaseService
    db *sql.DB
}

// CreateOrder creates a new order in Postgres.
func (h *OrderHandler) CreateOrder(id string) error {
    _, err := h.db.Exec("INSERT INTO orders (id) VALUES ($1)", id)
    return err
}

func RegisterRoutes(r chi.Router, h *OrderHandler) {
    r.Route("/api/v1", func(r chi.Router) {
        r.Post("/orders", h.CreateOrder)
    })
}

func helperPrivate() {}
"#;
        let extracted = extract_go_file("internal/orders/handler.go", src);
        assert!(!extracted.has_parse_error);
        assert!(!extracted.is_test_file);
        assert_eq!(extract_go_package_name(&extracted), Some("orders"));
        assert_eq!(
            extracted.module_doc_summary.as_deref(),
            Some("Package orders implements order processing.")
        );
        assert_eq!(extracted.imports.len(), 3);
        assert_eq!(extracted.imports[2].local_alias, "chi");

        let handler = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "OrderHandler")
            .expect("OrderHandler struct");
        assert_eq!(handler.visibility, Visibility::Public);
        assert!(
            handler
                .inheritances
                .iter()
                .any(|i| { i.kind == InheritanceKind::Extends && i.target_name == "BaseService" })
        );

        let create = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "OrderHandler::CreateOrder")
            .expect("OrderHandler::CreateOrder");
        assert_eq!(create.kind, EntityKind::Endpoint);
        assert!(create.role_signals.contains(&RoleSignal::HttpEndpoint));
        assert!(create.role_signals.contains(&RoleSignal::EmbeddedSqlQuery));
        assert!(create.contracts.iter().any(|c| {
            c.key == "http:POST:/api/v1/orders" && c.polarity == ContractPolarity::Provider
        }));
        assert!(
            create
                .contracts
                .iter()
                .any(|c| { c.key == "sql:orders" && c.polarity == ContractPolarity::Producer })
        );

        let priv_fn = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "helperPrivate")
            .expect("helperPrivate");
        assert_eq!(priv_fn.visibility, Visibility::Private);

        // Parse-error resilience preserving valid sibling declarations
        let broken = r#"
package orders

func BrokenFunc( {
    unclosed
}

func ValidSibling() int {
    return 42
}
"#;
        let recovered = extract_go_file("internal/orders/broken.go", broken);
        assert!(recovered.has_parse_error);
        assert!(
            recovered
                .entities
                .iter()
                .any(|e| e.qualified_name == "ValidSibling"),
            "expected ValidSibling preserved after parse error, got {:?}",
            recovered
                .entities
                .iter()
                .map(|e| &e.qualified_name)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn extracts_go_grpc_echo_gin_fiber_and_messaging_contracts() {
        let src = r#"
package transport

import (
    "context"
    billingpb "example.com/acme/gen/billingpb"
    "google.golang.org/grpc"
)

type BillingServer struct {
    billingpb.UnimplementedBillingServiceServer
}

func (s *BillingServer) Charge(ctx context.Context, req *billingpb.ChargeRequest) (*billingpb.ChargeReply, error) {
    return nil, nil
}

func CallRemoteCharge(conn *grpc.ClientConn, nc any) error {
    client := billingpb.NewBillingServiceClient(conn)
    _, _ = client.Charge(context.Background(), nil)
    _ = conn.Invoke(context.Background(), "/billing.v1.BillingService/Charge", nil, nil)
    _ = nc
    return nil
}

func SetupGinAndFiber(r any, app any) {
    v1 := r.Group("/api/v2")
    v1.GET("/invoices/:id", GetInvoice)
    api := app.Group("/fiber")
    api.Post("/webhooks", HandleWebhook)
}

func GetInvoice() {}
func HandleWebhook() {}
"#;
        let f = extract_go_file("internal/transport/routes.go", src);
        let charge_srv = f
            .entities
            .iter()
            .find(|e| e.qualified_name == "BillingServer::Charge")
            .expect("BillingServer::Charge");
        assert_eq!(charge_srv.kind, EntityKind::Endpoint);
        assert!(charge_srv.contracts.iter().any(|c| {
            c.key == "rpc:billingservice.charge" && c.polarity == ContractPolarity::Provider
        }));

        let caller = f
            .entities
            .iter()
            .find(|e| e.qualified_name == "CallRemoteCharge")
            .expect("CallRemoteCharge");
        assert!(caller.contracts.iter().any(|c| {
            c.key == "rpc:billingservice.charge" && c.polarity == ContractPolarity::Consumer
        }));
        assert!(caller.contracts.iter().any(|c| {
            c.key == "rpc:billing.v1.billingservice.charge"
                && c.polarity == ContractPolarity::Consumer
        }));

        let inv = f
            .entities
            .iter()
            .find(|e| e.qualified_name == "GetInvoice")
            .expect("GetInvoice");
        assert_eq!(inv.kind, EntityKind::Endpoint);
        assert!(inv.contracts.iter().any(|c| {
            c.key == "http:GET:/api/v2/invoices/{}" && c.polarity == ContractPolarity::Provider
        }));

        let wh = f
            .entities
            .iter()
            .find(|e| e.qualified_name == "HandleWebhook")
            .expect("HandleWebhook");
        assert!(wh.contracts.iter().any(|c| {
            c.key == "http:POST:/fiber/webhooks" && c.polarity == ContractPolarity::Provider
        }));
    }
}
