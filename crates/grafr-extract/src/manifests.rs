use crate::languages::{blake3_digest, source_line_count};
use crate::model::{ExtractedFile, FileKind, ManifestInfo, RawImport};

pub fn extract_manifest(repo_rel_path: &str, kind: FileKind, source: &str) -> ExtractedFile {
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
        _ => (false, None, Vec::new()),
    };

    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind,
        has_parse_error,
        module_signature: format!("manifest {repo_rel_path}"),
        module_body_digest: blake3_digest(source.trim()),
        module_doc_summary: None,
        line_count: source_line_count(source),
        imports,
        entities: Vec::new(),
        manifest,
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

    (
        false,
        Some(ManifestInfo {
            ecosystem: "npm".to_string(),
            package_name,
            external_packages: deps,
        }),
    )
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
