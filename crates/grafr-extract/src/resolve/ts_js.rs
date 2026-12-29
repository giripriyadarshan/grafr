use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::{external_symbol_iri, module_iri};

use crate::model::{ExternalSymbolRecord, ExtractedFile, FileKind, ResolutionConfidence};
use crate::resolve::language_pack::{
    LanguagePack, ModuleTarget, RelationRecorder, ResolvedTsConfig, WorkspaceRegistries,
    join_rel_path, nearest_ancestor_dir, normalize_rel_segments, parent_dir,
};

pub struct TsJsPack;

impl LanguagePack for TsJsPack {
    fn family(&self) -> &'static str {
        "ts_js"
    }

    fn allow_default_entity_match(&self) -> bool {
        true
    }

    fn register_manifest_or_config(
        &self,
        file: &ExtractedFile,
        reg: &mut WorkspaceRegistries<'_>,
        external_set: &mut BTreeSet<ExternalSymbolRecord>,
        record_relation: RelationRecorder<'_>,
    ) {
        let dir = parent_dir(&file.repo_rel_path).to_string();
        match file.kind {
            FileKind::PackageJson => {
                let Some(ref manifest) = file.manifest else {
                    return;
                };
                let mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();
                reg.npm_manifest_dirs.push(dir.clone());
                for glob in &manifest.workspace_globs {
                    reg.npm_workspace_globs.push((dir.clone(), glob.clone()));
                }
                if let Some(ref pkg_name) = manifest.package_name {
                    reg.npm_in_repo_packages.insert(pkg_name.clone(), dir);
                    if !manifest.exports.is_empty() {
                        reg.npm_package_exports
                            .insert(pkg_name.clone(), manifest.exports.clone());
                    }
                }
                for dep in &manifest.external_packages {
                    let rec = ExternalSymbolRecord {
                        ecosystem: "npm".to_string(),
                        package: dep.clone(),
                        symbol: None,
                    };
                    let ext_iri = external_symbol_iri("npm", dep, None).as_str().to_string();
                    external_set.insert(rec);
                    record_relation(
                        mod_iri.clone(),
                        "dependsOn",
                        ext_iri,
                        ResolutionConfidence::Resolved,
                    );
                }
            }
            FileKind::TsConfig | FileKind::JsConfig => {
                if let Some(ref cfg) = file.ts_config {
                    reg.raw_ts_configs
                        .insert(file.repo_rel_path.clone(), (dir, cfg.clone()));
                }
            }
            FileKind::PnpmWorkspace => {
                if let Some(ref manifest) = file.manifest {
                    for glob in &manifest.workspace_globs {
                        reg.npm_workspace_globs.push((dir.clone(), glob.clone()));
                    }
                }
            }
            _ => {}
        }
    }

    fn finalize_workspace(
        &self,
        reg: &mut WorkspaceRegistries<'_>,
        _external_set: &mut BTreeSet<ExternalSymbolRecord>,
        _record_relation: RelationRecorder<'_>,
    ) {
        // Resolve `tsconfig.json` / `jsconfig.json` `extends` chains (with cycle guard).
        let mut resolved = Vec::with_capacity(reg.raw_ts_configs.len());
        for (cfg_path, (cfg_dir, _)) in &reg.raw_ts_configs {
            let mut chain = Vec::new();
            let mut visited = BTreeSet::new();
            let mut cur_path = cfg_path.clone();
            for _ in 0..8 {
                if !visited.insert(cur_path.clone()) {
                    break;
                }
                let Some((cur_dir, cur_info)) = reg.raw_ts_configs.get(&cur_path) else {
                    break;
                };
                chain.push((cur_dir.clone(), cur_info.clone()));
                let Some(ref ext_spec) = cur_info.extends else {
                    break;
                };
                if let Some(next_path) = resolve_tsconfig_extends_path(cur_dir, ext_spec, reg) {
                    cur_path = next_path;
                } else {
                    break;
                }
            }
            chain.reverse(); // root parent first, leaf child last

            let mut effective_base_dir: Option<String> = None;
            let mut merged_paths: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
            for (layer_dir, layer_info) in chain {
                if let Some(ref bu) = layer_info.base_url {
                    effective_base_dir =
                        Some(normalize_rel_segments(&join_rel_path(&layer_dir, bu)));
                }
                let layer_base = layer_info
                    .base_url
                    .as_deref()
                    .map(|bu| normalize_rel_segments(&join_rel_path(&layer_dir, bu)))
                    .or_else(|| effective_base_dir.clone())
                    .unwrap_or_else(|| layer_dir.clone());
                for (pat, targets) in layer_info.paths {
                    merged_paths.insert(pat, (layer_base.clone(), targets));
                }
            }

            resolved.push(ResolvedTsConfig {
                cfg_dir: cfg_dir.clone(),
                base_dir: effective_base_dir,
                paths: merged_paths,
            });
        }
        // Prefer deepest directory match first when querying nearest ancestor config.
        resolved.sort_by(|a, b| {
            b.cfg_dir
                .len()
                .cmp(&a.cfg_dir.len())
                .then_with(|| a.cfg_dir.cmp(&b.cfg_dir))
        });
        reg.resolved_ts_configs = resolved;
    }

    fn resolve_import(
        &self,
        current_file: &str,
        _relative_level: usize,
        module_spec: &str,
        _imported_symbol: Option<&str>,
        reg: &WorkspaceRegistries<'_>,
    ) -> ModuleTarget {
        if module_spec.starts_with('.') {
            let base_dir = parent_dir(current_file);
            let joined = normalize_rel_segments(&join_rel_path(base_dir, module_spec));
            if let Some(found) = probe_ts_file(&joined, &reg.files_by_path) {
                return ModuleTarget::InRepo {
                    file_path: found,
                    trailing_symbol: None,
                };
            }
            return ModuleTarget::StdlibOrIgnored;
        }

        // 1. Check `tsconfig.json` / `jsconfig.json` `paths` and `baseUrl` for nearest ancestor config.
        let file_dir = parent_dir(current_file);
        for cfg in &reg.resolved_ts_configs {
            let is_ancestor = cfg.cfg_dir.is_empty()
                || file_dir == cfg.cfg_dir
                || file_dir.starts_with(&format!("{}/", cfg.cfg_dir));
            if !is_ancestor {
                continue;
            }
            if let Some(found) = resolve_via_tsconfig(module_spec, cfg, &reg.files_by_path) {
                return ModuleTarget::InRepo {
                    file_path: found,
                    trailing_symbol: None,
                };
            }
            // Stop at nearest enclosing tsconfig unless nothing matched and parent has paths?
            // Checking nearest first and continuing only if no match handles project-reference setups cleanly.
        }

        // 2. Legacy `@/` fallback when no tsconfig matched
        if let Some(alias_rest) = module_spec.strip_prefix("@/") {
            let pkg_dir = nearest_ancestor_dir(current_file, &reg.npm_manifest_dirs);
            for candidate_base in [join_rel_path(&pkg_dir, "src"), "src".to_string(), pkg_dir] {
                let joined = normalize_rel_segments(&join_rel_path(&candidate_base, alias_rest));
                if let Some(found) = probe_ts_file(&joined, &reg.files_by_path) {
                    return ModuleTarget::InRepo {
                        file_path: found,
                        trailing_symbol: None,
                    };
                }
            }
        }

        let pkg_name = parse_npm_package_name(module_spec);
        if is_node_builtin(&pkg_name) {
            return ModuleTarget::StdlibOrIgnored;
        }

        // 3. Monorepo workspace package + `package.json#exports` resolution
        if let Some(ws_dir) = reg.npm_in_repo_packages.get(&pkg_name) {
            let sub = module_spec
                .strip_prefix(&pkg_name)
                .unwrap_or("")
                .trim_start_matches('/');
            let export_key = if sub.is_empty() {
                ".".to_string()
            } else {
                format!("./{sub}")
            };

            if let Some(exports_map) = reg.npm_package_exports.get(&pkg_name)
                && let Some(found) = resolve_via_package_exports(
                    ws_dir,
                    &export_key,
                    exports_map,
                    &reg.files_by_path,
                )
            {
                return ModuleTarget::InRepo {
                    file_path: found,
                    trailing_symbol: None,
                };
            }

            let candidates = if sub.is_empty() {
                vec![
                    join_rel_path(ws_dir, "src/index"),
                    join_rel_path(ws_dir, "index"),
                ]
            } else {
                vec![
                    join_rel_path(&join_rel_path(ws_dir, "src"), sub),
                    join_rel_path(ws_dir, sub),
                ]
            };
            for cand in candidates {
                let norm = normalize_rel_segments(&cand);
                if let Some(found) = probe_ts_file(&norm, &reg.files_by_path) {
                    return ModuleTarget::InRepo {
                        file_path: found,
                        trailing_symbol: None,
                    };
                }
            }
        }

        ModuleTarget::External {
            ecosystem: "npm".to_string(),
            package: pkg_name,
            subpath_symbol: None,
        }
    }
}

