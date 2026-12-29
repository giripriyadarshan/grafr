use std::collections::{BTreeMap, BTreeSet};

use crate::model::{ExternalSymbolRecord, ExtractedFile, ResolutionConfidence, TsConfigInfo};

#[derive(Debug, Clone)]
pub enum ModuleTarget {
    InRepo {
        file_path: String,
        trailing_symbol: Option<String>,
    },
    External {
        ecosystem: String,
        package: String,
        subpath_symbol: Option<String>,
    },
    StdlibOrIgnored,
}

#[derive(Debug, Clone)]
pub struct ResolvedTsConfig {
    pub cfg_dir: String,
    pub base_dir: Option<String>,
    /// `(pattern, Vec<(declaring_base_dir, target_templates)>)`
    pub paths: BTreeMap<String, (String, Vec<String>)>,
}

pub struct WorkspaceRegistries<'a> {
    pub files_by_path: BTreeMap<String, &'a ExtractedFile>,

    // Rust / Cargo
    pub cargo_in_repo_crates: BTreeMap<String, String>,
    pub cargo_internal_names: BTreeSet<String>,
    pub cargo_manifest_dirs: Vec<String>,
    pub cargo_external_by_ident: BTreeMap<String, String>,
    pub cargo_pending_deps: Vec<(String, String)>,

    // TypeScript / JavaScript / npm / pnpm
    pub npm_in_repo_packages: BTreeMap<String, String>,
    pub npm_package_exports: BTreeMap<String, BTreeMap<String, Vec<String>>>,
    pub npm_manifest_dirs: Vec<String>,
    pub npm_workspace_globs: Vec<(String, String)>,
    pub raw_ts_configs: BTreeMap<String, (String, TsConfigInfo)>,
    pub resolved_ts_configs: Vec<ResolvedTsConfig>,

    // Python / PyPI
    pub pypi_manifest_dirs: Vec<String>,
    pub pypi_external_by_ident: BTreeMap<String, String>,
}

impl<'a> WorkspaceRegistries<'a> {
    pub fn new(files: &'a [ExtractedFile]) -> Self {
        let mut files_by_path = BTreeMap::new();
        for f in files {
            files_by_path.insert(f.repo_rel_path.clone(), f);
        }
        Self {
            files_by_path,
            cargo_in_repo_crates: BTreeMap::new(),
            cargo_internal_names: BTreeSet::new(),
            cargo_manifest_dirs: Vec::new(),
            cargo_external_by_ident: BTreeMap::new(),
            cargo_pending_deps: Vec::new(),
            npm_in_repo_packages: BTreeMap::new(),
            npm_package_exports: BTreeMap::new(),
            npm_manifest_dirs: Vec::new(),
            npm_workspace_globs: Vec::new(),
            raw_ts_configs: BTreeMap::new(),
            resolved_ts_configs: Vec::new(),
            pypi_manifest_dirs: Vec::new(),
            pypi_external_by_ident: BTreeMap::new(),
        }
    }
}

pub type RelationRecorder<'a> =
    &'a mut dyn FnMut(String, &'static str, String, ResolutionConfidence);

/// Decouples language/ecosystem-specific manifest registration, import target resolution,
/// unscoped external symbol lookup, and default import behavior from the shared Pass-2
/// symbol-table, re-export, inheritance, and test-traceability orchestrator.
pub trait LanguagePack: Send + Sync {
    fn family(&self) -> &'static str;

    fn register_manifest_or_config(
        &self,
        _file: &ExtractedFile,
        _reg: &mut WorkspaceRegistries<'_>,
        _external_set: &mut BTreeSet<ExternalSymbolRecord>,
        _record_relation: RelationRecorder<'_>,
    ) {
    }

    fn finalize_workspace(
        &self,
        _reg: &mut WorkspaceRegistries<'_>,
        _external_set: &mut BTreeSet<ExternalSymbolRecord>,
        _record_relation: RelationRecorder<'_>,
    ) {
    }

    fn resolve_import(
        &self,
        current_file: &str,
        relative_level: usize,
        module_spec: &str,
        imported_symbol: Option<&str>,
        reg: &WorkspaceRegistries<'_>,
    ) -> ModuleTarget;

    fn resolve_unscoped_external(
        &self,
        _base: &str,
        _member: &str,
        _reg: &WorkspaceRegistries<'_>,
    ) -> Option<(String, String, String)> {
        None
    }

    fn allow_default_entity_match(&self) -> bool {
        false
    }
}

pub fn parent_dir(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((dir, _)) => dir,
        None => "",
    }
}

pub fn join_rel_path(base: &str, child: &str) -> String {
    let b = base.trim_matches('/');
    let c = child.trim_matches('/');
    if b.is_empty() {
        c.to_string()
    } else if c.is_empty() {
        b.to_string()
    } else {
        format!("{b}/{c}")
    }
}

pub fn normalize_rel_segments(path: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    stack.join("/")
}

pub fn nearest_ancestor_dir(file_path: &str, candidate_dirs: &[String]) -> String {
    let mut best = String::new();
    let mut best_len = 0usize;
    let file_dir = parent_dir(file_path);
    for dir in candidate_dirs {
        if dir.is_empty() {
            continue;
        }
        if (file_dir == dir || file_dir.starts_with(&format!("{dir}/"))) && dir.len() >= best_len {
            best = dir.clone();
            best_len = dir.len();
        }
    }
    best
}
