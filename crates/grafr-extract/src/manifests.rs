use std::collections::BTreeMap;

use crate::languages::{blake3_digest, source_line_count};
use crate::model::{ExtractedFile, FileKind, ManifestInfo, RawImport, TsConfigInfo};

pub fn extract_manifest(repo_rel_path: &str, kind: FileKind, source: &str) -> ExtractedFile {
    let mut ts_config = None;
    let (has_parse_error, manifest, imports) = match kind {
        FileKind::CargoToml => parse_cargo_toml(source),
        FileKind::PackageJson => {
            let (err, info) = parse_package_json(source);
            (err, info, Vec::new())
        }
        FileKind::PyprojectToml => {
            let (err, info) = parse_pyproject_toml(source);
            (err, info, Vec::new())
        }
        FileKind::TsConfig | FileKind::JsConfig => {
            let (err, cfg) = parse_tsconfig_json(source);
            ts_config = cfg;
            (err, None, Vec::new())
        }
        FileKind::PnpmWorkspace => {
            let (err, info) = parse_pnpm_workspace(source);
            (err, info, Vec::new())
        }
        FileKind::GoMod => return crate::languages::go::parse_go_mod(repo_rel_path, source),
        FileKind::GoWork => return crate::languages::go::parse_go_work(repo_rel_path, source),
        FileKind::PomXml => return crate::languages::java::parse_pom_xml(repo_rel_path, source),
        FileKind::Gradle => return crate::languages::java::parse_gradle(repo_rel_path, source),
        FileKind::Csproj => crate::languages::csharp::parse_csproj(source),
        FileKind::DirectoryPackagesProps => {
            let (err, info) = crate::languages::csharp::parse_directory_packages_props(source);
            (err, info, Vec::new())
        }
        FileKind::Sln => {
            let (err, info) = crate::languages::csharp::parse_sln(source);
            (err, info, Vec::new())
        }
        FileKind::ComposerJson => {
            let (err, info) = crate::languages::php::parse_composer_json(source);
            (err, info, Vec::new())
        }
        FileKind::Gemfile => {
            let (err, info) = crate::languages::ruby::parse_gemfile(source);
            (err, info, Vec::new())
        }
        FileKind::Gemspec => {
            let (err, info) = crate::languages::ruby::parse_gemspec(source);
            (err, info, Vec::new())
        }
        FileKind::CMakeLists => {
            return crate::resolve::c_cpp::extract_cmake_manifest(repo_rel_path, source);
        }
        FileKind::CompileCommands => {
            return crate::resolve::c_cpp::extract_compile_commands_manifest(repo_rel_path, source);
        }
        _ => (false, None, Vec::new()),
    };

    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind,
        has_parse_error,
        is_test_file: false,
        module_signature: format!("manifest {repo_rel_path}"),
        module_body_digest: blake3_digest(source.trim()),
        module_doc_summary: None,
        line_count: source_line_count(source),
        imports,
        re_exports: Vec::new(),
        inheritances: Vec::new(),
        top_level_references: Vec::new(),
        entities: Vec::new(),
        manifest,
        ts_config,
        python_all: None,
        router_mounts: Vec::new(),
    }
}

fn parse_cargo_toml(source: &str) -> (bool, Option<ManifestInfo>, Vec<RawImport>) {
    let Ok(doc) = toml::from_str::<toml::Value>(source) else {
        return (true, None, Vec::new());
    };

    let package_name = doc
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str)
        .map(ToOwned::to_owned);

    let mut deps = Vec::new();
    let mut path_deps = Vec::new();
    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
        collect_cargo_dep_table(doc.get(section), &mut deps, &mut path_deps);
    }
    if let Some(ws) = doc.get("workspace") {
        collect_cargo_dep_table(ws.get("dependencies"), &mut deps, &mut path_deps);
    }
    deps.sort();
    deps.dedup();

    (
        false,
        Some(ManifestInfo {
            ecosystem: "cargo".to_string(),
            package_name,
            external_packages: deps,
            ..ManifestInfo::default()
        }),
        path_deps,
    )
}

