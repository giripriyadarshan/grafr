use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::{external_symbol_iri, module_iri};

use crate::model::{ExternalSymbolRecord, ExtractedFile, FileKind, ResolutionConfidence};
use crate::resolve::language_pack::{
    LanguagePack, ModuleTarget, RelationRecorder, WorkspaceRegistries, join_rel_path,
    nearest_ancestor_dir, normalize_rel_segments, parent_dir,
};

pub struct RustPack;

impl LanguagePack for RustPack {
    fn family(&self) -> &'static str {
        "rust"
    }

    fn register_manifest_or_config(
        &self,
        file: &ExtractedFile,
        reg: &mut WorkspaceRegistries<'_>,
        _external_set: &mut BTreeSet<ExternalSymbolRecord>,
        _record_relation: RelationRecorder<'_>,
    ) {
        if file.kind != FileKind::CargoToml {
            return;
        }
        let Some(ref manifest) = file.manifest else {
            return;
        };
        let dir = parent_dir(&file.repo_rel_path).to_string();
        let mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();

        reg.cargo_manifest_dirs.push(dir.clone());
        if let Some(ref pkg_name) = manifest.package_name {
            let ident = pkg_name.replace('-', "_");
            reg.cargo_in_repo_crates.insert(ident.clone(), dir.clone());
            reg.cargo_internal_names.insert(pkg_name.clone());
            reg.cargo_internal_names.insert(ident);
        }
        for path_dep in &file.imports {
            let resolved_dir = normalize_rel_segments(&join_rel_path(&dir, &path_dep.local_alias));
            reg.cargo_internal_names
                .insert(path_dep.module_spec.clone());
            let ident = path_dep.module_spec.replace('-', "_");
            reg.cargo_internal_names.insert(ident.clone());
            reg.cargo_in_repo_crates
                .entry(ident)
                .or_insert_with(|| resolved_dir.clone());
            if let Some(ref real_pkg) = path_dep.imported_symbol {
                reg.cargo_internal_names.insert(real_pkg.clone());
                let real_ident = real_pkg.replace('-', "_");
                reg.cargo_internal_names.insert(real_ident.clone());
                reg.cargo_in_repo_crates
                    .entry(real_ident)
                    .or_insert_with(|| resolved_dir.clone());
            }
        }
        for dep in &manifest.external_packages {
            reg.cargo_pending_deps.push((mod_iri.clone(), dep.clone()));
        }
    }

    fn finalize_workspace(
        &self,
        reg: &mut WorkspaceRegistries<'_>,
        external_set: &mut BTreeSet<ExternalSymbolRecord>,
        record_relation: RelationRecorder<'_>,
    ) {
        let pending = std::mem::take(&mut reg.cargo_pending_deps);
        for (mod_iri, dep) in pending {
            let ident = dep.replace('-', "_");
            if reg.cargo_internal_names.contains(&dep)
                || reg.cargo_internal_names.contains(&ident)
                || reg.cargo_in_repo_crates.contains_key(&ident)
            {
                continue;
            }
            reg.cargo_external_by_ident.insert(ident, dep.clone());
            let rec = ExternalSymbolRecord {
                ecosystem: "cargo".to_string(),
                package: dep.clone(),
                symbol: None,
            };
            let ext_iri = external_symbol_iri("cargo", &dep, None)
                .as_str()
                .to_string();
            external_set.insert(rec);
            record_relation(
                mod_iri,
                "dependsOn",
                ext_iri,
                ResolutionConfidence::Resolved,
            );
        }
    }

    fn resolve_import(
        &self,
        current_file: &str,
        _relative_level: usize,
        module_spec: &str,
        _imported_symbol: Option<&str>,
        reg: &WorkspaceRegistries<'_>,
    ) -> ModuleTarget {
        if module_spec == "__self_file__" {
            return ModuleTarget::InRepo {
                file_path: current_file.to_string(),
                trailing_symbol: None,
            };
        }

        let segments: Vec<&str> = module_spec.split("::").filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return ModuleTarget::StdlibOrIgnored;
        }

        let first = segments[0];
        if matches!(first, "std" | "core" | "alloc" | "proc_macro" | "test") {
            return ModuleTarget::StdlibOrIgnored;
        }

        let crate_dir = nearest_ancestor_dir(current_file, &reg.cargo_manifest_dirs);
        let crate_src_dir = join_rel_path(&crate_dir, "src");

        if first == "crate" {
            return probe_rust_segments(&crate_src_dir, &segments[1..], &reg.files_by_path, true)
                .unwrap_or(ModuleTarget::StdlibOrIgnored);
        }

        if first == "self" {
            let base_dir = rust_submodule_base_dir(current_file);
            if let Some(found) =
                probe_rust_segments(&base_dir, &segments[1..], &reg.files_by_path, true)
            {
                return found;
            }
            // Fallback for inline `mod` inside a non-mod.rs file where `super::foo` became `self::foo`.
            return ModuleTarget::InRepo {
                file_path: current_file.to_string(),
                trailing_symbol: (segments.len() > 1).then(|| segments[1..].join("::")),
            };
        }

        if first == "super" {
            let mut base_dir = rust_submodule_base_dir(current_file);
            let mut idx = 0;
            while idx < segments.len() && segments[idx] == "super" {
                base_dir = parent_dir(&base_dir).to_string();
                idx += 1;
            }
            return probe_rust_segments(&base_dir, &segments[idx..], &reg.files_by_path, true)
                .unwrap_or(ModuleTarget::StdlibOrIgnored);
        }

        if let Some(target_crate_dir) = reg.cargo_in_repo_crates.get(first) {
            let target_src = join_rel_path(target_crate_dir, "src");
            if let Some(found) =
                probe_rust_segments(&target_src, &segments[1..], &reg.files_by_path, true)
            {
                return found;
            }
        }

        if reg.cargo_internal_names.contains(first) {
            return ModuleTarget::StdlibOrIgnored;
        }

        if let Some(pkg) = reg.cargo_external_by_ident.get(first) {
            let subpath_symbol =
                (segments.len() > 1).then(|| segments[segments.len() - 1].to_string());
            return ModuleTarget::External {
                ecosystem: "cargo".to_string(),
                package: pkg.clone(),
                subpath_symbol,
            };
        }

        if let Some(found) =
            probe_rust_segments(&crate_src_dir, &segments, &reg.files_by_path, false)
        {
            return found;
        }

        let pkg = first.to_string();
        let subpath_symbol = (segments.len() > 1).then(|| segments[segments.len() - 1].to_string());
        ModuleTarget::External {
            ecosystem: "cargo".to_string(),
            package: pkg,
            subpath_symbol,
        }
    }

    fn resolve_unscoped_external(
        &self,
        base: &str,
        member: &str,
        reg: &WorkspaceRegistries<'_>,
    ) -> Option<(String, String, String)> {
        reg.cargo_external_by_ident
            .get(base)
            .map(|pkg| ("cargo".to_string(), pkg.clone(), member.to_string()))
    }
}

