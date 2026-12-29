use std::collections::BTreeSet;
use std::path::Path;

use yaml_rust2::{Yaml, YamlLoader};

use crate::contracts::{compose_http_route, make_http_contract};
use crate::languages::{blake3_digest, clean_doc_summary, source_line_count};
use crate::model::{
    EntityKind, ExtractedEntity, ExtractedFile, FileKind, RawImport, RawReference, RoleSignal,
    Visibility,
};

const EXCLUDED_CONFIG_FILENAMES: &[&str] = &[
    "package.json",
    "package-lock.json",
    "composer.json",
    "tsconfig.json",
    "jsconfig.json",
    "compile_commands.json",
    "pnpm-workspace.yaml",
];

#[derive(Debug, Clone)]
enum SchemaDoc {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Array(Vec<SchemaDoc>),
    Map(Vec<(String, SchemaDoc)>),
}

impl SchemaDoc {
    fn as_map(&self) -> Option<&[(String, SchemaDoc)]> {
        match self {
            Self::Map(entries) => Some(entries),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[SchemaDoc]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn get(&self, key: &str) -> Option<&SchemaDoc> {
        self.as_map()?
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(SchemaDoc::as_str)
    }

    fn canonical_digest_string(&self) -> String {
        let mut out = String::new();
        self.write_canonical(&mut out);
        out
    }

    fn write_canonical(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Self::Num(n) => out.push_str(n),
            Self::Str(s) => {
                out.push('"');
                out.push_str(s);
                out.push('"');
            }
            Self::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_canonical(out);
                }
                out.push(']');
            }
            Self::Map(entries) => {
                let mut sorted: Vec<(&String, &SchemaDoc)> =
                    entries.iter().map(|(k, v)| (k, v)).collect();
                sorted.sort_by(|a, b| a.0.cmp(b.0));
                out.push('{');
                for (i, (k, v)) in sorted.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push('"');
                    out.push_str(k);
                    out.push_str("\":");
                    v.write_canonical(out);
                }
                out.push('}');
            }
        }
    }
}

/// Strictly detects whether `path` + `content` is an OpenAPI 3.x or Swagger 2.0 document.
///
/// Only `.yaml`, `.yml`, and `.json` files declaring a top-level `openapi` (`3.x`) or `swagger`
/// (`2.x`) version scalar are accepted so `tsconfig.json`, `package.json`, `composer.json`,
/// GitHub workflows, and arbitrary config files are never misclassified.
pub fn is_openapi_document(path: &Path, content: &str) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    let ext_lower = ext.to_ascii_lowercase();
    if !matches!(ext_lower.as_str(), "yaml" | "yml" | "json") {
        return false;
    }

    if let Some(file_name) = path.file_name().and_then(|s| s.to_str()) {
        let lower_name = file_name.to_ascii_lowercase();
        if EXCLUDED_CONFIG_FILENAMES.contains(&lower_name.as_str())
            || (lower_name.starts_with("tsconfig.") && lower_name.ends_with(".json"))
            || (lower_name.starts_with("jsconfig.") && lower_name.ends_with(".json"))
        {
            return false;
        }
    }

    let norm_path = path.to_string_lossy().replace('\\', "/");
    if norm_path.contains("/.github/workflows/")
        || norm_path.starts_with(".github/workflows/")
        || norm_path.contains("/.grafr/")
        || norm_path.starts_with(".grafr/")
    {
        return false;
    }

    if !content.contains("openapi") && !content.contains("swagger") {
        return false;
    }

    if ext_lower == "json" {
        let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(content)
        else {
            return false;
        };
        return is_valid_openapi_version_str(map.get("openapi").and_then(|v| v.as_str()), "3")
            || is_valid_openapi_version_str(map.get("swagger").and_then(|v| v.as_str()), "2");
    }

    let Ok(docs) = YamlLoader::load_from_str(content) else {
        return false;
    };
    let Some(Yaml::Hash(map)) = docs.first() else {
        return false;
    };
    let openapi_val = map.get(&Yaml::String("openapi".to_string()));
    let swagger_val = map.get(&Yaml::String("swagger".to_string()));

    yaml_version_matches(openapi_val, "3") || yaml_version_matches(swagger_val, "2")
}