fn collect_cargo_dep_table(
    section: Option<&toml::Value>,
    out: &mut Vec<String>,
    path_deps: &mut Vec<RawImport>,
) {
    let Some(table) = section.and_then(toml::Value::as_table) else {
        return;
    };
    for (name, spec) in table {
        if let Some(spec_tbl) = spec.as_table() {
            if let Some(path_val) = spec_tbl.get("path").and_then(toml::Value::as_str) {
                let pkg_alias = spec_tbl
                    .get("package")
                    .and_then(toml::Value::as_str)
                    .map(ToOwned::to_owned);
                path_deps.push(RawImport {
                    module_spec: name.clone(),
                    relative_level: 0,
                    imported_symbol: pkg_alias,
                    local_alias: path_val.to_string(),
                });
                continue;
            }
            if let Some(pkg) = spec_tbl.get("package").and_then(toml::Value::as_str) {
                out.push(pkg.to_string());
                continue;
            }
        }
        out.push(name.clone());
    }
}

fn parse_package_json(source: &str) -> (bool, Option<ManifestInfo>) {
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(source) else {
        return (true, None);
    };

    let package_name = doc
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned);

    let mut deps = Vec::new();
    for section in ["dependencies", "devDependencies", "peerDependencies"] {
        if let Some(obj) = doc.get(section).and_then(serde_json::Value::as_object) {
            for (pkg, ver) in obj {
                let ver_str = ver.as_str().unwrap_or("");
                if ver_str.starts_with("workspace:") || ver_str.starts_with("file:") {
                    continue;
                }
                deps.push(pkg.clone());
            }
        }
    }
    deps.sort();
    deps.dedup();

    let mut exports = BTreeMap::new();
    if let Some(exp_val) = doc.get("exports") {
        collect_package_exports(exp_val, &mut exports);
    }
    if !exports.contains_key(".") {
        let mut fallback_targets = Vec::new();
        for key in ["source", "types", "module", "main"] {
            if let Some(val) = doc.get(key).and_then(serde_json::Value::as_str) {
                let trimmed = val.trim();
                if !trimmed.is_empty() && !fallback_targets.contains(&trimmed.to_string()) {
                    fallback_targets.push(trimmed.to_string());
                }
            }
        }
        if !fallback_targets.is_empty() {
            exports.insert(".".to_string(), fallback_targets);
        }
    }

    let mut workspace_globs = Vec::new();
    if let Some(ws_val) = doc.get("workspaces") {
        match ws_val {
            serde_json::Value::Array(arr) => {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            workspace_globs.push(trimmed.to_string());
                        }
                    }
                }
            }
            serde_json::Value::Object(obj) => {
                if let Some(arr) = obj.get("packages").and_then(serde_json::Value::as_array) {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            let trimmed = s.trim();
                            if !trimmed.is_empty() {
                                workspace_globs.push(trimmed.to_string());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    (
        false,
        Some(ManifestInfo {
            ecosystem: "npm".to_string(),
            package_name,
            external_packages: deps,
            exports,
            workspace_globs,
            ..ManifestInfo::default()
        }),
    )
}

fn collect_package_exports(val: &serde_json::Value, out: &mut BTreeMap<String, Vec<String>>) {
    match val {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.insert(".".to_string(), vec![trimmed.to_string()]);
            }
        }
        serde_json::Value::Object(map) => {
            let is_subpath_map = map.keys().any(|k| k.starts_with('.'));
            if is_subpath_map {
                for (subpath, target_val) in map {
                    if !subpath.starts_with('.') {
                        continue;
                    }
                    let mut targets = Vec::new();
                    collect_export_condition_targets(target_val, &mut targets);
                    if !targets.is_empty() {
                        out.insert(subpath.clone(), targets);
                    }
                }
            } else {
                let mut targets = Vec::new();
                collect_export_condition_targets(val, &mut targets);
                if !targets.is_empty() {
                    out.insert(".".to_string(), targets);
                }
            }
        }
        _ => {}
    }
}

