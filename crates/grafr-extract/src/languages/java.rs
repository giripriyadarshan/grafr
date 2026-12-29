use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use quick_xml::Reader;
use quick_xml::events::Event;
use tree_sitter::{Language, Node, Parser, Query};

use crate::contracts::{
    compose_http_route, extract_embedded_sql_contracts, first_quoted_literal, make_http_contract,
    normalize_http_method, normalize_rpc_or_topic_key,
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

const JAVA_SCM: &str = include_str!("../../queries/java.scm");

pub fn bundled_java_query() -> &'static Query {
    static QUERY: OnceLock<Query> = OnceLock::new();
    QUERY.get_or_init(|| {
        let lang: Language = tree_sitter_java::LANGUAGE.into();
        Query::new(&lang, JAVA_SCM).expect("valid bundled queries/java.scm")
    })
}

struct JavaEntityItem {
    entity: ExtractedEntity,
    span: (usize, usize),
}

pub fn extract_java_file(repo_rel_path: &str, source: &str) -> ExtractedFile {
    extract_java_with_queries(repo_rel_path, source, &[])
}

pub fn extract_java_with_queries(
    repo_rel_path: &str,
    source: &str,
    custom_queries: &[Query],
) -> ExtractedFile {
    let is_test_file = crate::walk::is_test_or_fixture_path(repo_rel_path);
    let lang: Language = tree_sitter_java::LANGUAGE.into();
    let mut parser = Parser::new();
    let _ = parser.set_language(&lang);

    let Some(tree) = parser.parse(source, None) else {
        return ExtractedFile {
            repo_rel_path: repo_rel_path.to_string(),
            kind: FileKind::Java,
            has_parse_error: true,
            is_test_file,
            module_signature: format!("module {repo_rel_path}"),
            module_body_digest: blake3_digest(""),
            module_doc_summary: extract_java_module_doc_comment(source),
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
    let query_index = collect_bundled_query_index(bundled_java_query(), root, source);

    let mut package_name: Option<String> = None;
    let mut imports = Vec::new();
    let mut items = Vec::new();

    collect_java_items(
        root,
        source,
        0,
        None,
        is_test_file,
        &query_index,
        &mut package_name,
        &mut imports,
        &mut items,
    );

    if has_parse_error {
        resync_java_errored_siblings(
            root,
            source,
            0,
            is_test_file,
            &lang,
            &mut package_name,
            &mut imports,
            &mut items,
        );
    }

    let mut seen_keys = BTreeSet::new();
    items.retain(|item| {
        seen_keys.insert((
            item.entity.qualified_name.clone(),
            item.entity.signature.clone(),
            item.entity.body_digest.clone(),
        ))
    });

    let mut entities = Vec::with_capacity(items.len());
    let mut spans = Vec::with_capacity(items.len());
    for mut item in items {
        let (start_line, end_line) = byte_span_to_lines(source, item.span);
        item.entity.start_line = start_line;
        item.entity.end_line = end_line;
        item.entity.doc_summary = extract_java_leading_doc_comment(source, item.span.0);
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
        kind: FileKind::Java,
        has_parse_error,
        is_test_file,
        module_signature,
        module_body_digest: blake3_digest(&normalize_code_fragment(source, FileKind::Java)),
        module_doc_summary: extract_java_module_doc_comment(source),
        line_count: source_line_count(source),
        imports,
        re_exports: Vec::new(),
        inheritances: Vec::new(),
        top_level_references: Vec::new(),
        entities,
        manifest: None,
        ts_config: None,
        python_all: None,
        router_mounts: Vec::new(),
    }
}

pub fn extract_java_package_name(file: &ExtractedFile) -> Option<&str> {
    let rest = file.module_signature.strip_prefix("package ")?;
    let pkg = rest.split_whitespace().next()?;
    (!pkg.is_empty()).then_some(pkg)
}

pub fn parse_pom_xml(repo_rel_path: &str, source: &str) -> ExtractedFile {
    let (has_parse_error, manifest) = parse_pom_xml_manifest(source);
    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::PomXml,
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

pub fn parse_gradle(repo_rel_path: &str, source: &str) -> ExtractedFile {
    let (has_parse_error, manifest) = parse_gradle_manifest(source);
    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::Gradle,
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

pub fn parse_pom_xml_manifest(source: &str) -> (bool, Option<ManifestInfo>) {
    let mut reader = Reader::from_str(source);
    reader.config_mut().trim_text(true);

    let mut stack: Vec<String> = Vec::new();
    let mut proj_group = String::new();
    let mut parent_group = String::new();
    let mut proj_artifact = String::new();
    let mut modules = Vec::new();
    let mut deps = Vec::new();

    let mut cur_dep_group = String::new();
    let mut cur_dep_artifact = String::new();
    let mut parse_err = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let tag: String = e.name().as_ref().to_string();
                if tag == "dependency" {
                    cur_dep_group.clear();
                    cur_dep_artifact.clear();
                }
                stack.push(tag);
            }
            Ok(Event::End(e)) => {
                let qname = e.name();
                let tag: &str = qname.as_ref();
                if tag == "dependency"
                    && !cur_dep_group.is_empty()
                    && !cur_dep_artifact.is_empty()
                    && !cur_dep_group.starts_with("${")
                {
                    deps.push(format!("{cur_dep_group}:{cur_dep_artifact}"));
                }
                if let Some(pos) = stack.iter().rposition(|t| t == tag) {
                    stack.truncate(pos);
                }
            }
            Ok(Event::Text(t)) => {
                let text = t.as_ref().trim().to_string();
                if text.is_empty() {
                    continue;
                }
                match stack.as_slice() {
                    [a, b] if a == "project" && b == "groupId" => proj_group = text,
                    [a, b] if a == "project" && b == "artifactId" => proj_artifact = text,
                    [a, b, c] if a == "project" && b == "parent" && c == "groupId" => {
                        parent_group = text;
                    }
                    [a, b, c] if a == "project" && b == "modules" && c == "module" => {
                        modules.push(text.trim_matches('/').to_string());
                    }
                    _ if stack.ends_with(&["dependency".to_string(), "groupId".to_string()]) => {
                        cur_dep_group = text;
                    }
                    _ if stack.ends_with(&["dependency".to_string(), "artifactId".to_string()]) => {
                        cur_dep_artifact = text;
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => {
                parse_err = true;
                break;
            }
            _ => {}
        }
    }

    let group = if !proj_group.is_empty() {
        proj_group
    } else {
        parent_group
    };
    let package_name = if !group.is_empty() && !proj_artifact.is_empty() {
        Some(format!("{group}:{proj_artifact}"))
    } else if !proj_artifact.is_empty() {
        Some(proj_artifact)
    } else {
        None
    };

    deps.sort();
    deps.dedup();
    modules.sort();
    modules.dedup();

    (
        parse_err,
        Some(ManifestInfo {
            ecosystem: "maven".to_string(),
            package_name,
            external_packages: deps,
            workspace_dirs: modules,
            ..ManifestInfo::default()
        }),
    )
}

pub fn parse_gradle_manifest(source: &str) -> (bool, Option<ManifestInfo>) {
    let mut root_name: Option<String> = None;
    let mut group_name: Option<String> = None;
    let mut workspace_dirs = Vec::new();
    let mut project_refs = Vec::new();
    let mut deps = Vec::new();

    for raw_line in source.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = line.strip_prefix("rootProject.name")
            && let Some(eq) = rest.trim_start().strip_prefix('=')
            && let Some(lit) = first_quoted_literal(eq)
        {
            root_name = Some(lit);
        } else if line.starts_with("group")
            && let Some(eq) = line["group".len()..].trim_start().strip_prefix('=')
            && let Some(lit) = first_quoted_literal(eq)
        {
            group_name = Some(lit);
        } else if let Some(mut rem) = line.strip_prefix("include") {
            while let Some(lit) = first_quoted_literal(rem) {
                let norm = lit.trim().trim_start_matches(':').replace(':', "/");
                if !norm.is_empty() {
                    workspace_dirs.push(norm);
                }
                let Some(pos) = rem.find(&lit) else {
                    break;
                };
                rem = &rem[pos + lit.len() + 1..];
            }
        }

        // `implementation(project(":billing"))` / `implementation project(':billing')`
        if let Some(idx) = line.find("project(")
            && let Some(lit) = first_quoted_literal(&line[idx..])
        {
            let norm = lit.trim().trim_start_matches(':').replace(':', "/");
            if !norm.is_empty() {
                project_refs.push(norm);
            }
        }

        // Standard Gradle dependency configurations (`implementation`, `api`, `compileOnly`, etc.)
        const GRADLE_CONFIGS: &[&str] = &[
            "implementation",
            "api",
            "compileOnly",
            "runtimeOnly",
            "testImplementation",
            "testCompileOnly",
            "testRuntimeOnly",
            "annotationProcessor",
            "kapt",
            "ksp",
        ];
        if GRADLE_CONFIGS
            .iter()
            .any(|cfg| line.starts_with(cfg) && line[cfg.len()..].starts_with([' ', '(', '\t']))
        {
            if let Some(lit) = first_quoted_literal(line)
                && let Some((grp, art)) = parse_maven_coord(&lit)
            {
                deps.push(format!("{grp}:{art}"));
            }
            // Groovy map notation: `implementation group: 'org.foo', name: 'bar', version: '1.0'`
            if line.contains("group:")
                && line.contains("name:")
                && let (Some(g), Some(n)) = (
                    extract_groovy_kv(line, "group:"),
                    extract_groovy_kv(line, "name:"),
                )
            {
                deps.push(format!("{g}:{n}"));
            }
        }
    }

    deps.sort();
    deps.dedup();
    workspace_dirs.sort();
    workspace_dirs.dedup();
    project_refs.sort();
    project_refs.dedup();

    let package_name = match (group_name, root_name) {
        (Some(g), Some(a)) => Some(format!("{g}:{a}")),
        (None, Some(a)) => Some(a),
        (Some(g), None) => Some(g),
        (None, None) => None,
    };

    (
        false,
        Some(ManifestInfo {
            ecosystem: "maven".to_string(),
            package_name,
            external_packages: deps,
            workspace_dirs,
            project_refs,
            ..ManifestInfo::default()
        }),
    )
}

fn parse_maven_coord(coord: &str) -> Option<(String, String)> {
    let mut parts = coord.split(':');
    let grp = parts.next()?.trim();
    let art = parts.next()?.trim();
    if grp.is_empty() || art.is_empty() || grp.contains(' ') {
        return None;
    }
    Some((grp.to_string(), art.to_string()))
}

fn extract_groovy_kv(line: &str, key: &str) -> Option<String> {
    let idx = line.find(key)?;
    first_quoted_literal(&line[idx + key.len()..])
}

#[allow(clippy::too_many_arguments)]
fn collect_java_items<'tree>(
    parent: Node<'tree>,
    source: &str,
    base_offset: usize,
    enclosing_class: Option<&str>,
    is_test_file: bool,
    query_index: &BundledQueryIndex<'_, 'tree>,
    package_name: &mut Option<String>,
    imports: &mut Vec<RawImport>,
    items: &mut Vec<JavaEntityItem>,
) {
    let mut cursor = parent.walk();
    for child in parent.children(&mut cursor) {
        if let Some(qmatch) = query_index.match_for_node(child) {
            match qmatch.tag {
                "package" => {
                    let txt = node_text(child, source);
                    let pkg = txt
                        .trim()
                        .strip_prefix("package")
                        .unwrap_or(txt)
                        .trim()
                        .trim_end_matches(';')
                        .trim();
                    if !pkg.is_empty() {
                        *package_name = Some(pkg.to_string());
                    }
                }
                "import" => {
                    parse_java_import(child, source, imports);
                }
                "class_def" => {
                    collect_java_type(
                        child,
                        qmatch.sub_capture("class_name"),
                        source,
                        base_offset,
                        enclosing_class,
                        is_test_file,
                        items,
                    );
                }
                "callable" => {
                    if let Some(enc) = enclosing_class
                        && let Some(entity) = extract_java_callable(
                            child,
                            qmatch.sub_capture("fn_name"),
                            source,
                            enc,
                            Visibility::Public,
                            None,
                            &[],
                            false,
                            is_test_file,
                        )
                    {
                        items.push(JavaEntityItem {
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
            collect_java_items(
                child,
                source,
                base_offset,
                enclosing_class,
                is_test_file,
                query_index,
                package_name,
                imports,
                items,
            );
        }
    }
}

fn parse_java_import(node: Node<'_>, source: &str, imports: &mut Vec<RawImport>) {
    let raw = node_text(node, source).trim();
    let body = raw
        .strip_prefix("import")
        .unwrap_or(raw)
        .trim()
        .trim_end_matches(';')
        .trim();
    let (is_static, path) = if let Some(rest) = body.strip_prefix("static ") {
        (true, rest.trim())
    } else {
        (false, body)
    };
    if path.is_empty() {
        return;
    }

    if let Some(pkg) = path.strip_suffix(".*") {
        imports.push(RawImport {
            module_spec: pkg.to_string(),
            relative_level: 0,
            imported_symbol: Some("*".to_string()),
            local_alias: "*".to_string(),
        });
        return;
    }

    if let Some((pkg, sym)) = path.rsplit_once('.') {
        let _ = is_static;
        imports.push(RawImport {
            module_spec: pkg.to_string(),
            relative_level: 0,
            imported_symbol: Some(sym.to_string()),
            local_alias: sym.to_string(),
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_java_type(
    type_node: Node<'_>,
    name_cap: Option<Node<'_>>,
    source: &str,
    base_offset: usize,
    enclosing_class: Option<&str>,
    is_test_file: bool,
    items: &mut Vec<JavaEntityItem>,
) {
    let Some(name_node) = name_cap.or_else(|| type_node.child_by_field_name("name")) else {
        return;
    };
    let short_name = node_text(name_node, source).trim().to_string();
    if short_name.is_empty() {
        return;
    }
    let qualified_name = match enclosing_class {
        Some(outer) => format!("{outer}::{short_name}"),
        None => short_name.clone(),
    };

    let modifiers_text = extract_java_modifiers_text(type_node, source);
    let visibility = java_visibility(&modifiers_text);
    let annotations = extract_java_annotations(type_node, source);

    let body_node = type_node.child_by_field_name("body");
    let header_raw = match body_node {
        Some(b) => source
            .get(type_node.start_byte()..b.start_byte())
            .unwrap_or(""),
        None => node_text(type_node, source),
    };
    let signature = normalize_code_fragment(header_raw, FileKind::Java);
    let body_norm = body_node
        .map(|b| normalize_code_fragment(node_text(b, source), FileKind::Java))
        .unwrap_or_else(|| signature.clone());

    let mut inheritances = Vec::new();
    let mut type_refs = Vec::new();
    collect_java_type_heritage(
        type_node,
        source,
        &qualified_name,
        &mut inheritances,
        &mut type_refs,
    );

    let mut role_signals = Vec::new();
    let mut contracts = Vec::new();

    // Check Spring / JPA / JAX-RS class-level annotations
    let class_route_prefix = extract_java_class_route_prefix(&annotations);
    let is_feign_client = annotations
        .iter()
        .any(|a| annotation_name(a) == "FeignClient");
    let grpc_service_name = inheritances.iter().find_map(|inh| {
        if inh.kind != InheritanceKind::Extends {
            return None;
        }
        let leaf = inh
            .target_name
            .rsplit('.')
            .next()
            .unwrap_or(&inh.target_name);
        leaf.strip_suffix("ImplBase")
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    });
    let is_jpa_entity = annotations
        .iter()
        .any(|a| matches!(annotation_name(a), "Entity" | "Table"));
    let is_repo_annotated = annotations
        .iter()
        .any(|a| annotation_name(a) == "Repository")
        || inheritances.iter().any(|inh| {
            let leaf = inh
                .target_name
                .rsplit('.')
                .next()
                .unwrap_or(&inh.target_name);
            matches!(
                leaf,
                "JpaRepository"
                    | "CrudRepository"
                    | "ListCrudRepository"
                    | "PagingAndSortingRepository"
                    | "ReactiveCrudRepository"
            )
        });

    if is_repo_annotated {
        role_signals.push(RoleSignal::CustomRepository);
    }

    let mut jpa_table_name: Option<String> = None;
    if is_jpa_entity {
        for ann in &annotations {
            if annotation_name(ann) == "Table"
                && let Some(tbl) = extract_annotation_string_attr(ann, &["name", "value"])
            {
                jpa_table_name = Some(tbl.to_ascii_lowercase());
                break;
            }
        }
        if jpa_table_name.is_none() {
            let stripped = short_name
                .strip_suffix("Entity")
                .unwrap_or(&short_name)
                .to_ascii_lowercase();
            if !stripped.is_empty() {
                jpa_table_name = Some(stripped);
            }
        }
        if let Some(ref tbl) = jpa_table_name {
            contracts.push(ContractRecord {
                key: format!("sql:{tbl}"),
                polarity: ContractPolarity::Provider,
                http_method: None,
            });
        }
    }

    // Collect fields & constructor-injected parameter types so DI receivers resolve (`ledger.record(...)`).
    let mut injected_fields: Vec<(String, String)> = Vec::new();
    let mut has_test_method = false;

    if let Some(body) = body_node {
        collect_java_fields_and_ctor_params(body, source, &mut injected_fields, &mut type_refs);

        let mut b_cur = body.walk();
        for member in body.children(&mut b_cur) {
            match member.kind() {
                "method_declaration"
                | "constructor_declaration"
                | "compact_constructor_declaration" => {
                    if let Some(mut entity) = extract_java_callable(
                        member,
                        None,
                        source,
                        &qualified_name,
                        visibility,
                        class_route_prefix.as_deref(),
                        &injected_fields,
                        is_feign_client,
                        is_test_file,
                    ) {
                        if let Some(ref svc) = grpc_service_name
                            && entity.visibility == Visibility::Public
                            && entity.short_name != short_name
                            && let Some(rk) =
                                normalize_rpc_or_topic_key(&format!("{svc}.{}", entity.short_name))
                        {
                            entity.kind = EntityKind::Endpoint;
                            entity.contracts.push(ContractRecord {
                                key: rk,
                                polarity: ContractPolarity::Provider,
                                http_method: None,
                            });
                            entity.contracts.sort();
                            entity.contracts.dedup();
                        }
                        if entity.is_test_entity {
                            has_test_method = true;
                        }
                        items.push(JavaEntityItem {
                            entity,
                            span: (
                                base_offset + member.start_byte(),
                                base_offset + member.end_byte(),
                            ),
                        });
                    }
                }
                "class_declaration"
                | "interface_declaration"
                | "record_declaration"
                | "enum_declaration"
                | "annotation_type_declaration" => {
                    collect_java_type(
                        member,
                        None,
                        source,
                        base_offset,
                        Some(&qualified_name),
                        is_test_file,
                        items,
                    );
                }
                _ => {}
            }
        }
    }

    let kind = if is_jpa_entity {
        EntityKind::DataStore
    } else {
        EntityKind::TypeDefinition
    };

    items.push(JavaEntityItem {
        entity: ExtractedEntity {
            qualified_name,
            short_name,
            enclosing_type: enclosing_class.map(ToOwned::to_owned),
            kind,
            visibility,
            signature,
            body_digest: blake3_digest(&body_norm),
            start_line: 1,
            end_line: 1,
            doc_summary: None,
            references: type_refs,
            local_var_types: injected_fields,
            role_signals,
            contracts,
            inheritances,
            is_test_entity: is_test_file || has_test_method,
        },
        span: (
            base_offset + type_node.start_byte(),
            base_offset + type_node.end_byte(),
        ),
    });
}

fn collect_java_type_heritage(
    type_node: Node<'_>,
    source: &str,
    child_qname: &str,
    inheritances: &mut Vec<RawInheritance>,
    refs: &mut Vec<RawReference>,
) {
    let mut cursor = type_node.walk();
    for child in type_node.children(&mut cursor) {
        match child.kind() {
            "superclass" => {
                collect_java_heritage_list(
                    child,
                    source,
                    child_qname,
                    InheritanceKind::Extends,
                    inheritances,
                    refs,
                );
            }
            "super_interfaces" => {
                collect_java_heritage_list(
                    child,
                    source,
                    child_qname,
                    InheritanceKind::Implements,
                    inheritances,
                    refs,
                );
            }
            "extends_interfaces" => {
                collect_java_heritage_list(
                    child,
                    source,
                    child_qname,
                    InheritanceKind::Extends,
                    inheritances,
                    refs,
                );
            }
            _ => {}
        }
    }
}

fn collect_java_heritage_list(
    clause: Node<'_>,
    source: &str,
    child_qname: &str,
    kind: InheritanceKind,
    inheritances: &mut Vec<RawInheritance>,
    refs: &mut Vec<RawReference>,
) {
    let mut cursor = clause.walk();
    for child in clause.named_children(&mut cursor) {
        match child.kind() {
            "type_list" => {
                collect_java_heritage_list(child, source, child_qname, kind, inheritances, refs);
            }
            "type_identifier" | "scoped_type_identifier" | "generic_type" => {
                let target = clean_java_type_name(node_text(child, source));
                if !target.is_empty() && target != child_qname && !is_java_builtin_type(&target) {
                    inheritances.push(RawInheritance {
                        child_qname: child_qname.to_string(),
                        target_name: target.clone(),
                        kind,
                    });
                }
                collect_java_type_refs(child, source, child_qname, refs);
            }
            _ => {}
        }
    }
}

fn collect_java_fields_and_ctor_params(
    body: Node<'_>,
    source: &str,
    injected_fields: &mut Vec<(String, String)>,
    refs: &mut Vec<RawReference>,
) {
    let mut cursor = body.walk();
    for member in body.children(&mut cursor) {
        match member.kind() {
            "field_declaration" => {
                let Some(ty_node) = member.child_by_field_name("type") else {
                    continue;
                };
                let ty_name = clean_java_type_name(node_text(ty_node, source));
                collect_java_type_refs(ty_node, source, "", refs);
                if ty_name.is_empty() || is_java_builtin_type(&ty_name) {
                    continue;
                }
                let mut f_cur = member.walk();
                for sub in member.children(&mut f_cur) {
                    if sub.kind() == "variable_declarator"
                        && let Some(name_node) = sub.child_by_field_name("name")
                    {
                        let fname = node_text(name_node, source).trim();
                        if !fname.is_empty() {
                            injected_fields.push((fname.to_string(), ty_name.clone()));
                        }
                    }
                }
            }
            "constructor_declaration" | "compact_constructor_declaration" => {
                if let Some(params) = member.child_by_field_name("parameters") {
                    collect_java_param_types(params, source, injected_fields, refs);
                }
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_java_callable(
    node: Node<'_>,
    name_cap: Option<Node<'_>>,
    source: &str,
    enclosing_class: &str,
    class_vis: Visibility,
    class_route_prefix: Option<&str>,
    class_fields: &[(String, String)],
    is_feign_client: bool,
    is_test_file: bool,
) -> Option<ExtractedEntity> {
    let name_node = name_cap.or_else(|| node.child_by_field_name("name"))?;
    let short_name = node_text(name_node, source).trim().to_string();
    if short_name.is_empty() {
        return None;
    }

    let is_ctor = matches!(
        node.kind(),
        "constructor_declaration" | "compact_constructor_declaration"
    );
    let qualified_name = if is_ctor {
        format!("{enclosing_class}::<init>")
    } else {
        format!("{enclosing_class}::{short_name}")
    };

    let modifiers_text = extract_java_modifiers_text(node, source);
    let own_vis = java_visibility(&modifiers_text);
    let visibility = if class_vis == Visibility::Private {
        Visibility::Private
    } else {
        own_vis
    };
    let annotations = extract_java_annotations(node, source);

    let body_node = node.child_by_field_name("body");
    let header_raw = match body_node {
        Some(b) => source.get(node.start_byte()..b.start_byte()).unwrap_or(""),
        None => node_text(node, source).trim_end_matches(';'),
    };
    let signature = normalize_code_fragment(header_raw, FileKind::Java);
    let body_norm = body_node
        .map(|b| normalize_code_fragment(node_text(b, source), FileKind::Java))
        .unwrap_or_else(|| signature.clone());

    let mut local_var_types: Vec<(String, String)> = class_fields.to_vec();
    let mut references = Vec::new();
    let mut role_signals = Vec::new();
    let mut contracts = Vec::new();

    if let Some(params) = node.child_by_field_name("parameters") {
        collect_java_param_types(params, source, &mut local_var_types, &mut references);
    }
    if let Some(ret) = node.child_by_field_name("type") {
        collect_java_type_refs(ret, source, enclosing_class, &mut references);
    }

    let mut is_endpoint = false;
    if let Some((method_opt, route_opt)) = extract_java_method_http_mapping(&annotations) {
        let route_suffix = route_opt.as_deref().unwrap_or("/");
        let full_route = match class_route_prefix {
            Some(prefix) => compose_http_route(prefix, route_suffix),
            None => route_suffix.to_string(),
        };
        let polarity = if is_feign_client {
            ContractPolarity::Consumer
        } else {
            is_endpoint = true;
            role_signals.push(RoleSignal::HttpEndpoint);
            ContractPolarity::Provider
        };
        if let Some(rec) = make_http_contract(method_opt.as_deref(), &full_route, polarity) {
            contracts.push(rec);
        }
    }

    // Messaging & Spring Data `@Query` annotations
    for ann in &annotations {
        let name = annotation_name(ann);
        match name {
            "KafkaListener" | "RabbitListener" | "JmsListener" | "SqsListener" => {
                if !role_signals.contains(&RoleSignal::ConsumerDecorator) {
                    role_signals.push(RoleSignal::ConsumerDecorator);
                }
                if let Some(topic) = extract_annotation_string_attr(
                    ann,
                    &["topics", "queues", "destination", "value"],
                ) && let Some(rk) = normalize_rpc_or_topic_key(&topic)
                {
                    contracts.push(ContractRecord {
                        key: rk,
                        polarity: ContractPolarity::Consumer,
                        http_method: None,
                    });
                }
            }
            "Query" => {
                if let Some(sql_lit) = extract_annotation_string_attr(ann, &["value"]) {
                    let sql_contracts = extract_embedded_sql_contracts(&sql_lit);
                    if !sql_contracts.is_empty() {
                        if !role_signals.contains(&RoleSignal::EmbeddedSqlQuery) {
                            role_signals.push(RoleSignal::EmbeddedSqlQuery);
                        }
                        contracts.extend(sql_contracts);
                    }
                }
            }
            _ => {}
        }
    }

    let is_test_ann = annotations.iter().any(|ann| {
        matches!(
            annotation_name(ann),
            "Test" | "ParameterizedTest" | "RepeatedTest" | "TestFactory"
        )
    });

    if let Some(body) = body_node {
        collect_java_body_refs(
            body,
            source,
            &mut local_var_types,
            &mut references,
            &mut role_signals,
            &mut contracts,
        );
    }

    // Detect gRPC stub calls (`stub.charge(...)` where stub has type `*BlockingStub` / `*FutureStub` / `*Stub`)
    let stub_services: BTreeMap<String, String> = local_var_types
        .iter()
        .filter_map(|(var, ty)| {
            let leaf = ty.rsplit('.').next().unwrap_or(ty);
            let svc = leaf
                .strip_suffix("BlockingStub")
                .or_else(|| leaf.strip_suffix("FutureStub"))
                .or_else(|| leaf.strip_suffix("CoroutineStub"))
                .or_else(|| leaf.strip_suffix("Stub"))?;
            (!svc.is_empty()).then(|| (var.clone(), svc.to_string()))
        })
        .collect();
    if !stub_services.is_empty() {
        for r in &references {
            if let RawReference::MemberCall { base, member, .. } = r
                && let Some(svc) = stub_services.get(base)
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

    Some(ExtractedEntity {
        qualified_name,
        short_name,
        enclosing_type: Some(enclosing_class.to_string()),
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
        is_test_entity: is_test_file || is_test_ann,
    })
}

fn collect_java_param_types(
    params_node: Node<'_>,
    source: &str,
    local_var_types: &mut Vec<(String, String)>,
    refs: &mut Vec<RawReference>,
) {
    let mut cursor = params_node.walk();
    for child in params_node.children(&mut cursor) {
        if !matches!(child.kind(), "formal_parameter" | "spread_parameter") {
            continue;
        }
        let Some(ty_node) = child.child_by_field_name("type") else {
            continue;
        };
        let ty_name = clean_java_type_name(node_text(ty_node, source));
        collect_java_type_refs(ty_node, source, "", refs);
        if ty_name.is_empty() || is_java_builtin_type(&ty_name) {
            continue;
        }
        if let Some(name_node) = child.child_by_field_name("name") {
            let pname = node_text(name_node, source).trim();
            if !pname.is_empty() {
                local_var_types.push((pname.to_string(), ty_name));
            }
        }
    }
}

fn collect_java_type_refs(
    node: Node<'_>,
    source: &str,
    self_name: &str,
    refs: &mut Vec<RawReference>,
) {
    match node.kind() {
        "scoped_type_identifier" => {
            let raw = node_text(node, source).trim();
            if let Some((b, m)) = raw.rsplit_once('.') {
                refs.push(RawReference::QualifiedTypeRef {
                    base: b.to_string(),
                    member: m.to_string(),
                });
            }
            return;
        }
        "type_identifier" => {
            let name = node_text(node, source).trim();
            if !name.is_empty() && name != self_name && !is_java_builtin_type(name) {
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
        collect_java_type_refs(child, source, self_name, refs);
    }
}

fn collect_java_body_refs(
    node: Node<'_>,
    source: &str,
    local_var_types: &mut Vec<(String, String)>,
    refs: &mut Vec<RawReference>,
    role_signals: &mut Vec<RoleSignal>,
    contracts: &mut Vec<ContractRecord>,
) {
    match node.kind() {
        "local_variable_declaration" => {
            if let Some(ty_node) = node.child_by_field_name("type") {
                let raw_ty = node_text(ty_node, source).trim();
                let mut ty_name = clean_java_type_name(raw_ty);
                collect_java_type_refs(ty_node, source, "", refs);

                let mut cursor = node.walk();
                for sub in node.children(&mut cursor) {
                    if sub.kind() == "variable_declarator"
                        && let Some(name_node) = sub.child_by_field_name("name")
                    {
                        let vname = node_text(name_node, source).trim();
                        if (ty_name.is_empty() || ty_name == "var")
                            && let Some(val_node) = sub.child_by_field_name("value")
                            && val_node.kind() == "object_creation_expression"
                            && let Some(new_ty) = val_node.child_by_field_name("type")
                        {
                            ty_name = clean_java_type_name(node_text(new_ty, source));
                        }
                        if !vname.is_empty()
                            && !ty_name.is_empty()
                            && ty_name != "var"
                            && !is_java_builtin_type(&ty_name)
                        {
                            local_var_types.push((vname.to_string(), ty_name.clone()));
                        }
                    }
                }
            }
        }
        "object_creation_expression" => {
            if let Some(ty_node) = node.child_by_field_name("type") {
                collect_java_type_refs(ty_node, source, "", refs);
            }
        }
        "string_literal" => {
            let raw = node_text(node, source);
            let sql_contracts = extract_embedded_sql_contracts(raw);
            if !sql_contracts.is_empty() {
                if !role_signals.contains(&RoleSignal::EmbeddedSqlQuery) {
                    role_signals.push(RoleSignal::EmbeddedSqlQuery);
                }
                contracts.extend(sql_contracts);
            }
        }
        "method_invocation" => {
            let name_node = node.child_by_field_name("name");
            let obj_node = node.child_by_field_name("object");
            let args_node = node.child_by_field_name("arguments");

            if let Some(mn) = name_node {
                let member = node_text(mn, source).trim();
                if let Some(obj) = obj_node {
                    let obj_raw = node_text(obj, source).trim();
                    let base_ident = match obj.kind() {
                        "field_access" => obj
                            .child_by_field_name("field")
                            .map(|f| node_text(f, source).trim())
                            .unwrap_or(obj_raw),
                        _ => obj_raw,
                    };
                    if !base_ident.is_empty() && !member.is_empty() {
                        let is_static = base_ident.chars().next().is_some_and(char::is_uppercase);
                        refs.push(RawReference::MemberCall {
                            base: base_ident.to_string(),
                            member: member.to_string(),
                            is_static_path: is_static,
                        });
                    }
                    detect_java_call_contracts(
                        obj_raw,
                        member,
                        args_node,
                        source,
                        role_signals,
                        contracts,
                    );
                } else if !member.is_empty() {
                    refs.push(RawReference::DirectCall {
                        name: member.to_string(),
                    });
                }
            }
        }
        "method_reference" => {
            let raw = node_text(node, source).trim();
            if let Some((base, member)) = raw.split_once("::") {
                let base = base.trim();
                let member = member.trim();
                if !base.is_empty() && !member.is_empty() && member != "new" {
                    refs.push(RawReference::MemberCall {
                        base: base.to_string(),
                        member: member.to_string(),
                        is_static_path: base.chars().next().is_some_and(char::is_uppercase),
                    });
                }
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_java_body_refs(
            child,
            source,
            local_var_types,
            refs,
            role_signals,
            contracts,
        );
    }
}

fn detect_java_call_contracts(
    obj_raw: &str,
    member: &str,
    args_opt: Option<Node<'_>>,
    source: &str,
    role_signals: &mut Vec<RoleSignal>,
    contracts: &mut Vec<ContractRecord>,
) {
    let lower_obj = obj_raw.to_ascii_lowercase();
    let args_text = args_opt.map(|a| node_text(a, source)).unwrap_or("");

    // Kafka / RabbitMQ / JMS publishers
    if matches!(member, "send" | "convertAndSend" | "publish")
        && (lower_obj.contains("kafka")
            || lower_obj.contains("rabbit")
            || lower_obj.contains("jms")
            || lower_obj.contains("template")
            || lower_obj.contains("producer")
            || lower_obj.contains("publisher"))
    {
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

    // RestTemplate / WebClient HTTP consumers
    if (lower_obj.contains("resttemplate") || lower_obj.contains("webclient"))
        && let Some(lit) = first_quoted_literal(args_text)
    {
        let method = if member.starts_with("get") {
            Some("GET")
        } else if member.starts_with("post") {
            Some("POST")
        } else if member.starts_with("put") {
            Some("PUT")
        } else if member.starts_with("delete") {
            Some("DELETE")
        } else if member.starts_with("patch") {
            Some("PATCH")
        } else {
            None
        };
        if let Some(rec) = make_http_contract(method, &lit, ContractPolarity::Consumer) {
            contracts.push(rec);
        }
    }
}

fn extract_java_modifiers_text(node: Node<'_>, source: &str) -> String {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "modifiers" {
            return node_text(child, source).to_string();
        }
    }
    String::new()
}

pub(crate) fn extract_java_annotations(node: Node<'_>, source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "modifiers" {
            let mut m_cur = child.walk();
            for sub in child.children(&mut m_cur) {
                if matches!(sub.kind(), "annotation" | "marker_annotation") {
                    out.push(node_text(sub, source).trim().to_string());
                }
            }
        }
    }
    out
}

pub(crate) fn annotation_name(ann: &str) -> &str {
    let no_at = ann.trim().trim_start_matches('@');
    let head = no_at.split('(').next().unwrap_or(no_at).trim();
    head.rsplit('.').next().unwrap_or(head).trim()
}

pub(crate) fn extract_annotation_string_attr(ann: &str, keys: &[&str]) -> Option<String> {
    let open = ann.find('(')?;
    let inner = ann[open + 1..].trim_end_matches(')').trim();
    if inner.is_empty() {
        return None;
    }
    if inner.starts_with(['"', '\'', '`']) {
        return first_quoted_literal(inner);
    }
    for key in keys {
        if let Some(pos) = inner.find(key) {
            let after_key = inner[pos + key.len()..].trim_start();
            if let Some(after_eq) = after_key.strip_prefix('=')
                && let Some(lit) = first_quoted_literal(after_eq)
            {
                return Some(lit);
            }
        }
    }
    if !inner.contains('=') {
        return first_quoted_literal(inner);
    }
    None
}

fn extract_java_class_route_prefix(annotations: &[String]) -> Option<String> {
    for ann in annotations {
        if matches!(annotation_name(ann), "RequestMapping" | "Path")
            && let Some(route) = extract_annotation_string_attr(ann, &["value", "path"])
        {
            return Some(route);
        }
    }
    None
}

fn extract_java_method_http_mapping(
    annotations: &[String],
) -> Option<(Option<String>, Option<String>)> {
    let mut jaxrs_method: Option<String> = None;
    let mut jaxrs_path: Option<String> = None;

    for ann in annotations {
        let name = annotation_name(ann);
        match name {
            "GetMapping" => {
                return Some((
                    Some("GET".to_string()),
                    extract_annotation_string_attr(ann, &["value", "path"]),
                ));
            }
            "PostMapping" => {
                return Some((
                    Some("POST".to_string()),
                    extract_annotation_string_attr(ann, &["value", "path"]),
                ));
            }
            "PutMapping" => {
                return Some((
                    Some("PUT".to_string()),
                    extract_annotation_string_attr(ann, &["value", "path"]),
                ));
            }
            "DeleteMapping" => {
                return Some((
                    Some("DELETE".to_string()),
                    extract_annotation_string_attr(ann, &["value", "path"]),
                ));
            }
            "PatchMapping" => {
                return Some((
                    Some("PATCH".to_string()),
                    extract_annotation_string_attr(ann, &["value", "path"]),
                ));
            }
            "RequestMapping" => {
                let route = extract_annotation_string_attr(ann, &["value", "path"]);
                let method = extract_request_mapping_method(ann);
                return Some((method, route));
            }
            "GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "HEAD" | "OPTIONS" => {
                jaxrs_method = normalize_http_method(name);
            }
            "Path" => {
                jaxrs_path = extract_annotation_string_attr(ann, &["value"]);
            }
            _ => {}
        }
    }

    if jaxrs_method.is_some() || jaxrs_path.is_some() {
        Some((jaxrs_method, jaxrs_path))
    } else {
        None
    }
}

fn extract_request_mapping_method(ann: &str) -> Option<String> {
    for m in ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"] {
        if ann.contains(&format!("RequestMethod.{m}")) {
            return Some(m.to_string());
        }
    }
    None
}

fn java_visibility(modifiers: &str) -> Visibility {
    if modifiers
        .split_whitespace()
        .any(|tok| matches!(tok, "public" | "protected"))
    {
        Visibility::Public
    } else {
        Visibility::Private
    }
}

#[allow(clippy::too_many_arguments)]
fn resync_java_errored_siblings(
    root: Node<'_>,
    source: &str,
    base_offset: usize,
    is_test_file: bool,
    lang: &Language,
    package_name: &mut Option<String>,
    imports: &mut Vec<RawImport>,
    items: &mut Vec<JavaEntityItem>,
) {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if !child.has_error() {
            continue;
        }
        let slice = node_text(child, source);
        if let Some(rel_off) = find_next_java_decl_offset(slice) {
            let suffix = &slice[rel_off..];
            let next_base = base_offset + child.start_byte() + rel_off;
            let mut parser = Parser::new();
            let _ = parser.set_language(lang);
            if let Some(sub_tree) = parser.parse(suffix, None) {
                let sub_root = sub_tree.root_node();
                let sub_idx = collect_bundled_query_index(bundled_java_query(), sub_root, suffix);
                collect_java_items(
                    sub_root,
                    suffix,
                    next_base,
                    None,
                    is_test_file,
                    &sub_idx,
                    package_name,
                    imports,
                    items,
                );
                if sub_root.has_error() {
                    resync_java_errored_siblings(
                        sub_root,
                        suffix,
                        next_base,
                        is_test_file,
                        lang,
                        package_name,
                        imports,
                        items,
                    );
                }
            }
        }
    }
}

fn find_next_java_decl_offset(errored_slice: &str) -> Option<usize> {
    const PREFIXES: &[&str] = &[
        "public ",
        "protected ",
        "private ",
        "abstract ",
        "final ",
        "sealed ",
        "class ",
        "interface ",
        "record ",
        "enum ",
        "@",
    ];
    let mut offset = 0usize;
    for (line_idx, line) in errored_slice.split_inclusive('\n').enumerate() {
        if line_idx > 0 && PREFIXES.iter().any(|p| line.starts_with(p)) {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

fn extract_java_leading_doc_comment(source: &str, start_byte: usize) -> Option<String> {
    let prefix = source.get(..start_byte.min(source.len()))?;
    let nl = prefix.rfind('\n')?;
    let lines: Vec<&str> = prefix[..nl].split('\n').collect();
    if lines.is_empty() {
        return None;
    }

    let mut idx = lines.len();
    while idx > 0 && lines[idx - 1].trim().starts_with('@') {
        idx -= 1;
    }
    if idx == 0 {
        return None;
    }
    if lines[idx - 1].trim().ends_with("*/") {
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
    }
    None
}

fn extract_java_module_doc_comment(source: &str) -> Option<String> {
    let trimmed = source.trim_start();
    if !trimmed.starts_with("/**") || trimmed.starts_with("/**/") {
        return None;
    }
    let after_open = &trimmed[3..];
    let close_off = after_open.find("*/")?;
    let block = &trimmed[..3 + close_off + 2];
    // Only treat top-of-file Javadoc as module doc if followed by `package` or `import`
    let rest = trimmed[3 + close_off + 2..].trim_start();
    if rest.starts_with("package ") || rest.starts_with("import ") {
        clean_doc_summary(block)
    } else {
        None
    }
}

fn clean_java_type_name(raw: &str) -> String {
    let no_generics = raw.split('<').next().unwrap_or(raw).trim();
    let no_arr = no_generics.trim_end_matches("[]").trim();
    let no_varargs = no_arr.trim_end_matches("...").trim();
    no_varargs
        .split_whitespace()
        .last()
        .unwrap_or("")
        .trim()
        .to_string()
}

fn is_java_builtin_type(ty: &str) -> bool {
    let leaf = ty.rsplit('.').next().unwrap_or(ty);
    matches!(
        leaf,
        "void"
            | "boolean"
            | "byte"
            | "short"
            | "int"
            | "long"
            | "float"
            | "double"
            | "char"
            | "String"
            | "Object"
            | "Boolean"
            | "Byte"
            | "Short"
            | "Integer"
            | "Long"
            | "Float"
            | "Double"
            | "Character"
            | "Void"
            | "List"
            | "Map"
            | "Set"
            | "Optional"
            | "Collection"
            | "ResponseEntity"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pom_xml_and_gradle_manifests() {
        let pom = parse_pom_xml(
            "pom.xml",
            r#"
<project>
  <groupId>com.acme</groupId>
  <artifactId>billing-service</artifactId>
  <modules>
    <module>billing-api</module>
    <module>billing-core</module>
  </modules>
  <dependencies>
    <dependency>
      <groupId>org.springframework.boot</groupId>
      <artifactId>spring-boot-starter-web</artifactId>
      <version>3.3.0</version>
    </dependency>
  </dependencies>
</project>
"#,
        );
        assert!(!pom.has_parse_error);
        let pm = pom.manifest.expect("pom manifest");
        assert_eq!(pm.ecosystem, "maven");
        assert_eq!(pm.package_name.as_deref(), Some("com.acme:billing-service"));
        assert_eq!(
            pm.external_packages,
            vec!["org.springframework.boot:spring-boot-starter-web".to_string()]
        );
        assert_eq!(
            pm.workspace_dirs,
            vec!["billing-api".to_string(), "billing-core".to_string()]
        );

        let gradle = parse_gradle(
            "build.gradle.kts",
            r#"
group = "com.acme"
dependencies {
    implementation("org.springframework.boot:spring-boot-starter-data-jpa:3.3.0")
    implementation(project(":shared-kernel"))
}
"#,
        );
        let gm = gradle.manifest.expect("gradle manifest");
        assert_eq!(
            gm.external_packages,
            vec!["org.springframework.boot:spring-boot-starter-data-jpa".to_string()]
        );
        assert_eq!(gm.project_refs, vec!["shared-kernel".to_string()]);
    }

    #[test]
    fn extracts_java_spring_jpa_di_and_parse_error_recovery() {
        let src = r#"
package com.acme.billing;

import org.springframework.web.bind.annotation.*;
import com.acme.ledger.*;

/**
 * Handles HTTP billing requests.
 */
@RestController
@RequestMapping("/api/v1")
public class OrderController extends BaseController implements Auditable {
    private final LedgerService ledger;

    public OrderController(LedgerService ledger) {
        this.ledger = ledger;
    }

    /** Creates an order. */
    @PostMapping("/orders")
    public void createOrder() {
        ledger.record();
    }
}
"#;
        let extracted =
            extract_java_file("src/main/java/com/acme/billing/OrderController.java", src);
        assert!(!extracted.has_parse_error);
        assert_eq!(
            extract_java_package_name(&extracted),
            Some("com.acme.billing")
        );
        assert_eq!(extracted.imports.len(), 2);
        assert_eq!(extracted.imports[1].imported_symbol.as_deref(), Some("*"));

        let cls = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "OrderController")
            .expect("OrderController class");
        assert_eq!(cls.visibility, Visibility::Public);
        assert_eq!(
            cls.doc_summary.as_deref(),
            Some("Handles HTTP billing requests.")
        );
        assert!(
            cls.inheritances.iter().any(|i| {
                i.kind == InheritanceKind::Extends && i.target_name == "BaseController"
            })
        );
        assert!(
            cls.inheritances
                .iter()
                .any(|i| { i.kind == InheritanceKind::Implements && i.target_name == "Auditable" })
        );

        let ep = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "OrderController::createOrder")
            .expect("createOrder endpoint");
        assert_eq!(ep.kind, EntityKind::Endpoint);
        assert!(ep.role_signals.contains(&RoleSignal::HttpEndpoint));
        assert!(ep.contracts.iter().any(|c| {
            c.key == "http:POST:/api/v1/orders" && c.polarity == ContractPolarity::Provider
        }));
        assert!(
            ep.local_var_types
                .iter()
                .any(|(v, t)| v == "ledger" && t == "LedgerService")
        );

        // Parse error recovery
        let broken = r#"
package com.acme.billing;

public class Broken {
    public void oops( {
}

public class HealthySibling {
    public void ok() {}
}
"#;
        let rec = extract_java_file("src/main/java/com/acme/billing/Broken.java", broken);
        assert!(rec.has_parse_error);
        assert!(
            rec.entities
                .iter()
                .any(|e| e.qualified_name == "HealthySibling")
        );
    }

    #[test]
    fn extracts_java_grpc_service_jaxrs_and_kafka_listener() {
        let src = r#"
package com.acme.grpc;

import jakarta.ws.rs.GET;
import jakarta.ws.rs.Path;
import org.springframework.kafka.annotation.KafkaListener;

public class BillingServiceImpl extends BillingServiceGrpc.BillingServiceImplBase {
    @Override
    public void charge(Object req, Object resp) {}
}

@Path("/jaxrs")
public class InvoiceResource {
    private final BillingServiceGrpc.BillingServiceBlockingStub stub;

    public InvoiceResource(BillingServiceGrpc.BillingServiceBlockingStub stub) {
        this.stub = stub;
    }

    @GET
    @Path("/ping")
    public void ping() {
        stub.charge(null);
    }

    @KafkaListener(topics = "events.billing.settled")
    public void onSettled(String msg) {}
}
"#;
        let f = extract_java_file("src/main/java/com/acme/grpc/BillingServiceImpl.java", src);
        let charge = f
            .entities
            .iter()
            .find(|e| e.qualified_name == "BillingServiceImpl::charge")
            .expect("BillingServiceImpl::charge");
        assert_eq!(charge.kind, EntityKind::Endpoint);
        assert!(charge.contracts.iter().any(|c| {
            c.key == "rpc:billingservice.charge" && c.polarity == ContractPolarity::Provider
        }));

        let ping = f
            .entities
            .iter()
            .find(|e| e.qualified_name == "InvoiceResource::ping")
            .expect("InvoiceResource::ping");
        assert!(ping.contracts.iter().any(|c| {
            c.key == "http:GET:/jaxrs/ping" && c.polarity == ContractPolarity::Provider
        }));
        assert!(ping.contracts.iter().any(|c| {
            c.key == "rpc:billingservice.charge" && c.polarity == ContractPolarity::Consumer
        }));

        let on_settled = f
            .entities
            .iter()
            .find(|e| e.qualified_name == "InvoiceResource::onSettled")
            .expect("InvoiceResource::onSettled");
        assert!(
            on_settled
                .role_signals
                .contains(&RoleSignal::ConsumerDecorator)
        );
        assert!(on_settled.contracts.iter().any(|c| {
            c.key == "rpc:events.billing.settled" && c.polarity == ContractPolarity::Consumer
        }));
    }
}