fn yaml_version_matches(val: Option<&Yaml>, expected_major: &str) -> bool {
    match val {
        Some(Yaml::String(s)) | Some(Yaml::Real(s)) => {
            is_valid_openapi_version_str(Some(s.as_str()), expected_major)
        }
        _ => false,
    }
}

fn is_valid_openapi_version_str(val: Option<&str>, expected_major: &str) -> bool {
    let Some(raw) = val else {
        return false;
    };
    let trimmed = raw.trim();
    trimmed == expected_major || trimmed.starts_with(&format!("{expected_major}."))
}

pub fn extract_openapi_file(repo_rel_path: &str, source: &str) -> ExtractedFile {
    let is_test_file = crate::walk::is_test_or_fixture_path(repo_rel_path);
    let line_count = source_line_count(source);

    let doc = match parse_schema_doc(repo_rel_path, source) {
        Some(doc) if doc.as_map().is_some() => doc,
        _ => {
            return ExtractedFile {
                repo_rel_path: repo_rel_path.to_string(),
                kind: FileKind::OpenApi,
                has_parse_error: true,
                is_test_file,
                module_signature: format!("module {repo_rel_path}"),
                module_body_digest: blake3_digest(source.trim()),
                module_doc_summary: None,
                line_count,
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
        }
    };

    let module_doc_summary = extract_info_summary(&doc);
    let base_prefix = extract_base_path_prefix(&doc);

    let mut imports: Vec<RawImport> = Vec::new();
    let mut entities: Vec<ExtractedEntity> = Vec::new();
    let mut used_endpoint_qnames = BTreeSet::new();

    if let Some(paths_entries) = doc.get("paths").and_then(SchemaDoc::as_map) {
        let paths_search_start = find_section_line(source, "paths", 1);
        for (raw_route, path_item) in paths_entries {
            if !raw_route.starts_with('/') {
                continue;
            }
            let Some(op_entries) = path_item.as_map() else {
                continue;
            };
            let route_line = find_key_line_from(source, raw_route, paths_search_start);
            let effective_route = compose_route_with_prefix(base_prefix.as_deref(), raw_route);

            let mut path_item_refs = Vec::new();
            if let Some(params) = path_item.get("parameters") {
                collect_schema_refs(params, &mut path_item_refs, &mut imports);
            }

            for (raw_method, op_doc) in op_entries {
                let method_lower = raw_method.to_ascii_lowercase();
                if !matches!(
                    method_lower.as_str(),
                    "get" | "post" | "put" | "delete" | "patch" | "head" | "options" | "trace"
                ) {
                    continue;
                }
                let method_upper = method_lower.to_ascii_uppercase();
                let base_qname = op_doc
                    .get_str("operationId")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("{method_upper} {effective_route}"));

                let qualified_name =
                    disambiguate_qname(&base_qname, &effective_route, &mut used_endpoint_qnames);
                let short_name = qualified_name.clone();

                let mut references = path_item_refs.clone();
                collect_schema_refs(op_doc, &mut references, &mut imports);
                dedup_references(&mut references);

                let mut contracts = Vec::new();
                if let Some(contract) = make_http_contract(
                    Some(&method_upper),
                    &effective_route,
                    crate::model::ContractPolarity::Provider,
                ) {
                    contracts.push(contract);
                }

                let start_line = find_key_line_from(source, raw_method, route_line);
                let doc_summary = extract_operation_summary(op_doc);
                let signature = format!("{method_upper} {effective_route}");
                let body_digest = blake3_digest(&op_doc.canonical_digest_string());

                entities.push(ExtractedEntity {
                    qualified_name,
                    short_name,
                    enclosing_type: None,
                    kind: EntityKind::Endpoint,
                    visibility: Visibility::Public,
                    signature,
                    body_digest,
                    start_line,
                    end_line: start_line,
                    doc_summary,
                    references,
                    local_var_types: Vec::new(),
                    role_signals: vec![RoleSignal::HttpEndpoint],
                    contracts,
                    inheritances: Vec::new(),
                    is_test_entity: false,
                });
            }
        }
    }

    // Extract schemas from OpenAPI 3.x `components.schemas` and Swagger 2.0 `definitions`.
    let mut seen_schemas = BTreeSet::new();
    if let Some(schemas) = doc
        .get("components")
        .and_then(|c| c.get("schemas"))
        .and_then(SchemaDoc::as_map)
    {
        let schemas_start = find_section_line(source, "schemas", 1);
        collect_schema_entities(
            schemas,
            source,
            schemas_start,
            &mut seen_schemas,
            &mut imports,
            &mut entities,
        );
    }

    if let Some(definitions) = doc.get("definitions").and_then(SchemaDoc::as_map) {
        let defs_start = find_section_line(source, "definitions", 1);
        collect_schema_entities(
            definitions,
            source,
            defs_start,
            &mut seen_schemas,
            &mut imports,
            &mut entities,
        );
    }

    dedup_imports(&mut imports);

    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::OpenApi,
        has_parse_error: false,
        is_test_file,
        module_signature: format!("module {repo_rel_path}"),
        module_body_digest: blake3_digest(&doc.canonical_digest_string()),
        module_doc_summary,
        line_count,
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

fn collect_schema_entities(
    entries: &[(String, SchemaDoc)],
    source: &str,
    section_start_line: u32,
    seen_schemas: &mut BTreeSet<String>,
    imports: &mut Vec<RawImport>,
    entities: &mut Vec<ExtractedEntity>,
) {
    for (name, schema_doc) in entries {
        let clean_name = name.trim();
        if clean_name.is_empty() || !seen_schemas.insert(clean_name.to_string()) {
            continue;
        }

        let mut references = Vec::new();
        collect_schema_refs(schema_doc, &mut references, imports);
        references.retain(
            |r| !matches!(r, RawReference::SymbolRef { name: target } if target == clean_name),
        );
        dedup_references(&mut references);

        let schema_kind = describe_schema_type(schema_doc);
        let signature = match schema_kind {
            Some(k) => format!("schema {clean_name}: {k}"),
            None => format!("schema {clean_name}"),
        };
        let doc_summary = extract_schema_summary(schema_doc);
        let start_line = find_key_line_from(source, clean_name, section_start_line);

        entities.push(ExtractedEntity {
            qualified_name: clean_name.to_string(),
            short_name: clean_name.to_string(),
            enclosing_type: None,
            kind: EntityKind::TypeDefinition,
            visibility: Visibility::Public,
            signature,
            body_digest: blake3_digest(&schema_doc.canonical_digest_string()),
            start_line,
            end_line: start_line,
            doc_summary,
            references,
            local_var_types: Vec::new(),
            role_signals: Vec::new(),
            contracts: Vec::new(),
            inheritances: Vec::new(),
            is_test_entity: false,
        });
    }
}

fn parse_schema_doc(repo_rel_path: &str, source: &str) -> Option<SchemaDoc> {
    let lower_path = repo_rel_path.to_ascii_lowercase();
    let trimmed = source.trim_start();
    if lower_path.ends_with(".json") || trimmed.starts_with('{') {
        let val = serde_json::from_str::<serde_json::Value>(source).ok()?;
        return Some(json_to_schema_doc(&val));
    }
    let docs = YamlLoader::load_from_str(source).ok()?;
    let root = docs.first()?;
    Some(yaml_to_schema_doc(root))
}

fn json_to_schema_doc(val: &serde_json::Value) -> SchemaDoc {
    match val {
        serde_json::Value::Null => SchemaDoc::Null,
        serde_json::Value::Bool(b) => SchemaDoc::Bool(*b),
        serde_json::Value::Number(n) => SchemaDoc::Num(n.to_string()),
        serde_json::Value::String(s) => SchemaDoc::Str(s.clone()),
        serde_json::Value::Array(arr) => {
            SchemaDoc::Array(arr.iter().map(json_to_schema_doc).collect())
        }
        serde_json::Value::Object(obj) => SchemaDoc::Map(
            obj.iter()
                .map(|(k, v)| (k.clone(), json_to_schema_doc(v)))
                .collect(),
        ),
    }
}

fn yaml_to_schema_doc(val: &Yaml) -> SchemaDoc {
    match val {
        Yaml::Null | Yaml::BadValue | Yaml::Alias(_) => SchemaDoc::Null,
        Yaml::Boolean(b) => SchemaDoc::Bool(*b),
        Yaml::Integer(i) => SchemaDoc::Num(i.to_string()),
        Yaml::Real(r) => SchemaDoc::Num(r.clone()),
        Yaml::String(s) => SchemaDoc::Str(s.clone()),
        Yaml::Array(arr) => SchemaDoc::Array(arr.iter().map(yaml_to_schema_doc).collect()),
        Yaml::Hash(map) => {
            let mut entries = Vec::with_capacity(map.len());
            for (k, v) in map {
                if let Some(key_str) = yaml_key_to_string(k) {
                    entries.push((key_str, yaml_to_schema_doc(v)));
                }
            }
            SchemaDoc::Map(entries)
        }
    }
}

fn yaml_key_to_string(k: &Yaml) -> Option<String> {
    match k {
        Yaml::String(s) => Some(s.clone()),
        Yaml::Integer(i) => Some(i.to_string()),
        Yaml::Real(r) => Some(r.clone()),
        Yaml::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

fn extract_info_summary(doc: &SchemaDoc) -> Option<String> {
    let info = doc.get("info")?;
    let title = info
        .get_str("title")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let desc = info
        .get_str("description")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    combine_title_and_desc(title, desc)
}

fn extract_operation_summary(op_doc: &SchemaDoc) -> Option<String> {
    let summary = op_doc
        .get_str("summary")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let desc = op_doc
        .get_str("description")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    combine_title_and_desc(summary, desc)
}

fn extract_schema_summary(schema_doc: &SchemaDoc) -> Option<String> {
    let title = schema_doc
        .get_str("title")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let desc = schema_doc
        .get_str("description")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    combine_title_and_desc(title, desc)
}

fn combine_title_and_desc(first: Option<&str>, second: Option<&str>) -> Option<String> {
    match (first, second) {
        (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => clean_doc_summary(a),
        (Some(a), Some(b)) => clean_doc_summary(&format!("{a} — {b}")),
        (Some(a), None) => clean_doc_summary(a),
        (None, Some(b)) => clean_doc_summary(b),
        (None, None) => None,
    }
}

fn extract_base_path_prefix(doc: &SchemaDoc) -> Option<String> {
    if let Some(bp) = doc.get_str("basePath").map(str::trim)
        && !bp.is_empty()
        && bp != "/"
    {
        return Some(bp.to_string());
    }
    if let Some(servers) = doc.get("servers").and_then(SchemaDoc::as_array)
        && let Some(first) = servers.first()
        && let Some(url) = first.get_str("url").map(str::trim)
        && url.starts_with('/')
        && url != "/"
    {
        return Some(url.to_string());
    }
    None
}

fn compose_route_with_prefix(prefix: Option<&str>, route: &str) -> String {
    let Some(p) = prefix else {
        return route.to_string();
    };
    let norm_p = p.trim_end_matches('/');
    if norm_p.is_empty() || route == norm_p || route.starts_with(&format!("{norm_p}/")) {
        return route.to_string();
    }
    compose_http_route(norm_p, route)
}

fn describe_schema_type(schema: &SchemaDoc) -> Option<&'static str> {
    if let Some(t) = schema.get_str("type") {
        return match t {
            "object" => Some("object"),
            "array" => Some("array"),
            "string" => {
                if schema.get("enum").is_some() {
                    Some("enum")
                } else {
                    Some("string")
                }
            }
            "integer" => Some("integer"),
            "number" => Some("number"),
            "boolean" => Some("boolean"),
            _ => None,
        };
    }
    if schema.get("properties").is_some() {
        return Some("object");
    }
    if schema.get("allOf").is_some() {
        return Some("allOf");
    }
    if schema.get("oneOf").is_some() {
        return Some("oneOf");
    }
    if schema.get("anyOf").is_some() {
        return Some("anyOf");
    }
    if schema.get("enum").is_some() {
        return Some("enum");
    }
    None
}

fn collect_schema_refs(
    node: &SchemaDoc,
    references: &mut Vec<RawReference>,
    imports: &mut Vec<RawImport>,
) {
    match node {
        SchemaDoc::Array(items) => {
            for item in items {
                collect_schema_refs(item, references, imports);
            }
        }
        SchemaDoc::Map(entries) => {
            for (k, v) in entries {
                if k == "$ref"
                    && let Some(ref_str) = v.as_str()
                {
                    record_openapi_ref(ref_str, references, imports);
                } else {
                    collect_schema_refs(v, references, imports);
                }
            }
        }
        _ => {}
    }
}

fn record_openapi_ref(
    raw_ref: &str,
    references: &mut Vec<RawReference>,
    imports: &mut Vec<RawImport>,
) {
    let trimmed = raw_ref.trim();
    if trimmed.is_empty() || trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return;
    }

    if let Some(fragment) = trimmed.strip_prefix('#') {
        if let Some(target) = extract_schema_name_from_pointer(fragment) {
            references.push(RawReference::SymbolRef { name: target });
        }
        return;
    }

    let (file_part, fragment_opt) = match trimmed.split_once('#') {
        Some((f, frag)) => (f.trim(), Some(frag)),
        None => (trimmed, None),
    };
    if file_part.is_empty() {
        return;
    }

    let target_sym = fragment_opt.and_then(extract_schema_name_from_pointer);
    if let Some(ref sym) = target_sym {
        imports.push(RawImport {
            module_spec: file_part.to_string(),
            relative_level: 0,
            imported_symbol: Some(sym.clone()),
            local_alias: sym.clone(),
        });
        references.push(RawReference::SymbolRef { name: sym.clone() });
    } else {
        imports.push(RawImport {
            module_spec: file_part.to_string(),
            relative_level: 0,
            imported_symbol: None,
            local_alias: String::new(),
        });
    }
}

fn extract_schema_name_from_pointer(fragment: &str) -> Option<String> {
    let clean = fragment.trim_start_matches('/');
    for prefix in [
        "components/schemas/",
        "definitions/",
        "$defs/",
        "components/requestBodies/",
        "components/responses/",
        "components/parameters/",
    ] {
        if let Some(rest) = clean.strip_prefix(prefix) {
            let name = rest.split('/').next().unwrap_or("").trim();
            if !name.is_empty() {
                return Some(unescape_json_pointer(name));
            }
        }
    }
    None
}

fn unescape_json_pointer(segment: &str) -> String {
    segment.replace("~1", "/").replace("~0", "~")
}

fn disambiguate_qname(
    base_qname: &str,
    route_hint: &str,
    used_qnames: &mut BTreeSet<String>,
) -> String {
    if used_qnames.insert(base_qname.to_string()) {
        return base_qname.to_string();
    }
    let with_hint = format!("{base_qname} ({route_hint})");
    if used_qnames.insert(with_hint.clone()) {
        return with_hint;
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{base_qname}#{suffix}");
        if used_qnames.insert(candidate.clone()) {
            return candidate;
        }
        suffix += 1;
    }
}

fn find_section_line(source: &str, key: &str, start_line: u32) -> u32 {
    find_key_line_from(source, key, start_line)
}

fn find_key_line_from(source: &str, key: &str, start_line: u32) -> u32 {
    let start_idx = usize::try_from(start_line.saturating_sub(1)).unwrap_or(0);
    let quoted_double = format!("\"{key}\"");
    let quoted_single = format!("'{key}'");
    let yaml_plain = format!("{key}:");

    for (offset, line) in source.lines().enumerate().skip(start_idx) {
        let t = line.trim_start();
        if t.starts_with(&yaml_plain)
            || t.starts_with(&quoted_double)
            || t.starts_with(&quoted_single)
        {
            return u32::try_from(offset + 1).unwrap_or(u32::MAX).max(1);
        }
    }
    start_line.max(1)
}

fn dedup_references(refs: &mut Vec<RawReference>) {
    let mut out = Vec::with_capacity(refs.len());
    for r in refs.drain(..) {
        if !out.contains(&r) {
            out.push(r);
        }
    }
    *refs = out;
}

fn dedup_imports(imports: &mut Vec<RawImport>) {
    let mut seen = BTreeSet::new();
    imports.retain(|imp| seen.insert((imp.module_spec.clone(), imp.imported_symbol.clone())));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ContractPolarity;

    #[test]
    fn sniffer_accepts_openapi_and_swagger_rejects_configs_and_workflows() {
        assert!(is_openapi_document(
            Path::new("specs/orders.openapi.yaml"),
            "openapi: 3.0.3\ninfo:\n  title: Orders API\n  version: 1.0.0\npaths: {}\n"
        ));
        assert!(is_openapi_document(
            Path::new("specs/orders.yml"),
            "openapi: \"3.1.0\"\ninfo:\n  title: Orders API\npaths: {}\n"
        ));
        assert!(is_openapi_document(
            Path::new("specs/legacy-swagger.yaml"),
            "swagger: 2.0\ninfo:\n  title: Legacy API\npaths: {}\n"
        ));
        assert!(is_openapi_document(
            Path::new("specs/orders.json"),
            r#"{"openapi":"3.0.1","info":{"title":"Orders"},"paths":{}}"#
        ));

        // Must NEVER misclassify configs, manifests, workflows, or nested keys!
        assert!(!is_openapi_document(
            Path::new("tsconfig.json"),
            r#"{"compilerOptions":{"target":"ES2022"},"openapi":"3.0.0"}"#
        ));
        assert!(!is_openapi_document(
            Path::new("package.json"),
            r#"{"name":"web","openapi":"3.0.0"}"#
        ));
        assert!(!is_openapi_document(
            Path::new("composer.json"),
            r#"{"name":"acme/app","openapi":"3.0.0"}"#
        ));
        assert!(!is_openapi_document(
            Path::new("package-lock.json"),
            r#"{"name":"web","lockfileVersion":3}"#
        ));
        assert!(!is_openapi_document(
            Path::new(".github/workflows/ci.yml"),
            "name: CI\non: [push]\njobs:\n  test:\n    runs-on: ubuntu-latest\n"
        ));
        assert!(!is_openapi_document(
            Path::new("config/swagger.json"),
            r#"{"swagger":{"enabled":true,"path":"/docs"}}"#
        ));
        assert!(!is_openapi_document(
            Path::new("config/nested.yaml"),
            "service:\n  openapi: \"3.0.0\"\n"
        ));
        assert!(!is_openapi_document(
            Path::new("README.md"),
            "openapi: 3.0.3\n"
        ));
    }

    #[test]
    fn extracts_openapi3_yaml_endpoints_schemas_refs_and_doc_summaries() {
        let yaml = r#"openapi: 3.0.3
info:
  title: Orders Gateway API
  description: Handles order intake and checkout orchestration.
  version: 1.0.0
paths:
  /api/v1/orders:
    post:
      operationId: createOrder
      summary: Create an order
      description: Validates line items and triggers billing.
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/CreateOrderRequest'
      responses:
        '201':
          description: Created
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/OrderResponse'
  /api/v1/orders/{orderId}:
    get:
      summary: Fetch order by ID
      responses:
        '200':
          description: Order found
components:
  schemas:
    CreateOrderRequest:
      type: object
      description: Payload submitted by the web frontend.
      properties:
        amount:
          $ref: '#/components/schemas/Money'
        externalRef:
          $ref: './common.yaml#/components/schemas/TraceContext'
    OrderResponse:
      type: object
      properties:
        total:
          $ref: '#/components/schemas/Money'
    Money:
      type: object
      description: Monetary amount in minor units.
      properties:
        currency:
          type: string
        cents:
          type: integer
"#;

        let extracted = extract_openapi_file("specs/orders.openapi.yaml", yaml);
        assert!(!extracted.has_parse_error);
        assert_eq!(extracted.kind, FileKind::OpenApi);
        assert_eq!(extracted.kind.language_tag(), "openapi");
        assert_eq!(
            extracted.module_doc_summary.as_deref(),
            Some("Orders Gateway API — Handles order intake and checkout orchestration.")
        );

        let create_ep = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "createOrder")
            .expect("createOrder endpoint");
        assert_eq!(create_ep.kind, EntityKind::Endpoint);
        assert_eq!(create_ep.signature, "POST /api/v1/orders");
        assert_eq!(
            create_ep.doc_summary.as_deref(),
            Some("Create an order — Validates line items and triggers billing.")
        );
        assert_eq!(create_ep.contracts.len(), 1);
        assert_eq!(create_ep.contracts[0].key, "http:POST:/api/v1/orders");
        assert_eq!(create_ep.contracts[0].polarity, ContractPolarity::Provider);
        assert_eq!(create_ep.contracts[0].http_method.as_deref(), Some("POST"));
        assert!(create_ep.references.contains(&RawReference::SymbolRef {
            name: "CreateOrderRequest".to_string()
        }));
        assert!(create_ep.references.contains(&RawReference::SymbolRef {
            name: "OrderResponse".to_string()
        }));

        let get_ep = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "GET /api/v1/orders/{orderId}")
            .expect("GET endpoint without operationId");
        assert_eq!(get_ep.kind, EntityKind::Endpoint);
        assert_eq!(get_ep.contracts[0].key, "http:GET:/api/v1/orders/{}");
        assert_eq!(get_ep.doc_summary.as_deref(), Some("Fetch order by ID"));

        let req_schema = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "CreateOrderRequest")
            .expect("CreateOrderRequest schema");
        assert_eq!(req_schema.kind, EntityKind::TypeDefinition);
        assert_eq!(
            req_schema.doc_summary.as_deref(),
            Some("Payload submitted by the web frontend.")
        );
        assert!(req_schema.references.contains(&RawReference::SymbolRef {
            name: "Money".to_string()
        }));
        assert!(req_schema.references.contains(&RawReference::SymbolRef {
            name: "TraceContext".to_string()
        }));

        assert!(extracted.imports.iter().any(|imp| {
            imp.module_spec == "./common.yaml"
                && imp.imported_symbol.as_deref() == Some("TraceContext")
        }));
    }

    #[test]
    fn extracts_swagger2_json_with_base_path_and_definitions() {
        let json = r##"{
  "swagger": "2.0",
  "info": {
    "title": "Legacy Billing",
    "version": "2.0"
  },
  "basePath": "/api/v1",
  "paths": {
    "/invoices/{id}": {
      "delete": {
        "operationId": "voidInvoice",
        "summary": "Void an invoice",
        "responses": {
          "200": {
            "description": "OK",
            "schema": {
              "$ref": "#/definitions/Invoice"
            }
          }
        }
      }
    }
  },
  "definitions": {
    "Invoice": {
      "type": "object",
      "description": "Invoice record.",
      "properties": {
        "customer": {
          "$ref": "#/definitions/Customer"
        }
      }
    },
    "Customer": {
      "type": "object"
    }
  }
}"##;

        let extracted = extract_openapi_file("specs/legacy.json", json);
        assert!(!extracted.has_parse_error);
        assert_eq!(
            extracted.module_doc_summary.as_deref(),
            Some("Legacy Billing")
        );

        let ep = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "voidInvoice")
            .expect("voidInvoice endpoint");
        assert_eq!(ep.contracts[0].key, "http:DELETE:/api/v1/invoices/{}");
        assert!(ep.references.contains(&RawReference::SymbolRef {
            name: "Invoice".to_string()
        }));

        let invoice = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "Invoice")
            .expect("Invoice definition");
        assert_eq!(invoice.kind, EntityKind::TypeDefinition);
        assert!(invoice.references.contains(&RawReference::SymbolRef {
            name: "Customer".to_string()
        }));
    }

    #[test]
    fn invalid_yaml_sets_has_parse_error_cleanly() {
        let extracted = extract_openapi_file("specs/broken.yaml", "openapi: [\nunclosed");
        assert!(extracted.has_parse_error);
        assert_eq!(extracted.kind, FileKind::OpenApi);
        assert!(extracted.entities.is_empty());
    }

    #[test]
    fn extracts_polyglot_schema_seams_fixture_openapi_spec() {
        let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../grafr-cli/tests/fixtures/polyglot_schema_seams/specs/orders.openapi.yaml");
        let content = std::fs::read_to_string(&fixture_path).expect("read fixture openapi yaml");
        assert!(is_openapi_document(&fixture_path, &content));

        let extracted = extract_openapi_file("specs/orders.openapi.yaml", &content);
        assert!(!extracted.has_parse_error);
        let create_ep = extracted
            .entities
            .iter()
            .find(|e| e.qualified_name == "createOrder")
            .expect("createOrder endpoint");
        assert_eq!(create_ep.contracts[0].key, "http:POST:/api/v1/orders");
        assert_eq!(create_ep.contracts[0].polarity, ContractPolarity::Provider);
    }
}
