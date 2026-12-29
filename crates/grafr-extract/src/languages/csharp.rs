use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use grafr_core::iri::disambiguated_qualified_symbol;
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

const CSHARP_SCM: &str = include_str!("../../queries/c_sharp.scm");

pub fn bundled_csharp_query() -> &'static Query {
    static QUERY: OnceLock<Query> = OnceLock::new();
    QUERY.get_or_init(|| {
        let lang: Language = tree_sitter_c_sharp::LANGUAGE.into();
        Query::new(&lang, CSHARP_SCM).expect("valid bundled queries/c_sharp.scm")
    })
}

#[derive(Default)]
struct CsCollectAcc {
    imports: Vec<RawImport>,
    items: Vec<CsEntityItem>,
    minimal_api_routes: Vec<MinimalApiRoute>,
    top_level_refs: Vec<RawReference>,
    file_scoped_namespace: Option<String>,
}

struct CsEntityItem {
    entity: ExtractedEntity,
    span: (usize, usize),
}

struct MinimalApiRoute {
    method: Option<String>,
    route: String,
    handler_name: Option<String>,
    span: (usize, usize),
    references: Vec<RawReference>,
    contracts: Vec<ContractRecord>,
}

/// Public Pass-1 entrypoint for C# source files.
pub fn extract_csharp_file(repo_rel_path: &str, source: &str) -> ExtractedFile {
    extract_csharp_with_queries(repo_rel_path, source, &[])
}

/// Alias matching `extract_<lang>` naming in sibling language modules.
pub fn extract_csharp(repo_rel_path: &str, source: &str) -> ExtractedFile {
    extract_csharp_file(repo_rel_path, source)
}

