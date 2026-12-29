use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use grafr_core::iri::disambiguated_qualified_symbol;
use tree_sitter::{Language, Node, Parser, Query};

use crate::contracts::{
    extract_embedded_sql_contracts, first_quoted_literal, make_http_contract,
    normalize_http_method, normalize_rpc_or_topic_key,
};
use crate::languages::queries::{apply_custom_scm_queries, collect_bundled_query_index};
use crate::languages::{
    blake3_digest, byte_span_to_lines, clean_doc_summary, node_text, normalize_code_fragment,
    source_line_count,
};
use crate::model::{
    ContractPolarity, ContractRecord, EntityKind, ExtractedEntity, ExtractedFile, FileKind,
    InheritanceKind, RawImport, RawInheritance, RawReExport, RawReference, RoleSignal, Visibility,
};

const C_SCM: &str = include_str!("../../queries/c.scm");
const CPP_SCM: &str = include_str!("../../queries/cpp.scm");

pub fn bundled_c_query() -> &'static Query {
    static QUERY: OnceLock<Query> = OnceLock::new();
    QUERY.get_or_init(|| {
        let lang: Language = tree_sitter_c::LANGUAGE.into();
        Query::new(&lang, C_SCM).expect("valid bundled queries/c.scm")
    })
}

pub fn bundled_cpp_query() -> &'static Query {
    static QUERY: OnceLock<Query> = OnceLock::new();
    QUERY.get_or_init(|| {
        let lang: Language = tree_sitter_cpp::LANGUAGE.into();
        Query::new(&lang, CPP_SCM).expect("valid bundled queries/cpp.scm")
    })
}

pub fn extract_c(repo_rel_path: &str, source: &str) -> ExtractedFile {
    extract_c_cpp_with_queries(repo_rel_path, FileKind::C, source, &[])
}

pub fn extract_cpp(repo_rel_path: &str, source: &str) -> ExtractedFile {
    extract_c_cpp_with_queries(repo_rel_path, FileKind::Cpp, source, &[])
}

pub fn extract_c_cpp_file(repo_rel_path: &str, kind: FileKind, source: &str) -> ExtractedFile {
    extract_c_cpp_with_queries(repo_rel_path, kind, source, &[])
}