fn rust_submodule_base_dir(current_file: &str) -> String {
    let file_name = current_file.rsplit('/').next().unwrap_or(current_file);
    let dir = parent_dir(current_file);
    if matches!(file_name, "lib.rs" | "main.rs" | "mod.rs") {
        dir.to_string()
    } else {
        let stem = file_name.strip_suffix(".rs").unwrap_or(file_name);
        join_rel_path(dir, stem)
    }
}

fn probe_rust_segments(
    base_dir: &str,
    segments: &[&str],
    files_by_path: &BTreeMap<String, &ExtractedFile>,
    allow_root_inline: bool,
) -> Option<ModuleTarget> {
    if segments.is_empty() {
        for root_name in ["lib.rs", "main.rs", "mod.rs"] {
            let cand = join_rel_path(base_dir, root_name);
            if files_by_path.contains_key(&cand) {
                return Some(ModuleTarget::InRepo {
                    file_path: cand,
                    trailing_symbol: None,
                });
            }
        }
        return None;
    }

    for split_idx in (1..=segments.len()).rev() {
        let mod_part = segments[..split_idx].join("/");
        let trailing = (split_idx < segments.len()).then(|| segments[split_idx..].join("::"));

        let direct_rs = format!("{}.rs", join_rel_path(base_dir, &mod_part));
        if files_by_path.contains_key(&direct_rs) {
            return Some(ModuleTarget::InRepo {
                file_path: direct_rs,
                trailing_symbol: trailing,
            });
        }
        let mod_rs = join_rel_path(&join_rel_path(base_dir, &mod_part), "mod.rs");
        if files_by_path.contains_key(&mod_rs) {
            return Some(ModuleTarget::InRepo {
                file_path: mod_rs,
                trailing_symbol: trailing,
            });
        }
    }

    if allow_root_inline {
        for root_name in ["lib.rs", "main.rs", "mod.rs"] {
            let cand = join_rel_path(base_dir, root_name);
            if files_by_path.contains_key(&cand) {
                return Some(ModuleTarget::InRepo {
                    file_path: cand,
                    trailing_symbol: Some(segments.join("::")),
                });
            }
        }
    }

    None
}