/// Pass-1 C# extractor supporting custom `.grafr/queries/c_sharp.scm` overrides.
pub fn extract_csharp_with_queries(
    repo_rel_path: &str,
    source: &str,
    custom_queries: &[Query],
) -> ExtractedFile {
    let is_test_file = is_csharp_test_path(repo_rel_path);
    let lang: Language = tree_sitter_c_sharp::LANGUAGE.into();
    let mut parser = Parser::new();
    let _ = parser.set_language(&lang);

    let Some(tree) = parser.parse(source, None) else {
        return ExtractedFile {
            repo_rel_path: repo_rel_path.to_string(),
            kind: FileKind::CSharp,
            has_parse_error: true,
            is_test_file,
            module_signature: format!("module {repo_rel_path}"),
            module_body_digest: blake3_digest(""),
            module_doc_summary: extract_csharp_module_doc(source),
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
    let query_index = collect_bundled_query_index(bundled_csharp_query(), root, source);
    let mut acc = CsCollectAcc::default();

    collect_csharp_items(
        root,
        source,
        0,
        "",
        is_test_file,
        false,
        &query_index,
        &mut acc,
    );

    if has_parse_error {
        resync_csharp_errored_siblings(root, source, 0, is_test_file, &lang, &mut acc);
    }

    let (mut entities, mut spans) = finalize_csharp_entities(acc.items);

    // Promote Minimal API route handlers or emit synthetic Endpoint entities.
    let mut group_prefixes: BTreeMap<String, String> = BTreeMap::new();
    collect_minimal_api_groups(root, source, &mut group_prefixes);

    for route_item in acc.minimal_api_routes {
        let mut matched = false;
        if let Some(ref handler) = route_item.handler_name {
            let short_handler = handler.rsplit('.').next().unwrap_or(handler);
            for ent in &mut entities {
                if matches!(ent.kind, EntityKind::Callable | EntityKind::Endpoint)
                    && (ent.qualified_name == *handler
                        || ent.short_name == short_handler
                        || ent.qualified_name.ends_with(&format!("::{short_handler}")))
                {
                    ent.kind = EntityKind::Endpoint;
                    if !ent.role_signals.contains(&RoleSignal::HttpEndpoint) {
                        ent.role_signals.push(RoleSignal::HttpEndpoint);
                    }
                    if let Some(rec) = make_http_contract(
                        route_item.method.as_deref(),
                        &route_item.route,
                        ContractPolarity::Provider,
                    ) && !ent.contracts.contains(&rec)
                    {
                        ent.contracts.push(rec);
                    }
                    matched = true;
                }
            }
        }

        if !matched {
            let verb = route_item.method.as_deref().unwrap_or("ANY");
            let norm_path = crate::contracts::normalize_http_route_path(&route_item.route)
                .unwrap_or_else(|| route_item.route.clone());
            let qname = format!("MinimalApi::{verb} {norm_path}");
            let mut contracts = route_item.contracts;
            if let Some(rec) = make_http_contract(
                route_item.method.as_deref(),
                &route_item.route,
                ContractPolarity::Provider,
            ) && !contracts.contains(&rec)
            {
                contracts.push(rec);
            }
            let (sl, el) = byte_span_to_lines(source, route_item.span);
            entities.push(ExtractedEntity {
                qualified_name: qname.clone(),
                short_name: format!("{verb} {norm_path}"),
                enclosing_type: None,
                kind: EntityKind::Endpoint,
                visibility: Visibility::Public,
                signature: format!("Map{verb}(\"{}\")", route_item.route),
                body_digest: blake3_digest(
                    source
                        .get(route_item.span.0..route_item.span.1)
                        .unwrap_or(""),
                ),
                start_line: sl,
                end_line: el,
                doc_summary: None,
                references: route_item.references,
                local_var_types: Vec::new(),
                role_signals: vec![RoleSignal::HttpEndpoint],
                contracts,
                inheritances: Vec::new(),
                is_test_entity: is_test_file,
            });
            spans.push(route_item.span);
        }
    }

    for (ent, span) in entities.iter_mut().zip(spans.iter().copied()) {
        let (start_line, end_line) = byte_span_to_lines(source, span);
        ent.start_line = start_line;
        ent.end_line = end_line;
        if ent.doc_summary.is_none() {
            ent.doc_summary = extract_csharp_doc_summary(source, span.0);
        }
        ent.contracts.sort();
        ent.contracts.dedup();
    }

    apply_custom_scm_queries(custom_queries, root, source, &spans, &mut entities);

    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::CSharp,
        has_parse_error,
        is_test_file,
        module_signature: format!("module {repo_rel_path}"),
        module_body_digest: blake3_digest(&normalize_code_fragment(source, FileKind::CSharp)),
        module_doc_summary: extract_csharp_module_doc(source),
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

fn is_csharp_test_path(repo_rel_path: &str) -> bool {
    if crate::walk::is_test_or_fixture_path(repo_rel_path) {
        return true;
    }
    let norm = repo_rel_path.replace('\\', "/");
    norm.split('/')
        .any(|seg| seg.ends_with(".Tests") || seg.ends_with(".Test") || seg == "Tests")
}

/// Parses a `.csproj` XML manifest using `quick-xml`, extracting `<RootNamespace>`,
/// `<AssemblyName>`, `<PackageReference>`, and `<ProjectReference>`.
pub fn parse_csproj(source: &str) -> (bool, Option<ManifestInfo>, Vec<RawImport>) {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let mut reader = Reader::from_str(source);
    reader.config_mut().trim_text(true);

    let mut root_namespace: Option<String> = None;
    let mut assembly_name: Option<String> = None;
    let mut packages: Vec<String> = Vec::new();
    let mut project_refs: Vec<String> = Vec::new();
    let mut imports: Vec<RawImport> = Vec::new();
    let mut current_tag: Option<String> = None;
    let mut has_error = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let tag = e.local_name().as_ref().to_string();
                match tag.as_str() {
                    "PackageReference" => {
                        if let Some(pkg) =
                            xml_attr(&e, "Include").or_else(|| xml_attr(&e, "Update"))
                        {
                            packages.push(pkg);
                        }
                    }
                    "ProjectReference" => {
                        if let Some(raw_path) = xml_attr(&e, "Include") {
                            let norm = raw_path.replace('\\', "/");
                            let alias = norm
                                .rsplit('/')
                                .next()
                                .unwrap_or(&norm)
                                .strip_suffix(".csproj")
                                .unwrap_or(&norm)
                                .to_string();
                            project_refs.push(norm.clone());
                            imports.push(RawImport {
                                module_spec: norm,
                                relative_level: 0,
                                imported_symbol: None,
                                local_alias: alias,
                            });
                        }
                    }
                    _ => {}
                }
                current_tag = Some(tag);
            }
            Ok(Event::Empty(e)) => {
                let tag = e.local_name().as_ref().to_string();
                match tag.as_str() {
                    "PackageReference" => {
                        if let Some(pkg) =
                            xml_attr(&e, "Include").or_else(|| xml_attr(&e, "Update"))
                        {
                            packages.push(pkg);
                        }
                    }
                    "ProjectReference" => {
                        if let Some(raw_path) = xml_attr(&e, "Include") {
                            let norm = raw_path.replace('\\', "/");
                            let alias = norm
                                .rsplit('/')
                                .next()
                                .unwrap_or(&norm)
                                .strip_suffix(".csproj")
                                .unwrap_or(&norm)
                                .to_string();
                            project_refs.push(norm.clone());
                            imports.push(RawImport {
                                module_spec: norm,
                                relative_level: 0,
                                imported_symbol: None,
                                local_alias: alias,
                            });
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(t)) => {
                if let Some(ref tag) = current_tag {
                    let val = t.as_ref().trim().to_string();
                    if !val.is_empty() {
                        match tag.as_str() {
                            "RootNamespace" if root_namespace.is_none() => {
                                root_namespace = Some(val);
                            }
                            "AssemblyName" if assembly_name.is_none() => {
                                assembly_name = Some(val);
                            }
                            _ => {}
                        }
                    }
                }
            }
            Ok(Event::End(_)) => {
                current_tag = None;
            }
            Ok(Event::Eof) => break,
            Err(_) => {
                has_error = true;
                break;
            }
            _ => {}
        }
    }

    packages.sort();
    packages.dedup();
    project_refs.sort();
    project_refs.dedup();

    let package_name = assembly_name.or_else(|| root_namespace.clone());
    (
        has_error,
        Some(ManifestInfo {
            ecosystem: "nuget".to_string(),
            package_name,
            external_packages: packages,
            root_namespace,
            project_refs,
            ..ManifestInfo::default()
        }),
        imports,
    )
}

/// Parses `Directory.Packages.props` Central Package Management XML using `quick-xml`.
pub fn parse_directory_packages_props(source: &str) -> (bool, Option<ManifestInfo>) {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let mut reader = Reader::from_str(source);
    reader.config_mut().trim_text(true);

    let mut packages: Vec<String> = Vec::new();
    let mut has_error = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let tag = e.local_name().as_ref().to_string();
                if matches!(tag.as_str(), "PackageVersion" | "PackageReference")
                    && let Some(pkg) = xml_attr(&e, "Include").or_else(|| xml_attr(&e, "Update"))
                {
                    packages.push(pkg);
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => {
                has_error = true;
                break;
            }
            _ => {}
        }
    }

    packages.sort();
    packages.dedup();
    (
        has_error,
        Some(ManifestInfo {
            ecosystem: "nuget".to_string(),
            external_packages: packages,
            ..ManifestInfo::default()
        }),
    )
}

/// Parses a Visual Studio `.sln` solution file into project references.
pub fn parse_sln(source: &str) -> (bool, Option<ManifestInfo>) {
    let mut project_refs = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("Project(") {
            continue;
        }
        // Ignore Solution Folder GUID `{2150E333-8FDC-42A3-9474-1A3956D46DE8}`.
        if trimmed.contains("2150E333-8FDC-42A3-9474-1A3956D46DE8") {
            continue;
        }
        let Some((_lhs, rhs)) = trimmed.split_once('=') else {
            continue;
        };
        let parts: Vec<&str> = rhs.split(',').collect();
        if parts.len() >= 2 {
            let proj_path = unquote_any(parts[1]).replace('\\', "/");
            if proj_path.ends_with(".csproj")
                || proj_path.ends_with(".fsproj")
                || proj_path.ends_with(".vbproj")
            {
                project_refs.push(proj_path);
            }
        }
    }
    project_refs.sort();
    project_refs.dedup();

    (
        false,
        Some(ManifestInfo {
            ecosystem: "nuget".to_string(),
            project_refs,
            ..ManifestInfo::default()
        }),
    )
}

fn xml_attr(e: &quick_xml::events::BytesStart<'_>, attr_name: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.local_name().as_ref() == attr_name {
            let val = attr.value.trim().to_string();
            if !val.is_empty() {
                return Some(val);
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn collect_csharp_items<'tree>(
    parent: Node<'tree>,
    source: &str,
    base_offset: usize,
    ns_prefix: &str,
    is_test_file: bool,
    in_test_class: bool,
    query_index: &BundledQueryIndex<'_, 'tree>,
    acc: &mut CsCollectAcc,
) {
    let mut active_ns = ns_prefix.to_string();
    let mut cursor = parent.walk();

    for child in parent.children(&mut cursor) {
        if let Some(qmatch) = query_index.match_for_node(child) {
            match qmatch.tag {
                "import" => {
                    if let Some(imp) = parse_csharp_using(child, source) {
                        acc.imports.push(imp);
                    }
                    continue;
                }
                "file_namespace" => {
                    if let Some(name_node) = qmatch
                        .sub_capture("ns_name")
                        .or_else(|| child.child_by_field_name("name"))
                    {
                        let ns = node_text(name_node, source).trim();
                        if !ns.is_empty() {
                            active_ns = if ns_prefix.is_empty() {
                                ns.to_string()
                            } else {
                                format!("{ns_prefix}.{ns}")
                            };
                            acc.file_scoped_namespace = Some(active_ns.clone());
                        }
                    }
                    collect_csharp_items(
                        child,
                        source,
                        base_offset,
                        &active_ns,
                        is_test_file,
                        in_test_class,
                        query_index,
                        acc,
                    );
                    continue;
                }
                "namespace" => {
                    let sub_ns = qmatch
                        .sub_capture("ns_name")
                        .or_else(|| child.child_by_field_name("name"))
                        .map(|n| node_text(n, source).trim())
                        .unwrap_or("");
                    let next_ns = if sub_ns.is_empty() {
                        active_ns.clone()
                    } else if active_ns.is_empty() {
                        sub_ns.to_string()
                    } else {
                        format!("{active_ns}.{sub_ns}")
                    };
                    if let Some(body) = child.child_by_field_name("body") {
                        collect_csharp_items(
                            body,
                            source,
                            base_offset,
                            &next_ns,
                            is_test_file,
                            in_test_class,
                            query_index,
                            acc,
                        );
                    }
                    continue;
                }
                "type_def" => {
                    collect_csharp_type_def(
                        child,
                        source,
                        base_offset,
                        &active_ns,
                        None,
                        is_test_file,
                        in_test_class,
                        acc,
                    );
                    continue;
                }
                "callable" => {
                    // Top-level local function (e.g. inside Program.cs)
                    if let Some(item) = extract_csharp_callable(
                        child,
                        source,
                        base_offset,
                        None,
                        "",
                        &[],
                        &[],
                        is_test_file || in_test_class,
                    ) {
                        acc.items.push(item);
                    }
                    continue;
                }
                _ => {}
            }
        }

        // Top-level statements (e.g. Minimal API `app.MapGet(...)` in `Program.cs`)
        if matches!(
            child.kind(),
            "global_statement" | "expression_statement" | "local_declaration_statement"
        ) {
            scan_csharp_minimal_api_routes(child, source, base_offset, acc);
            let mut sigs = Vec::new();
            let mut contracts = Vec::new();
            let mut vars = Vec::new();
            collect_csharp_body_refs(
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

#[allow(clippy::too_many_arguments)]
fn collect_csharp_type_def(
    node: Node<'_>,
    source: &str,
    base_offset: usize,
    ns_prefix: &str,
    enclosing_type_qname: Option<&str>,
    is_test_file: bool,
    in_test_class: bool,
    acc: &mut CsCollectAcc,
) {
    let Some(name_node) = node.child_by_field_name("name") else {
        return;
    };
    let short_name = node_text(name_node, source).trim().to_string();
    if short_name.is_empty() {
        return;
    }

    let qname = if let Some(enc) = enclosing_type_qname {
        format!("{enc}::{short_name}")
    } else if ns_prefix.is_empty() {
        short_name.clone()
    } else {
        format!("{ns_prefix}.{short_name}")
    };

    let raw_node = node_text(node, source);
    let attrs = collect_node_attributes(node, source);
    let vis = csharp_visibility(node, source);
    let is_interface = node.kind() == "interface_declaration";
    let is_test_cls = is_test_file
        || in_test_class
        || attrs.iter().any(|a| is_test_attribute(&a.name))
        || short_name.ends_with("Tests")
        || short_name.ends_with("Test");

    let mut references = Vec::new();
    let mut inheritances = Vec::new();
    let mut role_signals = Vec::new();
    let mut contracts = Vec::new();
    let mut class_var_types: Vec<(String, String)> = Vec::new();

    // Extract base class & interfaces from `base_list`
    let mut is_db_context = false;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "base_list" {
            let mut seen_class_base = false;
            let mut bc = child.walk();
            for bchild in child.children(&mut bc) {
                if !bchild.is_named() {
                    continue;
                }
                let raw_base = node_text(bchild, source).trim();
                if raw_base.is_empty() {
                    continue;
                }
                collect_type_node_refs(bchild, source, &mut references);
                let base_clean = strip_generic_args(raw_base);
                let base_leaf = base_clean.rsplit('.').next().unwrap_or(&base_clean);

                if matches!(base_leaf, "DbContext" | "IdentityDbContext") {
                    is_db_context = true;
                    role_signals.push(RoleSignal::CustomRepository);
                }

                // MassTransit `IConsumer<OrderPlaced>`
                if base_leaf == "IConsumer"
                    && let Some(msg_type) = extract_first_generic_arg(raw_base)
                    && let Some(rpc_key) = normalize_rpc_or_topic_key(&format!("msg.{msg_type}"))
                {
                    role_signals.push(RoleSignal::CustomEventConsumer);
                    contracts.push(ContractRecord {
                        key: rpc_key,
                        polarity: ContractPolarity::Consumer,
                        http_method: None,
                    });
                }

                let kind = if is_interface {
                    InheritanceKind::Extends
                } else if looks_like_csharp_interface(base_leaf) || seen_class_base {
                    InheritanceKind::Implements
                } else {
                    seen_class_base = true;
                    InheritanceKind::Extends
                };
                inheritances.push(RawInheritance {
                    child_qname: qname.clone(),
                    target_name: base_clean,
                    kind,
                });
            }
        } else if child.kind() == "parameter_list" {
            // C# 12 primary constructor parameters: `class OrderService(IPaymentGateway gateway)`
            extract_csharp_params(child, source, &mut class_var_types, &mut references);
        }
    }

    // Class-level `[Route("api/[controller]")]` prefix & `[Table("orders")]`
    let controller_slug = short_name
        .strip_suffix("Controller")
        .unwrap_or(&short_name)
        .to_ascii_lowercase();
    let mut class_route_prefix: Option<String> = None;
    for attr in &attrs {
        let attr_leaf = attr.name.rsplit('.').next().unwrap_or(&attr.name);
        if matches!(attr_leaf, "Route" | "RouteAttribute")
            && let Some(first_arg) = attr.positional_args.first()
        {
            let resolved = first_arg
                .replace("[controller]", &controller_slug)
                .replace("[Controller]", &controller_slug);
            class_route_prefix = Some(resolved);
        } else if matches!(attr_leaf, "Table" | "TableAttribute")
            && let Some(tbl) = attr.positional_args.first()
            && let Some(clean_tbl) = crate::languages::sql::clean_sql_table_identifier(tbl)
        {
            let ds_span = (
                base_offset + node.start_byte(),
                base_offset + node.end_byte(),
            );
            acc.items.push(CsEntityItem {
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
    }

    // Collect fields, properties, constructors, and methods inside the body.
    let mut body_members: Vec<Node<'_>> = Vec::new();
    let mut dbset_tables: Vec<(String, String)> = Vec::new();
    if let Some(body) = node.child_by_field_name("body") {
        let mut bc = body.walk();
        for member in body.children(&mut bc) {
            match member.kind() {
                "field_declaration" => {
                    extract_csharp_field_types(
                        member,
                        source,
                        &mut class_var_types,
                        &mut references,
                    );
                }
                "property_declaration" => {
                    if let Some((prop_name, prop_type)) =
                        extract_csharp_property_type(member, source, &mut references)
                    {
                        if let Some(inner_entity) = extract_dbset_inner_type(&prop_type) {
                            let table_name = prop_name.to_ascii_lowercase();
                            dbset_tables.push((prop_name.clone(), table_name.clone()));
                            dbset_tables
                                .push((inner_entity.to_ascii_lowercase(), table_name.clone()));
                            let ds_span = (
                                base_offset + member.start_byte(),
                                base_offset + member.end_byte(),
                            );
                            acc.items.push(CsEntityItem {
                                entity: ExtractedEntity {
                                    qualified_name: format!("table::{table_name}"),
                                    short_name: table_name.clone(),
                                    enclosing_type: None,
                                    kind: EntityKind::DataStore,
                                    visibility: Visibility::Public,
                                    signature: format!("DbSet<{inner_entity}> {prop_name}"),
                                    body_digest: blake3_digest(&table_name),
                                    start_line: 1,
                                    end_line: 1,
                                    doc_summary: None,
                                    references: Vec::new(),
                                    local_var_types: Vec::new(),
                                    role_signals: Vec::new(),
                                    contracts: vec![ContractRecord {
                                        key: format!("sql:{table_name}"),
                                        polarity: ContractPolarity::Provider,
                                        http_method: None,
                                    }],
                                    inheritances: Vec::new(),
                                    is_test_entity: is_test_cls,
                                },
                                span: ds_span,
                            });
                            if is_db_context
                                || !role_signals.contains(&RoleSignal::CustomRepository)
                            {
                                role_signals.push(RoleSignal::CustomRepository);
                            }
                        }
                        class_var_types.push((prop_name, strip_generic_args(&prop_type)));
                    }
                }
                "constructor_declaration" => {
                    if let Some(params) = member.child_by_field_name("parameters") {
                        extract_csharp_params(
                            params,
                            source,
                            &mut class_var_types,
                            &mut references,
                        );
                    }
                    body_members.push(member);
                }
                "method_declaration"
                | "class_declaration"
                | "record_declaration"
                | "struct_declaration"
                | "interface_declaration"
                | "enum_declaration" => {
                    body_members.push(member);
                }
                _ => {}
            }
        }
    }

    if (short_name.ends_with("Repository") || short_name.ends_with("Dao"))
        && !role_signals.contains(&RoleSignal::CustomRepository)
    {
        role_signals.push(RoleSignal::CustomRepository);
    }

    let sig = csharp_header_signature(raw_node);
    let body_digest = blake3_digest(&normalize_code_fragment(raw_node, FileKind::CSharp));
    let span = (
        base_offset + node.start_byte(),
        base_offset + node.end_byte(),
    );

    acc.items.push(CsEntityItem {
        entity: ExtractedEntity {
            qualified_name: qname.clone(),
            short_name: short_name.clone(),
            enclosing_type: enclosing_type_qname.map(ToOwned::to_owned),
            kind: EntityKind::TypeDefinition,
            visibility: vis,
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

    for member in body_members {
        match member.kind() {
            "class_declaration"
            | "record_declaration"
            | "struct_declaration"
            | "interface_declaration"
            | "enum_declaration" => {
                collect_csharp_type_def(
                    member,
                    source,
                    base_offset,
                    ns_prefix,
                    Some(&qname),
                    is_test_file,
                    is_test_cls,
                    acc,
                );
            }
            "constructor_declaration" | "method_declaration" => {
                if let Some(item) = extract_csharp_callable(
                    member,
                    source,
                    base_offset,
                    Some(&qname),
                    class_route_prefix.as_deref().unwrap_or(""),
                    &class_var_types,
                    &dbset_tables,
                    is_test_cls,
                ) {
                    acc.items.push(item);
                }
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_csharp_callable(
    node: Node<'_>,
    source: &str,
    base_offset: usize,
    enclosing_type: Option<&str>,
    class_route_prefix: &str,
    class_var_types: &[(String, String)],
    _dbset_tables: &[(String, String)],
    in_test_class: bool,
) -> Option<CsEntityItem> {
    let name_node = node.child_by_field_name("name")?;
    let short_name = node_text(name_node, source).trim().to_string();
    if short_name.is_empty() {
        return None;
    }

    let raw = node_text(node, source);
    let attrs = collect_node_attributes(node, source);
    let vis = csharp_visibility(node, source);
    let is_ctor = node.kind() == "constructor_declaration";
    let base_qname = match enclosing_type {
        Some(enc) => format!("{enc}::{short_name}"),
        None => short_name.clone(),
    };

    let param_sig = node
        .child_by_field_name("parameters")
        .map(|p| normalize_code_fragment(node_text(p, source), FileKind::CSharp))
        .unwrap_or_default();
    let disambig = if is_ctor || param_sig.len() > 2 {
        Some(param_sig.as_str())
    } else {
        None
    };
    let qname = disambiguated_qualified_symbol(&base_qname, disambig);

    let mut local_var_types = class_var_types.to_vec();
    let mut references = Vec::new();
    let mut role_signals = Vec::new();
    let mut contracts = Vec::new();

    if let Some(params) = node.child_by_field_name("parameters") {
        extract_csharp_params(params, source, &mut local_var_types, &mut references);
    }
    if let Some(ret) = node.child_by_field_name("returns") {
        collect_type_node_refs(ret, source, &mut references);
    }

    let is_test_method = in_test_class || attrs.iter().any(|a| is_test_attribute(&a.name));

    let mut kind = EntityKind::Callable;
    let action_slug = short_name.to_ascii_lowercase();
    for attr in &attrs {
        let leaf = attr.name.rsplit('.').next().unwrap_or(&attr.name);
        let http_method = match leaf {
            "HttpGet" | "HttpGetAttribute" => Some("GET"),
            "HttpPost" | "HttpPostAttribute" => Some("POST"),
            "HttpPut" | "HttpPutAttribute" => Some("PUT"),
            "HttpDelete" | "HttpDeleteAttribute" => Some("DELETE"),
            "HttpPatch" | "HttpPatchAttribute" => Some("PATCH"),
            "HttpHead" | "HttpHeadAttribute" => Some("HEAD"),
            "HttpOptions" | "HttpOptionsAttribute" => Some("OPTIONS"),
            _ => None,
        };
        if let Some(method) = http_method {
            kind = EntityKind::Endpoint;
            if !role_signals.contains(&RoleSignal::HttpEndpoint) {
                role_signals.push(RoleSignal::HttpEndpoint);
            }
            let suffix = attr
                .positional_args
                .first()
                .map(String::as_str)
                .unwrap_or("");
            let composed =
                compose_http_route(class_route_prefix, suffix).replace("[action]", &action_slug);
            if let Some(rec) =
                make_http_contract(Some(method), &composed, ContractPolarity::Provider)
                && !contracts.contains(&rec)
            {
                contracts.push(rec);
            }
        } else if matches!(leaf, "Route" | "RouteAttribute")
            && let Some(route_arg) = attr.positional_args.first()
        {
            kind = EntityKind::Endpoint;
            if !role_signals.contains(&RoleSignal::HttpEndpoint) {
                role_signals.push(RoleSignal::HttpEndpoint);
            }
            let composed =
                compose_http_route(class_route_prefix, route_arg).replace("[action]", &action_slug);
            if let Some(rec) = make_http_contract(None, &composed, ContractPolarity::Provider)
                && !contracts.contains(&rec)
            {
                contracts.push(rec);
            }
        }
    }

    if let Some(body) = node.child_by_field_name("body") {
        collect_csharp_body_refs(
            body,
            source,
            &mut role_signals,
            &mut contracts,
            &mut local_var_types,
            &mut references,
        );
    } else {
        // Expression-bodied member `=> ...`
        let mut mc = node.walk();
        for ch in node.children(&mut mc) {
            if ch.kind() == "arrow_expression_clause" {
                collect_csharp_body_refs(
                    ch,
                    source,
                    &mut role_signals,
                    &mut contracts,
                    &mut local_var_types,
                    &mut references,
                );
            }
        }
    }

    // Also infer EF Core table read/write from method calls like `_db.Orders.Add(...)`
    infer_ef_core_contracts_from_refs(&references, &mut role_signals, &mut contracts);

    let sig = csharp_header_signature(raw);
    let body_digest = blake3_digest(&normalize_code_fragment(raw, FileKind::CSharp));
    let span = (
        base_offset + node.start_byte(),
        base_offset + node.end_byte(),
    );

    Some(CsEntityItem {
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

fn infer_ef_core_contracts_from_refs(
    references: &[RawReference],
    role_signals: &mut Vec<RoleSignal>,
    contracts: &mut Vec<ContractRecord>,
) {
    for r in references {
        if let RawReference::MemberCall { base, member, .. } = r {
            let polarity = match member.as_str() {
                "Add" | "AddAsync" | "AddRange" | "Update" | "Remove" | "ExecuteUpdate"
                | "ExecuteDelete" => Some(ContractPolarity::Producer),
                "Find"
                | "FindAsync"
                | "FirstOrDefault"
                | "FirstOrDefaultAsync"
                | "SingleOrDefaultAsync"
                | "Where"
                | "ToList"
                | "ToListAsync"
                | "AnyAsync" => Some(ContractPolarity::Consumer),
                _ => None,
            };
            if let Some(pol) = polarity {
                let seg = base.rsplit('.').next().unwrap_or(base);
                let lower = seg.trim_start_matches('_').to_ascii_lowercase();
                if !lower.is_empty()
                    && !matches!(
                        lower.as_str(),
                        "db" | "context" | "dbcontext" | "this" | "self" | "list" | "items"
                    )
                {
                    if !role_signals.contains(&RoleSignal::CustomRepository) {
                        role_signals.push(RoleSignal::CustomRepository);
                    }
                    let rec = ContractRecord {
                        key: format!("sql:{lower}"),
                        polarity: pol,
                        http_method: None,
                    };
                    if !contracts.contains(&rec) {
                        contracts.push(rec);
                    }
                }
            }
        }
    }
}

fn collect_csharp_body_refs(
    node: Node<'_>,
    source: &str,
    role_signals: &mut Vec<RoleSignal>,
    contracts: &mut Vec<ContractRecord>,
    local_var_types: &mut Vec<(String, String)>,
    references: &mut Vec<RawReference>,
) {
    match node.kind() {
        "variable_declaration" => {
            if let Some(ty_node) = node.child_by_field_name("type") {
                let ty_raw = node_text(ty_node, source).trim();
                let explicit_ty =
                    (!matches!(ty_raw, "var" | "dynamic" | "")).then(|| strip_generic_args(ty_raw));
                if explicit_ty.is_some() {
                    collect_type_node_refs(ty_node, source, references);
                }
                let mut vc = node.walk();
                for ch in node.children(&mut vc) {
                    if ch.kind() == "variable_declarator"
                        && let Some(name_node) = ch.child_by_field_name("name")
                    {
                        let vname = node_text(name_node, source).trim().to_string();
                        if vname.is_empty() {
                            continue;
                        }
                        if let Some(ref ty_clean) = explicit_ty {
                            local_var_types.push((vname, ty_clean.clone()));
                        } else if let Some(inferred) =
                            find_object_creation_type_in_subtree(ch, source)
                        {
                            local_var_types.push((vname, inferred));
                        }
                    }
                }
            }
        }
        "object_creation_expression" => {
            if let Some(ty_node) = node.child_by_field_name("type") {
                collect_type_node_refs(ty_node, source, references);
                let ty_clean = strip_generic_args(node_text(ty_node, source));
                if !ty_clean.is_empty() {
                    references.push(RawReference::DirectCall { name: ty_clean });
                }
            }
        }
        "invocation_expression" => {
            if let Some(fn_node) = node.child_by_field_name("function") {
                match fn_node.kind() {
                    "identifier" => {
                        let name = node_text(fn_node, source).trim().to_string();
                        if !name.is_empty() {
                            references.push(RawReference::DirectCall { name });
                        }
                    }
                    "member_access_expression" => {
                        if let Some(expr) = fn_node.child_by_field_name("expression")
                            && let Some(mem) = fn_node.child_by_field_name("name")
                        {
                            let member = strip_generic_args(node_text(mem, source));
                            let expr_text = node_text(expr, source).trim();
                            let base_clean = expr_text
                                .strip_prefix("this.")
                                .unwrap_or(expr_text)
                                .to_string();
                            let is_static =
                                base_clean.chars().next().is_some_and(char::is_uppercase);

                            if matches!(
                                member.as_str(),
                                "Publish"
                                    | "PublishAsync"
                                    | "Send"
                                    | "SendAsync"
                                    | "SendMessageAsync"
                                    | "BasicPublish"
                            ) {
                                if !role_signals.contains(&RoleSignal::MessagingPublishCall) {
                                    role_signals.push(RoleSignal::MessagingPublishCall);
                                }
                                if !role_signals.contains(&RoleSignal::CustomEventPublisher) {
                                    role_signals.push(RoleSignal::CustomEventPublisher);
                                }
                                if let Some(args) = node.child_by_field_name("arguments")
                                    && let Some(msg_type) =
                                        extract_csharp_published_message_type(args, source)
                                    && let Some(rpc_key) =
                                        normalize_rpc_or_topic_key(&format!("msg.{msg_type}"))
                                {
                                    contracts.push(ContractRecord {
                                        key: rpc_key,
                                        polarity: ContractPolarity::Producer,
                                        http_method: None,
                                    });
                                }
                            } else if matches!(
                                member.as_str(),
                                "GetAsync"
                                    | "PostAsync"
                                    | "PutAsync"
                                    | "DeleteAsync"
                                    | "PatchAsync"
                            ) && let Some(args) = node.child_by_field_name("arguments")
                                && let Some(url) = first_quoted_literal(node_text(args, source))
                            {
                                let http_m =
                                    member.strip_suffix("Async").and_then(normalize_http_method);
                                if let Some(rec) = make_http_contract(
                                    http_m.as_deref(),
                                    &url,
                                    ContractPolarity::Consumer,
                                ) {
                                    contracts.push(rec);
                                }
                            }

                            if !base_clean.is_empty() && !member.is_empty() {
                                references.push(RawReference::MemberCall {
                                    base: base_clean.clone(),
                                    member: member.clone(),
                                    is_static_path: is_static,
                                });
                                // Also emit inner expression leaf if chained (`_db.Orders.Add(...)`)
                                if let Some((_, inner_leaf)) = base_clean.rsplit_once('.') {
                                    references.push(RawReference::MemberCall {
                                        base: inner_leaf.to_string(),
                                        member,
                                        is_static_path: false,
                                    });
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        "string_literal" | "verbatim_string_literal" | "raw_string_literal" => {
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
        collect_csharp_body_refs(
            ch,
            source,
            role_signals,
            contracts,
            local_var_types,
            references,
        );
    }
}

fn find_object_creation_type_in_subtree(node: Node<'_>, source: &str) -> Option<String> {
    if node.kind() == "object_creation_expression"
        && let Some(ty_node) = node.child_by_field_name("type")
    {
        let ty_clean = strip_generic_args(node_text(ty_node, source));
        if !ty_clean.is_empty() {
            return Some(ty_clean);
        }
    }
    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        if let Some(found) = find_object_creation_type_in_subtree(ch, source) {
            return Some(found);
        }
    }
    None
}

fn extract_csharp_published_message_type(args: Node<'_>, source: &str) -> Option<String> {
    let raw = node_text(args, source);
    if let Some(after_new) = raw.split("new ").nth(1) {
        let ident: String = after_new
            .trim()
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !ident.is_empty() {
            return Some(ident);
        }
    }
    first_quoted_literal(raw)
}

fn scan_csharp_minimal_api_routes(
    node: Node<'_>,
    source: &str,
    base_offset: usize,
    acc: &mut CsCollectAcc,
) {
    if node.kind() == "invocation_expression"
        && let Some(fn_node) = node.child_by_field_name("function")
        && fn_node.kind() == "member_access_expression"
        && let Some(mem) = fn_node.child_by_field_name("name")
    {
        let m_name = node_text(mem, source).trim();
        let http_method = match m_name {
            "MapGet" => Some("GET"),
            "MapPost" => Some("POST"),
            "MapPut" => Some("PUT"),
            "MapDelete" => Some("DELETE"),
            "MapPatch" => Some("PATCH"),
            _ => None,
        };
        if let Some(verb) = http_method
            && let Some(args) = node.child_by_field_name("arguments")
        {
            let mut arg_nodes = Vec::new();
            let mut ac = args.walk();
            for ch in args.children(&mut ac) {
                if ch.kind() == "argument" {
                    arg_nodes.push(ch);
                }
            }
            if let Some(first_arg) = arg_nodes.first()
                && let Some(route) = first_quoted_literal(node_text(*first_arg, source))
            {
                let mut handler_name = None;
                let mut references = Vec::new();
                let mut contracts = Vec::new();
                let mut sigs = Vec::new();
                let mut vars = Vec::new();
                if let Some(second_arg) = arg_nodes.get(1) {
                    let h_text = node_text(*second_arg, source).trim();
                    if h_text
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))
                    {
                        handler_name = Some(h_text.to_string());
                    } else {
                        collect_csharp_body_refs(
                            *second_arg,
                            source,
                            &mut sigs,
                            &mut contracts,
                            &mut vars,
                            &mut references,
                        );
                    }
                }
                acc.minimal_api_routes.push(MinimalApiRoute {
                    method: Some(verb.to_string()),
                    route,
                    handler_name,
                    span: (
                        base_offset + node.start_byte(),
                        base_offset + node.end_byte(),
                    ),
                    references,
                    contracts,
                });
            }
        }
    }

    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        scan_csharp_minimal_api_routes(ch, source, base_offset, acc);
    }
}

fn collect_minimal_api_groups(
    _root: Node<'_>,
    _source: &str,
    _groups: &mut BTreeMap<String, String>,
) {
    // Reserved for MapGroup prefix tracking if needed; routes already normalize via make_http_contract.
}

struct ParsedAttr {
    name: String,
    positional_args: Vec<String>,
}

fn collect_node_attributes(node: Node<'_>, source: &str) -> Vec<ParsedAttr> {
    let mut out = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "attribute_list" {
            let mut ac = child.walk();
            for attr in child.children(&mut ac) {
                if attr.kind() == "attribute"
                    && let Some(name_node) = attr.child_by_field_name("name")
                {
                    let name = node_text(name_node, source).trim().to_string();
                    let mut positional_args = Vec::new();
                    let mut argc = attr.walk();
                    for sub in attr.children(&mut argc) {
                        if sub.kind() == "attribute_argument_list" {
                            let mut sc = sub.walk();
                            for arg in sub.children(&mut sc) {
                                if arg.kind() == "attribute_argument"
                                    && arg.child_by_field_name("name").is_none()
                                    && let Some(lit) = first_quoted_literal(node_text(arg, source))
                                {
                                    positional_args.push(lit);
                                }
                            }
                        }
                    }
                    out.push(ParsedAttr {
                        name,
                        positional_args,
                    });
                }
            }
        }
    }
    out
}

fn parse_csharp_using(node: Node<'_>, source: &str) -> Option<RawImport> {
    let raw = node_text(node, source).trim();
    let is_global = raw.starts_with("global ") || raw.contains("global using ");
    let relative_level = usize::from(is_global);
    let body = raw
        .trim_start_matches("global")
        .trim()
        .strip_prefix("using")?
        .trim()
        .trim_end_matches(';')
        .trim();

    if let Some(static_rest) = body.strip_prefix("static ") {
        let target = static_rest.trim();
        let alias = target.rsplit('.').next().unwrap_or(target).to_string();
        return Some(RawImport {
            module_spec: target.to_string(),
            relative_level,
            imported_symbol: None,
            local_alias: alias,
        });
    }

    if let Some((alias, target)) = body.split_once('=') {
        let alias = alias.trim().to_string();
        let target = target.trim().to_string();
        if !alias.is_empty() && !target.is_empty() {
            return Some(RawImport {
                module_spec: target,
                relative_level,
                imported_symbol: None,
                local_alias: alias,
            });
        }
    }

    let ns = body.trim();
    if ns.is_empty() {
        return None;
    }
    Some(RawImport {
        module_spec: ns.to_string(),
        relative_level,
        imported_symbol: Some("*".to_string()),
        local_alias: "*".to_string(),
    })
}

fn extract_csharp_field_types(
    node: Node<'_>,
    source: &str,
    var_types: &mut Vec<(String, String)>,
    references: &mut Vec<RawReference>,
) {
    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        if ch.kind() == "variable_declaration"
            && let Some(ty_node) = ch.child_by_field_name("type")
        {
            let ty_clean = strip_generic_args(node_text(ty_node, source));
            collect_type_node_refs(ty_node, source, references);
            let mut vc = ch.walk();
            for v in ch.children(&mut vc) {
                if v.kind() == "variable_declarator"
                    && let Some(name_node) = v.child_by_field_name("name")
                {
                    let name = node_text(name_node, source).trim().to_string();
                    if !name.is_empty() && !ty_clean.is_empty() {
                        var_types.push((name, ty_clean.clone()));
                    }
                }
            }
        }
    }
}

fn extract_csharp_property_type(
    node: Node<'_>,
    source: &str,
    references: &mut Vec<RawReference>,
) -> Option<(String, String)> {
    let ty_node = node.child_by_field_name("type")?;
    let name_node = node.child_by_field_name("name")?;
    collect_type_node_refs(ty_node, source, references);
    let prop_name = node_text(name_node, source).trim().to_string();
    let prop_ty = node_text(ty_node, source).trim().to_string();
    (!prop_name.is_empty() && !prop_ty.is_empty()).then_some((prop_name, prop_ty))
}

fn extract_csharp_params(
    params_node: Node<'_>,
    source: &str,
    var_types: &mut Vec<(String, String)>,
    references: &mut Vec<RawReference>,
) {
    let mut cursor = params_node.walk();
    for ch in params_node.children(&mut cursor) {
        if ch.kind() == "parameter"
            && let Some(ty_node) = ch.child_by_field_name("type")
            && let Some(name_node) = ch.child_by_field_name("name")
        {
            collect_type_node_refs(ty_node, source, references);
            let ty_clean = strip_generic_args(node_text(ty_node, source));
            let pname = node_text(name_node, source).trim().to_string();
            if !pname.is_empty() && !ty_clean.is_empty() {
                var_types.push((pname, ty_clean));
            }
        }
    }
}

fn collect_type_node_refs(node: Node<'_>, source: &str, references: &mut Vec<RawReference>) {
    match node.kind() {
        "identifier" => {
            let name = node_text(node, source).trim();
            if !name.is_empty() && !is_csharp_builtin_type(name) {
                references.push(RawReference::SymbolRef {
                    name: name.to_string(),
                });
            }
        }
        "generic_name" => {
            if let Some(name_node) = node.child(0) {
                let name = node_text(name_node, source).trim();
                if !name.is_empty() && !is_csharp_builtin_type(name) {
                    references.push(RawReference::SymbolRef {
                        name: name.to_string(),
                    });
                }
            }
            let mut cursor = node.walk();
            for ch in node.children(&mut cursor) {
                if ch.kind() == "type_argument_list" {
                    collect_type_node_refs(ch, source, references);
                }
            }
        }
        "qualified_name" => {
            let raw = node_text(node, source).trim();
            if let Some((base, member)) = raw.rsplit_once('.') {
                references.push(RawReference::QualifiedTypeRef {
                    base: base.to_string(),
                    member: strip_generic_args(member),
                });
            }
        }
        _ => {
            let mut cursor = node.walk();
            for ch in node.children(&mut cursor) {
                collect_type_node_refs(ch, source, references);
            }
        }
    }
}

fn extract_dbset_inner_type(prop_type: &str) -> Option<String> {
    let trimmed = prop_type.trim();
    let after_dbset = trimmed
        .strip_prefix("DbSet<")
        .or_else(|| trimmed.split("DbSet<").nth(1))?;
    let inner = after_dbset.trim_end_matches(['>', '?', ' ']).trim();
    let leaf = inner.rsplit('.').next().unwrap_or(inner).trim();
    (!leaf.is_empty()).then(|| leaf.to_string())
}

fn extract_first_generic_arg(raw_type: &str) -> Option<String> {
    let open = raw_type.find('<')?;
    let close = raw_type.rfind('>')?;
    if close <= open + 1 {
        return None;
    }
    let inner = raw_type[open + 1..close]
        .split(',')
        .next()
        .unwrap_or("")
        .trim();
    let leaf = inner.rsplit('.').next().unwrap_or(inner).trim();
    (!leaf.is_empty()).then(|| leaf.to_string())
}

fn strip_generic_args(raw: &str) -> String {
    raw.split('<')
        .next()
        .unwrap_or(raw)
        .trim()
        .trim_end_matches('?')
        .trim()
        .to_string()
}

fn looks_like_csharp_interface(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next() == Some('I') && chars.next().is_some_and(char::is_uppercase)
}

fn is_test_attribute(name: &str) -> bool {
    let leaf = name.rsplit('.').next().unwrap_or(name);
    matches!(
        leaf,
        "Fact"
            | "FactAttribute"
            | "Theory"
            | "TheoryAttribute"
            | "Test"
            | "TestAttribute"
            | "TestCase"
            | "TestMethod"
            | "TestClass"
            | "TestFixture"
    )
}

fn is_csharp_builtin_type(name: &str) -> bool {
    matches!(
        name,
        "void"
            | "bool"
            | "byte"
            | "sbyte"
            | "char"
            | "decimal"
            | "double"
            | "float"
            | "int"
            | "uint"
            | "long"
            | "ulong"
            | "short"
            | "ushort"
            | "string"
            | "object"
            | "dynamic"
            | "var"
            | "Task"
            | "ValueTask"
            | "CancellationToken"
            | "IActionResult"
            | "ActionResult"
    )
}

fn csharp_visibility(node: Node<'_>, source: &str) -> Visibility {
    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        if ch.kind() == "modifier" {
            let txt = node_text(ch, source).trim();
            if txt == "public" {
                return Visibility::Public;
            }
            if matches!(txt, "private" | "protected" | "internal") {
                return Visibility::Private;
            }
        }
    }
    Visibility::Private
}

fn csharp_header_signature(raw: &str) -> String {
    let before_brace = raw.split('{').next().unwrap_or(raw);
    let before_arrow = before_brace.split("=>").next().unwrap_or(before_brace);
    normalize_code_fragment(before_arrow, FileKind::CSharp)
}

fn finalize_csharp_entities(
    items: Vec<CsEntityItem>,
) -> (Vec<ExtractedEntity>, Vec<(usize, usize)>) {
    let mut seen: BTreeSet<String> = BTreeSet::new();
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

fn resync_csharp_errored_siblings(
    root: Node<'_>,
    source: &str,
    base_offset: usize,
    is_test_file: bool,
    lang: &Language,
    acc: &mut CsCollectAcc,
) {
    resync_csharp_node(root, source, base_offset, is_test_file, lang, acc, 0);
}

fn resync_csharp_node(
    parent: Node<'_>,
    source: &str,
    base_offset: usize,
    is_test_file: bool,
    lang: &Language,
    acc: &mut CsCollectAcc,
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
        if matches!(
            child.kind(),
            "file_scoped_namespace_declaration" | "namespace_declaration"
        ) {
            let target = child.child_by_field_name("body").unwrap_or(child);
            resync_csharp_node(
                target,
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
        if let Some(rel_off) = find_next_csharp_decl_offset(slice) {
            let suffix = &slice[rel_off..];
            let next_base = base_offset + child.start_byte() + rel_off;
            let mut parser = Parser::new();
            let _ = parser.set_language(lang);
            if let Some(sub_tree) = parser.parse(suffix, None) {
                let sub_root = sub_tree.root_node();
                let sub_query =
                    collect_bundled_query_index(bundled_csharp_query(), sub_root, suffix);
                let ns_prefix = acc.file_scoped_namespace.clone().unwrap_or_default();
                collect_csharp_items(
                    sub_root,
                    suffix,
                    next_base,
                    &ns_prefix,
                    is_test_file,
                    false,
                    &sub_query,
                    acc,
                );
                if sub_root.has_error() {
                    resync_csharp_node(
                        sub_root,
                        suffix,
                        next_base,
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

fn find_next_csharp_decl_offset(slice: &str) -> Option<usize> {
    const PREFIXES: &[&str] = &[
        "namespace ",
        "public ",
        "internal ",
        "private ",
        "protected ",
        "class ",
        "record ",
        "struct ",
        "interface ",
        "enum ",
        "[",
        "using ",
        "global using ",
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

fn extract_csharp_doc_summary(source: &str, start_byte: usize) -> Option<String> {
    let prefix = source.get(..start_byte.min(source.len()))?;
    let nl = prefix.rfind('\n')?;
    let lines: Vec<&str> = prefix[..nl].split('\n').collect();
    let mut idx = lines.len();
    while idx > 0 && lines[idx - 1].trim().starts_with('[') {
        idx -= 1;
    }
    if idx == 0 {
        return None;
    }
    let mut collected = Vec::new();
    while idx > 0 {
        let t = lines[idx - 1].trim();
        if t.starts_with("///") {
            collected.push(t);
            idx -= 1;
        } else {
            break;
        }
    }
    if collected.is_empty() {
        return None;
    }
    collected.reverse();
    let raw_xml = collected
        .into_iter()
        .map(|l| l.trim_start_matches("///").trim())
        .collect::<Vec<_>>()
        .join(" ");
    let cleaned = strip_xml_doc_tags(&raw_xml);
    clean_doc_summary(&cleaned)
}

fn extract_csharp_module_doc(source: &str) -> Option<String> {
    let mut collected = Vec::new();
    for line in source.lines() {
        let t = line.trim();
        if t.is_empty() && collected.is_empty() {
            continue;
        }
        if t.starts_with("///") {
            collected.push(t.trim_start_matches("///").trim());
        } else {
            break;
        }
    }
    if collected.is_empty() {
        None
    } else {
        clean_doc_summary(&strip_xml_doc_tags(&collected.join(" ")))
    }
}

fn strip_xml_doc_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_csproj_directory_packages_props_and_sln() {
        let csproj = r#"
<Project Sdk="Microsoft.NET.Sdk.Web">
  <PropertyGroup>
    <TargetFramework>net8.0</TargetFramework>
    <RootNamespace>Acme.Api</RootNamespace>
    <AssemblyName>Acme.Api</AssemblyName>
  </PropertyGroup>
  <ItemGroup>
    <PackageReference Include="MassTransit" Version="8.2.0" />
    <PackageReference Include="Microsoft.EntityFrameworkCore" Version="8.0.0" />
  </ItemGroup>
  <ItemGroup>
    <ProjectReference Include="..\Acme.Billing\Acme.Billing.csproj" />
  </ItemGroup>
</Project>
"#;
        let (err, manifest, imports) = parse_csproj(csproj);
        assert!(!err);
        let m = manifest.expect("manifest");
        assert_eq!(m.ecosystem, "nuget");
        assert_eq!(m.root_namespace.as_deref(), Some("Acme.Api"));
        assert_eq!(
            m.external_packages,
            vec!["MassTransit", "Microsoft.EntityFrameworkCore"]
        );
        assert_eq!(m.project_refs, vec!["../Acme.Billing/Acme.Billing.csproj"]);
        assert_eq!(imports.len(), 1);
        assert_eq!(imports[0].local_alias, "Acme.Billing");

        let props = r#"
<Project>
  <ItemGroup>
    <PackageVersion Include="xunit" Version="2.7.0" />
    <PackageVersion Include="Npgsql.EntityFrameworkCore.PostgreSQL" Version="8.0.0" />
  </ItemGroup>
</Project>
"#;
        let (perr, pmanifest) = parse_directory_packages_props(props);
        assert!(!perr);
        assert_eq!(
            pmanifest.unwrap().external_packages,
            vec!["Npgsql.EntityFrameworkCore.PostgreSQL", "xunit"]
        );

        let sln = r#"
Microsoft Visual Studio Solution File, Format Version 12.00
Project("{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}") = "Acme.Api", "Acme.Api\Acme.Api.csproj", "{11111111-1111-1111-1111-111111111111}"
EndProject
Project("{2150E333-8FDC-42A3-9474-1A3956D46DE8}") = "Solution Items", "Solution Items", "{22222222-2222-2222-2222-222222222222}"
EndProject
Project("{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}") = "Acme.Tests", "Acme.Tests\Acme.Tests.csproj", "{33333333-3333-3333-3333-333333333333}"
EndProject
"#;
        let (serr, smanifest) = parse_sln(sln);
        assert!(!serr);
        assert_eq!(
            smanifest.unwrap().project_refs,
            vec!["Acme.Api/Acme.Api.csproj", "Acme.Tests/Acme.Tests.csproj"]
        );
    }

    #[test]
    fn extracts_csharp_controller_di_efcore_xunit_and_parse_error_recovery() {
        let src = r#"
using Acme.Billing;
using Microsoft.AspNetCore.Mvc;

namespace Acme.Api.Controllers;

/// <summary>Handles order HTTP requests.</summary>
[ApiController]
[Route("api/[controller]")]
public class OrdersController : ControllerBase
{
    private readonly IOrderService _orders;

    public OrdersController(IOrderService orders)
    {
        _orders = orders;
    }

    [HttpPost("{id}/charge")]
    public IActionResult Charge(string id)
    {
        return Ok(_orders.ChargeOrder(id));
    }
}
"#;
        let extracted = extract_csharp_file("Acme.Api/Controllers/OrdersController.cs", src);
        assert!(!extracted.has_parse_error);
        assert_eq!(extracted.imports.len(), 2);

        let cls = extracted
            .entities
            .iter()
            .find(|e| e.short_name == "OrdersController")
            .expect("OrdersController");
        assert_eq!(cls.qualified_name, "Acme.Api.Controllers.OrdersController");
        assert_eq!(
            cls.doc_summary.as_deref(),
            Some("Handles order HTTP requests.")
        );
        assert!(
            cls.local_var_types
                .iter()
                .any(|(v, t)| v == "_orders" && t == "IOrderService")
        );
        assert!(
            cls.inheritances
                .iter()
                .any(|i| i.target_name == "ControllerBase" && i.kind == InheritanceKind::Extends)
        );

        let charge = extracted
            .entities
            .iter()
            .find(|e| e.short_name == "Charge")
            .expect("Charge endpoint");
        assert_eq!(charge.kind, EntityKind::Endpoint);
        assert!(
            charge
                .contracts
                .iter()
                .any(|c| c.key == "http:POST:/api/orders/{}/charge"
                    && c.polarity == ContractPolarity::Provider)
        );
        assert!(charge.references.iter().any(|r| matches!(
            r,
            RawReference::MemberCall { base, member, .. } if base == "_orders" && member == "ChargeOrder"
        )));

        let broken_src = r#"
namespace Acme.Billing;

public class Broken {
    public void Incomplete(

public class ValidSibling
{
    [Fact]
    public void ShouldRecoverSibling()
    {
    }
}
"#;
        let broken = extract_csharp_file("Acme.Tests/BrokenTests.cs", broken_src);
        assert!(broken.has_parse_error);
        assert!(broken.is_test_file);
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