pub fn extract_c_cpp_with_queries(
    repo_rel_path: &str,
    kind: FileKind,
    source: &str,
    custom_queries: &[Query],
) -> ExtractedFile {
    let is_test_file = is_c_cpp_test_path(repo_rel_path);
    let is_header = is_header_file(repo_rel_path);

    let parse_as_cpp = match kind {
        FileKind::Cpp => true,
        FileKind::C => is_header && looks_like_cpp_header(source),
        _ => true,
    };

    let mut lang: Language = if parse_as_cpp {
        tree_sitter_cpp::LANGUAGE.into()
    } else {
        tree_sitter_c::LANGUAGE.into()
    };

    let mut parser = Parser::new();
    let _ = parser.set_language(&lang);

    let normalized_guard_buf = normalize_extern_c_cpp_guards(source);
    let parse_source = normalized_guard_buf.as_deref().unwrap_or(source);

    let mut tree_opt = parser.parse(parse_source, None);
    let mut using_cpp_grammar = parse_as_cpp;

    // If a `.h` file classified as C has parse errors under C grammar, try C++ grammar if it parses cleaner.
    if !using_cpp_grammar
        && is_header
        && tree_opt.as_ref().is_some_and(|t| t.root_node().has_error())
    {
        let cpp_lang: Language = tree_sitter_cpp::LANGUAGE.into();
        let mut cpp_parser = Parser::new();
        let _ = cpp_parser.set_language(&cpp_lang);
        if let Some(cpp_tree) = cpp_parser.parse(parse_source, None)
            && !has_real_c_cpp_parse_error(cpp_tree.root_node(), parse_source)
        {
            tree_opt = Some(cpp_tree);
            lang = cpp_lang;
            using_cpp_grammar = true;
        }
    }

    let Some(tree) = tree_opt else {
        return ExtractedFile {
            repo_rel_path: repo_rel_path.to_string(),
            kind,
            has_parse_error: true,
            is_test_file,
            module_signature: format!("module {repo_rel_path}"),
            module_body_digest: blake3_digest(""),
            module_doc_summary: extract_c_cpp_module_doc_comment(source),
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
    let has_parse_error = has_real_c_cpp_parse_error(root, parse_source);
    let query = if using_cpp_grammar {
        bundled_cpp_query()
    } else {
        bundled_c_query()
    };
    let _query_index = collect_bundled_query_index(query, root, parse_source);

    let mut acc = CCppCollectAcc::default();
    let ctx = CCppScopeCtx {
        source: parse_source,
        base_offset: 0,
        is_header,
        is_test_file,
        using_cpp_grammar,
        ns_prefix: "",
        enclosing_type: None,
        in_anon_ns: false,
        in_extern_c: false,
        default_member_vis: Visibility::Public,
    };

    collect_c_cpp_items(root, &ctx, &mut acc);

    if has_parse_error {
        resync_c_cpp_errored_siblings(root, parse_source, 0, &ctx, &lang, &mut acc);
    }

    let (mut entities, spans) = finalize_c_cpp_entities(acc.items, &acc.pure_virtual_types);

    // Promote route callbacks registered via `CROW_ROUTE` / `httplib` / `drogon` inside setup functions.
    for ent in &mut entities {
        if matches!(ent.kind, EntityKind::Callable | EntityKind::Endpoint) {
            let mut matched = Vec::new();
            if let Some(routes) = acc.route_handlers.get(&ent.qualified_name) {
                matched.extend(routes.iter().cloned());
            }
            if let Some(routes) = acc.route_handlers.get(&ent.short_name) {
                matched.extend(routes.iter().cloned());
            }
            if !matched.is_empty() {
                ent.kind = EntityKind::Endpoint;
                if !ent.role_signals.contains(&RoleSignal::HttpEndpoint) {
                    ent.role_signals.push(RoleSignal::HttpEndpoint);
                }
                for (method, raw_route) in matched {
                    if let Some(rec) = make_http_contract(
                        method.as_deref(),
                        &raw_route,
                        ContractPolarity::Provider,
                    ) && !ent.contracts.contains(&rec)
                    {
                        ent.contracts.push(rec);
                    }
                }
            }
            ent.contracts.sort();
            ent.contracts.dedup();
        }
    }

    for (ent, span) in entities.iter_mut().zip(spans.iter().copied()) {
        let (start_line, end_line) = byte_span_to_lines(source, span);
        ent.start_line = start_line;
        ent.end_line = end_line;
        ent.doc_summary = extract_c_cpp_leading_doc_comment(source, span.0);
    }

    apply_custom_scm_queries(custom_queries, root, source, &spans, &mut entities);

    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind,
        has_parse_error,
        is_test_file,
        module_signature: format!("module {repo_rel_path}"),
        module_body_digest: blake3_digest(&normalize_code_fragment(source, kind)),
        module_doc_summary: extract_c_cpp_module_doc_comment(source),
        line_count: source_line_count(source),
        imports: acc.imports,
        re_exports: acc.re_exports,
        inheritances: Vec::new(),
        top_level_references: Vec::new(),
        entities,
        manifest: None,
        ts_config: None,
        python_all: None,
        router_mounts: Vec::new(),
    }
}

pub fn is_header_file(repo_rel_path: &str) -> bool {
    let lower = repo_rel_path.to_ascii_lowercase();
    lower.ends_with(".h")
        || lower.ends_with(".hh")
        || lower.ends_with(".hpp")
        || lower.ends_with(".hxx")
        || lower.ends_with(".ipp")
}

/// Checks whether a `.cpp`/`.cc`/`.c`/`.hpp` entity signature or class methods represent a
/// C++ pure-virtual interface (`= 0`).
pub fn type_has_pure_virtual_marker(file: &ExtractedFile, type_qname: &str) -> bool {
    let type_short = type_qname.rsplit("::").next().unwrap_or(type_qname);
    for ent in &file.entities {
        if matches!(ent.kind, EntityKind::Callable | EntityKind::Endpoint)
            && let Some(ref enc) = ent.enclosing_type
            && (enc == type_qname || enc.rsplit("::").next().unwrap_or(enc) == type_short)
            && is_pure_virtual_signature(&ent.signature)
        {
            return true;
        }
        if ent.kind == EntityKind::TypeDefinition
            && (ent.qualified_name == type_qname || ent.short_name == type_short)
            && is_pure_virtual_signature(&ent.signature)
        {
            return true;
        }
    }
    false
}

fn is_pure_virtual_signature(sig: &str) -> bool {
    let compact: String = sig.chars().filter(|c| !c.is_whitespace()).collect();
    compact.contains("=0;") || compact.ends_with("=0") || compact.contains("=0override")
}

fn is_c_cpp_test_path(repo_rel_path: &str) -> bool {
    if crate::walk::is_test_or_fixture_path(repo_rel_path) {
        return true;
    }
    let file_name = repo_rel_path
        .rsplit('/')
        .next()
        .unwrap_or(repo_rel_path)
        .to_ascii_lowercase();
    file_name.ends_with("_test.c")
        || file_name.ends_with("_test.cxx")
        || file_name.ends_with("_tests.cpp")
        || file_name.ends_with("_tests.cc")
        || file_name.starts_with("test_")
            && (file_name.ends_with(".c")
                || file_name.ends_with(".cpp")
                || file_name.ends_with(".cc"))
}

fn looks_like_cpp_header(source: &str) -> bool {
    source.contains("namespace ")
        || source.contains("class ")
        || source.contains("template<")
        || source.contains("template <")
        || source.contains("public:")
        || source.contains("private:")
        || source.contains("protected:")
        || source.contains("extern \"C\"")
        || source.contains("virtual ")
        || source.contains("::")
}

/// Replaces balanced `#ifdef __cplusplus \n extern "C" { \n #endif` and `#ifdef __cplusplus \n } \n #endif`
/// preprocessor guard lines with equal-byte-length ASCII spaces so `tree-sitter` parses the
/// `extern "C" { ... }` linkage block without spurious brace-mismatch errors while preserving all
/// byte offsets and line numbers.
fn normalize_extern_c_cpp_guards(source: &str) -> Option<String> {
    if !source.contains("__cplusplus") || !source.contains("extern \"C\"") {
        return None;
    }
    let mut line_spans: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    for line in source.split_inclusive('\n') {
        let len = line.len();
        line_spans.push((start, start + len));
        start += len;
    }
    if start < source.len() {
        line_spans.push((start, source.len()));
    }

    let mut mask_lines = vec![false; line_spans.len()];
    let mut i = 0;
    while i < line_spans.len() {
        let t = source[line_spans[i].0..line_spans[i].1].trim();
        let is_cplusplus_guard =
            t.starts_with("#ifdef __cplusplus") || t.starts_with("#if defined(__cplusplus)");
        if is_cplusplus_guard {
            let mut j = i + 1;
            while j < line_spans.len() && source[line_spans[j].0..line_spans[j].1].trim().is_empty()
            {
                j += 1;
            }
            if j < line_spans.len() {
                let body_t = source[line_spans[j].0..line_spans[j].1].trim();
                let is_open_or_close =
                    (body_t.contains("extern \"C\"") && body_t.contains('{')) || body_t == "}";
                if is_open_or_close {
                    let mut k = j + 1;
                    while k < line_spans.len()
                        && source[line_spans[k].0..line_spans[k].1].trim().is_empty()
                    {
                        k += 1;
                    }
                    if k < line_spans.len()
                        && source[line_spans[k].0..line_spans[k].1]
                            .trim()
                            .starts_with("#endif")
                    {
                        mask_lines[i] = true;
                        mask_lines[k] = true;
                        i = k + 1;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }

    if !mask_lines.iter().any(|&m| m) {
        return None;
    }

    let mut bytes = source.as_bytes().to_vec();
    for (idx, &mask) in mask_lines.iter().enumerate() {
        if mask {
            let (s, e) = line_spans[idx];
            for b in &mut bytes[s..e] {
                if !matches!(*b, b'\n' | b'\r') {
                    *b = b' ';
                }
            }
        }
    }
    String::from_utf8(bytes).ok()
}

/// Returns `true` if `root` contains syntax errors other than benign Catch2 `TEST_CASE`/`SCENARIO`
/// macro headers whose string-literal arguments `tree-sitter-cpp` cannot distinguish from declarations.
fn has_real_c_cpp_parse_error(root: Node<'_>, source: &str) -> bool {
    if !root.has_error() {
        return false;
    }
    fn check_node(node: Node<'_>, source: &str) -> bool {
        if !node.has_error() && !node.is_error() && !node.is_missing() {
            return false;
        }
        if node.is_error() || node.is_missing() {
            let txt = node_text(node, source).trim_start();
            if txt.starts_with("TEST_CASE(")
                || txt.starts_with("TEST_CASE (")
                || txt.starts_with("SCENARIO(")
                || txt.starts_with("SCENARIO (")
            {
                return false;
            }
            if let Some(parent) = node.parent() {
                let p_txt = node_text(parent, source).trim_start();
                if p_txt.starts_with("TEST_CASE(") || p_txt.starts_with("SCENARIO(") {
                    return false;
                }
            }
            return true;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if check_node(child, source) {
                return true;
            }
        }
        false
    }
    check_node(root, source)
}

#[derive(Default)]
struct CCppCollectAcc {
    imports: Vec<RawImport>,
    re_exports: Vec<RawReExport>,
    items: Vec<CCppEntityItem>,
    pure_virtual_types: BTreeSet<String>,
    route_handlers: BTreeMap<String, Vec<(Option<String>, String)>>,
    seen_include_specs: BTreeSet<(usize, String)>,
}

struct CCppEntityItem {
    entity: ExtractedEntity,
    span: (usize, usize),
    is_definition: bool,
    has_pure_virtual: bool,
}

#[derive(Clone)]
struct CCppScopeCtx<'a> {
    source: &'a str,
    base_offset: usize,
    is_header: bool,
    is_test_file: bool,
    using_cpp_grammar: bool,
    ns_prefix: &'a str,
    enclosing_type: Option<&'a str>,
    in_anon_ns: bool,
    in_extern_c: bool,
    default_member_vis: Visibility,
}

#[derive(Debug, Default)]
struct DeclaratorInfo {
    is_function: bool,
    qualifier_parts: Vec<String>,
    leaf_name: String,
    parameters_range: Option<(usize, usize)>,
}

fn collect_c_cpp_items(parent: Node<'_>, ctx: &CCppScopeCtx<'_>, acc: &mut CCppCollectAcc) {
    let mut current_member_vis = ctx.default_member_vis;
    let mut cursor = parent.walk();
    let children: Vec<Node<'_>> = parent.children(&mut cursor).collect();
    let mut idx = 0;

    // Track `#ifdef __cplusplus \n extern "C" { \n #endif` header guard pattern in C/C++ headers.
    let mut in_ifdef_extern_c = ctx.in_extern_c;

    while idx < children.len() {
        let child = children[idx];
        let kind = child.kind();

        match kind {
            "access_specifier" if ctx.enclosing_type.is_some() => {
                let text = node_text(child, ctx.source).trim().to_ascii_lowercase();
                if text.starts_with("public") {
                    current_member_vis = Visibility::Public;
                } else if text.starts_with("private") || text.starts_with("protected") {
                    current_member_vis = Visibility::Private;
                }
            }
            "preproc_include" => {
                record_c_cpp_include(child, ctx, acc);
            }
            "preproc_ifdef" | "preproc_if" | "preproc_else" | "preproc_elif" => {
                let raw_hdr = node_text(child, ctx.source);
                let has_extern_c_open =
                    raw_hdr.contains("extern \"C\"") && !raw_hdr.contains("extern \"C\" }");
                if has_extern_c_open && !raw_hdr.contains('}') {
                    in_ifdef_extern_c = true;
                }
                let next_ctx = CCppScopeCtx {
                    in_extern_c: in_ifdef_extern_c,
                    default_member_vis: current_member_vis,
                    ..*ctx
                };
                collect_c_cpp_items(child, &next_ctx, acc);
                if raw_hdr.trim().contains('}') && in_ifdef_extern_c && !ctx.in_extern_c {
                    in_ifdef_extern_c = false;
                }
            }
            "linkage_specification" => {
                let is_c_linkage = child
                    .child_by_field_name("value")
                    .map(|v| node_text(v, ctx.source).contains("\"C\""))
                    .unwrap_or_else(|| node_text(child, ctx.source).contains("\"C\""));
                let body_opt = child.child_by_field_name("body");
                let next_ctx = CCppScopeCtx {
                    in_extern_c: ctx.in_extern_c || is_c_linkage,
                    default_member_vis: current_member_vis,
                    ..*ctx
                };
                if let Some(body) = body_opt {
                    if body.kind() == "declaration_list" {
                        collect_c_cpp_items(body, &next_ctx, acc);
                    } else {
                        handle_single_c_cpp_node(body, &next_ctx, current_member_vis, acc);
                    }
                } else {
                    collect_c_cpp_items(child, &next_ctx, acc);
                }
            }
            "namespace_definition" => {
                let name_opt = child
                    .child_by_field_name("name")
                    .map(|n| clean_ns_name(node_text(n, ctx.source)))
                    .filter(|s| !s.is_empty());
                let is_anon = name_opt.is_none();
                let next_ns = match name_opt {
                    Some(ref n) => qualify(ctx.ns_prefix, n),
                    None => ctx.ns_prefix.to_string(),
                };
                if let Some(body) = child.child_by_field_name("body") {
                    let next_ctx = CCppScopeCtx {
                        ns_prefix: &next_ns,
                        in_anon_ns: ctx.in_anon_ns || is_anon,
                        in_extern_c: in_ifdef_extern_c,
                        ..*ctx
                    };
                    collect_c_cpp_items(body, &next_ctx, acc);
                }
            }
            "template_declaration" => {
                let mut t_cursor = child.walk();
                for sub in child.children(&mut t_cursor) {
                    if matches!(
                        sub.kind(),
                        "class_specifier"
                            | "struct_specifier"
                            | "union_specifier"
                            | "function_definition"
                            | "declaration"
                            | "alias_declaration"
                            | "template_declaration"
                    ) {
                        let next_ctx = CCppScopeCtx {
                            in_extern_c: in_ifdef_extern_c,
                            ..*ctx
                        };
                        handle_single_c_cpp_node(sub, &next_ctx, current_member_vis, acc);
                    }
                }
            }
            "using_declaration" => {
                record_cpp_using_directive(child, ctx, acc);
            }
            "alias_declaration" => {
                extract_cpp_alias_declaration(child, ctx, current_member_vis, acc);
            }
            "type_definition" => {
                extract_c_cpp_typedef(child, ctx, current_member_vis, acc);
            }
            "class_specifier" | "struct_specifier" | "union_specifier" | "enum_specifier" => {
                extract_c_cpp_type_specifier(child, ctx, current_member_vis, None, acc);
            }
            "function_definition" => {
                // Handle GoogleTest/Catch2 macro pattern if parsed as function_definition (`TEST(A, B) { ... }`)
                let next_ctx = CCppScopeCtx {
                    in_extern_c: in_ifdef_extern_c,
                    ..*ctx
                };
                extract_c_cpp_function_definition(child, &next_ctx, current_member_vis, acc);
            }
            "field_declaration" if ctx.enclosing_type.is_some() => {
                extract_cpp_field_declaration(child, ctx, current_member_vis, acc);
            }
            "declaration" => {
                // Check for GoogleTest / Catch2 macro written as declaration + compound_statement sibling
                if is_test_macro_node(child, ctx.source)
                    && idx + 1 < children.len()
                    && children[idx + 1].kind() == "compound_statement"
                {
                    extract_test_macro_pair(child, Some(children[idx + 1]), ctx, acc);
                    idx += 2;
                    continue;
                }
                let next_ctx = CCppScopeCtx {
                    in_extern_c: in_ifdef_extern_c,
                    ..*ctx
                };
                extract_c_cpp_declaration(child, &next_ctx, current_member_vis, acc);
            }
            "expression_statement" | "call_expression" => {
                if is_test_macro_node(child, ctx.source) {
                    let body_opt = (idx + 1 < children.len()
                        && children[idx + 1].kind() == "compound_statement")
                        .then(|| children[idx + 1]);
                    extract_test_macro_pair(child, body_opt, ctx, acc);
                    if body_opt.is_some() {
                        idx += 2;
                        continue;
                    }
                } else if child.has_error() {
                    let next_ctx = CCppScopeCtx {
                        in_extern_c: in_ifdef_extern_c,
                        ..*ctx
                    };
                    collect_c_cpp_items(child, &next_ctx, acc);
                }
            }
            _ => {
                if child.has_error() {
                    let next_ctx = CCppScopeCtx {
                        in_extern_c: in_ifdef_extern_c,
                        ..*ctx
                    };
                    collect_c_cpp_items(child, &next_ctx, acc);
                }
            }
        }

        idx += 1;
    }
}

fn handle_single_c_cpp_node(
    node: Node<'_>,
    ctx: &CCppScopeCtx<'_>,
    current_member_vis: Visibility,
    acc: &mut CCppCollectAcc,
) {
    match node.kind() {
        "class_specifier" | "struct_specifier" | "union_specifier" | "enum_specifier" => {
            extract_c_cpp_type_specifier(node, ctx, current_member_vis, None, acc);
        }
        "function_definition" => {
            extract_c_cpp_function_definition(node, ctx, current_member_vis, acc);
        }
        "declaration" => {
            extract_c_cpp_declaration(node, ctx, current_member_vis, acc);
        }
        "alias_declaration" => {
            extract_cpp_alias_declaration(node, ctx, current_member_vis, acc);
        }
        "type_definition" => {
            extract_c_cpp_typedef(node, ctx, current_member_vis, acc);
        }
        "template_declaration" => {
            let mut t_cursor = node.walk();
            for sub in node.children(&mut t_cursor) {
                if matches!(
                    sub.kind(),
                    "class_specifier"
                        | "struct_specifier"
                        | "union_specifier"
                        | "function_definition"
                        | "declaration"
                        | "alias_declaration"
                ) {
                    handle_single_c_cpp_node(sub, ctx, current_member_vis, acc);
                }
            }
        }
        _ => {}
    }
}

fn record_c_cpp_include(node: Node<'_>, ctx: &CCppScopeCtx<'_>, acc: &mut CCppCollectAcc) {
    let Some(path_node) = node.child_by_field_name("path") else {
        return;
    };
    let raw = node_text(path_node, ctx.source).trim();
    let (relative_level, spec) =
        if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            (1usize, inner.trim().replace('\\', "/"))
        } else if let Some(inner) = raw.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
            (0usize, inner.trim().replace('\\', "/"))
        } else {
            return;
        };
    if spec.is_empty()
        || !acc
            .seen_include_specs
            .insert((relative_level, spec.clone()))
    {
        return;
    }

    acc.imports.push(RawImport {
        module_spec: spec.clone(),
        relative_level,
        imported_symbol: Some("*".to_string()),
        local_alias: "*".to_string(),
    });
    if ctx.is_header {
        acc.re_exports.push(RawReExport {
            source_module_spec: spec,
            relative_level,
            exported_symbol: None,
            alias: None,
            is_wildcard: true,
        });
    }
}

fn record_cpp_using_directive(node: Node<'_>, ctx: &CCppScopeCtx<'_>, acc: &mut CCppCollectAcc) {
    let raw = normalize_code_fragment(node_text(node, ctx.source), FileKind::Cpp);
    let trimmed = raw.trim_end_matches(';').trim();
    if let Some(ns_part) = trimmed.strip_prefix("using namespace ") {
        let ns = clean_ns_name(ns_part);
        if !ns.is_empty() {
            acc.imports.push(RawImport {
                module_spec: format!("__using_ns__::{ns}"),
                relative_level: 0,
                imported_symbol: None,
                local_alias: ns,
            });
        }
    } else if let Some(sym_part) = trimmed.strip_prefix("using ") {
        let sym = clean_ns_name(sym_part);
        if sym.contains("::") {
            let short = sym.rsplit("::").next().unwrap_or(&sym).to_string();
            acc.imports.push(RawImport {
                module_spec: format!("__using_sym__::{sym}"),
                relative_level: 0,
                imported_symbol: Some(sym),
                local_alias: short,
            });
        }
    }
}

fn extract_cpp_alias_declaration(
    node: Node<'_>,
    ctx: &CCppScopeCtx<'_>,
    current_member_vis: Visibility,
    acc: &mut CCppCollectAcc,
) {
    let Some(name_node) = node.child_by_field_name("name") else {
        return;
    };
    let short_name = node_text(name_node, ctx.source).trim().to_string();
    if short_name.is_empty() {
        return;
    }
    let scope = active_type_or_ns_scope(ctx);
    let qualified_name = qualify(&scope, &short_name);
    let vis = if ctx.enclosing_type.is_some() {
        current_member_vis
    } else if ctx.in_anon_ns {
        Visibility::Private
    } else {
        Visibility::Public
    };
    let kind = if ctx.using_cpp_grammar {
        FileKind::Cpp
    } else {
        FileKind::C
    };
    let sig = normalize_code_fragment(node_text(node, ctx.source).trim_end_matches(';'), kind);
    let mut refs = Vec::new();
    if let Some(ty_node) = node.child_by_field_name("type") {
        collect_c_cpp_type_refs(ty_node, ctx.source, &short_name, &mut refs);
    }

    acc.items.push(CCppEntityItem {
        entity: ExtractedEntity {
            qualified_name,
            short_name,
            enclosing_type: ctx.enclosing_type.map(ToOwned::to_owned),
            kind: EntityKind::TypeDefinition,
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
            is_test_entity: ctx.is_test_file,
        },
        span: (
            ctx.base_offset + node.start_byte(),
            ctx.base_offset + node.end_byte(),
        ),
        is_definition: true,
        has_pure_virtual: false,
    });
}

fn extract_c_cpp_typedef(
    node: Node<'_>,
    ctx: &CCppScopeCtx<'_>,
    current_member_vis: Visibility,
    acc: &mut CCppCollectAcc,
) {
    let Some(decl_node) = node.child_by_field_name("declarator") else {
        return;
    };
    let decl_info = extract_c_cpp_declarator_info(decl_node, ctx.source);
    let alias_name = decl_info.leaf_name;
    if alias_name.is_empty() {
        return;
    }

    let type_node_opt = node.child_by_field_name("type");
    if let Some(type_node) = type_node_opt
        && matches!(
            type_node.kind(),
            "struct_specifier" | "union_specifier" | "enum_specifier"
        )
    {
        let tag_name = type_node
            .child_by_field_name("name")
            .map(|n| node_text(n, ctx.source).trim().to_string())
            .unwrap_or_default();
        if tag_name.is_empty() || tag_name == alias_name {
            extract_c_cpp_type_specifier(
                type_node,
                ctx,
                current_member_vis,
                Some(&alias_name),
                acc,
            );
            return;
        }
        extract_c_cpp_type_specifier(type_node, ctx, current_member_vis, None, acc);
    }

    let scope = active_type_or_ns_scope(ctx);
    let qualified_name = qualify(&scope, &alias_name);
    let vis = if ctx.enclosing_type.is_some() {
        current_member_vis
    } else if ctx.in_anon_ns {
        Visibility::Private
    } else {
        Visibility::Public
    };
    let lang_kind = if ctx.using_cpp_grammar {
        FileKind::Cpp
    } else {
        FileKind::C
    };
    let sig = normalize_code_fragment(node_text(node, ctx.source).trim_end_matches(';'), lang_kind);
    let mut refs = Vec::new();
    if let Some(type_node) = type_node_opt {
        collect_c_cpp_type_refs(type_node, ctx.source, &alias_name, &mut refs);
    }

    acc.items.push(CCppEntityItem {
        entity: ExtractedEntity {
            qualified_name,
            short_name: alias_name,
            enclosing_type: ctx.enclosing_type.map(ToOwned::to_owned),
            kind: EntityKind::TypeDefinition,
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
            is_test_entity: ctx.is_test_file,
        },
        span: (
            ctx.base_offset + node.start_byte(),
            ctx.base_offset + node.end_byte(),
        ),
        is_definition: true,
        has_pure_virtual: false,
    });
}

fn extract_c_cpp_type_specifier(
    node: Node<'_>,
    ctx: &CCppScopeCtx<'_>,
    current_member_vis: Visibility,
    typedef_alias_override: Option<&str>,
    acc: &mut CCppCollectAcc,
) {
    let body_opt = node.child_by_field_name("body");
    // Skip forward declarations like `class LedgerService;` or elaborated type references without body
    if body_opt.is_none() && typedef_alias_override.is_none() {
        return;
    }

    let raw_name = node
        .child_by_field_name("name")
        .map(|n| clean_ns_name(node_text(n, ctx.source)))
        .filter(|s| !s.is_empty())
        .or_else(|| typedef_alias_override.map(ToOwned::to_owned));
    let Some(short_name) = raw_name else {
        return;
    };

    let scope = active_type_or_ns_scope(ctx);
    let qualified_name = qualify(&scope, &short_name);
    let vis = if ctx.enclosing_type.is_some() {
        current_member_vis
    } else if ctx.in_anon_ns {
        Visibility::Private
    } else {
        Visibility::Public
    };

    let lang_kind = if ctx.using_cpp_grammar {
        FileKind::Cpp
    } else {
        FileKind::C
    };
    let full_norm = normalize_code_fragment(node_text(node, ctx.source), lang_kind);
    let body_norm = body_opt
        .map(|b| normalize_code_fragment(node_text(b, ctx.source), lang_kind))
        .unwrap_or_else(|| full_norm.clone());

    let mut refs = Vec::new();
    let mut inheritances = Vec::new();
    let mut is_grpc_service = false;

    let mut c_walk = node.walk();
    for child in node.children(&mut c_walk) {
        if child.kind() == "base_class_clause" {
            let mut b_walk = child.walk();
            for base_node in child.children(&mut b_walk) {
                if matches!(
                    base_node.kind(),
                    "type_identifier" | "qualified_identifier" | "template_type"
                ) {
                    let raw_base = node_text(base_node, ctx.source);
                    let base_name = clean_cpp_base_name(raw_base);
                    if !base_name.is_empty() && base_name != short_name {
                        if base_name.ends_with("::Service") || base_name == "grpc::Service" {
                            is_grpc_service = true;
                        }
                        let inh_kind = if acc.pure_virtual_types.contains(&base_name)
                            || acc
                                .pure_virtual_types
                                .contains(&qualify(ctx.ns_prefix, &base_name))
                        {
                            InheritanceKind::Implements
                        } else {
                            InheritanceKind::Extends
                        };
                        inheritances.push(RawInheritance {
                            child_qname: qualified_name.clone(),
                            target_name: base_name.clone(),
                            kind: inh_kind,
                        });
                        push_c_cpp_type_ref(&base_name, &mut refs);
                    }
                }
            }
        }
    }

    let member_default_vis = if node.kind() == "class_specifier" {
        Visibility::Private
    } else {
        Visibility::Public
    };

    let item_idx = acc.items.len();
    acc.items.push(CCppEntityItem {
        entity: ExtractedEntity {
            qualified_name: qualified_name.clone(),
            short_name: short_name.clone(),
            enclosing_type: ctx.enclosing_type.map(ToOwned::to_owned),
            kind: EntityKind::TypeDefinition,
            visibility: vis,
            signature: full_norm,
            body_digest: blake3_digest(&body_norm),
            start_line: 1,
            end_line: 1,
            doc_summary: None,
            references: refs,
            local_var_types: Vec::new(),
            role_signals: if is_grpc_service {
                vec![RoleSignal::HttpEndpoint]
            } else {
                Vec::new()
            },
            contracts: Vec::new(),
            inheritances,
            is_test_entity: ctx.is_test_file,
        },
        span: (
            ctx.base_offset + node.start_byte(),
            ctx.base_offset + node.end_byte(),
        ),
        is_definition: true,
        has_pure_virtual: false,
    });

    if let Some(body) = body_opt {
        let before_len = acc.items.len();
        let next_ctx = CCppScopeCtx {
            enclosing_type: Some(&qualified_name),
            default_member_vis: member_default_vis,
            ..*ctx
        };
        collect_c_cpp_items(body, &next_ctx, acc);

        // Extract member fields from `field_declaration` nodes inside this class/struct and
        // propagate them onto the TypeDefinition and its inline methods.
        let (field_types, field_refs, has_pure_virtual_field) =
            collect_class_member_fields_and_pure_virtual(body, ctx.source, &short_name);

        let mut has_pure_virtual = has_pure_virtual_field;
        let mut extra_refs = field_refs;
        for member_item in &mut acc.items[before_len..] {
            if member_item.has_pure_virtual {
                has_pure_virtual = true;
            }
            if is_grpc_service
                && matches!(
                    member_item.entity.kind,
                    EntityKind::Callable | EntityKind::Endpoint
                )
                && member_item.entity.visibility == Visibility::Public
                && !member_item.entity.short_name.starts_with('~')
                && member_item.entity.short_name != short_name
                && let Some(c) = normalize_rpc_or_topic_key(&format!(
                    "{}.{}",
                    short_name, member_item.entity.short_name
                ))
            {
                member_item.entity.contracts.push(ContractRecord {
                    key: c,
                    polarity: ContractPolarity::Provider,
                    http_method: None,
                });
            }
            for ft in &field_types {
                if !member_item.entity.local_var_types.contains(ft) {
                    member_item.entity.local_var_types.push(ft.clone());
                }
            }
        }

        acc.items[item_idx].has_pure_virtual = has_pure_virtual;
        if has_pure_virtual {
            acc.pure_virtual_types.insert(qualified_name.clone());
            acc.pure_virtual_types.insert(short_name);
        }
        acc.items[item_idx]
            .entity
            .local_var_types
            .extend(field_types);
        acc.items[item_idx]
            .entity
            .references
            .append(&mut extra_refs);
    }
}

fn collect_class_member_fields_and_pure_virtual(
    body: Node<'_>,
    source: &str,
    owner_short: &str,
) -> (Vec<(String, String)>, Vec<RawReference>, bool) {
    let mut field_types = Vec::new();
    let mut field_refs = Vec::new();
    let mut has_pure_virtual = false;

    let mut cursor = body.walk();
    for child in body.children(&mut cursor) {
        if child.kind() != "field_declaration" {
            continue;
        }
        let raw_text = node_text(child, source);
        if is_pure_virtual_signature(raw_text) {
            has_pure_virtual = true;
        }
        let Some(decl) = child.child_by_field_name("declarator") else {
            continue;
        };
        let info = extract_c_cpp_declarator_info(decl, source);
        if info.is_function {
            continue;
        }
        if let Some(ty_node) = child.child_by_field_name("type") {
            collect_c_cpp_type_refs(ty_node, source, owner_short, &mut field_refs);
            let ty_clean = clean_c_cpp_var_type(node_text(ty_node, source));
            if !info.leaf_name.is_empty() && !ty_clean.is_empty() && !is_c_cpp_primitive(&ty_clean)
            {
                field_types.push((info.leaf_name, ty_clean));
            }
        }
    }

    (field_types, field_refs, has_pure_virtual)
}

fn extract_cpp_field_declaration(
    node: Node<'_>,
    ctx: &CCppScopeCtx<'_>,
    current_member_vis: Visibility,
    acc: &mut CCppCollectAcc,
) {
    let Some(decl_node) = node.child_by_field_name("declarator") else {
        return;
    };
    let info = extract_c_cpp_declarator_info(decl_node, ctx.source);
    if !info.is_function || info.leaf_name.is_empty() {
        return;
    }

    let Some(enc_type) = ctx.enclosing_type else {
        return;
    };

    let lang_kind = if ctx.using_cpp_grammar {
        FileKind::Cpp
    } else {
        FileKind::C
    };
    let sig = normalize_code_fragment(node_text(node, ctx.source), lang_kind);
    let has_pure_virtual = is_pure_virtual_signature(&sig)
        || node
            .child_by_field_name("default_value")
            .is_some_and(|dv| node_text(dv, ctx.source).trim() == "0");

    let mut local_var_types = Vec::new();
    let mut references = Vec::new();
    if let Some(ty_node) = node.child_by_field_name("type") {
        collect_c_cpp_type_refs(ty_node, ctx.source, &info.leaf_name, &mut references);
    }
    if let Some((p_start, p_end)) = info.parameters_range
        && let Some(p_node) = find_descendant_by_span(node, p_start, p_end)
    {
        collect_c_cpp_param_types(
            p_node,
            ctx.source,
            &info.leaf_name,
            &mut local_var_types,
            &mut references,
        );
    }

    let mut role_signals = Vec::new();
    let mut contracts = Vec::new();
    detect_grpc_signature_contract(
        &sig,
        enc_type,
        &info.leaf_name,
        &mut role_signals,
        &mut contracts,
    );
    if ctx.in_extern_c {
        contracts.push(ContractRecord {
            key: format!("rpc:ffi.{}", info.leaf_name.to_ascii_lowercase()),
            polarity: ContractPolarity::Provider,
            http_method: None,
        });
    }

    acc.items.push(CCppEntityItem {
        entity: ExtractedEntity {
            qualified_name: qualify(enc_type, &info.leaf_name),
            short_name: info.leaf_name,
            enclosing_type: Some(enc_type.to_string()),
            kind: EntityKind::Callable,
            visibility: current_member_vis,
            signature: sig.clone(),
            body_digest: blake3_digest(&sig),
            start_line: 1,
            end_line: 1,
            doc_summary: None,
            references,
            local_var_types,
            role_signals,
            contracts,
            inheritances: Vec::new(),
            is_test_entity: ctx.is_test_file,
        },
        span: (
            ctx.base_offset + node.start_byte(),
            ctx.base_offset + node.end_byte(),
        ),
        is_definition: false,
        has_pure_virtual,
    });
}

fn extract_c_cpp_declaration(
    node: Node<'_>,
    ctx: &CCppScopeCtx<'_>,
    current_member_vis: Visibility,
    acc: &mut CCppCollectAcc,
) {
    let Some(decl_node) = node.child_by_field_name("declarator") else {
        return;
    };
    let info = extract_c_cpp_declarator_info(decl_node, ctx.source);
    if !info.is_function || info.leaf_name.is_empty() {
        return;
    }

    let is_static = has_storage_class_static(node, ctx.source);
    let vis = if ctx.enclosing_type.is_some() {
        current_member_vis
    } else if is_static || ctx.in_anon_ns {
        Visibility::Private
    } else {
        Visibility::Public
    };

    let (enclosing_type, qualified_name) = resolve_callable_scope(ctx, &info);
    let lang_kind = if ctx.using_cpp_grammar {
        FileKind::Cpp
    } else {
        FileKind::C
    };
    let sig = normalize_code_fragment(node_text(node, ctx.source), lang_kind);

    let mut local_var_types = Vec::new();
    let mut references = Vec::new();
    if let Some(ty_node) = node.child_by_field_name("type") {
        collect_c_cpp_type_refs(ty_node, ctx.source, &info.leaf_name, &mut references);
    }
    if let Some((p_start, p_end)) = info.parameters_range
        && let Some(p_node) = find_descendant_by_span(node, p_start, p_end)
    {
        collect_c_cpp_param_types(
            p_node,
            ctx.source,
            &info.leaf_name,
            &mut local_var_types,
            &mut references,
        );
    }

    let mut contracts = Vec::new();
    let mut role_signals = Vec::new();
    if ctx.in_extern_c {
        contracts.push(ContractRecord {
            key: format!("rpc:ffi.{}", info.leaf_name.to_ascii_lowercase()),
            polarity: ContractPolarity::Provider,
            http_method: None,
        });
    }
    if let Some(ref enc) = enclosing_type {
        detect_grpc_signature_contract(
            &sig,
            enc,
            &info.leaf_name,
            &mut role_signals,
            &mut contracts,
        );
    }

    acc.items.push(CCppEntityItem {
        entity: ExtractedEntity {
            qualified_name,
            short_name: info.leaf_name,
            enclosing_type,
            kind: EntityKind::Callable,
            visibility: vis,
            signature: sig.clone(),
            body_digest: blake3_digest(&sig),
            start_line: 1,
            end_line: 1,
            doc_summary: None,
            references,
            local_var_types,
            role_signals,
            contracts,
            inheritances: Vec::new(),
            is_test_entity: ctx.is_test_file,
        },
        span: (
            ctx.base_offset + node.start_byte(),
            ctx.base_offset + node.end_byte(),
        ),
        is_definition: false,
        has_pure_virtual: false,
    });
}

fn extract_c_cpp_function_definition(
    node: Node<'_>,
    ctx: &CCppScopeCtx<'_>,
    current_member_vis: Visibility,
    acc: &mut CCppCollectAcc,
) {
    let Some(decl_node) = node.child_by_field_name("declarator") else {
        return;
    };

    // Detect GoogleTest/Catch2 macro parsed as `function_definition`: e.g. `TEST(Suite, Case) { ... }`
    let decl_text = node_text(decl_node, ctx.source).trim();
    if is_test_macro_prefix(decl_text) {
        let body_opt = node.child_by_field_name("body");
        extract_test_macro_pair(node, body_opt, ctx, acc);
        return;
    }

    let info = extract_c_cpp_declarator_info(decl_node, ctx.source);
    if info.leaf_name.is_empty() {
        return;
    }

    let is_static = has_storage_class_static(node, ctx.source);
    let vis = if ctx.enclosing_type.is_some() {
        current_member_vis
    } else if is_static || ctx.in_anon_ns {
        Visibility::Private
    } else {
        Visibility::Public
    };

    let (enclosing_type, qualified_name) = resolve_callable_scope(ctx, &info);
    let lang_kind = if ctx.using_cpp_grammar {
        FileKind::Cpp
    } else {
        FileKind::C
    };

    let body_node = node.child_by_field_name("body");
    let header_raw = match body_node {
        Some(b) => ctx
            .source
            .get(node.start_byte()..b.start_byte())
            .unwrap_or(""),
        None => node_text(node, ctx.source),
    };
    let signature = normalize_code_fragment(header_raw, lang_kind);
    let body_norm = body_node
        .map(|b| normalize_code_fragment(node_text(b, ctx.source), lang_kind))
        .unwrap_or_else(|| signature.clone());

    let mut local_var_types = Vec::new();
    let mut references = Vec::new();
    let mut role_signals = Vec::new();
    let mut contracts = Vec::new();

    if ctx.in_extern_c {
        contracts.push(ContractRecord {
            key: format!("rpc:ffi.{}", info.leaf_name.to_ascii_lowercase()),
            polarity: ContractPolarity::Provider,
            http_method: None,
        });
    }
    if let Some(ref enc) = enclosing_type {
        detect_grpc_signature_contract(
            &signature,
            enc,
            &info.leaf_name,
            &mut role_signals,
            &mut contracts,
        );
    }

    if let Some(ty_node) = node.child_by_field_name("type") {
        collect_c_cpp_type_refs(ty_node, ctx.source, &info.leaf_name, &mut references);
    }
    if let Some((p_start, p_end)) = info.parameters_range
        && let Some(p_node) = find_descendant_by_span(node, p_start, p_end)
    {
        collect_c_cpp_param_types(
            p_node,
            ctx.source,
            &info.leaf_name,
            &mut local_var_types,
            &mut references,
        );
    }

    if let Some(body) = body_node {
        let mut scan = CCppBodyScan {
            source: ctx.source,
            owner_short: &info.leaf_name,
            role_signals: &mut role_signals,
            contracts: &mut contracts,
            local_var_types: &mut local_var_types,
            references: &mut references,
            route_handlers: &mut acc.route_handlers,
        };
        collect_c_cpp_body_refs(body, &mut scan);
    }

    let is_endpoint = role_signals.contains(&RoleSignal::HttpEndpoint);
    contracts.sort();
    contracts.dedup();

    acc.items.push(CCppEntityItem {
        entity: ExtractedEntity {
            qualified_name,
            short_name: info.leaf_name,
            enclosing_type,
            kind: if is_endpoint {
                EntityKind::Endpoint
            } else {
                EntityKind::Callable
            },
            visibility: vis,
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
            is_test_entity: ctx.is_test_file,
        },
        span: (
            ctx.base_offset + node.start_byte(),
            ctx.base_offset + node.end_byte(),
        ),
        is_definition: true,
        has_pure_virtual: false,
    });
}

fn is_test_macro_prefix(text: &str) -> bool {
    for prefix in ["TEST(", "TEST_F(", "TEST_P(", "TEST_CASE(", "SCENARIO("] {
        if let Some(rest) = text.strip_prefix(prefix.trim_end_matches('(')) {
            let trimmed = rest.trim_start();
            if trimmed.starts_with('(') {
                return true;
            }
        }
    }
    false
}

fn is_test_macro_node(node: Node<'_>, source: &str) -> bool {
    let text = node_text(node, source).trim_start();
    is_test_macro_prefix(text)
}

fn extract_test_macro_pair(
    head_node: Node<'_>,
    body_opt: Option<Node<'_>>,
    ctx: &CCppScopeCtx<'_>,
    acc: &mut CCppCollectAcc,
) {
    let head_text = node_text(head_node, ctx.source).trim();
    let Some((macro_name, args_raw)) = split_macro_call_args(head_text) else {
        return;
    };

    let args = split_top_level_commas(&args_raw);
    let mut references = Vec::new();
    let mut local_var_types = Vec::new();
    let mut role_signals = Vec::new();
    let mut contracts = Vec::new();

    let (suite_opt, short_name) = match macro_name {
        "TEST" | "TEST_P" if args.len() >= 2 => {
            let suite = args[0].trim();
            let case = args[1].trim();
            (Some(suite.to_string()), case.to_string())
        }
        "TEST_F" if args.len() >= 2 => {
            let fixture = args[0].trim();
            let case = args[1].trim();
            if !fixture.is_empty() {
                references.push(RawReference::SymbolRef {
                    name: fixture.to_string(),
                });
            }
            (Some(fixture.to_string()), case.to_string())
        }
        "TEST_CASE" | "SCENARIO" if !args.is_empty() => {
            let raw_desc =
                first_quoted_literal(args[0]).unwrap_or_else(|| args[0].trim().to_string());
            let sanitized = sanitize_test_ident(&raw_desc);
            (None, sanitized)
        }
        _ => return,
    };

    if short_name.is_empty() {
        return;
    }

    let base_qname = match &suite_opt {
        Some(suite) if !suite.is_empty() => qualify(&qualify(ctx.ns_prefix, suite), &short_name),
        _ => qualify(ctx.ns_prefix, &short_name),
    };

    let body_node = body_opt.or_else(|| {
        let mut cur = head_node.walk();
        head_node
            .children(&mut cur)
            .find(|c| c.kind() == "compound_statement")
    });

    if let Some(body) = body_node {
        let mut scan = CCppBodyScan {
            source: ctx.source,
            owner_short: &short_name,
            role_signals: &mut role_signals,
            contracts: &mut contracts,
            local_var_types: &mut local_var_types,
            references: &mut references,
            route_handlers: &mut acc.route_handlers,
        };
        collect_c_cpp_body_refs(body, &mut scan);
    }

    let end_byte = body_node.map_or_else(|| head_node.end_byte(), |b| b.end_byte());
    let sig_raw = ctx
        .source
        .get(head_node.start_byte()..body_node.map_or(end_byte, |b| b.start_byte()))
        .unwrap_or(head_text);
    let lang_kind = if ctx.using_cpp_grammar {
        FileKind::Cpp
    } else {
        FileKind::C
    };
    let sig = normalize_code_fragment(sig_raw, lang_kind);
    let body_norm = body_node
        .map(|b| normalize_code_fragment(node_text(b, ctx.source), lang_kind))
        .unwrap_or_else(|| sig.clone());

    acc.items.push(CCppEntityItem {
        entity: ExtractedEntity {
            qualified_name: base_qname,
            short_name,
            enclosing_type: None,
            kind: EntityKind::Callable,
            visibility: Visibility::Public,
            signature: sig,
            body_digest: blake3_digest(&body_norm),
            start_line: 1,
            end_line: 1,
            doc_summary: None,
            references,
            local_var_types,
            role_signals,
            contracts,
            inheritances: Vec::new(),
            is_test_entity: true,
        },
        span: (
            ctx.base_offset + head_node.start_byte(),
            ctx.base_offset + end_byte,
        ),
        is_definition: true,
        has_pure_virtual: false,
    });
}

fn split_macro_call_args(raw: &str) -> Option<(&str, String)> {
    let open = raw.find('(')?;
    let macro_name = raw[..open].trim();
    let rest = &raw[open + 1..];
    let mut depth = 1usize;
    let mut close_rel = None;
    let mut in_str = false;
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
        } else if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth == 0 {
                close_rel = Some(i);
                break;
            }
        }
        i += 1;
    }
    let close = close_rel?;
    Some((macro_name, rest[..close].to_string()))
}