fn collect_export_condition_targets(val: &serde_json::Value, out: &mut Vec<String>) {
    match val {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() && !out.contains(&trimmed.to_string()) {
                out.push(trimmed.to_string());
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                collect_export_condition_targets(item, out);
            }
        }
        serde_json::Value::Object(obj) => {
            for key in ["source", "types", "import", "module", "default", "require"] {
                if let Some(sub) = obj.get(key) {
                    collect_export_condition_targets(sub, out);
                }
            }
            for (key, sub) in obj {
                if !matches!(
                    key.as_str(),
                    "source" | "types" | "import" | "module" | "default" | "require"
                ) {
                    collect_export_condition_targets(sub, out);
                }
            }
        }
        _ => {}
    }
}

fn parse_tsconfig_json(source: &str) -> (bool, Option<TsConfigInfo>) {
    let cleaned = strip_jsonc_comments_and_trailing_commas(source);
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(&cleaned) else {
        return (true, None);
    };

    let extends = match doc.get("extends") {
        Some(serde_json::Value::String(s)) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Some(serde_json::Value::Array(arr)) => arr
            .first()
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        _ => None,
    };

    let mut base_url = None;
    let mut paths = BTreeMap::new();
    if let Some(opts) = doc
        .get("compilerOptions")
        .and_then(serde_json::Value::as_object)
    {
        base_url = opts
            .get("baseUrl")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        if let Some(paths_obj) = opts.get("paths").and_then(serde_json::Value::as_object) {
            for (alias, targets_val) in paths_obj {
                if let Some(arr) = targets_val.as_array() {
                    let targets: Vec<String> = arr
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .collect();
                    if !targets.is_empty() {
                        paths.insert(alias.clone(), targets);
                    }
                }
            }
        }
    }

    let mut references = Vec::new();
    if let Some(arr) = doc.get("references").and_then(serde_json::Value::as_array) {
        for item in arr {
            if let Some(p) = item.get("path").and_then(serde_json::Value::as_str) {
                let t = p.trim();
                if !t.is_empty() {
                    references.push(t.to_string());
                }
            }
        }
    }

    (
        false,
        Some(TsConfigInfo {
            base_url,
            paths,
            extends,
            references,
        }),
    )
}

fn strip_jsonc_comments_and_trailing_commas(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut no_comments = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_str = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' && i + 1 < bytes.len() {
                no_comments.push(b as char);
                let next_ch = input[i + 1..].chars().next().unwrap_or(' ');
                no_comments.push(next_ch);
                i += 1 + next_ch.len_utf8();
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            let ch = input[i..].chars().next().unwrap_or(' ');
            no_comments.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'"' {
            in_str = true;
            no_comments.push('"');
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or(' ');
        no_comments.push(ch);
        i += ch.len_utf8();
    }

    // Remove trailing commas before `}` or `]` outside string literals.
    let nb = no_comments.as_bytes();
    let mut out = String::with_capacity(no_comments.len());
    let mut j = 0;
    let mut in_s = false;
    while j < nb.len() {
        let b = nb[j];
        if in_s {
            if b == b'\\' && j + 1 < nb.len() {
                out.push(b as char);
                let next_ch = no_comments[j + 1..].chars().next().unwrap_or(' ');
                out.push(next_ch);
                j += 1 + next_ch.len_utf8();
                continue;
            }
            if b == b'"' {
                in_s = false;
            }
            let ch = no_comments[j..].chars().next().unwrap_or(' ');
            out.push(ch);
            j += ch.len_utf8();
            continue;
        }
        if b == b'"' {
            in_s = true;
            out.push('"');
            j += 1;
            continue;
        }
        if b == b',' {
            let mut k = j + 1;
            while k < nb.len() && nb[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < nb.len() && matches!(nb[k], b'}' | b']') {
                j += 1;
                continue;
            }
        }
        let ch = no_comments[j..].chars().next().unwrap_or(' ');
        out.push(ch);
        j += ch.len_utf8();
    }
    out
}

fn parse_pnpm_workspace(source: &str) -> (bool, Option<ManifestInfo>) {
    let mut globs = Vec::new();
    let mut in_packages = false;

    for raw_line in source.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let line_no_comment = strip_yaml_inline_comment(trimmed);
        if line_no_comment.is_empty() {
            continue;
        }
        if let Some(rest) = line_no_comment.strip_prefix("packages:") {
            in_packages = true;
            let rest = rest.trim();
            if rest.starts_with('[') && rest.ends_with(']') {
                for item in rest[1..rest.len() - 1].split(',') {
                    let g = item.trim().trim_matches(|c| matches!(c, '"' | '\''));
                    if !g.is_empty() {
                        globs.push(g.to_string());
                    }
                }
                in_packages = false;
            }
            continue;
        }
        if in_packages {
            if let Some(item) = line_no_comment.strip_prefix('-') {
                let g = item.trim().trim_matches(|c| matches!(c, '"' | '\''));
                if !g.is_empty() {
                    globs.push(g.to_string());
                }
            } else if !raw_line.starts_with([' ', '\t']) && line_no_comment.contains(':') {
                in_packages = false;
            }
        }
    }

    (
        false,
        Some(ManifestInfo {
            ecosystem: "npm".to_string(),
            workspace_globs: globs,
            ..ManifestInfo::default()
        }),
    )
}

