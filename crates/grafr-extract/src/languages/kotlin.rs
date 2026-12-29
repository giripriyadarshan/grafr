use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use tree_sitter::{Language, Node, Parser, Query};

use crate::contracts::{
    compose_http_route, extract_embedded_sql_contracts, first_quoted_literal, make_http_contract,
    normalize_http_method, normalize_rpc_or_topic_key,
};
use crate::languages::java::{annotation_name, extract_annotation_string_attr};
use crate::languages::queries::{
    BundledQueryIndex, apply_custom_scm_queries, collect_bundled_query_index,
};
use crate::languages::{
    blake3_digest, byte_span_to_lines, clean_doc_summary, node_text, normalize_code_fragment,
    source_line_count,
};
use crate::model::{
    ContractPolarity, ContractRecord, EntityKind, ExtractedEntity, ExtractedFile, FileKind,
    InheritanceKind, RawImport, RawInheritance, RawReference, RoleSignal, Visibility,
};

const KOTLIN_SCM: &str = include_str!("../../queries/kotlin.scm");

pub fn bundled_kotlin_query() -> &'static Query {
    static QUERY: OnceLock<Query> = OnceLock::new();
    QUERY.get_or_init(|| {
        let lang: Language = tree_sitter_kotlin_ng::LANGUAGE.into();
        Query::new(&lang, KOTLIN_SCM).expect("valid bundled queries/kotlin.scm")
    })
}

struct KotlinEntityItem {
    entity: ExtractedEntity,
    span: (usize, usize),
}

pub fn extract_kotlin_file(repo_rel_path: &str, source: &str) -> ExtractedFile {
    extract_kotlin_with_queries(repo_rel_path, source, &[])
}