fn sanitize_test_ident(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_us = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_us = false;
        } else if !prev_us && !out.is_empty() {
            out.push('_');
            prev_us = true;
        }
    }
    out.trim_matches('_').to_string()
}

fn resolve_callable_scope(
    ctx: &CCppScopeCtx<'_>,
    info: &DeclaratorInfo,
) -> (Option<String>, String) {
    if let Some(enc) = ctx.enclosing_type {
        return (Some(enc.to_string()), qualify(enc, &info.leaf_name));
    }
    if !info.qualifier_parts.is_empty() {
        let class_or_scope = info.qualifier_parts.join("::");
        let full_enc = qualify(ctx.ns_prefix, &class_or_scope);
        return (Some(full_enc.clone()), qualify(&full_enc, &info.leaf_name));
    }
    (None, qualify(ctx.ns_prefix, &info.leaf_name))
}

fn active_type_or_ns_scope(ctx: &CCppScopeCtx<'_>) -> String {
    ctx.enclosing_type
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| ctx.ns_prefix.to_string())
}

fn extract_c_cpp_declarator_info(node: Node<'_>, source: &str) -> DeclaratorInfo {
    let mut info = DeclaratorInfo::default();
    walk_declarator(node, source, &mut info);
    info
}

fn walk_declarator(node: Node<'_>, source: &str, info: &mut DeclaratorInfo) {
    match node.kind() {
        "function_declarator" => {
            info.is_function = true;
            if let Some(params) = node.child_by_field_name("parameters") {
                info.parameters_range = Some((params.start_byte(), params.end_byte()));
            }
            if let Some(inner) = node.child_by_field_name("declarator") {
                walk_declarator(inner, source, info);
            }
        }
        "pointer_declarator"
        | "reference_declarator"
        | "parenthesized_declarator"
        | "attributed_declarator"
        | "array_declarator" => {
            if let Some(inner) = node.child_by_field_name("declarator") {
                walk_declarator(inner, source, info);
            } else {
                let mut cursor = node.walk();
                for ch in node.children(&mut cursor) {
                    if ch.is_named() {
                        walk_declarator(ch, source, info);
                        if !info.leaf_name.is_empty() {
                            break;
                        }
                    }
                }
            }
        }
        "qualified_identifier" => {
            if let Some(scope_node) = node.child_by_field_name("scope") {
                collect_qualifier_parts(scope_node, source, &mut info.qualifier_parts);
            }
            if let Some(name_node) = node.child_by_field_name("name") {
                walk_declarator(name_node, source, info);
            }
        }
        "identifier" | "field_identifier" | "type_identifier" | "destructor_name"
        | "operator_name" => {
            info.leaf_name = node_text(node, source).trim().to_string();
        }
        _ => {
            if let Some(inner) = node.child_by_field_name("declarator") {
                walk_declarator(inner, source, info);
            } else {
                let text = node_text(node, source).trim();
                if !text.is_empty() && info.leaf_name.is_empty() {
                    info.leaf_name = text.to_string();
                }
            }
        }
    }
}

