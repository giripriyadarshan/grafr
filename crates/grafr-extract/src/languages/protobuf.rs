use std::collections::BTreeSet;
use std::sync::OnceLock;

use tree_sitter::{Language, Node, Parser, Query};

use crate::contracts::normalize_rpc_or_topic_key;
use crate::languages::queries::{
    BundledQueryIndex, apply_custom_scm_queries, collect_bundled_query_index,
};
use crate::languages::{
    blake3_digest, byte_span_to_lines, clean_doc_summary, node_text, normalize_code_fragment,
    source_line_count,
};
use crate::model::{
    ContractPolarity, ContractRecord, EntityKind, ExtractedEntity, ExtractedFile, FileKind,
    RawImport, RawReExport, RawReference, Visibility,
};

const PROTO_SCM: &str = include_str!("../../queries/proto.scm");

pub fn bundled_proto_query() -> &'static Query {
    static QUERY: OnceLock<Query> = OnceLock::new();
    QUERY.get_or_init(|| {
        let lang: Language = tree_sitter_proto::LANGUAGE.into();
        Query::new(&lang, PROTO_SCM).expect("valid bundled queries/proto.scm")
    })
}

struct ProtoEntityItem {
    entity: ExtractedEntity,
    span: (usize, usize),
}

#[derive(Default)]
struct ProtoCollectAcc {
    package_name: Option<String>,
    imports: Vec<RawImport>,
    re_exports: Vec<RawReExport>,
    items: Vec<ProtoEntityItem>,
}

pub fn extract_protobuf_file(repo_rel_path: &str, source: &str) -> ExtractedFile {
    extract_protobuf_file_with_queries(repo_rel_path, source, &[])
}

