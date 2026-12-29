use std::collections::BTreeSet;
use std::sync::OnceLock;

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

const RUBY_SCM: &str = include_str!("../../queries/ruby.scm");

pub fn bundled_ruby_query() -> &'static Query {
    static QUERY: OnceLock<Query> = OnceLock::new();
    QUERY.get_or_init(|| {
        let lang: Language = tree_sitter_ruby::LANGUAGE.into();
        Query::new(&lang, RUBY_SCM).expect("valid bundled queries/ruby.scm")
    })
}

#[derive(Default)]
struct RubyCollectAcc {
    imports: Vec<RawImport>,
    items: Vec<RubyEntityItem>,
    top_level_refs: Vec<RawReference>,
}

struct RubyEntityItem {
    entity: ExtractedEntity,
    span: (usize, usize),
}

/// Public Pass-1 entrypoint for Ruby source files.
pub fn extract_ruby_file(repo_rel_path: &str, source: &str) -> ExtractedFile {
    extract_ruby_with_queries(repo_rel_path, source, &[])
}

/// Alias matching `extract_<lang>` naming in sibling language modules.
pub fn extract_ruby(repo_rel_path: &str, source: &str) -> ExtractedFile {
    extract_ruby_file(repo_rel_path, source)
}

/// Pass-1 Ruby extractor supporting custom `.grafr/queries/ruby.scm` overrides.
pub fn extract_ruby_with_queries(
    repo_rel_path: &str,
    source: &str,
    custom_queries: &[Query],
) -> ExtractedFile {
    let is_test_file = is_ruby_test_path(repo_rel_path);
    let lang: Language = tree_sitter_ruby::LANGUAGE.into();
    let mut parser = Parser::new();
    let _ = parser.set_language(&lang);

    let Some(tree) = parser.parse(source, None) else {
        return ExtractedFile {
            repo_rel_path: repo_rel_path.to_string(),
            kind: FileKind::Ruby,
            has_parse_error: true,
            is_test_file,
            module_signature: format!("module {repo_rel_path}"),
            module_body_digest: blake3_digest(""),
            module_doc_summary: extract_ruby_module_doc(source),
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
    let query_index = collect_bundled_query_index(bundled_ruby_query(), root, source);
    let mut acc = RubyCollectAcc::default();

    collect_ruby_items(root, source, 0, "", is_test_file, &query_index, &mut acc);

    if has_parse_error {
        resync_ruby_errored_siblings(root, source, 0, is_test_file, &lang, &mut acc);
    }

    // Scan Rails `config/routes.rb` or `Rails.application.routes.draw`
    if repo_rel_path.ends_with("routes.rb") || source.contains("routes.draw") {
        scan_rails_routes(root, source, 0, "", "", is_test_file, &mut acc);
    }

    let (mut entities, spans) = finalize_ruby_entities(acc.items);
    for (ent, span) in entities.iter_mut().zip(spans.iter().copied()) {
        let (start_line, end_line) = byte_span_to_lines(source, span);
        ent.start_line = start_line;
        ent.end_line = end_line;
        if ent.doc_summary.is_none() {
            ent.doc_summary = extract_ruby_doc_summary(source, span.0);
        }
        ent.contracts.sort();
        ent.contracts.dedup();
    }

    apply_custom_scm_queries(custom_queries, root, source, &spans, &mut entities);

    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::Ruby,
        has_parse_error,
        is_test_file,
        module_signature: format!("module {repo_rel_path}"),
        module_body_digest: blake3_digest(&normalize_code_fragment(source, FileKind::Ruby)),
        module_doc_summary: extract_ruby_module_doc(source),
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

fn is_ruby_test_path(repo_rel_path: &str) -> bool {
    crate::walk::is_test_or_fixture_path(repo_rel_path)
}

/// Parses a Ruby `Gemfile` into `urn:grafr:ext:rubygems:<gem>` external packages.
pub fn parse_gemfile(source: &str) -> (bool, Option<ManifestInfo>) {
    let mut gems = Vec::new();
    for raw_line in source.lines() {
        let line = strip_ruby_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line
            .strip_prefix("gem ")
            .or_else(|| line.strip_prefix("gem("))
            && let Some(name) = first_quoted_literal(rest)
            && !name.is_empty()
        {
            gems.push(name);
        }
    }
    gems.sort();
    gems.dedup();

    (
        false,
        Some(ManifestInfo {
            ecosystem: "rubygems".to_string(),
            external_packages: gems,
            ..ManifestInfo::default()
        }),
    )
}

/// Parses a Ruby `*.gemspec` manifest into package name and gem dependencies.
pub fn parse_gemspec(source: &str) -> (bool, Option<ManifestInfo>) {
    let mut package_name: Option<String> = None;
    let mut gems = Vec::new();

    for raw_line in source.lines() {
        let line = strip_ruby_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if package_name.is_none()
            && let Some((lhs, rhs)) = line.split_once('=')
            && lhs.trim().ends_with(".name")
            && let Some(name) = first_quoted_literal(rhs)
            && !name.is_empty()
        {
            package_name = Some(name);
        }
        if (line.contains("add_dependency")
            || line.contains("add_runtime_dependency")
            || line.contains("add_development_dependency"))
            && let Some(after) = line
                .split("add_dependency")
                .nth(1)
                .or_else(|| line.split("add_runtime_dependency").nth(1))
                .or_else(|| line.split("add_development_dependency").nth(1))
            && let Some(dep) = first_quoted_literal(after)
            && !dep.is_empty()
        {
            gems.push(dep);
        }
    }

    gems.sort();
    gems.dedup();

    (
        false,
        Some(ManifestInfo {
            ecosystem: "rubygems".to_string(),
            package_name,
            external_packages: gems,
            ..ManifestInfo::default()
        }),
    )
}

fn strip_ruby_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn collect_ruby_items<'tree>(
    parent: Node<'tree>,
    source: &str,
    base_offset: usize,
    ns_prefix: &str,
    is_test_file: bool,
    query_index: &BundledQueryIndex<'_, 'tree>,
    acc: &mut RubyCollectAcc,
) {
    let mut cursor = parent.walk();
    for child in parent.children(&mut cursor) {
        if let Some(qmatch) = query_index.match_for_node(child) {
            match qmatch.tag {
                "module" | "class_def" => {
                    collect_ruby_container(
                        child,
                        source,
                        base_offset,
                        ns_prefix,
                        is_test_file,
                        acc,
                    );
                    continue;
                }
                "callable" | "singleton_callable" => {
                    if let Some(item) = extract_ruby_method(
                        child,
                        source,
                        base_offset,
                        ns_prefix,
                        None,
                        Visibility::Public,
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

        if child.kind() == "call" {
            if let Some(imp) = parse_ruby_require(child, source) {
                acc.imports.push(imp);
                continue;
            }
            let mut sigs = Vec::new();
            let mut contracts = Vec::new();
            let mut vars = Vec::new();
            collect_ruby_body_refs(
                child,
                source,
                &mut sigs,
                &mut contracts,
                &mut vars,
                &mut acc.top_level_refs,
            );
        } else if matches!(child.kind(), "assignment" | "expression_statement") {
            let mut sigs = Vec::new();
            let mut contracts = Vec::new();
            let mut vars = Vec::new();
            collect_ruby_body_refs(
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

fn collect_ruby_container(
    node: Node<'_>,
    source: &str,
    base_offset: usize,
    ns_prefix: &str,
    is_test_file: bool,
    acc: &mut RubyCollectAcc,
) {
    let Some(name_node) = node.child_by_field_name("name") else {
        return;
    };
    let raw_name = node_text(name_node, source).trim();
    if raw_name.is_empty() {
        return;
    }

    let qname = if ns_prefix.is_empty() {
        raw_name.to_string()
    } else {
        format!("{ns_prefix}::{raw_name}")
    };
    let short_name = raw_name.rsplit("::").next().unwrap_or(raw_name).to_string();

    let raw = node_text(node, source);
    let mut references = Vec::new();
    let mut inheritances = Vec::new();
    let mut role_signals = Vec::new();
    let mut contracts = Vec::new();
    let mut class_var_types: Vec<(String, String)> = Vec::new();
    let mut is_active_record = false;
    let mut is_job = false;
    let mut is_test_cls = is_test_file || short_name.ends_with("Test");
    let mut explicit_table_name: Option<String> = None;

    if let Some(super_node) = node.child_by_field_name("superclass") {
        let super_raw = node_text(super_node, source)
            .trim()
            .trim_start_matches('<')
            .trim()
            .trim_start_matches("::")
            .to_string();
        if !super_raw.is_empty() {
            if matches!(
                super_raw.as_str(),
                "ApplicationRecord" | "ActiveRecord::Base"
            ) {
                is_active_record = true;
            }
            if matches!(super_raw.as_str(), "ApplicationJob" | "ActiveJob::Base") {
                is_job = true;
                role_signals.push(RoleSignal::CustomEventConsumer);
            }
            if super_raw.contains("Minitest::Test") || super_raw.contains("TestCase") {
                is_test_cls = true;
            }
            inheritances.push(RawInheritance {
                child_qname: qname.clone(),
                target_name: super_raw.clone(),
                kind: InheritanceKind::Extends,
            });
            references.push(RawReference::SymbolRef { name: super_raw });
        }
    }

    if (short_name.ends_with("Repository") || short_name.ends_with("Dao"))
        && !role_signals.contains(&RoleSignal::CustomRepository)
    {
        role_signals.push(RoleSignal::CustomRepository);
    }

    let mut body_methods: Vec<(Node<'_>, Visibility)> = Vec::new();
    let mut nested_containers: Vec<Node<'_>> = Vec::new();
    let mut singleton_classes: Vec<Node<'_>> = Vec::new();
    let mut cur_visibility = Visibility::Public;

    if let Some(body) = node.child_by_field_name("body") {
        let mut bc = body.walk();
        for stmt in body.children(&mut bc) {
            match stmt.kind() {
                "identifier" => match node_text(stmt, source).trim() {
                    "public" => cur_visibility = Visibility::Public,
                    "private" | "protected" => cur_visibility = Visibility::Private,
                    _ => {}
                },
                "call" => {
                    if let Some(imp) = parse_ruby_require(stmt, source) {
                        acc.imports.push(imp);
                        continue;
                    }
                    let method_name = stmt
                        .child_by_field_name("method")
                        .map(|m| node_text(m, source).trim())
                        .unwrap_or("");
                    if stmt.child_by_field_name("receiver").is_none()
                        && matches!(method_name, "include" | "extend" | "prepend")
                        && let Some(args) = stmt.child_by_field_name("arguments")
                    {
                        for arg_txt in extract_ruby_arg_constants(args, source) {
                            if arg_txt.contains("Sidekiq::Worker")
                                || arg_txt.contains("Sidekiq::Job")
                            {
                                is_job = true;
                                if !role_signals.contains(&RoleSignal::CustomEventConsumer) {
                                    role_signals.push(RoleSignal::CustomEventConsumer);
                                }
                            }
                            inheritances.push(RawInheritance {
                                child_qname: qname.clone(),
                                target_name: arg_txt.clone(),
                                kind: InheritanceKind::Implements,
                            });
                            references.push(RawReference::SymbolRef { name: arg_txt });
                        }
                    } else if stmt.child_by_field_name("receiver").is_none()
                        && matches!(method_name, "has_many" | "has_one" | "belongs_to")
                        && let Some(args) = stmt.child_by_field_name("arguments")
                    {
                        is_active_record = true;
                        if let Some(assoc_sym) =
                            first_ruby_symbol_or_string(node_text(args, source))
                        {
                            let model_name = snake_to_pascal_singular(&assoc_sym);
                            if !model_name.is_empty() {
                                references.push(RawReference::SymbolRef { name: model_name });
                            }
                        }
                    } else if let Some(recv) = stmt.child_by_field_name("receiver")
                        && node_text(recv, source).trim() == "self"
                        && method_name == "table_name="
                        && let Some(args) = stmt.child_by_field_name("arguments")
                        && let Some(tbl) = first_quoted_literal(node_text(args, source))
                    {
                        is_active_record = true;
                        explicit_table_name = Some(tbl);
                    } else if method_name == "public"
                        && stmt.child_by_field_name("arguments").is_none()
                    {
                        cur_visibility = Visibility::Public;
                    } else if matches!(method_name, "private" | "protected")
                        && stmt.child_by_field_name("arguments").is_none()
                    {
                        cur_visibility = Visibility::Private;
                    } else {
                        collect_ruby_body_refs(
                            stmt,
                            source,
                            &mut role_signals,
                            &mut contracts,
                            &mut class_var_types,
                            &mut references,
                        );
                    }
                }
                "assignment" => {
                    let raw_assign = node_text(stmt, source);
                    if raw_assign.contains("self.table_name")
                        && let Some(tbl) = first_quoted_literal(raw_assign)
                    {
                        is_active_record = true;
                        explicit_table_name = Some(tbl);
                    }
                    collect_ruby_body_refs(
                        stmt,
                        source,
                        &mut role_signals,
                        &mut contracts,
                        &mut class_var_types,
                        &mut references,
                    );
                }
                "module" | "class" => {
                    nested_containers.push(stmt);
                }
                "singleton_class" => {
                    singleton_classes.push(stmt);
                }
                "method" => {
                    let m_name = stmt
                        .child_by_field_name("name")
                        .map(|n| node_text(n, source).trim())
                        .unwrap_or("");
                    if m_name == "initialize"
                        && let Some(body) = stmt.child_by_field_name("body")
                    {
                        collect_ruby_body_refs(
                            body,
                            source,
                            &mut role_signals,
                            &mut contracts,
                            &mut class_var_types,
                            &mut references,
                        );
                    }
                    body_methods.push((stmt, cur_visibility));
                }
                "singleton_method" => {
                    body_methods.push((stmt, cur_visibility));
                }
                _ => {}
            }
        }
    }

    if is_job {
        let job_slug = pascal_to_snake_case(&short_name);
        if let Some(rpc_key) = normalize_rpc_or_topic_key(&format!("jobs.{job_slug}")) {
            contracts.push(ContractRecord {
                key: rpc_key,
                polarity: ContractPolarity::Consumer,
                http_method: None,
            });
        }
    }

    // ActiveRecord DataStore entity
    let resolved_table = explicit_table_name.or_else(|| {
        if is_active_record {
            Some(pluralize_ruby_model(&short_name))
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
        acc.items.push(RubyEntityItem {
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
            span: (
                base_offset + node.start_byte(),
                base_offset + node.end_byte(),
            ),
        });
    }

    let sig = ruby_header_signature(raw);
    let body_digest = blake3_digest(&normalize_code_fragment(raw, FileKind::Ruby));
    let span = (
        base_offset + node.start_byte(),
        base_offset + node.end_byte(),
    );

    acc.items.push(RubyEntityItem {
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

    for (method_node, vis) in body_methods {
        if let Some(item) = extract_ruby_method(
            method_node,
            source,
            base_offset,
            ns_prefix,
            Some(&qname),
            vis,
            &class_var_types,
            is_test_cls,
        ) {
            acc.items.push(item);
        }
    }

    for sc in singleton_classes {
        if let Some(sc_body) = sc.child_by_field_name("body") {
            let mut scc = sc_body.walk();
            for m in sc_body.children(&mut scc) {
                if matches!(m.kind(), "method" | "singleton_method")
                    && let Some(item) = extract_ruby_method(
                        m,
                        source,
                        base_offset,
                        ns_prefix,
                        Some(&qname),
                        Visibility::Public,
                        &class_var_types,
                        is_test_cls,
                    )
                {
                    acc.items.push(item);
                }
            }
        }
    }

    for nested in nested_containers {
        collect_ruby_container(nested, source, base_offset, &qname, is_test_file, acc);
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_ruby_method(
    node: Node<'_>,
    source: &str,
    base_offset: usize,
    ns_prefix: &str,
    enclosing_type: Option<&str>,
    visibility: Visibility,
    class_var_types: &[(String, String)],
    in_test_class: bool,
) -> Option<RubyEntityItem> {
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
        format!("{ns_prefix}::{short_name}")
    };

    let raw = node_text(node, source);
    let mut local_var_types = class_var_types.to_vec();
    let mut references = Vec::new();
    let mut role_signals = Vec::new();
    let mut contracts = Vec::new();

    if short_name == "perform"
        && let Some(enc) = enclosing_type
    {
        let enc_short = enc.rsplit("::").next().unwrap_or(enc);
        if enc_short.ends_with("Job") || enc_short.ends_with("Worker") {
            role_signals.push(RoleSignal::CustomEventConsumer);
            if let Some(rpc_key) =
                normalize_rpc_or_topic_key(&format!("jobs.{}", pascal_to_snake_case(enc_short)))
            {
                contracts.push(ContractRecord {
                    key: rpc_key,
                    polarity: ContractPolarity::Consumer,
                    http_method: None,
                });
            }
        }
    }

    if let Some(body) = node.child_by_field_name("body") {
        collect_ruby_body_refs(
            body,
            source,
            &mut role_signals,
            &mut contracts,
            &mut local_var_types,
            &mut references,
        );
    }

    let is_test_method = in_test_class || short_name.starts_with("test_");
    let sig = ruby_header_signature(raw);
    let body_digest = blake3_digest(&normalize_code_fragment(raw, FileKind::Ruby));
    let span = (
        base_offset + node.start_byte(),
        base_offset + node.end_byte(),
    );

    Some(RubyEntityItem {
        entity: ExtractedEntity {
            qualified_name: qname,
            short_name,
            enclosing_type: enclosing_type.map(ToOwned::to_owned),
            kind: EntityKind::Callable,
            visibility,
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

fn collect_ruby_body_refs(
    node: Node<'_>,
    source: &str,
    role_signals: &mut Vec<RoleSignal>,
    contracts: &mut Vec<ContractRecord>,
    local_var_types: &mut Vec<(String, String)>,
    references: &mut Vec<RawReference>,
) {
    match node.kind() {
        "assignment" => {
            if let Some(lhs) = node.child_by_field_name("left")
                && let Some(rhs) = node.child_by_field_name("right")
                && rhs.kind() == "call"
                && let Some(m) = rhs.child_by_field_name("method")
                && node_text(m, source).trim() == "new"
                && let Some(recv) = rhs.child_by_field_name("receiver")
            {
                let vname = node_text(lhs, source).trim().to_string();
                let ty = node_text(recv, source).trim().trim_start_matches("::");
                if !vname.is_empty() && !ty.is_empty() {
                    local_var_types.push((vname.clone(), ty.to_string()));
                    if let Some(stripped) = vname.strip_prefix('@') {
                        local_var_types.push((stripped.to_string(), ty.to_string()));
                    }
                }
            }
        }
        "scope_resolution" => {
            let full = node_text(node, source)
                .trim()
                .trim_start_matches("::")
                .to_string();
            if !full.is_empty() {
                references.push(RawReference::SymbolRef { name: full });
            }
        }
        "constant" => {
            if node.parent().is_none_or(|p| p.kind() != "scope_resolution") {
                let name = node_text(node, source).trim().to_string();
                if !name.is_empty() && !is_ruby_builtin_const(&name) {
                    references.push(RawReference::SymbolRef { name });
                }
            }
        }
        "call" => {
            if let Some(m_node) = node.child_by_field_name("method") {
                let member = node_text(m_node, source).trim().to_string();
                if let Some(recv) = node.child_by_field_name("receiver") {
                    let base = node_text(recv, source)
                        .trim()
                        .trim_start_matches("::")
                        .to_string();
                    let is_static = base.chars().next().is_some_and(char::is_uppercase);

                    if !base.is_empty() && !member.is_empty() {
                        if matches!(
                            member.as_str(),
                            "perform_async" | "perform_in" | "perform_at" | "perform_later"
                        ) {
                            if !role_signals.contains(&RoleSignal::MessagingPublishCall) {
                                role_signals.push(RoleSignal::MessagingPublishCall);
                            }
                            if !role_signals.contains(&RoleSignal::CustomEventPublisher) {
                                role_signals.push(RoleSignal::CustomEventPublisher);
                            }
                            let job_leaf = base.rsplit("::").next().unwrap_or(&base);
                            if let Some(rpc_key) = normalize_rpc_or_topic_key(&format!(
                                "jobs.{}",
                                pascal_to_snake_case(job_leaf)
                            )) {
                                contracts.push(ContractRecord {
                                    key: rpc_key,
                                    polarity: ContractPolarity::Producer,
                                    http_method: None,
                                });
                            }
                            references.push(RawReference::MemberCall {
                                base: base.clone(),
                                member: "perform".to_string(),
                                is_static_path: true,
                            });
                        }

                        if is_static && !is_ruby_builtin_const(&base) {
                            let pol = match member.as_str() {
                                "create" | "create!" | "update" | "update!" | "destroy"
                                | "destroy!" | "delete_all" | "insert" => {
                                    Some(ContractPolarity::Producer)
                                }
                                "where" | "find" | "find_by" | "find_by!" | "all" | "first"
                                | "last" | "joins" => Some(ContractPolarity::Consumer),
                                _ => None,
                            };
                            if let Some(polarity) = pol {
                                let base_leaf = base.rsplit("::").next().unwrap_or(&base);
                                if !role_signals.contains(&RoleSignal::CustomRepository) {
                                    role_signals.push(RoleSignal::CustomRepository);
                                }
                                contracts.push(ContractRecord {
                                    key: format!("sql:{}", pluralize_ruby_model(base_leaf)),
                                    polarity,
                                    http_method: None,
                                });
                            }
                        }

                        if base == "Net::HTTP"
                            && matches!(
                                member.as_str(),
                                "get" | "post" | "put" | "delete" | "patch"
                            )
                            && let Some(args) = node.child_by_field_name("arguments")
                            && let Some(url) = first_quoted_literal(node_text(args, source))
                            && let Some(rec) = make_http_contract(
                                Some(&member.to_ascii_uppercase()),
                                &url,
                                ContractPolarity::Consumer,
                            )
                        {
                            contracts.push(rec);
                        }

                        references.push(RawReference::MemberCall {
                            base,
                            member,
                            is_static_path: is_static,
                        });
                    }
                } else if !member.is_empty()
                    && !matches!(member.as_str(), "require" | "require_relative")
                {
                    references.push(RawReference::DirectCall { name: member });
                }
            }
        }
        "string" => {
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
        collect_ruby_body_refs(
            ch,
            source,
            role_signals,
            contracts,
            local_var_types,
            references,
        );
    }
}

fn scan_rails_routes(
    node: Node<'_>,
    source: &str,
    base_offset: usize,
    route_prefix: &str,
    controller_ns: &str,
    is_test_file: bool,
    acc: &mut RubyCollectAcc,
) {
    if node.kind() == "call"
        && let Some(m_node) = node.child_by_field_name("method")
    {
        let m_name = node_text(m_node, source).trim();
        let args_text = node
            .child_by_field_name("arguments")
            .map(|a| node_text(a, source))
            .unwrap_or("");

        if m_name == "namespace" {
            if let Some(ns_sym) = first_ruby_symbol_or_string(args_text) {
                let next_prefix = compose_http_route(route_prefix, &format!("/{ns_sym}"));
                let pascal_ns = snake_to_pascal_raw(&ns_sym);
                let next_ctrl_ns = if controller_ns.is_empty() {
                    pascal_ns
                } else {
                    format!("{controller_ns}::{pascal_ns}")
                };
                if let Some(block) = node.child_by_field_name("block") {
                    scan_rails_routes(
                        block,
                        source,
                        base_offset,
                        &next_prefix,
                        &next_ctrl_ns,
                        is_test_file,
                        acc,
                    );
                }
                return;
            }
        } else if m_name == "scope" {
            if let Some(p) = first_quoted_literal(args_text) {
                let next_prefix = compose_http_route(route_prefix, &p);
                if let Some(block) = node.child_by_field_name("block") {
                    scan_rails_routes(
                        block,
                        source,
                        base_offset,
                        &next_prefix,
                        controller_ns,
                        is_test_file,
                        acc,
                    );
                }
                return;
            }
        } else if matches!(m_name, "resources" | "resource") {
            if let Some(res_sym) = first_ruby_symbol_or_string(args_text) {
                let base_route = compose_http_route(route_prefix, &format!("/{res_sym}"));
                let ctrl_base = format!("{}Controller", snake_to_pascal_raw(&res_sym));
                let ctrl_qname = if controller_ns.is_empty() {
                    ctrl_base
                } else {
                    format!("{controller_ns}::{ctrl_base}")
                };
                let rest_actions = if m_name == "resources" {
                    vec![
                        ("GET", base_route.clone(), "index"),
                        ("POST", base_route.clone(), "create"),
                        ("GET", format!("{base_route}/{{id}}"), "show"),
                        ("PATCH", format!("{base_route}/{{id}}"), "update"),
                        ("DELETE", format!("{base_route}/{{id}}"), "destroy"),
                    ]
                } else {
                    vec![
                        ("GET", base_route.clone(), "show"),
                        ("POST", base_route.clone(), "create"),
                        ("PATCH", base_route.clone(), "update"),
                        ("DELETE", base_route.clone(), "destroy"),
                    ]
                };
                for (verb, route_path, action) in rest_actions {
                    emit_rails_route_endpoint(
                        verb,
                        &route_path,
                        &ctrl_qname,
                        action,
                        (
                            base_offset + node.start_byte(),
                            base_offset + node.end_byte(),
                        ),
                        node_text(node, source),
                        is_test_file,
                        acc,
                    );
                }
                if let Some(block) = node.child_by_field_name("block") {
                    scan_rails_routes(
                        block,
                        source,
                        base_offset,
                        &base_route,
                        controller_ns,
                        is_test_file,
                        acc,
                    );
                }
                return;
            }
        } else if let Some(http_m) = normalize_http_method(m_name)
            && let Some(route_part) = first_quoted_literal(args_text)
        {
            let full_route = compose_http_route(route_prefix, &route_part);
            let mut ctrl_qname = String::new();
            let mut action_name = String::new();
            if let Some(after_to) = args_text.split("to:").nth(1)
                && let Some(target) = first_quoted_literal(after_to)
                && let Some((c, a)) = target.split_once('#')
            {
                let ctrl_cls = format!("{}Controller", snake_to_pascal_raw(c.trim()));
                ctrl_qname = if controller_ns.is_empty() {
                    ctrl_cls
                } else {
                    format!("{controller_ns}::{ctrl_cls}")
                };
                action_name = a.trim().to_string();
            }
            emit_rails_route_endpoint(
                &http_m,
                &full_route,
                &ctrl_qname,
                &action_name,
                (
                    base_offset + node.start_byte(),
                    base_offset + node.end_byte(),
                ),
                node_text(node, source),
                is_test_file,
                acc,
            );
            return;
        }
    }

    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        scan_rails_routes(
            ch,
            source,
            base_offset,
            route_prefix,
            controller_ns,
            is_test_file,
            acc,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_rails_route_endpoint(
    verb: &str,
    full_route: &str,
    ctrl_qname: &str,
    action: &str,
    span: (usize, usize),
    raw_src: &str,
    is_test_file: bool,
    acc: &mut RubyCollectAcc,
) {
    let Some(contract) = make_http_contract(Some(verb), full_route, ContractPolarity::Provider)
    else {
        return;
    };
    let norm_path = crate::contracts::normalize_http_route_path(full_route)
        .unwrap_or_else(|| full_route.to_string());
    let mut references = Vec::new();
    if !ctrl_qname.is_empty() {
        references.push(RawReference::SymbolRef {
            name: ctrl_qname.to_string(),
        });
        if !action.is_empty() {
            references.push(RawReference::MemberCall {
                base: ctrl_qname.to_string(),
                member: action.to_string(),
                is_static_path: true,
            });
        }
    }
    acc.items.push(RubyEntityItem {
        entity: ExtractedEntity {
            qualified_name: format!("Routes::{verb} {norm_path}"),
            short_name: format!("{verb} {norm_path}"),
            enclosing_type: None,
            kind: EntityKind::Endpoint,
            visibility: Visibility::Public,
            signature: format!("{verb} {full_route}"),
            body_digest: blake3_digest(raw_src),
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
        span,
    });
}

fn parse_ruby_require(node: Node<'_>, source: &str) -> Option<RawImport> {
    if node.child_by_field_name("receiver").is_some() {
        return None;
    }
    let m_node = node.child_by_field_name("method")?;
    let m_name = node_text(m_node, source).trim();
    let relative_level = match m_name {
        "require_relative" => 1,
        "require" => 0,
        _ => return None,
    };
    let args = node.child_by_field_name("arguments")?;
    let spec = first_quoted_literal(node_text(args, source))?;
    if spec.is_empty() {
        return None;
    }
    Some(RawImport {
        module_spec: spec,
        relative_level,
        imported_symbol: None,
        local_alias: String::new(),
    })
}

fn extract_ruby_arg_constants(args: Node<'_>, source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = args.walk();
    for ch in args.children(&mut cursor) {
        if matches!(ch.kind(), "constant" | "scope_resolution") {
            let txt = node_text(ch, source)
                .trim()
                .trim_start_matches("::")
                .to_string();
            if !txt.is_empty() {
                out.push(txt);
            }
        }
    }
    out
}

fn first_ruby_symbol_or_string(raw: &str) -> Option<String> {
    if let Some(lit) = first_quoted_literal(raw) {
        return Some(lit);
    }
    if let Some(colon_pos) = raw.find(':') {
        let sym: String = raw[colon_pos + 1..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !sym.is_empty() {
            return Some(sym);
        }
    }
    None
}

fn snake_to_pascal_raw(snake: &str) -> String {
    snake
        .split('/')
        .map(|seg| {
            seg.split('_')
                .filter(|p| !p.is_empty())
                .map(|part| {
                    let mut chars = part.chars();
                    match chars.next() {
                        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                        None => String::new(),
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("::")
}

fn snake_to_pascal_singular(snake: &str) -> String {
    let singular = snake
        .strip_suffix("ies")
        .map(|s| format!("{s}y"))
        .or_else(|| snake.strip_suffix('s').map(ToOwned::to_owned))
        .unwrap_or_else(|| snake.to_string());
    snake_to_pascal_raw(&singular)
}

fn pascal_to_snake_case(pascal: &str) -> String {
    let mut out = String::new();
    for (idx, ch) in pascal.chars().enumerate() {
        if ch.is_uppercase() {
            if idx > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn pluralize_ruby_model(pascal: &str) -> String {
    let snake = pascal_to_snake_case(pascal);
    if snake.ends_with('s') {
        snake
    } else if let Some(stem) = snake.strip_suffix('y') {
        format!("{stem}ies")
    } else {
        format!("{snake}s")
    }
}

fn is_ruby_builtin_const(name: &str) -> bool {
    matches!(
        name,
        "String"
            | "Integer"
            | "Float"
            | "Array"
            | "Hash"
            | "Symbol"
            | "Time"
            | "Date"
            | "DateTime"
            | "File"
            | "Dir"
            | "IO"
            | "ENV"
            | "STDIN"
            | "STDOUT"
            | "STDERR"
            | "StandardError"
            | "RuntimeError"
            | "ArgumentError"
            | "Exception"
            | "Kernel"
            | "Object"
            | "BasicObject"
            | "Module"
            | "Class"
            | "Enumerable"
            | "Comparable"
            | "JSON"
            | "YAML"
            | "Struct"
            | "OpenStruct"
            | "RSpec"
            | "Rails"
    )
}

fn ruby_header_signature(raw: &str) -> String {
    let first_line = raw.lines().next().unwrap_or(raw);
    normalize_code_fragment(first_line, FileKind::Ruby)
}

fn finalize_ruby_entities(
    items: Vec<RubyEntityItem>,
) -> (Vec<ExtractedEntity>, Vec<(usize, usize)>) {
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

fn resync_ruby_errored_siblings(
    root: Node<'_>,
    source: &str,
    base_offset: usize,
    is_test_file: bool,
    lang: &Language,
    acc: &mut RubyCollectAcc,
) {
    resync_ruby_node(root, source, base_offset, is_test_file, lang, acc, 0);
}

fn resync_ruby_node(
    parent: Node<'_>,
    source: &str,
    base_offset: usize,
    is_test_file: bool,
    lang: &Language,
    acc: &mut RubyCollectAcc,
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
        let slice = node_text(child, source);
        if let Some(rel_off) = find_next_ruby_decl_offset(slice) {
            let suffix = &slice[rel_off..];
            let next_base = base_offset + child.start_byte() + rel_off;
            let mut parser = Parser::new();
            let _ = parser.set_language(lang);
            if let Some(sub_tree) = parser.parse(suffix, None) {
                let sub_root = sub_tree.root_node();
                let sub_query = collect_bundled_query_index(bundled_ruby_query(), sub_root, suffix);
                collect_ruby_items(
                    sub_root,
                    suffix,
                    next_base,
                    "",
                    is_test_file,
                    &sub_query,
                    acc,
                );
                if sub_root.has_error() {
                    resync_ruby_node(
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

fn find_next_ruby_decl_offset(slice: &str) -> Option<usize> {
    const PREFIXES: &[&str] = &[
        "module ",
        "class ",
        "def ",
        "require ",
        "require_relative ",
        "RSpec.describe ",
        "describe ",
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

fn extract_ruby_doc_summary(source: &str, start_byte: usize) -> Option<String> {
    let prefix = source.get(..start_byte.min(source.len()))?;
    let nl = prefix.rfind('\n')?;
    let lines: Vec<&str> = prefix[..nl].split('\n').collect();
    let mut idx = lines.len();
    let mut collected = Vec::new();
    while idx > 0 {
        let t = lines[idx - 1].trim();
        if t.starts_with('#') && !t.starts_with("#!") && !t.starts_with("# frozen_string_literal") {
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
    clean_doc_summary(&collected.join("\n"))
}

fn extract_ruby_module_doc(source: &str) -> Option<String> {
    let mut collected = Vec::new();
    for line in source.lines() {
        let t = line.trim();
        if t.is_empty() && collected.is_empty() {
            continue;
        }
        if t.starts_with("#!") || t.starts_with("# frozen_string_literal") {
            continue;
        }
        if t.starts_with('#') {
            collected.push(t);
        } else {
            break;
        }
    }
    if collected.is_empty() {
        None
    } else {
        clean_doc_summary(&collected.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gemfile_and_gemspec() {
        let gemfile = r#"
source 'https://rubygems.org'
gem 'rails', '~> 7.1'
gem "sidekiq", ">= 7.0"
gem 'rspec-rails'
"#;
        let (err, manifest) = parse_gemfile(gemfile);
        assert!(!err);
        let m = manifest.expect("gemfile manifest");
        assert_eq!(m.ecosystem, "rubygems");
        assert_eq!(m.external_packages, vec!["rails", "rspec-rails", "sidekiq"]);

        let gemspec = r#"
Gem::Specification.new do |spec|
  spec.name = 'acme_billing'
  spec.add_runtime_dependency 'activerecord', '~> 7.1'
  spec.add_development_dependency 'rspec', '~> 3.13'
end
"#;
        let (gerr, gmanifest) = parse_gemspec(gemspec);
        assert!(!gerr);
        let gm = gmanifest.expect("gemspec manifest");
        assert_eq!(gm.package_name.as_deref(), Some("acme_billing"));
        assert_eq!(gm.external_packages, vec!["activerecord", "rspec"]);
    }

    #[test]
    fn extracts_ruby_nested_modules_routes_activerecord_sidekiq_and_error_recovery() {
        let service_src = r#"
# Processes refunds in the billing domain.
module Billing
  class RefundService < BaseService
    include Auditable

    def call(order_id:)
      order = Order.find_by(id: order_id)
      ReceiptJob.perform_async(order_id)
      order
    end

    private

    def audit_note
    end
  end
end
"#;
        let extracted = extract_ruby_file("app/services/billing/refund_service.rb", service_src);
        assert!(!extracted.has_parse_error);
        let cls = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "Billing::RefundService")
            .expect("Billing::RefundService");
        assert!(
            cls.inheritances
                .iter()
                .any(|i| i.target_name == "BaseService" && i.kind == InheritanceKind::Extends)
        );
        assert!(
            cls.inheritances
                .iter()
                .any(|i| i.target_name == "Auditable" && i.kind == InheritanceKind::Implements)
        );

        let call_m = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "Billing::RefundService::call")
            .expect("call method");
        assert_eq!(call_m.visibility, Visibility::Public);
        assert!(
            call_m
                .role_signals
                .contains(&RoleSignal::CustomEventPublisher)
        );
        assert!(call_m.role_signals.contains(&RoleSignal::CustomRepository));
        assert!(
            call_m
                .contracts
                .iter()
                .any(|c| c.key == "sql:orders" && c.polarity == ContractPolarity::Consumer)
        );
        assert!(
            call_m.contracts.iter().any(
                |c| c.key == "rpc:jobs.receipt_job" && c.polarity == ContractPolarity::Producer
            )
        );

        let priv_m = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "Billing::RefundService::audit_note")
            .expect("audit_note");
        assert_eq!(priv_m.visibility, Visibility::Private);

        let routes_src = r#"
Rails.application.routes.draw do
  namespace :api do
    resources :orders
    post '/refunds', to: 'refunds#create'
  end
end
"#;
        let routes = extract_ruby_file("config/routes.rb", routes_src);
        assert!(routes.entities.iter().any(|e| {
            e.kind == EntityKind::Endpoint
                && e.contracts.iter().any(|c| c.key == "http:POST:/api/orders")
        }));
        assert!(routes.entities.iter().any(|e| {
            e.kind == EntityKind::Endpoint
                && e.contracts
                    .iter()
                    .any(|c| c.key == "http:POST:/api/refunds")
        }));

        let broken_src = r#"
class Broken
  def incomplete(

class ValidSibling
  def ok
  end
end
"#;
        let broken = extract_ruby_file("app/services/broken.rb", broken_src);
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