fn collect_qualifier_parts(node: Node<'_>, source: &str, out: &mut Vec<String>) {
    match node.kind() {
        "qualified_identifier" => {
            if let Some(sc) = node.child_by_field_name("scope") {
                collect_qualifier_parts(sc, source, out);
            }
            if let Some(nm) = node.child_by_field_name("name") {
                let part = clean_cpp_base_name(node_text(nm, source));
                if !part.is_empty() {
                    out.push(part);
                }
            }
        }
        _ => {
            let cleaned = clean_cpp_base_name(node_text(node, source));
            for seg in cleaned.split("::") {
                let t = seg.trim();
                if !t.is_empty() {
                    out.push(t.to_string());
                }
            }
        }
    }
}

fn find_descendant_by_span<'tree>(
    root: Node<'tree>,
    start_byte: usize,
    end_byte: usize,
) -> Option<Node<'tree>> {
    if root.start_byte() == start_byte && root.end_byte() == end_byte {
        return Some(root);
    }
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if child.start_byte() <= start_byte
            && end_byte <= child.end_byte()
            && let Some(found) = find_descendant_by_span(child, start_byte, end_byte)
        {
            return Some(found);
        }
    }
    None
}

fn has_storage_class_static(node: Node<'_>, source: &str) -> bool {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "storage_class_specifier" && node_text(child, source).trim() == "static"
        {
            return true;
        }
    }
    false
}