fn resolve_tsconfig_extends_path(
    cur_dir: &str,
    ext_spec: &str,
    reg: &WorkspaceRegistries<'_>,
) -> Option<String> {
    let joined = normalize_rel_segments(&join_rel_path(cur_dir, ext_spec));
    [joined.clone(), format!("{joined}.json")]
        .into_iter()
        .find(|cand| reg.raw_ts_configs.contains_key(cand))
}

fn resolve_via_tsconfig(
    module_spec: &str,
    cfg: &ResolvedTsConfig,
    files_by_path: &BTreeMap<String, &ExtractedFile>,
) -> Option<String> {
    // Sort patterns by specificity: exact match first, then longest fixed prefix+suffix.
    let mut patterns: Vec<(&String, &(String, Vec<String>))> = cfg.paths.iter().collect();
    patterns.sort_by(|(a, _), (b, _)| {
        let a_exact = !a.contains('*');
        let b_exact = !b.contains('*');
        b_exact
            .cmp(&a_exact)
            .then_with(|| b.len().cmp(&a.len()))
            .then_with(|| a.cmp(b))
    });

    for (pattern, (declaring_base, targets)) in patterns {
        if let Some((prefix, suffix)) = pattern.split_once('*') {
            if module_spec.starts_with(prefix)
                && module_spec.ends_with(suffix)
                && module_spec.len() >= prefix.len() + suffix.len()
            {
                let captured = &module_spec[prefix.len()..module_spec.len() - suffix.len()];
                for target in targets {
                    let expanded = target.replace('*', captured);
                    let joined = normalize_rel_segments(&join_rel_path(declaring_base, &expanded));
                    if let Some(found) = probe_ts_file(&joined, files_by_path) {
                        return Some(found);
                    }
                }
            }
        } else if pattern == module_spec {
            for target in targets {
                let joined = normalize_rel_segments(&join_rel_path(declaring_base, target));
                if let Some(found) = probe_ts_file(&joined, files_by_path) {
                    return Some(found);
                }
            }
        }
    }

    if let Some(ref base_dir) = cfg.base_dir {
        let joined = normalize_rel_segments(&join_rel_path(base_dir, module_spec));
        if let Some(found) = probe_ts_file(&joined, files_by_path) {
            return Some(found);
        }
    }

    None
}

