use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::{external_symbol_iri, module_iri};

use crate::manifests::normalize_pypi_name;
use crate::model::{ExternalSymbolRecord, ExtractedFile, FileKind, ResolutionConfidence};
use crate::resolve::language_pack::{
    LanguagePack, ModuleTarget, RelationRecorder, WorkspaceRegistries, join_rel_path,
    nearest_ancestor_dir, parent_dir,
};

pub struct PythonPack;

impl LanguagePack for PythonPack {
    fn family(&self) -> &'static str {
        "python"
    }

    fn register_manifest_or_config(
        &self,
        file: &ExtractedFile,
        reg: &mut WorkspaceRegistries<'_>,
        external_set: &mut BTreeSet<ExternalSymbolRecord>,
        record_relation: RelationRecorder<'_>,
    ) {
        if file.kind != FileKind::PyprojectToml {
            return;
        }
        let Some(ref manifest) = file.manifest else {
            return;
        };
        let dir = parent_dir(&file.repo_rel_path).to_string();
        let mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();
        reg.pypi_manifest_dirs.push(dir);
        for dep in &manifest.external_packages {
            register_pypi_import_aliases(dep, &mut reg.pypi_external_by_ident);
            let rec = ExternalSymbolRecord {
                ecosystem: "pypi".to_string(),
                package: dep.clone(),
                symbol: None,
            };
            let ext_iri = external_symbol_iri("pypi", dep, None).as_str().to_string();
            external_set.insert(rec);
            record_relation(
                mod_iri.clone(),
                "dependsOn",
                ext_iri,
                ResolutionConfidence::Resolved,
            );
        }
    }

    fn resolve_import(
        &self,
        current_file: &str,
        relative_level: usize,
        module_spec: &str,
        imported_symbol: Option<&str>,
        reg: &WorkspaceRegistries<'_>,
    ) -> ModuleTarget {
        let mod_rel = module_spec.replace('.', "/");

        if relative_level > 0 {
            let mut base = parent_dir(current_file).to_string();
            for _ in 1..relative_level {
                base = parent_dir(&base).to_string();
            }
            if mod_rel.is_empty()
                && let Some(sym) = imported_symbol
                && sym != "*"
            {
                let sub_cand = join_rel_path(&base, sym);
                if let Some(found) = probe_python_file(&sub_cand, &reg.files_by_path) {
                    return ModuleTarget::InRepo {
                        file_path: found,
                        trailing_symbol: None,
                    };
                }
            }
            let target_stem = join_rel_path(&base, &mod_rel);
            if let Some(found) = probe_python_file(&target_stem, &reg.files_by_path) {
                return ModuleTarget::InRepo {
                    file_path: found,
                    trailing_symbol: None,
                };
            }
            return ModuleTarget::StdlibOrIgnored;
        }

        let py_pkg_dir = nearest_ancestor_dir(current_file, &reg.pypi_manifest_dirs);
        let mut search_roots = vec![String::new(), "src".to_string()];
        if !py_pkg_dir.is_empty() {
            search_roots.push(py_pkg_dir.clone());
            search_roots.push(join_rel_path(&py_pkg_dir, "src"));
        }

        for root in &search_roots {
            if let Some(sym) = imported_symbol
                && sym != "*"
            {
                let sub_stem = join_rel_path(&join_rel_path(root, &mod_rel), sym);
                if let Some(found) = probe_python_file(&sub_stem, &reg.files_by_path) {
                    return ModuleTarget::InRepo {
                        file_path: found,
                        trailing_symbol: None,
                    };
                }
            }
            let stem = join_rel_path(root, &mod_rel);
            if let Some(found) = probe_python_file(&stem, &reg.files_by_path) {
                return ModuleTarget::InRepo {
                    file_path: found,
                    trailing_symbol: None,
                };
            }
        }

        let top_mod = module_spec.split('.').next().unwrap_or(module_spec).trim();
        if top_mod.is_empty() || is_python_stdlib(top_mod) {
            return ModuleTarget::StdlibOrIgnored;
        }

        let pkg = reg
            .pypi_external_by_ident
            .get(&top_mod.to_ascii_lowercase())
            .cloned()
            .unwrap_or_else(|| normalize_pypi_name(top_mod));

        ModuleTarget::External {
            ecosystem: "pypi".to_string(),
            package: pkg,
            subpath_symbol: None,
        }
    }
}

fn probe_python_file(
    stem: &str,
    files_by_path: &BTreeMap<String, &ExtractedFile>,
) -> Option<String> {
    let trimmed = stem.trim_matches('/');
    if trimmed.is_empty() {
        let root_init = "__init__.py".to_string();
        return files_by_path.contains_key(&root_init).then_some(root_init);
    }
    let py_file = format!("{trimmed}.py");
    if files_by_path.contains_key(&py_file) {
        return Some(py_file);
    }
    let init_file = format!("{trimmed}/__init__.py");
    if files_by_path.contains_key(&init_file) {
        return Some(init_file);
    }
    None
}

fn register_pypi_import_aliases(pkg: &str, map: &mut BTreeMap<String, String>) {
    let lower = pkg.to_ascii_lowercase();
    map.insert(lower.clone(), pkg.to_string());
    map.insert(lower.replace('-', "_"), pkg.to_string());
    if let Some(stripped) = lower
        .strip_suffix("-python")
        .or_else(|| lower.strip_prefix("python-"))
        .or_else(|| lower.strip_suffix("-binary"))
        .or_else(|| lower.strip_prefix("py"))
        && !stripped.is_empty()
    {
        map.insert(stripped.replace('-', "_"), pkg.to_string());
    }
}

fn is_python_stdlib(top_mod: &str) -> bool {
    matches!(
        top_mod,
        "abc"
            | "argparse"
            | "asyncio"
            | "base64"
            | "collections"
            | "concurrent"
            | "contextlib"
            | "copy"
            | "csv"
            | "dataclasses"
            | "datetime"
            | "decimal"
            | "enum"
            | "functools"
            | "glob"
            | "hashlib"
            | "hmac"
            | "http"
            | "importlib"
            | "inspect"
            | "io"
            | "itertools"
            | "json"
            | "logging"
            | "math"
            | "os"
            | "pathlib"
            | "pickle"
            | "platform"
            | "queue"
            | "random"
            | "re"
            | "secrets"
            | "shutil"
            | "signal"
            | "socket"
            | "sqlite3"
            | "ssl"
            | "stat"
            | "string"
            | "struct"
            | "subprocess"
            | "sys"
            | "tempfile"
            | "textwrap"
            | "threading"
            | "time"
            | "traceback"
            | "types"
            | "typing"
            | "unittest"
            | "urllib"
            | "uuid"
            | "warnings"
            | "__future__"
    )
}