fn collect_c_cpp_param_types(
    params: Node<'_>,
    source: &str,
    owner_short: &str,
    local_var_types: &mut Vec<(String, String)>,
    references: &mut Vec<RawReference>,
) {
    let mut cursor = params.walk();
    for child in params.children(&mut cursor) {
        if !matches!(
            child.kind(),
            "parameter_declaration" | "optional_parameter_declaration"
        ) {
            continue;
        }
        if let Some(ty_node) = child.child_by_field_name("type") {
            collect_c_cpp_type_refs(ty_node, source, owner_short, references);
            let ty_clean = clean_c_cpp_var_type(node_text(ty_node, source));
            if let Some(decl) = child.child_by_field_name("declarator") {
                let info = extract_c_cpp_declarator_info(decl, source);
                if !info.leaf_name.is_empty()
                    && !ty_clean.is_empty()
                    && !is_c_cpp_primitive(&ty_clean)
                {
                    local_var_types.push((info.leaf_name, ty_clean));
                }
            }
        }
    }
}

struct CCppBodyScan<'a> {
    source: &'a str,
    owner_short: &'a str,
    role_signals: &'a mut Vec<RoleSignal>,
    contracts: &'a mut Vec<ContractRecord>,
    local_var_types: &'a mut Vec<(String, String)>,
    references: &'a mut Vec<RawReference>,
    route_handlers: &'a mut BTreeMap<String, Vec<(Option<String>, String)>>,
}