fn strip_yaml_inline_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return line[..idx].trim(),
            _ => {}
        }
    }
    line.trim()
}

fn parse_pyproject_toml(source: &str) -> (bool, Option<ManifestInfo>) {
    let Ok(doc) = toml::from_str::<toml::Value>(source) else {
        return (true, None);
    };

    let package_name = doc
        .get("project")
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str)
        .or_else(|| {
            doc.get("tool")
                .and_then(|t| t.get("poetry"))
                .and_then(|p| p.get("name"))
                .and_then(toml::Value::as_str)
        })
        .map(ToOwned::to_owned);

    let mut deps = Vec::new();
    if let Some(project) = doc.get("project") {
        if let Some(arr) = project.get("dependencies").and_then(toml::Value::as_array) {
            for item in arr {
                if let Some(raw) = item.as_str()
                    && let Some(pkg) = parse_pep508_package_name(raw)
                {
                    deps.push(pkg);
                }
            }
        }
        if let Some(opt_tbl) = project
            .get("optional-dependencies")
            .and_then(toml::Value::as_table)
        {
            for arr in opt_tbl.values().filter_map(toml::Value::as_array) {
                for item in arr {
                    if let Some(raw) = item.as_str()
                        && let Some(pkg) = parse_pep508_package_name(raw)
                    {
                        deps.push(pkg);
                    }
                }
            }
        }
    }
    if let Some(poetry_deps) = doc
        .get("tool")
        .and_then(|t| t.get("poetry"))
        .and_then(|p| p.get("dependencies"))
        .and_then(toml::Value::as_table)
    {
        for (name, spec) in poetry_deps {
            if name.eq_ignore_ascii_case("python") {
                continue;
            }
            if spec.as_table().is_some_and(|t| t.contains_key("path")) {
                continue;
            }
            deps.push(normalize_pypi_name(name));
        }
    }
    deps.sort();
    deps.dedup();

    (
        false,
        Some(ManifestInfo {
            ecosystem: "pypi".to_string(),
            package_name,
            external_packages: deps,
            ..ManifestInfo::default()
        }),
    )
}

pub fn parse_pep508_package_name(spec: &str) -> Option<String> {
    let end = spec
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .unwrap_or(spec.len());
    let name = spec[..end].trim();
    if name.is_empty() {
        None
    } else {
        Some(normalize_pypi_name(name))
    }
}

pub fn normalize_pypi_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_sep = false;
    for ch in name.trim().chars() {
        if matches!(ch, '-' | '_' | '.') {
            if !prev_sep && !out.is_empty() {
                out.push('-');
                prev_sep = true;
            }
        } else {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        }
    }
    out.trim_matches('-').to_string()
}