pub fn extract_protobuf_file_with_queries(
    repo_rel_path: &str,
    source: &str,
    custom_queries: &[Query],
) -> ExtractedFile {
    let is_test_file = crate::walk::is_test_or_fixture_path(repo_rel_path);
    let lang: Language = tree_sitter_proto::LANGUAGE.into();
    let mut parser = Parser::new();
    let _ = parser.set_language(&lang);

    let Some(tree) = parser.parse(source, None) else {
        return ExtractedFile {
            repo_rel_path: repo_rel_path.to_string(),
            kind: FileKind::Protobuf,
            has_parse_error: true,
            is_test_file,
            module_signature: format!("module {repo_rel_path}"),
            module_body_digest: blake3_digest(""),
            module_doc_summary: extract_proto_module_doc_comment(source),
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
    let query_index = collect_bundled_query_index(bundled_proto_query(), root, source);

    let mut acc = ProtoCollectAcc::default();
    if let Some(pkg) = extract_package_name(root, &query_index, source) {
        acc.package_name = Some(pkg);
    }

    collect_proto_node(root, source, 0, None, &mut acc);

    if has_parse_error {
        resync_proto_errored_siblings(root, source, &lang, &mut acc);
    }

    acc.items.sort_by_key(|item| item.span);

    let mut seen_qnames = BTreeSet::new();
    let mut spans = Vec::with_capacity(acc.items.len());
    let mut entities = Vec::with_capacity(acc.items.len());
    for mut item in acc.items {
        if !seen_qnames.insert(item.entity.qualified_name.clone()) {
            continue;
        }
        let (start_line, end_line) = byte_span_to_lines(source, item.span);
        item.entity.start_line = start_line;
        item.entity.end_line = end_line;
        item.entity.doc_summary = extract_proto_leading_doc_comment(source, item.span.0);
        spans.push(item.span);
        entities.push(item.entity);
    }

    if !custom_queries.is_empty() {
        apply_custom_scm_queries(custom_queries, root, source, &spans, &mut entities);
    }

    dedup_proto_imports(&mut acc.imports);
    dedup_proto_re_exports(&mut acc.re_exports);

    let normalized_file = normalize_code_fragment(source, FileKind::Protobuf);
    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::Protobuf,
        has_parse_error,
        is_test_file,
        module_signature: format!("module {repo_rel_path}"),
        module_body_digest: blake3_digest(&normalized_file),
        module_doc_summary: extract_proto_module_doc_comment(source),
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

fn extract_package_name(
    root: Node<'_>,
    query_index: &BundledQueryIndex<'_, '_>,
    source: &str,
) -> Option<String> {
    for m in query_index.matches_with_tag("package") {
        if let Some(pkg_node) = m.sub_capture("pkg_name") {
            let clean = normalize_proto_ident(node_text(pkg_node, source));
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if child.kind() == "package"
            && let Some(full_ident) = child_by_kind(child, "full_ident")
        {
            let clean = normalize_proto_ident(node_text(full_ident, source));
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    None
}

fn collect_proto_node(
    node: Node<'_>,
    source: &str,
    base_offset: usize,
    enclosing_qname: Option<&str>,
    acc: &mut ProtoCollectAcc,
) {
    match node.kind() {
        "package" => {
            if acc.package_name.is_none()
                && let Some(full_ident) = child_by_kind(node, "full_ident")
            {
                let clean = normalize_proto_ident(node_text(full_ident, source));
                if !clean.is_empty() {
                    acc.package_name = Some(clean);
                }
            }
        }
        "import" => {
            if let Some(path_node) = node.child_by_field_name("path") {
                let raw_path = node_text(path_node, source);
                let import_path = unquote_proto_string(raw_path);
                if !import_path.is_empty() {
                    let is_public = has_child_token(node, source, "public");
                    acc.imports.push(RawImport {
                        module_spec: import_path.clone(),
                        relative_level: 0,
                        imported_symbol: None,
                        local_alias: String::new(),
                    });
                    if is_public {
                        acc.re_exports.push(RawReExport {
                            source_module_spec: import_path,
                            relative_level: 0,
                            exported_symbol: Some("*".to_string()),
                            alias: None,
                            is_wildcard: true,
                        });
                    }
                }
            }
        }
        "service" => {
            if let Some(name_node) = child_by_kind(node, "service_name") {
                let svc_short = normalize_proto_ident(node_text(name_node, source));
                if !svc_short.is_empty() {
                    let svc_qname = qualify_proto_name(acc.package_name.as_deref(), &svc_short);
                    let raw_svc = node_text(node, source);
                    let norm_svc = normalize_code_fragment(raw_svc, FileKind::Protobuf);
                    let span = (
                        base_offset + node.start_byte(),
                        base_offset + node.end_byte(),
                    );
                    acc.items.push(ProtoEntityItem {
                        entity: ExtractedEntity {
                            qualified_name: svc_qname.clone(),
                            short_name: svc_short.clone(),
                            enclosing_type: None,
                            kind: EntityKind::TypeDefinition,
                            visibility: Visibility::Public,
                            signature: format!("service {svc_qname}"),
                            body_digest: blake3_digest(&norm_svc),
                            start_line: 1,
                            end_line: 1,
                            doc_summary: None,
                            references: Vec::new(),
                            local_var_types: Vec::new(),
                            role_signals: Vec::new(),
                            contracts: Vec::new(),
                            inheritances: Vec::new(),
                            is_test_entity: false,
                        },
                        span,
                    });

                    let mut cursor = node.walk();
                    for child in node.children(&mut cursor) {
                        if child.kind() == "rpc" {
                            collect_proto_rpc(
                                child,
                                source,
                                base_offset,
                                &svc_qname,
                                &svc_short,
                                acc,
                            );
                        }
                    }
                }
            }
            return;
        }
        "message" => {
            if let Some(name_node) = child_by_kind(node, "message_name") {
                let msg_short = normalize_proto_ident(node_text(name_node, source));
                if !msg_short.is_empty() {
                    let msg_qname = match enclosing_qname {
                        Some(enc) => format!("{enc}::{msg_short}"),
                        None => qualify_proto_name(acc.package_name.as_deref(), &msg_short),
                    };

                    let nested_names = child_by_kind(node, "message_body")
                        .map(|body| collect_direct_nested_type_names(body, source))
                        .unwrap_or_default();

                    let mut references = Vec::new();
                    if let Some(body) = child_by_kind(node, "message_body") {
                        collect_message_body_field_refs(
                            body,
                            source,
                            &msg_qname,
                            &nested_names,
                            &mut references,
                        );
                    }

                    let raw_msg = node_text(node, source);
                    let norm_msg = normalize_code_fragment(raw_msg, FileKind::Protobuf);
                    let span = (
                        base_offset + node.start_byte(),
                        base_offset + node.end_byte(),
                    );
                    acc.items.push(ProtoEntityItem {
                        entity: ExtractedEntity {
                            qualified_name: msg_qname.clone(),
                            short_name: msg_short,
                            enclosing_type: enclosing_qname.map(ToOwned::to_owned),
                            kind: EntityKind::TypeDefinition,
                            visibility: Visibility::Public,
                            signature: format!("message {msg_qname}"),
                            body_digest: blake3_digest(&norm_msg),
                            start_line: 1,
                            end_line: 1,
                            doc_summary: None,
                            references,
                            local_var_types: Vec::new(),
                            role_signals: Vec::new(),
                            contracts: Vec::new(),
                            inheritances: Vec::new(),
                            is_test_entity: false,
                        },
                        span,
                    });

                    if let Some(body) = child_by_kind(node, "message_body") {
                        let mut cursor = body.walk();
                        for child in body.children(&mut cursor) {
                            if matches!(child.kind(), "message" | "enum" | "ERROR") {
                                collect_proto_node(
                                    child,
                                    source,
                                    base_offset,
                                    Some(&msg_qname),
                                    acc,
                                );
                            }
                        }
                    }
                }
            }
            return;
        }
        "enum" => {
            if let Some(name_node) = child_by_kind(node, "enum_name") {
                let enum_short = normalize_proto_ident(node_text(name_node, source));
                if !enum_short.is_empty() {
                    let enum_qname = match enclosing_qname {
                        Some(enc) => format!("{enc}::{enum_short}"),
                        None => qualify_proto_name(acc.package_name.as_deref(), &enum_short),
                    };
                    let raw_enum = node_text(node, source);
                    let norm_enum = normalize_code_fragment(raw_enum, FileKind::Protobuf);
                    let span = (
                        base_offset + node.start_byte(),
                        base_offset + node.end_byte(),
                    );
                    acc.items.push(ProtoEntityItem {
                        entity: ExtractedEntity {
                            qualified_name: enum_qname.clone(),
                            short_name: enum_short,
                            enclosing_type: enclosing_qname.map(ToOwned::to_owned),
                            kind: EntityKind::TypeDefinition,
                            visibility: Visibility::Public,
                            signature: format!("enum {enum_qname}"),
                            body_digest: blake3_digest(&norm_enum),
                            start_line: 1,
                            end_line: 1,
                            doc_summary: None,
                            references: Vec::new(),
                            local_var_types: Vec::new(),
                            role_signals: Vec::new(),
                            contracts: Vec::new(),
                            inheritances: Vec::new(),
                            is_test_entity: false,
                        },
                        span,
                    });
                }
            }
            return;
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_proto_node(child, source, base_offset, enclosing_qname, acc);
    }
}

fn collect_proto_rpc(
    rpc_node: Node<'_>,
    source: &str,
    base_offset: usize,
    svc_qname: &str,
    svc_short: &str,
    acc: &mut ProtoCollectAcc,
) {
    let Some(name_node) = child_by_kind(rpc_node, "rpc_name") else {
        return;
    };
    let method_name = normalize_proto_ident(node_text(name_node, source));
    if method_name.is_empty() {
        return;
    }

    let mut type_nodes = Vec::new();
    let mut cursor = rpc_node.walk();
    for child in rpc_node.children(&mut cursor) {
        if child.kind() == "message_or_enum_type" {
            type_nodes.push(child);
        }
    }

    let mut references = Vec::new();
    for ty_node in &type_nodes {
        let raw_ty = node_text(*ty_node, source);
        push_proto_type_references(raw_ty, None, &BTreeSet::new(), &mut references);
    }

    let req_label = type_nodes
        .first()
        .map(|n| normalize_proto_ident(node_text(*n, source)))
        .unwrap_or_default();
    let resp_label = type_nodes
        .get(1)
        .map(|n| normalize_proto_ident(node_text(*n, source)))
        .unwrap_or_default();

    let signature = if !req_label.is_empty() && !resp_label.is_empty() {
        let raw_rpc = node_text(rpc_node, source);
        let req_stream = has_stream_before(raw_rpc, &req_label, true);
        let resp_stream = has_stream_before(raw_rpc, &resp_label, false);
        let req_part = if req_stream {
            format!("stream {req_label}")
        } else {
            req_label
        };
        let resp_part = if resp_stream {
            format!("stream {resp_label}")
        } else {
            resp_label
        };
        format!("rpc {method_name}({req_part}) returns ({resp_part})")
    } else {
        normalize_code_fragment(node_text(rpc_node, source), FileKind::Protobuf)
    };

    let mut contracts = Vec::new();
    if let Some(canonical_key) = normalize_rpc_or_topic_key(&format!("{svc_qname}.{method_name}")) {
        contracts.push(ContractRecord {
            key: canonical_key,
            polarity: ContractPolarity::Provider,
            http_method: None,
        });
    }
    if let Some(short_key) = normalize_rpc_or_topic_key(&format!("{svc_short}.{method_name}")) {
        let rec = ContractRecord {
            key: short_key,
            polarity: ContractPolarity::Provider,
            http_method: None,
        };
        if !contracts.contains(&rec) {
            contracts.push(rec);
        }
    }
    contracts.sort();
    contracts.dedup();

    let qname = format!("{svc_qname}::{method_name}");
    let norm_rpc = normalize_code_fragment(node_text(rpc_node, source), FileKind::Protobuf);
    let span = (
        base_offset + rpc_node.start_byte(),
        base_offset + rpc_node.end_byte(),
    );
    acc.items.push(ProtoEntityItem {
        entity: ExtractedEntity {
            qualified_name: qname,
            short_name: method_name,
            enclosing_type: Some(svc_qname.to_string()),
            kind: EntityKind::Endpoint,
            visibility: Visibility::Public,
            signature,
            body_digest: blake3_digest(&norm_rpc),
            start_line: 1,
            end_line: 1,
            doc_summary: None,
            references,
            local_var_types: Vec::new(),
            role_signals: Vec::new(),
            contracts,
            inheritances: Vec::new(),
            is_test_entity: false,
        },
        span,
    });
}

fn has_stream_before(raw_rpc: &str, type_name: &str, is_request: bool) -> bool {
    let section = if is_request {
        raw_rpc.split("returns").next().unwrap_or(raw_rpc)
    } else {
        raw_rpc.split("returns").nth(1).unwrap_or("")
    };
    let Some(open) = section.find('(') else {
        return false;
    };
    let inside = &section[open + 1..];
    let trimmed = inside.trim_start();
    trimmed
        .strip_prefix("stream")
        .is_some_and(|rest| rest.starts_with(char::is_whitespace) && rest.contains(type_name))
}

fn collect_direct_nested_type_names(body: Node<'_>, source: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut cursor = body.walk();
    for child in body.children(&mut cursor) {
        match child.kind() {
            "message" => {
                if let Some(n) = child_by_kind(child, "message_name") {
                    let name = normalize_proto_ident(node_text(n, source));
                    if !name.is_empty() {
                        names.insert(name);
                    }
                }
            }
            "enum" => {
                if let Some(n) = child_by_kind(child, "enum_name") {
                    let name = normalize_proto_ident(node_text(n, source));
                    if !name.is_empty() {
                        names.insert(name);
                    }
                }
            }
            _ => {}
        }
    }
    names
}

fn collect_message_body_field_refs(
    node: Node<'_>,
    source: &str,
    enclosing_msg_qname: &str,
    nested_names: &BTreeSet<String>,
    out: &mut Vec<RawReference>,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            // Nested message/enum definitions record their own field references.
            "message" | "enum" => {}
            "message_or_enum_type" => {
                push_proto_type_references(
                    node_text(child, source),
                    Some(enclosing_msg_qname),
                    nested_names,
                    out,
                );
            }
            _ => {
                collect_message_body_field_refs(
                    child,
                    source,
                    enclosing_msg_qname,
                    nested_names,
                    out,
                );
            }
        }
    }
}

fn push_proto_type_references(
    raw_type: &str,
    enclosing_msg_qname: Option<&str>,
    nested_names: &BTreeSet<String>,
    out: &mut Vec<RawReference>,
) {
    let clean = normalize_proto_ident(raw_type);
    let clean = clean.trim_start_matches('.');
    if clean.is_empty() {
        return;
    }

    if !clean.contains('.') {
        if let Some(enc) = enclosing_msg_qname
            && nested_names.contains(clean)
        {
            out.push(RawReference::SymbolRef {
                name: format!("{enc}::{clean}"),
            });
            return;
        }
        out.push(RawReference::SymbolRef {
            name: clean.to_string(),
        });
        return;
    }

    // Qualified type reference: e.g. `common.v1.Money`, `Outer.Inner`, or `billing.v1.ChargeRequest`.
    out.push(RawReference::SymbolRef {
        name: clean.to_string(),
    });
    if let Some((prefix, member)) = clean.rsplit_once('.')
        && !prefix.is_empty()
        && !member.is_empty()
    {
        out.push(RawReference::SymbolRef {
            name: format!("{prefix}::{member}"),
        });
        out.push(RawReference::QualifiedTypeRef {
            base: prefix.to_string(),
            member: member.to_string(),
        });
    }
}

fn resync_proto_errored_siblings(
    root: Node<'_>,
    source: &str,
    lang: &Language,
    acc: &mut ProtoCollectAcc,
) {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if !child.is_error() && !child.has_error() {
            continue;
        }
        let err_start = child.start_byte();
        let err_end = child.end_byte();
        let Some(err_slice) = source.get(err_start..err_end) else {
            continue;
        };
        let Some(rel_offset) = find_next_proto_decl_offset(err_slice) else {
            continue;
        };
        let resync_start = err_start + rel_offset;
        let Some(resync_slice) = source.get(resync_start..err_end) else {
            continue;
        };
        let mut parser = Parser::new();
        if parser.set_language(lang).is_err() {
            continue;
        }
        if let Some(sub_tree) = parser.parse(resync_slice, None) {
            collect_proto_node(sub_tree.root_node(), resync_slice, resync_start, None, acc);
        }
    }
}

fn find_next_proto_decl_offset(errored_slice: &str) -> Option<usize> {
    const PREFIXES: &[&str] = &[
        "service ",
        "message ",
        "enum ",
        "import ",
        "package ",
        "export message ",
        "export enum ",
        "local message ",
        "local enum ",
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

fn extract_proto_leading_doc_comment(source: &str, start_byte: usize) -> Option<String> {
    let prefix = source.get(..start_byte.min(source.len()))?;
    let nl = prefix.rfind('\n')?;
    let lines: Vec<&str> = prefix[..nl].split('\n').collect();
    if lines.is_empty() {
        return None;
    }

    let mut idx = lines.len();
    if idx > 0 && lines[idx - 1].trim().is_empty() {
        // Only attach comments immediately above the declaration (no blank line gap).
        return None;
    }

    let last = lines[idx - 1].trim();
    if last.starts_with("//") {
        let mut collected = Vec::new();
        while idx > 0 {
            let t = lines[idx - 1].trim();
            if let Some(rest) = t.strip_prefix("///").or_else(|| t.strip_prefix("//")) {
                collected.push(rest.trim());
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
                if t == "/**/" || t == "/*" {
                    return None;
                }
                collected.reverse();
                return clean_doc_summary(&collected.join("\n"));
            }
        }
    }

    None
}

fn extract_proto_module_doc_comment(source: &str) -> Option<String> {
    let mut started = false;
    let mut collected = Vec::new();
    for line in source.lines() {
        let t = line.trim();
        if !started {
            if t.is_empty() {
                continue;
            }
            if let Some(rest) = t.strip_prefix("///").or_else(|| t.strip_prefix("//")) {
                started = true;
                collected.push(rest.trim());
            } else if t.starts_with("/*") {
                let after_open = t.strip_prefix("/**").or_else(|| t.strip_prefix("/*"))?;
                let close_offset = source.find("*/")?;
                let start_offset = source.find("/*")?;
                if close_offset > start_offset && !after_open.starts_with('/') {
                    return clean_doc_summary(&source[start_offset..close_offset + 2]);
                }
                return None;
            } else {
                return None;
            }
        } else if let Some(rest) = t.strip_prefix("///").or_else(|| t.strip_prefix("//")) {
            collected.push(rest.trim());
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

fn qualify_proto_name(package_name: Option<&str>, ident: &str) -> String {
    match package_name {
        Some(pkg) if !pkg.is_empty() => format!("{pkg}.{ident}"),
        _ => ident.to_string(),
    }
}

fn normalize_proto_ident(raw: &str) -> String {
    raw.split_whitespace().collect::<String>()
}

fn unquote_proto_string(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .trim_matches(|c| matches!(c, '"' | '\''))
        .to_string()
}

fn child_by_kind<'tree>(node: Node<'tree>, kind: &str) -> Option<Node<'tree>> {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .find(|child| child.kind() == kind)
}

fn has_child_token(node: Node<'_>, source: &str, token: &str) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .any(|child| !child.is_named() && node_text(child, source).trim() == token)
}

fn dedup_proto_imports(imports: &mut Vec<RawImport>) {
    let mut seen = BTreeSet::new();
    imports.retain(|imp| seen.insert(imp.module_spec.clone()));
}

fn dedup_proto_re_exports(re_exports: &mut Vec<RawReExport>) {
    let mut seen = BTreeSet::new();
    re_exports.retain(|re| seen.insert(re.source_module_spec.clone()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_proto_scm_compiles_cleanly() {
        let query = bundled_proto_query();
        assert!(query.capture_names().contains(&"service"));
        assert!(query.capture_names().contains(&"rpc"));
        assert!(query.capture_names().contains(&"message"));
        assert!(query.capture_names().contains(&"enum"));
        assert!(query.capture_names().contains(&"import"));
        assert!(query.capture_names().contains(&"package"));
    }

    #[test]
    fn extracts_package_imports_services_rpcs_messages_enums_and_comments() {
        let src = r#"// Billing gRPC contract definitions.
syntax = "proto3";

package billing.v1;

import "common/money.proto";
import public "common/types.proto";

// BillingService handles payment charges and refunds.
service BillingService {
  // Charges a customer payment method for an order.
  rpc Charge(ChargeRequest) returns (ChargeResponse);
  rpc StreamLedger(stream LedgerQuery) returns (stream LedgerEntry) {}
}

// Request payload for Charge.
message ChargeRequest {
  string order_id = 1;
  common.v1.Money amount = 2;
  PaymentMethod method = 3;
  map<string, LineItem> items = 4;

  // Nested line item inside ChargeRequest.
  message LineItem {
    string sku = 1;
    int32 quantity = 2;
  }
}

message ChargeResponse {
  ChargeStatus status = 1;
  string transaction_id = 2;
}

// Status of a charge attempt.
enum ChargeStatus {
  CHARGE_STATUS_UNSPECIFIED = 0;
  CHARGE_STATUS_SUCCEEDED = 1;
  CHARGE_STATUS_FAILED = 2;
}
"#;

        let extracted = extract_protobuf_file("proto/billing/v1/billing.proto", src);
        assert!(!extracted.has_parse_error);
        assert_eq!(extracted.kind, FileKind::Protobuf);
        assert_eq!(extracted.kind.language_tag(), "protobuf");
        assert_eq!(
            extracted.module_doc_summary.as_deref(),
            Some("Billing gRPC contract definitions.")
        );

        assert_eq!(extracted.imports.len(), 2);
        assert_eq!(extracted.imports[0].module_spec, "common/money.proto");
        assert_eq!(extracted.imports[1].module_spec, "common/types.proto");
        assert_eq!(extracted.re_exports.len(), 1);
        assert_eq!(
            extracted.re_exports[0].source_module_spec,
            "common/types.proto"
        );
        assert!(extracted.re_exports[0].is_wildcard);

        let svc = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "billing.v1.BillingService")
            .expect("BillingService TypeDefinition");
        assert_eq!(svc.kind, EntityKind::TypeDefinition);
        assert_eq!(svc.short_name, "BillingService");
        assert_eq!(
            svc.doc_summary.as_deref(),
            Some("BillingService handles payment charges and refunds.")
        );

        let charge_rpc = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "billing.v1.BillingService::Charge")
            .expect("Charge RPC Endpoint");
        assert_eq!(charge_rpc.kind, EntityKind::Endpoint);
        assert_eq!(charge_rpc.short_name, "Charge");
        assert_eq!(
            charge_rpc.enclosing_type.as_deref(),
            Some("billing.v1.BillingService")
        );
        assert_eq!(
            charge_rpc.doc_summary.as_deref(),
            Some("Charges a customer payment method for an order.")
        );
        assert_eq!(
            charge_rpc.signature,
            "rpc Charge(ChargeRequest) returns (ChargeResponse)"
        );
        assert!(charge_rpc.contracts.contains(&ContractRecord {
            key: "rpc:billing.v1.billingservice.charge".to_string(),
            polarity: ContractPolarity::Provider,
            http_method: None,
        }));
        assert!(charge_rpc.contracts.contains(&ContractRecord {
            key: "rpc:billingservice.charge".to_string(),
            polarity: ContractPolarity::Provider,
            http_method: None,
        }));
        assert!(charge_rpc.references.contains(&RawReference::SymbolRef {
            name: "ChargeRequest".to_string()
        }));
        assert!(charge_rpc.references.contains(&RawReference::SymbolRef {
            name: "ChargeResponse".to_string()
        }));

        let stream_rpc = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "billing.v1.BillingService::StreamLedger")
            .expect("StreamLedger RPC Endpoint");
        assert_eq!(
            stream_rpc.signature,
            "rpc StreamLedger(stream LedgerQuery) returns (stream LedgerEntry)"
        );

        let req_msg = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "billing.v1.ChargeRequest")
            .expect("ChargeRequest message");
        assert_eq!(req_msg.kind, EntityKind::TypeDefinition);
        assert_eq!(
            req_msg.doc_summary.as_deref(),
            Some("Request payload for Charge.")
        );
        assert!(
            req_msg
                .references
                .contains(&RawReference::QualifiedTypeRef {
                    base: "common.v1".to_string(),
                    member: "Money".to_string(),
                })
        );
        assert!(req_msg.references.contains(&RawReference::SymbolRef {
            name: "PaymentMethod".to_string(),
        }));
        assert!(req_msg.references.contains(&RawReference::SymbolRef {
            name: "billing.v1.ChargeRequest::LineItem".to_string(),
        }));

        let nested_item = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "billing.v1.ChargeRequest::LineItem")
            .expect("nested LineItem message");
        assert_eq!(
            nested_item.enclosing_type.as_deref(),
            Some("billing.v1.ChargeRequest")
        );
        assert_eq!(
            nested_item.doc_summary.as_deref(),
            Some("Nested line item inside ChargeRequest.")
        );

        let status_enum = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "billing.v1.ChargeStatus")
            .expect("ChargeStatus enum");
        assert_eq!(status_enum.kind, EntityKind::TypeDefinition);
        assert_eq!(
            status_enum.doc_summary.as_deref(),
            Some("Status of a charge attempt.")
        );
    }

    #[test]
    fn extracts_unprefixed_proto2_without_package_and_recovers_from_parse_errors() {
        let broken = r#"syntax = "proto2";

message BrokenMessage {
  required string id =

message HealthyMessage {
  optional int64 count = 1;
}

service HealthService {
  rpc Check(HealthyMessage) returns (HealthyMessage);
}
"#;

        let extracted = extract_protobuf_file("proto/broken.proto", broken);
        assert!(extracted.has_parse_error);
        assert!(
            extracted
                .entities
                .iter()
                .any(|e| e.qualified_name == "HealthyMessage"),
            "expected HealthyMessage to be recovered after syntax error"
        );
        let check_rpc = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "HealthService::Check")
            .expect("recovered HealthService::Check RPC");
        assert_eq!(check_rpc.contracts.len(), 1);
        assert_eq!(check_rpc.contracts[0].key, "rpc:healthservice.check");
    }

    #[test]
    fn extracts_polyglot_schema_seams_fixture_protos() {
        let proto_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../grafr-cli/tests/fixtures/polyglot_schema_seams/proto");
        let billing_src =
            std::fs::read_to_string(proto_dir.join("billing.proto")).expect("read billing.proto");
        let common_src =
            std::fs::read_to_string(proto_dir.join("common.proto")).expect("read common.proto");

        let common = extract_protobuf_file("proto/common.proto", &common_src);
        assert!(!common.has_parse_error);
        assert!(
            common
                .entities
                .iter()
                .any(|e| e.qualified_name == "common.v1.Money")
        );

        let billing = extract_protobuf_file("proto/billing.proto", &billing_src);
        assert!(!billing.has_parse_error);
        assert_eq!(billing.imports[0].module_spec, "common.proto");
        let charge = billing
            .entities
            .iter()
            .find(|e| e.qualified_name == "billing.v1.BillingService::Charge")
            .expect("BillingService::Charge RPC");
        assert!(
            charge
                .contracts
                .iter()
                .any(|c| c.key == "rpc:billing.v1.billingservice.charge")
        );
        assert!(
            charge
                .contracts
                .iter()
                .any(|c| c.key == "rpc:billingservice.charge")
        );
    }
}