fn collect_c_cpp_body_refs(node: Node<'_>, scan: &mut CCppBodyScan<'_>) {
    match node.kind() {
        "declaration" => {
            if let Some(ty_node) = node.child_by_field_name("type") {
                let ty_raw = node_text(ty_node, scan.source).trim();
                let mut ty_clean = clean_c_cpp_var_type(ty_raw);
                collect_c_cpp_type_refs(ty_node, scan.source, scan.owner_short, scan.references);

                if ty_raw.contains("pqxx::") {
                    push_signal(scan.role_signals, RoleSignal::EmbeddedSqlQuery);
                }

                // Infer type from `auto x = std::make_unique<T>(...)` / `auto x = T(...)`
                let init_node = node.child_by_field_name("declarator").and_then(|d| {
                    if d.kind() == "init_declarator" {
                        d.child_by_field_name("value")
                    } else {
                        None
                    }
                });

                if (ty_clean.is_empty() || ty_clean == "auto")
                    && let Some(val) = init_node
                {
                    ty_clean = infer_c_cpp_expr_type(val, scan.source);
                }

                if let Some(decl) = node.child_by_field_name("declarator") {
                    let var_name = extract_init_var_name(decl, scan.source);
                    if !var_name.is_empty()
                        && !ty_clean.is_empty()
                        && !is_c_cpp_primitive(&ty_clean)
                    {
                        scan.local_var_types.push((var_name, ty_clean));
                    }
                }
            }
        }
        "new_expression" => {
            if let Some(ty_node) = node.child_by_field_name("type") {
                collect_c_cpp_type_refs(ty_node, scan.source, scan.owner_short, scan.references);
            }
        }
        "call_expression" => {
            handle_c_cpp_call_expression(node, scan);
        }
        "string_literal" | "raw_string_literal" => {
            let lit = node_text(node, scan.source);
            let sql_contracts = extract_embedded_sql_contracts(lit);
            if !sql_contracts.is_empty() {
                push_signal(scan.role_signals, RoleSignal::EmbeddedSqlQuery);
                for c in sql_contracts {
                    if !scan.contracts.contains(&c) {
                        scan.contracts.push(c);
                    }
                }
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_c_cpp_body_refs(child, scan);
    }
}

fn handle_c_cpp_call_expression(node: Node<'_>, scan: &mut CCppBodyScan<'_>) {
    let Some(func) = node.child_by_field_name("function") else {
        return;
    };
    let args_node = node.child_by_field_name("arguments");
    let full_call_text = node_text(node, scan.source);

    // 1. Crow macro: `CROW_ROUTE(app, "/api/v1/orders")...`
    if func.kind() == "identifier" && node_text(func, scan.source).trim() == "CROW_ROUTE" {
        if let Some(args) = args_node
            && let Some(route_lit) = first_quoted_literal(node_text(args, scan.source))
        {
            let method = extract_crow_method(node, scan.source);
            if let Some(rec) =
                make_http_contract(method.as_deref(), &route_lit, ContractPolarity::Provider)
            {
                push_signal(scan.role_signals, RoleSignal::HttpEndpoint);
                if !scan.contracts.contains(&rec) {
                    scan.contracts.push(rec);
                }
            }
        }
        return;
    }

    // 2. Drogon `METHOD_ADD(Class::method, "/orders/{1}", Get)` or `registerHandler`
    if func.kind() == "identifier" && node_text(func, scan.source).trim() == "METHOD_ADD" {
        if let Some(args) = args_node {
            let args_vec = collect_call_args_nodes(args);
            if args_vec.len() >= 2
                && let Some(route_lit) = first_quoted_literal(node_text(args_vec[1], scan.source))
            {
                let handler = clean_cpp_handler_name(node_text(args_vec[0], scan.source));
                let method = args_vec
                    .get(2)
                    .and_then(|m| extract_drogon_method(node_text(*m, scan.source)));
                if !handler.is_empty() {
                    scan.route_handlers
                        .entry(handler)
                        .or_default()
                        .push((method, route_lit));
                }
            }
        }
        return;
    }

    // 3. Standard AST callee extraction (`identifier`, `qualified_identifier`, `field_expression`)
    match func.kind() {
        "identifier" => {
            let name = node_text(func, scan.source).trim();
            if name.is_empty() || is_ignored_c_cpp_macro_or_stdlib_fn(name) {
                return;
            }
            if name.starts_with("sqlite3_") {
                push_signal(scan.role_signals, RoleSignal::EmbeddedSqlQuery);
                if let Some(args) = args_node {
                    for sql_c in extract_sql_from_args(args, scan.source) {
                        if !scan.contracts.contains(&sql_c) {
                            scan.contracts.push(sql_c);
                        }
                    }
                }
            }
            scan.references.push(RawReference::DirectCall {
                name: name.to_string(),
            });
        }
        "qualified_identifier" => {
            let raw = node_text(func, scan.source).trim();
            // Detect std::make_unique<T> / std::make_shared<T> -> record SymbolRef(T)
            if (raw.contains("make_unique<") || raw.contains("make_shared<"))
                && let Some(inner_ty) = extract_template_arg_type(raw)
                && !is_c_cpp_primitive(&inner_ty)
            {
                push_c_cpp_type_ref(&inner_ty, scan.references);
                return;
            }
            let clean_full = strip_template_args_preserving_scope(raw);
            if let Some((scope, member)) = clean_full.rsplit_once("::") {
                let scope_clean = scope.trim_start_matches("::").trim();
                let member_clean = member.trim();
                if scope_clean == "std"
                    || scope_clean.starts_with("std::")
                    || member_clean.is_empty()
                {
                    return;
                }
                scan.references.push(RawReference::MemberCall {
                    base: scope_clean.to_string(),
                    member: member_clean.to_string(),
                    is_static_path: true,
                });
                let last_seg = scope_clean.rsplit("::").next().unwrap_or(scope_clean);
                if last_seg != scope_clean {
                    scan.references.push(RawReference::MemberCall {
                        base: last_seg.to_string(),
                        member: member_clean.to_string(),
                        is_static_path: true,
                    });
                }
            }
        }
        "field_expression" => {
            let Some(arg) = func.child_by_field_name("argument") else {
                return;
            };
            let Some(field) = func.child_by_field_name("field") else {
                return;
            };
            let base_raw = node_text(arg, scan.source).trim();
            let member = node_text(field, scan.source).trim();
            if member.is_empty() {
                return;
            }

            let base_norm = normalize_c_cpp_receiver(base_raw);

            // Detect httplib server/client & drogon registerHandler & libpqxx & grpc stub calls
            if let Some(args) = args_node {
                let args_vec = collect_call_args_nodes(args);
                let args_text = node_text(args, scan.source);

                // `svr.Get("/api/orders", handler)` vs `cli.Get("/api/orders")`
                if matches!(
                    member,
                    "Get" | "Post" | "Put" | "Delete" | "Patch" | "Options" | "Head"
                ) && let Some(first_arg) = args_vec.first()
                    && let Some(route_lit) =
                        first_quoted_literal(node_text(*first_arg, scan.source))
                {
                    let http_method = normalize_http_method(member);
                    let looks_like_server = args_vec.len() >= 2
                        && (is_httplib_server_name(&base_norm, scan.local_var_types)
                            || looks_like_handler_arg(node_text(args_vec[1], scan.source)));
                    if looks_like_server {
                        let handler_name =
                            clean_cpp_handler_name(node_text(args_vec[1], scan.source));
                        if !handler_name.is_empty() && !handler_name.contains('{') {
                            scan.route_handlers
                                .entry(handler_name)
                                .or_default()
                                .push((http_method, route_lit));
                        } else if let Some(rec) = make_http_contract(
                            http_method.as_deref(),
                            &route_lit,
                            ContractPolarity::Provider,
                        ) {
                            push_signal(scan.role_signals, RoleSignal::HttpEndpoint);
                            if !scan.contracts.contains(&rec) {
                                scan.contracts.push(rec);
                            }
                        }
                    } else if let Some(rec) = make_http_contract(
                        http_method.as_deref(),
                        &route_lit,
                        ContractPolarity::Consumer,
                    ) && !scan.contracts.contains(&rec)
                    {
                        scan.contracts.push(rec);
                    }
                } else if member == "registerHandler"
                    && let Some(first_arg) = args_vec.first()
                    && let Some(route_lit) =
                        first_quoted_literal(node_text(*first_arg, scan.source))
                {
                    let method = extract_drogon_method(args_text);
                    if let Some(rec) = make_http_contract(
                        method.as_deref(),
                        &route_lit,
                        ContractPolarity::Provider,
                    ) {
                        push_signal(scan.role_signals, RoleSignal::HttpEndpoint);
                        if !scan.contracts.contains(&rec) {
                            scan.contracts.push(rec);
                        }
                    }
                }

                // libpqxx `txn.exec("SELECT ...")` / `exec0` / `exec1` / `exec_params`
                if matches!(
                    member,
                    "exec" | "exec0" | "exec1" | "exec_n" | "exec_params" | "exec_prepared"
                ) {
                    let sqls = extract_sql_from_args(args, scan.source);
                    if !sqls.is_empty() {
                        push_signal(scan.role_signals, RoleSignal::EmbeddedSqlQuery);
                        for c in sqls {
                            if !scan.contracts.contains(&c) {
                                scan.contracts.push(c);
                            }
                        }
                    }
                }

                // gRPC client stub call `stub->Dispatch(&ctx, req, &resp)`
                if let Some((_, ty)) = scan.local_var_types.iter().find(|(v, _)| v == &base_norm)
                    && ty.ends_with("::Stub")
                {
                    let svc = ty.trim_end_matches("::Stub");
                    let svc_short = svc.rsplit("::").next().unwrap_or(svc);
                    if let Some(key) = normalize_rpc_or_topic_key(&format!("{svc_short}.{member}"))
                    {
                        let rec = ContractRecord {
                            key,
                            polarity: ContractPolarity::Consumer,
                            http_method: None,
                        };
                        if !scan.contracts.contains(&rec) {
                            scan.contracts.push(rec);
                        }
                    }
                }
            }

            if !base_norm.is_empty() {
                crate::languages::record_messaging_method_signal(member, scan.role_signals);
                scan.references.push(RawReference::MemberCall {
                    base: base_norm,
                    member: member.to_string(),
                    is_static_path: false,
                });
            } else if full_call_text.contains("->") || full_call_text.contains('.') {
                // Dynamic / chained call like `get_plugin()->execute()` -> record MemberCall for Heuristic fallback
                scan.references.push(RawReference::MemberCall {
                    base: "__dynamic__".to_string(),
                    member: member.to_string(),
                    is_static_path: false,
                });
            }
        }
        _ => {}
    }
}

fn detect_grpc_signature_contract(
    sig: &str,
    enclosing_type: &str,
    method_name: &str,
    role_signals: &mut Vec<RoleSignal>,
    contracts: &mut Vec<ContractRecord>,
) {
    if sig.contains("ServerContext") && sig.contains("grpc") {
        push_signal(role_signals, RoleSignal::HttpEndpoint);
        let type_short = enclosing_type.rsplit("::").next().unwrap_or(enclosing_type);
        if let Some(key) = normalize_rpc_or_topic_key(&format!("{type_short}.{method_name}")) {
            let rec = ContractRecord {
                key,
                polarity: ContractPolarity::Provider,
                http_method: None,
            };
            if !contracts.contains(&rec) {
                contracts.push(rec);
            }
        }
    }
}

fn extract_crow_method(call_node: Node<'_>, source: &str) -> Option<String> {
    let mut cur = call_node;
    for _ in 0..4 {
        let Some(parent) = cur.parent() else {
            break;
        };
        let txt = node_text(parent, source);
        if txt.contains(".methods(")
            && let Some(idx) = txt.find(".methods(")
        {
            let slice = &txt[idx..];
            if let Some(lit) = first_quoted_literal(slice) {
                return normalize_http_method(&lit);
            }
            for m in ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"] {
                if slice.contains(m) {
                    return Some(m.to_string());
                }
            }
        }
        cur = parent;
    }
    None
}

fn extract_drogon_method(raw: &str) -> Option<String> {
    for (needle, canon) in [
        ("Get", "GET"),
        ("Post", "POST"),
        ("Put", "PUT"),
        ("Delete", "DELETE"),
        ("Patch", "PATCH"),
        ("Head", "HEAD"),
        ("Options", "OPTIONS"),
    ] {
        if raw.contains(needle) || raw.contains(&needle.to_ascii_uppercase()) {
            return Some(canon.to_string());
        }
    }
    None
}

fn is_httplib_server_name(base: &str, local_var_types: &[(String, String)]) -> bool {
    if let Some((_, ty)) = local_var_types.iter().find(|(v, _)| v == base) {
        return ty.contains("Server");
    }
    matches!(base, "svr" | "server" | "srv" | "http_server")
}

fn looks_like_handler_arg(raw: &str) -> bool {
    let t = raw.trim();
    t.starts_with('[') || t.starts_with('&') || (!t.starts_with('"') && !t.starts_with('{'))
}

fn clean_cpp_handler_name(raw: &str) -> String {
    raw.trim().trim_start_matches('&').trim().to_string()
}

fn extract_sql_from_args(args: Node<'_>, source: &str) -> Vec<ContractRecord> {
    let mut out = Vec::new();
    let mut cursor = args.walk();
    for ch in args.children(&mut cursor) {
        let txt = node_text(ch, source);
        if txt.contains('"') {
            for c in extract_embedded_sql_contracts(txt) {
                if !out.contains(&c) {
                    out.push(c);
                }
            }
        }
    }
    out
}

fn collect_call_args_nodes<'tree>(args: Node<'tree>) -> Vec<Node<'tree>> {
    let mut out = Vec::new();
    let mut cursor = args.walk();
    for child in args.named_children(&mut cursor) {
        out.push(child);
    }
    out
}

fn normalize_c_cpp_receiver(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .trim_start_matches('*')
        .trim();
    if trimmed == "this" {
        return "this".to_string();
    }
    let without_this = trimmed
        .strip_prefix("this->")
        .or_else(|| trimmed.strip_prefix("this."))
        .unwrap_or(trimmed);
    if without_this.contains('(') || without_this.contains(')') {
        return String::new();
    }
    without_this
        .split(['.', '-'])
        .next()
        .unwrap_or(without_this)
        .trim()
        .to_string()
}

fn extract_init_var_name(decl: Node<'_>, source: &str) -> String {
    let target = if decl.kind() == "init_declarator" {
        decl.child_by_field_name("declarator").unwrap_or(decl)
    } else {
        decl
    };
    let info = extract_c_cpp_declarator_info(target, source);
    info.leaf_name
}