fn resolve_via_package_exports(
    ws_dir: &str,
    export_key: &str,
    exports_map: &BTreeMap<String, Vec<String>>,
    files_by_path: &BTreeMap<String, &ExtractedFile>,
) -> Option<String> {
    if let Some(targets) = exports_map.get(export_key) {
        for target in targets {
            if let Some(found) = probe_export_target(ws_dir, target, files_by_path) {
                return Some(found);
            }
        }
    }

    // Wildcard export subpaths (`"./*"` -> `"./src/*.ts"` or `"./utils/*"` -> `"./src/utils/*"`)
    let mut wildcard_entries: Vec<(&String, &Vec<String>)> = exports_map
        .iter()
        .filter(|(k, _)| k.contains('*'))
        .collect();
    wildcard_entries.sort_by(|(a, _), (b, _)| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

    for (pat, targets) in wildcard_entries {
        if let Some((prefix, suffix)) = pat.split_once('*')
            && export_key.starts_with(prefix)
            && export_key.ends_with(suffix)
            && export_key.len() >= prefix.len() + suffix.len()
        {
            let captured = &export_key[prefix.len()..export_key.len() - suffix.len()];
            for target in targets {
                let expanded = target.replace('*', captured);
                if let Some(found) = probe_export_target(ws_dir, &expanded, files_by_path) {
                    return Some(found);
                }
            }
        }
    }

    None
}

fn probe_export_target(
    ws_dir: &str,
    target: &str,
    files_by_path: &BTreeMap<String, &ExtractedFile>,
) -> Option<String> {
    let cleaned = target.trim_start_matches("./");
    let joined = normalize_rel_segments(&join_rel_path(ws_dir, cleaned));
    if let Some(found) = probe_ts_file(&joined, files_by_path) {
        return Some(found);
    }
    // Fallback if `package.json#exports` points to `./dist/...` or `./build/...` while repo contains `src/...`
    for build_dir in ["dist/", "build/", "lib/"] {
        if let Some(rest) = cleaned.strip_prefix(build_dir) {
            let src_cand = normalize_rel_segments(&join_rel_path(ws_dir, &format!("src/{rest}")));
            if let Some(found) = probe_ts_file(&src_cand, files_by_path) {
                return Some(found);
            }
        }
    }
    None
}

pub(crate) fn probe_ts_file(
    stem_or_path: &str,
    files_by_path: &BTreeMap<String, &ExtractedFile>,
) -> Option<String> {
    if files_by_path.contains_key(stem_or_path) {
        return Some(stem_or_path.to_string());
    }

    let stripped = stem_or_path
        .strip_suffix(".d.ts")
        .or_else(|| stem_or_path.strip_suffix(".d.mts"))
        .or_else(|| stem_or_path.strip_suffix(".js"))
        .or_else(|| stem_or_path.strip_suffix(".jsx"))
        .or_else(|| stem_or_path.strip_suffix(".mjs"))
        .unwrap_or(stem_or_path);

    for ext in ["ts", "tsx", "js", "jsx", "mjs", "cjs"] {
        let cand = format!("{stripped}.{ext}");
        if files_by_path.contains_key(&cand) {
            return Some(cand);
        }
    }
    for idx in [
        "index.ts",
        "index.tsx",
        "index.js",
        "index.jsx",
        "index.mjs",
    ] {
        let cand = join_rel_path(stripped, idx);
        if files_by_path.contains_key(&cand) {
            return Some(cand);
        }
    }
    None
}

fn parse_npm_package_name(spec: &str) -> String {
    if spec.starts_with('@') {
        let mut parts = spec.splitn(3, '/');
        let scope = parts.next().unwrap_or("");
        let name = parts.next().unwrap_or("");
        if !name.is_empty() {
            return format!("{scope}/{name}");
        }
    }
    spec.split('/').next().unwrap_or(spec).to_string()
}

fn is_node_builtin(pkg: &str) -> bool {
    pkg.starts_with("node:")
        || matches!(
            pkg,
            "fs" | "fs/promises"
                | "path"
                | "os"
                | "crypto"
                | "http"
                | "https"
                | "url"
                | "util"
                | "stream"
                | "events"
                | "child_process"
                | "buffer"
                | "assert"
                | "net"
                | "tls"
                | "zlib"
        )
}