pub fn extract_kotlin_with_queries(
    repo_rel_path: &str,
    source: &str,
    custom_queries: &[Query],
) -> ExtractedFile {
    let is_test_file = crate::walk::is_test_or_fixture_path(repo_rel_path);
    let lang: Language = tree_sitter_kotlin_ng::LANGUAGE.into();
    let mut parser = Parser::new();
    let _ = parser.set_language(&lang);

    let Some(tree) = parser.parse(source, None) else {
        return ExtractedFile {
            repo_rel_path: repo_rel_path.to_string(),
            kind: FileKind::Kotlin,
            has_parse_error: true,
            is_test_file,
            module_signature: format!("module {repo_rel_path}"),
            module_body_digest: blake3_digest(""),
            module_doc_summary: extract_kotlin_module_doc_comment(source),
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
    let query_index = collect_bundled_query_index(bundled_kotlin_query(), root, source);

    let mut package_name: Option<String> = None;
    let mut imports = Vec::new();
    let mut items = Vec::new();
    let mut exposed_tables: BTreeMap<String, String> = BTreeMap::new();

    collect_kotlin_items(
        root,
        source,
        0,
        None,
        is_test_file,
        &query_index,
        &mut package_name,
        &mut imports,
        &mut items,
        &mut exposed_tables,
    );

    if has_parse_error {
        resync_kotlin_errored_siblings(
            root,
            source,
            0,
            is_test_file,
            &lang,
            &mut package_name,
            &mut imports,
            &mut items,
            &mut exposed_tables,
        );
    }

    // Resolve Exposed table references (`OrdersTable.select` / `OrdersTable.insert`) across all functions.
    if !exposed_tables.is_empty() {
        for item in &mut items {
            for r in &item.entity.references {
                if let RawReference::MemberCall { base, member, .. } = r
                    && let Some(tbl) = exposed_tables.get(base)
                {
                    let polarity = if matches!(
                        member.as_str(),
                        "insert"
                            | "insertAndGetId"
                            | "batchInsert"
                            | "update"
                            | "deleteWhere"
                            | "upsert"
                    ) {
                        Some(ContractPolarity::Producer)
                    } else if matches!(
                        member.as_str(),
                        "select" | "selectAll" | "selectWhere" | "slice"
                    ) {
                        Some(ContractPolarity::Consumer)
                    } else {
                        None
                    };
                    if let Some(pol) = polarity {
                        if !item
                            .entity
                            .role_signals
                            .contains(&RoleSignal::EmbeddedSqlQuery)
                        {
                            item.entity.role_signals.push(RoleSignal::EmbeddedSqlQuery);
                        }
                        item.entity.contracts.push(ContractRecord {
                            key: format!("sql:{tbl}"),
                            polarity: pol,
                            http_method: None,
                        });
                    }
                }
            }
            item.entity.contracts.sort();
            item.entity.contracts.dedup();
        }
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
        item.entity.doc_summary = extract_kotlin_leading_doc_comment(source, item.span.0);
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
        kind: FileKind::Kotlin,
        has_parse_error,
        is_test_file,
        module_signature,
        module_body_digest: blake3_digest(&normalize_code_fragment(source, FileKind::Kotlin)),
        module_doc_summary: extract_kotlin_module_doc_comment(source),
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

pub fn extract_kotlin_package_name(file: &ExtractedFile) -> Option<&str> {
    let rest = file.module_signature.strip_prefix("package ")?;
    let pkg = rest.split_whitespace().next()?;
    (!pkg.is_empty()).then_some(pkg)
}

#[allow(clippy::too_many_arguments)]
fn collect_kotlin_items<'tree>(
    parent: Node<'tree>,
    source: &str,
    base_offset: usize,
    enclosing_class: Option<&str>,
    is_test_file: bool,
    query_index: &BundledQueryIndex<'_, 'tree>,
    package_name: &mut Option<String>,
    imports: &mut Vec<RawImport>,
    items: &mut Vec<KotlinEntityItem>,
    exposed_tables: &mut BTreeMap<String, String>,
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
                    parse_kotlin_import(child, source, imports);
                }
                "class_def" => {
                    collect_kotlin_type(
                        child,
                        qmatch.sub_capture("class_name"),
                        source,
                        base_offset,
                        enclosing_class,
                        is_test_file,
                        items,
                        exposed_tables,
                    );
                }
                "type_def" => {
                    if let Some(entity) =
                        extract_kotlin_type_alias(child, source, enclosing_class, is_test_file)
                    {
                        items.push(KotlinEntityItem {
                            entity,
                            span: (
                                base_offset + child.start_byte(),
                                base_offset + child.end_byte(),
                            ),
                        });
                    }
                }
                "callable" => {
                    if let Some(entity) = extract_kotlin_function(
                        child,
                        qmatch.sub_capture("fn_name"),
                        source,
                        enclosing_class,
                        Visibility::Public,
                        None,
                        &[],
                        false,
                        is_test_file,
                    ) {
                        items.push(KotlinEntityItem {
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
            collect_kotlin_items(
                child,
                source,
                base_offset,
                enclosing_class,
                is_test_file,
                query_index,
                package_name,
                imports,
                items,
                exposed_tables,
            );
        }
    }
}

fn parse_kotlin_import(node: Node<'_>, source: &str, imports: &mut Vec<RawImport>) {
    let raw = node_text(node, source).trim();
    let body = raw
        .strip_prefix("import")
        .unwrap_or(raw)
        .trim()
        .trim_end_matches(';')
        .trim();
    if body.is_empty() {
        return;
    }

    let (path_part, alias_opt) = if let Some((lhs, rhs)) = body.split_once(" as ") {
        (lhs.trim(), Some(rhs.trim()))
    } else {
        (body, None)
    };

    if let Some(pkg) = path_part.strip_suffix(".*") {
        imports.push(RawImport {
            module_spec: pkg.to_string(),
            relative_level: 0,
            imported_symbol: Some("*".to_string()),
            local_alias: "*".to_string(),
        });
        return;
    }

    if let Some((pkg, sym)) = path_part.rsplit_once('.') {
        let alias = alias_opt.unwrap_or(sym);
        imports.push(RawImport {
            module_spec: pkg.to_string(),
            relative_level: 0,
            imported_symbol: Some(sym.to_string()),
            local_alias: alias.to_string(),
        });
    }
}

fn extract_kotlin_type_alias(
    node: Node<'_>,
    source: &str,
    enclosing_class: Option<&str>,
    is_test_file: bool,
) -> Option<ExtractedEntity> {
    let name_node = node.child_by_field_name("type").or_else(|| {
        let mut cur = node.walk();
        node.children(&mut cur).find(|c| c.kind() == "identifier")
    })?;
    let short_name = node_text(name_node, source).trim().to_string();
    if short_name.is_empty() {
        return None;
    }
    let qualified_name = match enclosing_class {
        Some(outer) => format!("{outer}::{short_name}"),
        None => short_name.clone(),
    };
    let visibility = kotlin_visibility(node, source);
    let sig = normalize_code_fragment(node_text(node, source), FileKind::Kotlin);
    let mut refs = Vec::new();
    collect_kotlin_type_refs(node, source, &short_name, &mut refs);

    Some(ExtractedEntity {
        qualified_name,
        short_name,
        enclosing_type: enclosing_class.map(ToOwned::to_owned),
        kind: EntityKind::TypeDefinition,
        visibility,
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
    })
}

#[allow(clippy::too_many_arguments)]
fn collect_kotlin_type(
    type_node: Node<'_>,
    name_cap: Option<Node<'_>>,
    source: &str,
    base_offset: usize,
    enclosing_class: Option<&str>,
    is_test_file: bool,
    items: &mut Vec<KotlinEntityItem>,
    exposed_tables: &mut BTreeMap<String, String>,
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

    let visibility = kotlin_visibility(type_node, source);
    let annotations = extract_kotlin_annotations(type_node, source);

    let body_node = {
        let mut cur = type_node.walk();
        type_node
            .children(&mut cur)
            .find(|c| matches!(c.kind(), "class_body" | "enum_class_body"))
    };
    let header_raw = match body_node {
        Some(b) => source
            .get(type_node.start_byte()..b.start_byte())
            .unwrap_or(""),
        None => node_text(type_node, source),
    };
    let signature = normalize_code_fragment(header_raw, FileKind::Kotlin);
    let body_norm = body_node
        .map(|b| normalize_code_fragment(node_text(b, source), FileKind::Kotlin))
        .unwrap_or_else(|| signature.clone());

    let mut inheritances = Vec::new();
    let mut type_refs = Vec::new();
    let mut exposed_table_name: Option<String> = None;
    let mut is_kotest_spec = false;

    collect_kotlin_delegation_specifiers(
        type_node,
        source,
        &qualified_name,
        &mut inheritances,
        &mut type_refs,
        &mut exposed_table_name,
        &mut is_kotest_spec,
    );

    // Primary constructor properties & parameters (`class OrderCtrl(private val ledger: LedgerService)`)
    let mut injected_fields: Vec<(String, String)> = Vec::new();
    collect_kotlin_primary_ctor_params(type_node, source, &mut injected_fields, &mut type_refs);

    let mut role_signals = Vec::new();
    let mut contracts = Vec::new();

    let class_route_prefix = extract_kotlin_class_route_prefix(&annotations);
    let is_feign_client = annotations
        .iter()
        .any(|a| annotation_name(a) == "FeignClient");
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

    if let Some(ref tbl) = exposed_table_name {
        let lower = tbl.to_ascii_lowercase();
        exposed_tables.insert(short_name.clone(), lower.clone());
        contracts.push(ContractRecord {
            key: format!("sql:{lower}"),
            polarity: ContractPolarity::Provider,
            http_method: None,
        });
    } else if is_jpa_entity {
        let mut tbl_name: Option<String> = None;
        for ann in &annotations {
            if annotation_name(ann) == "Table"
                && let Some(t) = extract_annotation_string_attr(ann, &["name", "value"])
            {
                tbl_name = Some(t.to_ascii_lowercase());
                break;
            }
        }
        let tbl = tbl_name.unwrap_or_else(|| {
            short_name
                .strip_suffix("Entity")
                .unwrap_or(&short_name)
                .to_ascii_lowercase()
        });
        if !tbl.is_empty() {
            contracts.push(ContractRecord {
                key: format!("sql:{tbl}"),
                polarity: ContractPolarity::Provider,
                http_method: None,
            });
        }
    }

    let mut has_test_method = false;

    if let Some(body) = body_node {
        collect_kotlin_class_properties(body, source, &mut injected_fields, &mut type_refs);

        let mut b_cur = body.walk();
        for member in body.children(&mut b_cur) {
            match member.kind() {
                "function_declaration" => {
                    if let Some(entity) = extract_kotlin_function(
                        member,
                        None,
                        source,
                        Some(&qualified_name),
                        visibility,
                        class_route_prefix.as_deref(),
                        &injected_fields,
                        is_feign_client,
                        is_test_file || is_kotest_spec,
                    ) {
                        if entity.is_test_entity {
                            has_test_method = true;
                        }
                        items.push(KotlinEntityItem {
                            entity,
                            span: (
                                base_offset + member.start_byte(),
                                base_offset + member.end_byte(),
                            ),
                        });
                    }
                }
                "companion_object" => {
                    let mut c_cur = member.walk();
                    for sub in member.children(&mut c_cur) {
                        if sub.kind() == "class_body" {
                            let mut cb_cur = sub.walk();
                            for c_member in sub.children(&mut cb_cur) {
                                if c_member.kind() == "function_declaration"
                                    && let Some(entity) = extract_kotlin_function(
                                        c_member,
                                        None,
                                        source,
                                        Some(&qualified_name),
                                        visibility,
                                        class_route_prefix.as_deref(),
                                        &injected_fields,
                                        is_feign_client,
                                        is_test_file || is_kotest_spec,
                                    )
                                {
                                    items.push(KotlinEntityItem {
                                        entity,
                                        span: (
                                            base_offset + c_member.start_byte(),
                                            base_offset + c_member.end_byte(),
                                        ),
                                    });
                                }
                            }
                        }
                    }
                }
                "class_declaration" | "object_declaration" => {
                    collect_kotlin_type(
                        member,
                        None,
                        source,
                        base_offset,
                        Some(&qualified_name),
                        is_test_file || is_kotest_spec,
                        items,
                        exposed_tables,
                    );
                }
                _ => {}
            }
        }
    }

    let kind = if is_jpa_entity || exposed_table_name.is_some() {
        EntityKind::DataStore
    } else {
        EntityKind::TypeDefinition
    };

    items.push(KotlinEntityItem {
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
            is_test_entity: is_test_file || is_kotest_spec || has_test_method,
        },
        span: (
            base_offset + type_node.start_byte(),
            base_offset + type_node.end_byte(),
        ),
    });
}

fn collect_kotlin_delegation_specifiers(
    type_node: Node<'_>,
    source: &str,
    child_qname: &str,
    inheritances: &mut Vec<RawInheritance>,
    refs: &mut Vec<RawReference>,
    exposed_table_name: &mut Option<String>,
    is_kotest_spec: &mut bool,
) {
    let mut cursor = type_node.walk();
    for child in type_node.children(&mut cursor) {
        if child.kind() != "delegation_specifiers" {
            continue;
        }
        let mut d_cur = child.walk();
        for spec in child.children(&mut d_cur) {
            if spec.kind() != "delegation_specifier" {
                continue;
            }
            let spec_text = node_text(spec, source);
            let mut has_ctor_invocation = false;
            let mut s_cur = spec.walk();
            for sub in spec.named_children(&mut s_cur) {
                if sub.kind() == "constructor_invocation" {
                    has_ctor_invocation = true;
                }
            }

            // Detect Exposed `Table("orders")` / `IntIdTable("orders")`
            let clean_target = clean_kotlin_delegation_target(spec_text);
            let leaf = clean_target.rsplit('.').next().unwrap_or(&clean_target);
            if matches!(
                leaf,
                "Table" | "IntIdTable" | "LongIdTable" | "UUIDTable" | "IdTable"
            ) && let Some(tbl) = first_quoted_literal(spec_text)
            {
                *exposed_table_name = Some(tbl);
            }
            if matches!(
                leaf,
                "FunSpec"
                    | "DescribeSpec"
                    | "BehaviorSpec"
                    | "StringSpec"
                    | "WordSpec"
                    | "ShouldSpec"
                    | "FreeSpec"
                    | "FeatureSpec"
                    | "ExpectSpec"
                    | "AnnotationSpec"
            ) {
                *is_kotest_spec = true;
                let mut dummy_vars = Vec::new();
                let mut dummy_sigs = Vec::new();
                let mut dummy_contracts = Vec::new();
                collect_kotlin_body_refs(
                    spec,
                    source,
                    &mut dummy_vars,
                    refs,
                    &mut dummy_sigs,
                    &mut dummy_contracts,
                );
            }

            if !clean_target.is_empty()
                && clean_target != child_qname
                && !is_kotlin_builtin_type(&clean_target)
            {
                let inh_kind = if has_ctor_invocation {
                    InheritanceKind::Extends
                } else {
                    InheritanceKind::Implements
                };
                inheritances.push(RawInheritance {
                    child_qname: child_qname.to_string(),
                    target_name: clean_target.clone(),
                    kind: inh_kind,
                });
                if let Some((b, m)) = clean_target.rsplit_once('.') {
                    refs.push(RawReference::QualifiedTypeRef {
                        base: b.to_string(),
                        member: m.to_string(),
                    });
                } else {
                    refs.push(RawReference::SymbolRef { name: clean_target });
                }
            }
        }
    }
}

fn clean_kotlin_delegation_target(raw: &str) -> String {
    let before_paren = raw.split('(').next().unwrap_or(raw).trim();
    let before_generics = before_paren
        .split('<')
        .next()
        .unwrap_or(before_paren)
        .trim();
    before_generics
        .split_whitespace()
        .last()
        .unwrap_or("")
        .trim_end_matches('?')
        .to_string()
}

fn collect_kotlin_primary_ctor_params(
    type_node: Node<'_>,
    source: &str,
    injected_fields: &mut Vec<(String, String)>,
    refs: &mut Vec<RawReference>,
) {
    let mut cursor = type_node.walk();
    for child in type_node.children(&mut cursor) {
        if child.kind() != "primary_constructor" {
            continue;
        }
        let mut p_cur = child.walk();
        for cp_list in child.children(&mut p_cur) {
            if cp_list.kind() != "class_parameters" {
                continue;
            }
            let mut param_cur = cp_list.walk();
            for param in cp_list.children(&mut param_cur) {
                if param.kind() != "class_parameter" {
                    continue;
                }
                let mut pname: Option<String> = None;
                let mut ptype: Option<String> = None;
                let mut sub_cur = param.walk();
                for sub in param.children(&mut sub_cur) {
                    match sub.kind() {
                        "identifier" if pname.is_none() => {
                            pname = Some(node_text(sub, source).trim().to_string());
                        }
                        "user_type" | "nullable_type" => {
                            let cleaned = clean_kotlin_type_name(node_text(sub, source));
                            collect_kotlin_type_refs(sub, source, "", refs);
                            if ptype.is_none() {
                                ptype = Some(cleaned);
                            }
                        }
                        _ => {}
                    }
                }
                if let (Some(n), Some(t)) = (pname, ptype)
                    && !n.is_empty()
                    && !t.is_empty()
                    && !is_kotlin_builtin_type(&t)
                {
                    injected_fields.push((n, t));
                }
            }
        }
    }
}

fn collect_kotlin_class_properties(
    body: Node<'_>,
    source: &str,
    injected_fields: &mut Vec<(String, String)>,
    refs: &mut Vec<RawReference>,
) {
    let mut cursor = body.walk();
    for member in body.children(&mut cursor) {
        if member.kind() == "property_declaration" {
            extract_kotlin_property_type(member, source, injected_fields, refs);
        }
    }
}

fn extract_kotlin_property_type(
    prop: Node<'_>,
    source: &str,
    local_var_types: &mut Vec<(String, String)>,
    refs: &mut Vec<RawReference>,
) {
    let mut var_name: Option<String> = None;
    let mut var_type: Option<String> = None;

    let mut cursor = prop.walk();
    for child in prop.children(&mut cursor) {
        match child.kind() {
            "variable_declaration" => {
                let mut v_cur = child.walk();
                for sub in child.children(&mut v_cur) {
                    match sub.kind() {
                        "identifier" if var_name.is_none() => {
                            var_name = Some(node_text(sub, source).trim().to_string());
                        }
                        "user_type" | "nullable_type" => {
                            collect_kotlin_type_refs(sub, source, "", refs);
                            if var_type.is_none() {
                                var_type = Some(clean_kotlin_type_name(node_text(sub, source)));
                            }
                        }
                        _ => {}
                    }
                }
            }
            "user_type" | "nullable_type" => {
                collect_kotlin_type_refs(child, source, "", refs);
                if var_type.is_none() {
                    var_type = Some(clean_kotlin_type_name(node_text(child, source)));
                }
            }
            "call_expression" if var_type.is_none() => {
                if let Some(target) = kotlin_call_head_name(child, source)
                    && target.chars().next().is_some_and(char::is_uppercase)
                {
                    let cleaned = clean_kotlin_type_name(&target);
                    if !is_kotlin_builtin_type(&cleaned) {
                        var_type = Some(cleaned);
                    }
                }
            }
            _ => {}
        }
    }

    if let (Some(n), Some(t)) = (var_name, var_type)
        && !n.is_empty()
        && !t.is_empty()
        && !is_kotlin_builtin_type(&t)
    {
        local_var_types.push((n, t));
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_kotlin_function(
    node: Node<'_>,
    name_cap: Option<Node<'_>>,
    source: &str,
    enclosing_class: Option<&str>,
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

    let qualified_name = match enclosing_class {
        Some(enc) => format!("{enc}::{short_name}"),
        None => short_name.clone(),
    };

    let own_vis = kotlin_visibility(node, source);
    let visibility = if class_vis == Visibility::Private {
        Visibility::Private
    } else {
        own_vis
    };
    let annotations = extract_kotlin_annotations(node, source);

    let body_node = {
        let mut cur = node.walk();
        node.children(&mut cur)
            .find(|c| c.kind() == "function_body")
    };
    let header_raw = match body_node {
        Some(b) => source.get(node.start_byte()..b.start_byte()).unwrap_or(""),
        None => node_text(node, source),
    };
    let signature = normalize_code_fragment(header_raw, FileKind::Kotlin);
    let body_norm = body_node
        .map(|b| normalize_code_fragment(node_text(b, source), FileKind::Kotlin))
        .unwrap_or_else(|| signature.clone());

    let mut local_var_types: Vec<(String, String)> = class_fields.to_vec();
    let mut references = Vec::new();
    let mut role_signals = Vec::new();
    let mut contracts = Vec::new();

    // Handle extension function receiver type (`fun Order.totalCents()`) and return type
    let name_start = name_node.start_byte();
    let mut fn_cur = node.walk();
    for child in node.children(&mut fn_cur) {
        match child.kind() {
            "user_type" | "nullable_type" => {
                collect_kotlin_type_refs(child, source, &short_name, &mut references);
                if child.end_byte() <= name_start {
                    let recv_ty = clean_kotlin_type_name(node_text(child, source));
                    if !recv_ty.is_empty() && !is_kotlin_builtin_type(&recv_ty) {
                        local_var_types.push(("this".to_string(), recv_ty));
                    }
                }
            }
            "function_value_parameters" => {
                collect_kotlin_fn_params(child, source, &mut local_var_types, &mut references);
            }
            _ => {}
        }
    }

    let mut is_endpoint = false;
    if let Some((method_opt, route_opt)) = extract_kotlin_method_http_mapping(&annotations) {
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
        scan_ktor_routing_dsl(
            body,
            source,
            "",
            &mut is_endpoint,
            &mut role_signals,
            &mut contracts,
        );
        collect_kotlin_body_refs(
            body,
            source,
            &mut local_var_types,
            &mut references,
            &mut role_signals,
            &mut contracts,
        );
    }

    contracts.sort();
    contracts.dedup();

    Some(ExtractedEntity {
        qualified_name,
        short_name,
        enclosing_type: enclosing_class.map(ToOwned::to_owned),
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

fn collect_kotlin_fn_params(
    params_node: Node<'_>,
    source: &str,
    local_var_types: &mut Vec<(String, String)>,
    refs: &mut Vec<RawReference>,
) {
    let mut cursor = params_node.walk();
    for child in params_node.children(&mut cursor) {
        if child.kind() != "parameter" {
            continue;
        }
        let mut pname: Option<String> = None;
        let mut ptype: Option<String> = None;
        let mut sub_cur = child.walk();
        for sub in child.children(&mut sub_cur) {
            match sub.kind() {
                "identifier" if pname.is_none() => {
                    pname = Some(node_text(sub, source).trim().to_string());
                }
                "user_type" | "nullable_type" => {
                    collect_kotlin_type_refs(sub, source, "", refs);
                    if ptype.is_none() {
                        ptype = Some(clean_kotlin_type_name(node_text(sub, source)));
                    }
                }
                _ => {}
            }
        }
        if let (Some(n), Some(t)) = (pname, ptype)
            && !n.is_empty()
            && !t.is_empty()
            && !is_kotlin_builtin_type(&t)
        {
            local_var_types.push((n, t));
        }
    }
}

fn collect_kotlin_type_refs(
    node: Node<'_>,
    source: &str,
    self_name: &str,
    refs: &mut Vec<RawReference>,
) {
    if node.kind() == "user_type" {
        let mut idents = Vec::new();
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            match child.kind() {
                "identifier" => {
                    idents.push(node_text(child, source).trim().to_string());
                }
                "type_arguments" => {
                    collect_kotlin_type_refs(child, source, self_name, refs);
                }
                _ => {}
            }
        }
        if idents.len() >= 2 {
            let member = idents.last().cloned().unwrap_or_default();
            let base = idents[..idents.len() - 1].join(".");
            if !member.is_empty() && member != self_name && !is_kotlin_builtin_type(&member) {
                refs.push(RawReference::QualifiedTypeRef { base, member });
            }
        } else if let Some(single) = idents.into_iter().next()
            && !single.is_empty()
            && single != self_name
            && !is_kotlin_builtin_type(&single)
        {
            refs.push(RawReference::SymbolRef { name: single });
        }
        return;
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_kotlin_type_refs(child, source, self_name, refs);
    }
}

fn scan_ktor_routing_dsl(
    node: Node<'_>,
    source: &str,
    prefix: &str,
    is_endpoint: &mut bool,
    role_signals: &mut Vec<RoleSignal>,
    contracts: &mut Vec<ContractRecord>,
) {
    if node.kind() == "call_expression"
        && let Some(callee) = kotlin_call_head_name(node, source)
    {
        let callee_leaf = callee.rsplit('.').next().unwrap_or(&callee);
        let args_lit = extract_ktor_first_route_literal(node, source);

        if callee_leaf == "route"
            && let Some(seg) = args_lit
        {
            let next_prefix = compose_http_route(prefix, &seg);
            let mut cur = node.walk();
            for child in node.children(&mut cur) {
                if child.kind() == "annotated_lambda" {
                    scan_ktor_routing_dsl(
                        child,
                        source,
                        &next_prefix,
                        is_endpoint,
                        role_signals,
                        contracts,
                    );
                }
            }
            return;
        }

        if let Some(method) = match callee_leaf {
            "get" => Some("GET"),
            "post" => Some("POST"),
            "put" => Some("PUT"),
            "delete" => Some("DELETE"),
            "patch" => Some("PATCH"),
            "head" => Some("HEAD"),
            "options" => Some("OPTIONS"),
            _ => None,
        } && let Some(seg) = args_lit
            && (seg.starts_with('/') || !prefix.is_empty())
            && has_ktor_lambda_or_route_context(node)
        {
            let full_route = compose_http_route(prefix, &seg);
            if let Some(rec) =
                make_http_contract(Some(method), &full_route, ContractPolarity::Provider)
            {
                *is_endpoint = true;
                if !role_signals.contains(&RoleSignal::HttpEndpoint) {
                    role_signals.push(RoleSignal::HttpEndpoint);
                }
                contracts.push(rec);
            }
        }
    }

    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        scan_ktor_routing_dsl(child, source, prefix, is_endpoint, role_signals, contracts);
    }
}

fn has_ktor_lambda_or_route_context(call_node: Node<'_>) -> bool {
    let mut cur = call_node.walk();
    call_node
        .children(&mut cur)
        .any(|c| c.kind() == "annotated_lambda")
}

fn extract_ktor_first_route_literal(call_node: Node<'_>, source: &str) -> Option<String> {
    let mut cur = call_node.walk();
    for child in call_node.children(&mut cur) {
        match child.kind() {
            "value_arguments" => return first_quoted_literal(node_text(child, source)),
            "call_expression" => {
                if let Some(lit) = extract_ktor_first_route_literal(child, source) {
                    return Some(lit);
                }
            }
            _ => {}
        }
    }
    None
}

fn collect_kotlin_body_refs(
    node: Node<'_>,
    source: &str,
    local_var_types: &mut Vec<(String, String)>,
    refs: &mut Vec<RawReference>,
    role_signals: &mut Vec<RoleSignal>,
    contracts: &mut Vec<ContractRecord>,
) {
    match node.kind() {
        "property_declaration" => {
            extract_kotlin_property_type(node, source, local_var_types, refs);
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
        "call_expression" => {
            let mut target_node: Option<Node<'_>> = None;
            let mut args_node: Option<Node<'_>> = None;
            let mut cur = node.walk();
            for child in node.children(&mut cur) {
                match child.kind() {
                    "value_arguments" => args_node = Some(child),
                    "annotated_lambda" => {}
                    _ if target_node.is_none() => target_node = Some(child),
                    _ => {}
                }
            }
            if let Some(t) = target_node {
                match t.kind() {
                    "identifier" => {
                        let name = node_text(t, source).trim();
                        if !name.is_empty() && !is_kotlin_builtin_func(name) {
                            refs.push(RawReference::DirectCall {
                                name: name.to_string(),
                            });
                            if name.chars().next().is_some_and(char::is_uppercase) {
                                refs.push(RawReference::SymbolRef {
                                    name: name.to_string(),
                                });
                            }
                        }
                    }
                    "navigation_expression" => {
                        if let Some((base, member)) = split_kotlin_navigation(t, source) {
                            let is_static = base.chars().next().is_some_and(char::is_uppercase);
                            refs.push(RawReference::MemberCall {
                                base: base.clone(),
                                member: member.clone(),
                                is_static_path: is_static,
                            });
                            detect_kotlin_call_contracts(
                                &base,
                                &member,
                                args_node,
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

    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        collect_kotlin_body_refs(
            child,
            source,
            local_var_types,
            refs,
            role_signals,
            contracts,
        );
    }
}

fn split_kotlin_navigation(nav: Node<'_>, source: &str) -> Option<(String, String)> {
    let mut named = Vec::new();
    let mut cur = nav.walk();
    for child in nav.named_children(&mut cur) {
        named.push(child);
    }
    if named.len() < 2 {
        return None;
    }
    let member_node = named.last()?;
    let member = node_text(*member_node, source).trim();
    let recv_node = named[named.len() - 2];
    let base = match recv_node.kind() {
        "navigation_expression" => split_kotlin_navigation(recv_node, source)
            .map(|(_, m)| m)
            .unwrap_or_else(|| node_text(recv_node, source).trim().to_string()),
        _ => node_text(recv_node, source).trim().to_string(),
    };
    if base.is_empty() || member.is_empty() {
        None
    } else {
        Some((base, member.to_string()))
    }
}

fn kotlin_call_head_name(call_node: Node<'_>, source: &str) -> Option<String> {
    let mut cur = call_node.walk();
    for child in call_node.children(&mut cur) {
        match child.kind() {
            "identifier" => return Some(node_text(child, source).trim().to_string()),
            "navigation_expression" => {
                if let Some((b, m)) = split_kotlin_navigation(child, source) {
                    return Some(format!("{b}.{m}"));
                }
            }
            "call_expression" => {
                if let Some(name) = kotlin_call_head_name(child, source) {
                    return Some(name);
                }
            }
            _ => {}
        }
    }
    None
}

fn detect_kotlin_call_contracts(
    base: &str,
    member: &str,
    args_opt: Option<Node<'_>>,
    source: &str,
    role_signals: &mut Vec<RoleSignal>,
    contracts: &mut Vec<ContractRecord>,
) {
    let lower_base = base.to_ascii_lowercase();
    let args_text = args_opt.map(|a| node_text(a, source)).unwrap_or("");

    if matches!(member, "send" | "convertAndSend" | "publish")
        && (lower_base.contains("kafka")
            || lower_base.contains("rabbit")
            || lower_base.contains("jms")
            || lower_base.contains("template")
            || lower_base.contains("producer")
            || lower_base.contains("publisher"))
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

    // Ktor client / RestTemplate / WebClient HTTP consumers
    if (lower_base.contains("client") || lower_base.contains("resttemplate"))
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

fn kotlin_visibility(node: Node<'_>, source: &str) -> Visibility {
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.kind() == "modifiers" {
            let mut m_cur = child.walk();
            for sub in child.children(&mut m_cur) {
                if sub.kind() == "visibility_modifier" {
                    let vis = node_text(sub, source).trim();
                    if vis == "private" {
                        return Visibility::Private;
                    }
                    return Visibility::Public;
                }
            }
        }
    }
    Visibility::Public
}

fn extract_kotlin_annotations(node: Node<'_>, source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = node.walk();
    for child in node.children(&mut cur) {
        if child.kind() == "modifiers" {
            let mut m_cur = child.walk();
            for sub in child.children(&mut m_cur) {
                if sub.kind() == "annotation" {
                    out.push(node_text(sub, source).trim().to_string());
                }
            }
        }
    }
    out
}

fn extract_kotlin_class_route_prefix(annotations: &[String]) -> Option<String> {
    for ann in annotations {
        if matches!(annotation_name(ann), "RequestMapping" | "Path")
            && let Some(route) = extract_annotation_string_attr(ann, &["value", "path"])
        {
            return Some(route);
        }
    }
    None
}

fn extract_kotlin_method_http_mapping(
    annotations: &[String],
) -> Option<(Option<String>, Option<String>)> {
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
                let method = ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"]
                    .into_iter()
                    .find(|m| ann.contains(&format!("RequestMethod.{m}")))
                    .map(ToOwned::to_owned);
                return Some((method, route));
            }
            "GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "HEAD" | "OPTIONS" => {
                return Some((normalize_http_method(name), None));
            }
            _ => {}
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn resync_kotlin_errored_siblings(
    root: Node<'_>,
    source: &str,
    base_offset: usize,
    is_test_file: bool,
    lang: &Language,
    package_name: &mut Option<String>,
    imports: &mut Vec<RawImport>,
    items: &mut Vec<KotlinEntityItem>,
    exposed_tables: &mut BTreeMap<String, String>,
) {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if !child.has_error() {
            continue;
        }
        let slice = node_text(child, source);
        if let Some(rel_off) = find_next_kotlin_decl_offset(slice) {
            let suffix = &slice[rel_off..];
            let next_base = base_offset + child.start_byte() + rel_off;
            let mut parser = Parser::new();
            let _ = parser.set_language(lang);
            if let Some(sub_tree) = parser.parse(suffix, None) {
                let sub_root = sub_tree.root_node();
                let sub_idx = collect_bundled_query_index(bundled_kotlin_query(), sub_root, suffix);
                collect_kotlin_items(
                    sub_root,
                    suffix,
                    next_base,
                    None,
                    is_test_file,
                    &sub_idx,
                    package_name,
                    imports,
                    items,
                    exposed_tables,
                );
                if sub_root.has_error() {
                    resync_kotlin_errored_siblings(
                        sub_root,
                        suffix,
                        next_base,
                        is_test_file,
                        lang,
                        package_name,
                        imports,
                        items,
                        exposed_tables,
                    );
                }
            }
        }
    }
}

fn find_next_kotlin_decl_offset(errored_slice: &str) -> Option<usize> {
    const PREFIXES: &[&str] = &[
        "public ",
        "internal ",
        "private ",
        "protected ",
        "data class ",
        "sealed class ",
        "sealed interface ",
        "enum class ",
        "class ",
        "interface ",
        "object ",
        "fun ",
        "suspend fun ",
        "typealias ",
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

fn extract_kotlin_leading_doc_comment(source: &str, start_byte: usize) -> Option<String> {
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

fn extract_kotlin_module_doc_comment(source: &str) -> Option<String> {
    let trimmed = source.trim_start();
    if !trimmed.starts_with("/**") || trimmed.starts_with("/**/") {
        return None;
    }
    let after_open = &trimmed[3..];
    let close_off = after_open.find("*/")?;
    let block = &trimmed[..3 + close_off + 2];
    let rest = trimmed[3 + close_off + 2..].trim_start();
    if rest.starts_with("package ") || rest.starts_with("import ") {
        clean_doc_summary(block)
    } else {
        None
    }
}

fn clean_kotlin_type_name(raw: &str) -> String {
    let no_generics = raw.split('<').next().unwrap_or(raw).trim();
    no_generics.trim_end_matches('?').trim().to_string()
}

fn is_kotlin_builtin_type(ty: &str) -> bool {
    let leaf = ty.rsplit('.').next().unwrap_or(ty);
    matches!(
        leaf,
        "Unit"
            | "Nothing"
            | "Any"
            | "Boolean"
            | "Byte"
            | "Short"
            | "Int"
            | "Long"
            | "Float"
            | "Double"
            | "Char"
            | "String"
            | "List"
            | "MutableList"
            | "Map"
            | "MutableMap"
            | "Set"
            | "MutableSet"
            | "Pair"
            | "Triple"
            | "Result"
            | "Sequence"
    )
}

fn is_kotlin_builtin_func(name: &str) -> bool {
    matches!(
        name,
        "println"
            | "print"
            | "listOf"
            | "mutableListOf"
            | "mapOf"
            | "mutableMapOf"
            | "setOf"
            | "mutableSetOf"
            | "emptyList"
            | "emptyMap"
            | "emptySet"
            | "require"
            | "check"
            | "error"
            | "TODO"
            | "let"
            | "apply"
            | "also"
            | "run"
            | "with"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_kotlin_classes_extensions_ktor_exposed_and_parse_errors() {
        let src = r#"
package com.acme.billing

import com.acme.billing.LedgerService

/**
 * Kotlin billing helpers and Ktor routes.
 */
data class BillingSummary(val totalCents: Long)

sealed class BillingResult {
    data class Ok(val id: String) : BillingResult()
}

object OrdersTable : Table("orders")

interface BillingPort {
    fun summarize(): BillingSummary
}

class DefaultBillingPort(private val ledger: LedgerService) : BillingPort {
    override fun summarize(): BillingSummary {
        ledger.record()
        OrdersTable.selectAll()
        return BillingSummary(100)
    }
}

fun BillingSummary.formatted(): String = "${totalCents}c"

internal fun helperInternal() {}

fun configureRoutes(app: Any) {
    routing {
        route("/api/v1") {
            get("/orders/{id}") {
                OrdersTable.selectAll()
            }
            post("/orders") {
                OrdersTable.insert()
            }
        }
    }
}
"#;
        let extracted = extract_kotlin_file("src/main/kotlin/com/acme/billing/KtorRoutes.kt", src);
        assert!(!extracted.has_parse_error);
        assert_eq!(
            extract_kotlin_package_name(&extracted),
            Some("com.acme.billing")
        );

        let tbl = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "OrdersTable")
            .expect("OrdersTable");
        assert_eq!(tbl.kind, EntityKind::DataStore);
        assert!(
            tbl.contracts
                .iter()
                .any(|c| { c.key == "sql:orders" && c.polarity == ContractPolarity::Provider })
        );

        let port = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "DefaultBillingPort")
            .expect("DefaultBillingPort");
        assert!(
            port.inheritances
                .iter()
                .any(|i| i.target_name == "BillingPort")
        );

        let summarize = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "DefaultBillingPort::summarize")
            .expect("summarize");
        assert!(
            summarize
                .local_var_types
                .iter()
                .any(|(v, t)| v == "ledger" && t == "LedgerService")
        );
        assert!(
            summarize
                .contracts
                .iter()
                .any(|c| { c.key == "sql:orders" && c.polarity == ContractPolarity::Consumer })
        );

        let routes = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "configureRoutes")
            .expect("configureRoutes");
        assert_eq!(routes.kind, EntityKind::Endpoint);
        assert!(routes.contracts.iter().any(|c| {
            c.key == "http:GET:/api/v1/orders/{}" && c.polarity == ContractPolarity::Provider
        }));
        assert!(routes.contracts.iter().any(|c| {
            c.key == "http:POST:/api/v1/orders" && c.polarity == ContractPolarity::Provider
        }));

        let internal_fn = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "helperInternal")
            .expect("helperInternal");
        assert_eq!(internal_fn.visibility, Visibility::Public);

        let ext_fn = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "formatted")
            .expect("extension fn formatted");
        assert!(
            ext_fn
                .local_var_types
                .iter()
                .any(|(v, t)| v == "this" && t == "BillingSummary")
        );

        // Parse error recovery
        let broken = r#"
package com.acme.billing

fun broken( {
    val x =
}

fun healthySibling(): Int {
    return 7
}
"#;
        let rec = extract_kotlin_file("src/main/kotlin/com/acme/billing/Broken.kt", broken);
        assert!(rec.has_parse_error);
        assert!(
            rec.entities
                .iter()
                .any(|e| e.qualified_name == "healthySibling")
        );
    }

    #[test]
    fn extracts_kotlin_kotest_spec_as_test_entity() {
        let src = r#"
package com.acme.billing

import io.kotest.core.spec.style.FunSpec

class BillingKotestSpec : FunSpec({
    test("calculates fee") {
        calculateFee(100)
    }
})
"#;
        let f = extract_kotlin_file("src/test/kotlin/com/acme/billing/BillingKotestSpec.kt", src);
        let spec = f
            .entities
            .iter()
            .find(|e| e.qualified_name == "BillingKotestSpec")
            .expect("BillingKotestSpec");
        assert!(spec.is_test_entity);
        assert!(f.is_test_file);
        assert!(
            spec.references.iter().any(|r| {
                matches!(r, RawReference::DirectCall { name } if name == "calculateFee")
            })
        );
    }
}