fn infer_c_cpp_expr_type(val: Node<'_>, source: &str) -> String {
    let raw = node_text(val, source).trim();
    if (raw.contains("make_unique<") || raw.contains("make_shared<"))
        && let Some(inner) = extract_template_arg_type(raw)
    {
        return clean_c_cpp_var_type(&inner);
    }
    if val.kind() == "new_expression"
        && let Some(ty) = val.child_by_field_name("type")
    {
        return clean_c_cpp_var_type(node_text(ty, source));
    }
    if val.kind() == "call_expression"
        && let Some(func) = val.child_by_field_name("function")
    {
        let fn_txt = node_text(func, source).trim();
        let leaf = fn_txt.rsplit("::").next().unwrap_or(fn_txt);
        if leaf.chars().next().is_some_and(char::is_uppercase) {
            return clean_c_cpp_var_type(fn_txt);
        }
    }
    String::new()
}

fn extract_template_arg_type(raw: &str) -> Option<String> {
    let lt = raw.find('<')?;
    let rest = &raw[lt + 1..];
    let mut depth = 1usize;
    let mut end = None;
    for (idx, ch) in rest.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let gt = end?;
    Some(rest[..gt].trim().to_string())
}

fn collect_c_cpp_type_refs(
    node: Node<'_>,
    source: &str,
    owner_short: &str,
    references: &mut Vec<RawReference>,
) {
    let raw = node_text(node, source).trim();
    if raw.is_empty() {
        return;
    }

    // Unwrap smart pointers/containers recursively so `std::shared_ptr<PaymentGateway>` references `PaymentGateway`.
    if let Some(inner) = extract_template_arg_type(raw) {
        for part in split_top_level_commas(&inner) {
            let cleaned = clean_c_cpp_var_type(part);
            if !cleaned.is_empty() && cleaned != owner_short && !is_c_cpp_primitive(&cleaned) {
                push_c_cpp_type_ref(&cleaned, references);
            }
        }
    }

    let cleaned = clean_c_cpp_var_type(raw);
    if !cleaned.is_empty() && cleaned != owner_short && !is_c_cpp_primitive(&cleaned) {
        push_c_cpp_type_ref(&cleaned, references);
    }
}

fn push_c_cpp_type_ref(cleaned_type: &str, references: &mut Vec<RawReference>) {
    if let Some((base, member)) = cleaned_type.rsplit_once("::") {
        if !base.is_empty() && !member.is_empty() && base != "std" && !base.starts_with("std::") {
            references.push(RawReference::QualifiedTypeRef {
                base: base.to_string(),
                member: member.to_string(),
            });
            references.push(RawReference::SymbolRef {
                name: cleaned_type.to_string(),
            });
        }
    } else {
        references.push(RawReference::SymbolRef {
            name: cleaned_type.to_string(),
        });
    }
}

fn clean_c_cpp_var_type(raw: &str) -> String {
    let mut s = raw.trim();
    for prefix in [
        "const ",
        "volatile ",
        "mutable ",
        "static ",
        "extern ",
        "struct ",
        "class ",
        "enum ",
        "union ",
        "typename ",
    ] {
        while let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
        }
    }
    s = s.trim_end_matches(['*', '&', ' ']).trim();
    for prefix in ["const ", "volatile "] {
        while let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
        }
    }

    // Unwrap std::unique_ptr<T>, std::shared_ptr<T>, std::weak_ptr<T>, std::optional<T>, etc.
    for wrapper in [
        "std::unique_ptr<",
        "std::shared_ptr<",
        "std::weak_ptr<",
        "std::optional<",
        "unique_ptr<",
        "shared_ptr<",
        "weak_ptr<",
        "optional<",
    ] {
        if s.starts_with(wrapper)
            && let Some(inner) = extract_template_arg_type(s)
        {
            let first = split_top_level_commas(&inner)
                .into_iter()
                .next()
                .unwrap_or("")
                .trim();
            return clean_c_cpp_var_type(first);
        }
    }

    strip_template_args_preserving_scope(s)
}

fn clean_cpp_base_name(raw: &str) -> String {
    strip_template_args_preserving_scope(raw.trim())
        .trim_start_matches("::")
        .to_string()
}

fn clean_ns_name(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join("")
        .trim_start_matches("::")
        .trim_end_matches("::")
        .to_string()
}

fn strip_template_args_preserving_scope(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut angle_depth = 0usize;
    for ch in raw.chars() {
        match ch {
            '<' => angle_depth += 1,
            '>' => angle_depth = angle_depth.saturating_sub(1),
            c if angle_depth == 0 && !c.is_whitespace() => out.push(c),
            _ => {}
        }
    }
    out.trim_start_matches("::").to_string()
}

fn qualify(prefix: &str, name: &str) -> String {
    let p = prefix.trim_matches(':');
    let n = name.trim_matches(':');
    if p.is_empty() {
        n.to_string()
    } else if n.is_empty() {
        p.to_string()
    } else {
        format!("{p}::{n}")
    }
}

fn push_signal(signals: &mut Vec<RoleSignal>, sig: RoleSignal) {
    if !signals.contains(&sig) {
        signals.push(sig);
    }
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut start = 0usize;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'(' | b'<' | b'[' | b'{' => depth += 1,
            b')' | b'>' | b']' | b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start <= s.len() {
        parts.push(&s[start..]);
    }
    parts
}

fn is_c_cpp_primitive(name: &str) -> bool {
    let leaf = name.rsplit("::").next().unwrap_or(name);
    matches!(
        leaf,
        "void"
            | "bool"
            | "char"
            | "signed"
            | "unsigned"
            | "short"
            | "int"
            | "long"
            | "float"
            | "double"
            | "wchar_t"
            | "char8_t"
            | "char16_t"
            | "char32_t"
            | "size_t"
            | "ssize_t"
            | "ptrdiff_t"
            | "intptr_t"
            | "uintptr_t"
            | "int8_t"
            | "int16_t"
            | "int32_t"
            | "int64_t"
            | "uint8_t"
            | "uint16_t"
            | "uint32_t"
            | "uint64_t"
            | "auto"
            | "string"
            | "string_view"
            | "vector"
            | "map"
            | "unordered_map"
            | "set"
            | "unordered_set"
            | "pair"
            | "tuple"
            | "span"
            | "function"
            | "unique_ptr"
            | "shared_ptr"
            | "weak_ptr"
            | "optional"
            | "variant"
            | "any"
            | "nullptr_t"
    ) || name.starts_with("std::")
}

fn is_ignored_c_cpp_macro_or_stdlib_fn(name: &str) -> bool {
    matches!(
        name,
        "sizeof"
            | "alignof"
            | "offsetof"
            | "decltype"
            | "static_assert"
            | "assert"
            | "printf"
            | "fprintf"
            | "sprintf"
            | "snprintf"
            | "scanf"
            | "sscanf"
            | "malloc"
            | "calloc"
            | "realloc"
            | "free"
            | "memcpy"
            | "memmove"
            | "memset"
            | "memcmp"
            | "strlen"
            | "strcmp"
            | "strncmp"
            | "strcpy"
            | "strncpy"
            | "strcat"
            | "exit"
            | "abort"
            | "move"
            | "forward"
            | "EXPECT_TRUE"
            | "EXPECT_FALSE"
            | "EXPECT_EQ"
            | "EXPECT_NE"
            | "EXPECT_LT"
            | "EXPECT_LE"
            | "EXPECT_GT"
            | "EXPECT_GE"
            | "EXPECT_STREQ"
            | "EXPECT_THROW"
            | "ASSERT_TRUE"
            | "ASSERT_FALSE"
            | "ASSERT_EQ"
            | "ASSERT_NE"
            | "ASSERT_STREQ"
            | "REQUIRE"
            | "REQUIRE_FALSE"
            | "CHECK"
            | "CHECK_FALSE"
            | "SECTION"
    )
}

fn finalize_c_cpp_entities(
    items: Vec<CCppEntityItem>,
    pure_virtual_types: &BTreeSet<String>,
) -> (Vec<ExtractedEntity>, Vec<(usize, usize)>) {
    // Merge exact duplicates and prefer concrete definition over forward declaration for same signature.
    let mut exact_seen = BTreeSet::new();
    let mut deduped: Vec<CCppEntityItem> = Vec::with_capacity(items.len());
    for mut item in items {
        for inh in &mut item.entity.inheritances {
            let short = inh
                .target_name
                .rsplit("::")
                .next()
                .unwrap_or(&inh.target_name);
            if pure_virtual_types.contains(&inh.target_name) || pure_virtual_types.contains(short) {
                inh.kind = InheritanceKind::Implements;
            }
        }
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
        let param_keys: Vec<String> = indices
            .iter()
            .map(|&idx| extract_c_cpp_sig_param_disambiguator(&deduped[idx].entity.signature))
            .collect();

        // If a declaration and definition share the exact same `(qname, param_types)` in one file,
        // drop the declaration-only stub and keep the concrete definition.
        let mut by_param: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (pos, &idx) in indices.iter().enumerate() {
            by_param
                .entry(param_keys[pos].as_str())
                .or_default()
                .push(idx);
        }
        let mut surviving = Vec::new();
        for (_pk, group) in by_param {
            if group.len() > 1
                && let Some(&def_idx) = group.iter().find(|&&i| deduped[i].is_definition)
            {
                for &i in &group {
                    if i != def_idx {
                        drop_indices.insert(i);
                    }
                }
                surviving.push(def_idx);
            } else {
                surviving.extend(group);
            }
        }

        if surviving.len() <= 1 {
            continue;
        }

        let mut used_names = BTreeSet::new();
        for (pos, &idx) in surviving.iter().enumerate() {
            let disambig = extract_c_cpp_sig_param_disambiguator(&deduped[idx].entity.signature);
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
    for (idx, item) in deduped.into_iter().enumerate() {
        if drop_indices.contains(&idx) {
            continue;
        }
        spans.push(item.span);
        entities.push(item.entity);
    }
    (entities, spans)
}

fn extract_c_cpp_sig_param_disambiguator(signature: &str) -> String {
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
    if inner.is_empty() || inner == "void" {
        return "void".to_string();
    }
    let types: Vec<String> = split_top_level_commas(inner)
        .into_iter()
        .map(|p| p.trim().chars().filter(|c| !c.is_whitespace()).collect())
        .filter(|s: &String| !s.is_empty())
        .collect();
    if types.is_empty() {
        "void".to_string()
    } else {
        types.join(",")
    }
}

fn extract_c_cpp_leading_doc_comment(source: &str, start_byte: usize) -> Option<String> {
    let prefix = source.get(..start_byte.min(source.len()))?;
    let nl = prefix.rfind('\n')?;
    let lines: Vec<&str> = prefix[..nl].split('\n').collect();
    if lines.is_empty() {
        return None;
    }

    let mut idx = lines.len();
    // Skip `template <...>` or `[[...]]` attribute lines immediately above declaration if needed
    while idx > 0 {
        let t = lines[idx - 1].trim();
        if t.starts_with("[[") && t.ends_with("]]") {
            idx -= 1;
            continue;
        }
        break;
    }
    if idx == 0 {
        return None;
    }

    let last = lines[idx - 1].trim();
    if (last.starts_with("///") && !last.starts_with("////"))
        || (last.starts_with("//!") && !last.starts_with("//!//!"))
    {
        let mut collected = Vec::new();
        while idx > 0 {
            let t = lines[idx - 1].trim();
            if (t.starts_with("///") && !t.starts_with("////")) || t.starts_with("//!") {
                collected.push(t);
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
            if t.starts_with("/**") || t.starts_with("/*!") || t.starts_with("/*") {
                if t == "/**/" {
                    return None;
                }
                collected.reverse();
                return clean_doc_summary(&collected.join("\n"));
            }
        }
    }

    None
}

fn extract_c_cpp_module_doc_comment(source: &str) -> Option<String> {
    let trimmed = source.trim_start();
    if trimmed.starts_with("/**") || trimmed.starts_with("/*!") {
        let opener_len = 3;
        if let Some(close) = trimmed[opener_len..].find("*/") {
            return clean_doc_summary(&trimmed[..opener_len + close + 2]);
        }
    }
    let mut started = false;
    let mut collected = Vec::new();
    for line in source.lines() {
        let t = line.trim();
        if !started {
            if t.is_empty() {
                continue;
            }
            if t.starts_with("///") || t.starts_with("//!") {
                started = true;
                collected.push(t);
            } else {
                return None;
            }
        } else if t.starts_with("///") || t.starts_with("//!") {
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

fn find_next_c_cpp_top_level_decl_offset(errored_slice: &str) -> Option<usize> {
    const PREFIXES: &[&str] = &[
        "namespace ",
        "class ",
        "struct ",
        "union ",
        "enum ",
        "typedef ",
        "using ",
        "template",
        "extern ",
        "static ",
        "inline ",
        "virtual ",
        "void ",
        "int ",
        "bool ",
        "auto ",
        "const ",
        "TEST(",
        "TEST_F(",
        "TEST_P(",
        "TEST_CASE(",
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

fn resync_c_cpp_errored_siblings(
    root: Node<'_>,
    source: &str,
    base_offset: usize,
    ctx: &CCppScopeCtx<'_>,
    lang: &Language,
    acc: &mut CCppCollectAcc,
) {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if !child.has_error() {
            continue;
        }
        let slice = node_text(child, source);
        if let Some(rel_off) = find_next_c_cpp_top_level_decl_offset(slice) {
            let suffix = &slice[rel_off..];
            let next_base = base_offset + child.start_byte() + rel_off;
            let mut parser = Parser::new();
            let _ = parser.set_language(lang);
            if let Some(sub_tree) = parser.parse(suffix, None) {
                let sub_root = sub_tree.root_node();
                let sub_ctx = CCppScopeCtx {
                    source: suffix,
                    base_offset: next_base,
                    ..*ctx
                };
                collect_c_cpp_items(sub_root, &sub_ctx, acc);
                if sub_root.has_error() {
                    resync_c_cpp_errored_siblings(sub_root, suffix, next_base, &sub_ctx, lang, acc);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_c_and_cpp_queries_compile_cleanly() {
        let _ = bundled_c_query();
        let _ = bundled_cpp_query();
    }

    #[test]
    fn extracts_cpp_namespaces_pure_virtual_interfaces_inheritance_and_doxygen() {
        let header = r#"
#pragma once
#include <string>
#include <myproj/types.hpp>

namespace billing {

/// Abstract payment gateway interface.
class PaymentGateway {
public:
    virtual ~PaymentGateway() = default;
    virtual bool charge(int cents) = 0;
};

/**
 * Stripe implementation of PaymentGateway.
 */
class StripeGateway : public PaymentGateway {
public:
    bool charge(int cents) override;
private:
    int retries_;
};

} // namespace billing
"#;

        let extracted = extract_cpp("include/myproj/gateway.hpp", header);
        assert!(!extracted.has_parse_error);
        assert!(
            extracted
                .imports
                .iter()
                .any(|i| i.module_spec == "string" && i.relative_level == 0)
        );
        assert!(
            extracted
                .imports
                .iter()
                .any(|i| i.module_spec == "myproj/types.hpp" && i.relative_level == 0)
        );
        assert!(
            extracted
                .re_exports
                .iter()
                .any(|r| r.is_wildcard && r.source_module_spec == "myproj/types.hpp")
        );

        let pg = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "billing::PaymentGateway")
            .expect("PaymentGateway entity");
        assert_eq!(pg.kind, EntityKind::TypeDefinition);
        assert_eq!(pg.visibility, Visibility::Public);
        assert_eq!(
            pg.doc_summary.as_deref(),
            Some("Abstract payment gateway interface.")
        );
        assert!(type_has_pure_virtual_marker(
            &extracted,
            "billing::PaymentGateway"
        ));

        let stripe = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "billing::StripeGateway")
            .expect("StripeGateway entity");
        assert_eq!(
            stripe.doc_summary.as_deref(),
            Some("Stripe implementation of PaymentGateway.")
        );
        assert!(
            stripe.inheritances.iter().any(|inh| {
                inh.target_name == "PaymentGateway" && inh.kind == InheritanceKind::Implements
            }),
            "expected implements PaymentGateway, got {:?}",
            stripe.inheritances
        );
    }

    #[test]
    fn extracts_c_visibility_typedefs_extern_c_and_sqlite_contracts() {
        let c_src = r#"
#include <stdio.h>
#include "ledger.h"

typedef struct LedgerRow {
    int id;
    int amount_cents;
} LedgerRow;

static int internal_validate(int amount) {
    return amount > 0;
}

extern "C" {
int ffi_record_ledger(void* db, int amount) {
    if (!internal_validate(amount)) return -1;
    sqlite3_exec(db, "INSERT INTO ledger_entries VALUES (1, 100)", 0, 0, 0);
    return 0;
}
}
"#;
        // Parse as C++ when `extern "C"` is directly in file, or test C file without extern "C" block
        let c_pure = r#"
#include <stdio.h>
#include "ledger.h"

typedef struct {
    int id;
} LedgerRow;

static int internal_validate(int amount) {
    return amount > 0;
}

int ffi_record_ledger(void* db, int amount) {
    if (!internal_validate(amount)) return -1;
    sqlite3_exec(db, "INSERT INTO ledger_entries VALUES (1, 100)", 0, 0, 0);
    return 0;
}
"#;
        let extracted = extract_c("src/ledger.c", c_pure);
        assert!(!extracted.has_parse_error);
        let row = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "LedgerRow")
            .expect("typedef struct LedgerRow");
        assert_eq!(row.kind, EntityKind::TypeDefinition);
        assert_eq!(row.visibility, Visibility::Public);

        let helper = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "internal_validate")
            .expect("static helper");
        assert_eq!(helper.visibility, Visibility::Private);

        let public_fn = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "ffi_record_ledger")
            .expect("public C fn");
        assert_eq!(public_fn.visibility, Visibility::Public);
        assert!(
            public_fn
                .role_signals
                .contains(&RoleSignal::EmbeddedSqlQuery)
        );
        assert!(public_fn.contracts.iter().any(|c| {
            c.key == "sql:ledger_entries" && c.polarity == ContractPolarity::Producer
        }));

        let cpp_extern = extract_cpp("src/ffi_bridge.cpp", c_src);
        let ffi_fn = cpp_extern
            .entities
            .iter()
            .find(|e| e.qualified_name == "ffi_record_ledger")
            .expect("extern C fn");
        assert!(ffi_fn.contracts.iter().any(|c| {
            c.key == "rpc:ffi.ffi_record_ledger" && c.polarity == ContractPolarity::Provider
        }));
    }

    #[test]
    fn extracts_googletest_catch2_and_recovers_from_parse_errors() {
        let test_src = r#"
#include <gtest/gtest.h>
#include "billing/ledger.hpp"

class LedgerFixture : public ::testing::Test {
protected:
    billing::LedgerService service;
};

TEST_F(LedgerFixture, RecordsValidCharge) {
    billing::LedgerService local_svc;
    local_svc.record(500);
}

TEST(LedgerUnit, RejectsNegativeAmount) {
    EXPECT_FALSE(billing::validate_amount(-1));
}
"#;
        let extracted = extract_cpp("tests/ledger_test.cpp", test_src);
        assert!(!extracted.has_parse_error);
        assert!(extracted.is_test_file);

        let tf = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "LedgerFixture::RecordsValidCharge")
            .expect("TEST_F entity");
        assert!(tf.is_test_entity);
        assert!(
            tf.local_var_types
                .iter()
                .any(|(v, t)| v == "local_svc" && t == "billing::LedgerService")
        );
        assert!(tf.references.iter().any(|r| {
            matches!(r, RawReference::MemberCall { base, member, is_static_path: false } if base == "local_svc" && member == "record")
        }));

        let tu = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "LedgerUnit::RejectsNegativeAmount")
            .expect("TEST entity");
        assert!(tu.is_test_entity);
        assert!(tu.references.iter().any(|r| {
            matches!(r, RawReference::MemberCall { base, member, is_static_path: true } if base == "billing" && member == "validate_amount")
        }));

        let broken_src = r#"
namespace billing {
void broken_wip( {
    int x = ;
}

void healthy_sibling() {
    return;
}
"#;
        let broken = extract_cpp("src/wip.cpp", broken_src);
        assert!(broken.has_parse_error);
        assert!(
            broken
                .entities
                .iter()
                .any(|e| e.short_name == "healthy_sibling"),
            "expected resync recovery of healthy_sibling, got {:?}",
            broken
                .entities
                .iter()
                .map(|e| &e.qualified_name)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn extracts_crow_httplib_drogon_grpc_libpqxx_and_catch2() {
        let src = r#"
#include <crow.h>
#include <httplib.h>
#include <pqxx/pqxx>
#include <catch2/catch_test_macros.hpp>

class OrderRpcService : public orders::OrderService::Service {
public:
    grpc::Status CreateOrder(grpc::ServerContext* ctx, const OrderReq* req, OrderResp* resp) {
        return grpc::Status::OK;
    }
};

void handle_health(const httplib::Request& req, httplib::Response& res) {}

void setup_routes(crow::SimpleApp& app, httplib::Server& svr, httplib::Client& cli) {
    CROW_ROUTE(app, "/api/v1/crow-orders").methods("POST"_method)([](const crow::request&) {
        return crow::response(200);
    });
    svr.Get("/api/v1/health", handle_health);
    cli.Post("/api/v1/webhooks", "{}");
}

void load_orders_pg(pqxx::work& txn) {
    txn.exec("SELECT id, total FROM orders WHERE active = true");
}

TEST_CASE("Order fee calculation", "[billing]") {
    handle_health;
}
"#;
        let extracted = extract_cpp("src/frameworks.cpp", src);
        assert!(!extracted.has_parse_error);

        let rpc_method = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "OrderRpcService::CreateOrder")
            .expect("gRPC CreateOrder method");
        assert!(rpc_method.contracts.iter().any(|c| {
            c.key == "rpc:orderrpcservice.createorder" && c.polarity == ContractPolarity::Provider
        }));

        let health = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "handle_health")
            .expect("handle_health endpoint");
        assert_eq!(health.kind, EntityKind::Endpoint);
        assert!(health.contracts.iter().any(|c| {
            c.key == "http:GET:/api/v1/health" && c.polarity == ContractPolarity::Provider
        }));

        let setup = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "setup_routes")
            .expect("setup_routes");
        assert!(setup.contracts.iter().any(|c| {
            c.key == "http:POST:/api/v1/crow-orders" && c.polarity == ContractPolarity::Provider
        }));
        assert!(setup.contracts.iter().any(|c| {
            c.key == "http:POST:/api/v1/webhooks" && c.polarity == ContractPolarity::Consumer
        }));

        let pg = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "load_orders_pg")
            .expect("load_orders_pg");
        assert!(pg.role_signals.contains(&RoleSignal::EmbeddedSqlQuery));
        assert!(
            pg.contracts
                .iter()
                .any(|c| { c.key == "sql:orders" && c.polarity == ContractPolarity::Consumer })
        );

        let catch_test = extracted
            .entities
            .iter()
            .find(|e| e.short_name == "Order_fee_calculation")
            .expect("Catch2 TEST_CASE");
        assert!(catch_test.is_test_entity);
    }
}
