use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::{code_entity_iri, external_symbol_iri, module_iri};

use crate::languages::go::{default_go_import_alias, extract_go_package_name};
use crate::model::{
    EntityKind, ExternalSymbolRecord, ExtractedEntity, ExtractedFile, FileKind, InheritanceKind,
    RawReference, ResolutionConfidence, ResolvedRelation,
};
use crate::resolve::Pass2Output;
use crate::resolve::language_pack::{
    LanguagePack, ModuleTarget, RelationRecorder, WorkspaceRegistries, join_rel_path,
    normalize_rel_segments, parent_dir,
};

pub struct GoLanguagePack;

#[derive(Debug, Clone)]
struct GoModuleEntry {
    mod_path: String,
    mod_dir: String,
    replace_directives: BTreeMap<String, String>,
}

#[derive(Debug, Default)]
struct GoWorkspaceIndex<'a> {
    modules: Vec<GoModuleEntry>,
    work_replace_directives: Vec<(String, BTreeMap<String, String>)>,
    external_modules: BTreeSet<String>,
    external_by_alias: BTreeMap<String, String>,
    go_files_by_dir: BTreeMap<String, Vec<&'a ExtractedFile>>,
}

impl<'a> GoWorkspaceIndex<'a> {
    fn from_files_iter<'b>(iter: impl Iterator<Item = &'a ExtractedFile>) -> Self {
        let mut idx = Self::default();
        for f in iter {
            match f.kind {
                FileKind::GoMod => {
                    if let Some(ref m) = f.manifest {
                        let dir = parent_dir(&f.repo_rel_path).to_string();
                        if let Some(ref mod_path) = m.package_name {
                            idx.modules.push(GoModuleEntry {
                                mod_path: mod_path.clone(),
                                mod_dir: dir,
                                replace_directives: m.replace_directives.clone(),
                            });
                        }
                        for dep in &m.external_packages {
                            idx.external_modules.insert(dep.clone());
                            let alias = default_go_import_alias(dep);
                            idx.external_by_alias
                                .entry(alias)
                                .or_insert_with(|| dep.clone());
                        }
                    }
                }
                FileKind::GoWork => {
                    if let Some(ref m) = f.manifest {
                        let dir = parent_dir(&f.repo_rel_path).to_string();
                        if !m.replace_directives.is_empty() {
                            idx.work_replace_directives
                                .push((dir, m.replace_directives.clone()));
                        }
                    }
                }
                FileKind::Go => {
                    let dir = parent_dir(&f.repo_rel_path).to_string();
                    idx.go_files_by_dir.entry(dir).or_default().push(f);
                }
                _ => {}
            }
        }

        idx.modules.sort_by(|a, b| {
            b.mod_path
                .len()
                .cmp(&a.mod_path.len())
                .then_with(|| a.mod_path.cmp(&b.mod_path))
        });
        for list in idx.go_files_by_dir.values_mut() {
            list.sort_by(|a, b| {
                a.is_test_file
                    .cmp(&b.is_test_file)
                    .then_with(|| a.repo_rel_path.cmp(&b.repo_rel_path))
            });
        }
        idx
    }

    fn resolve_target_dir(&self, current_file: &str, module_spec: &str) -> Option<String> {
        let cur_dir = parent_dir(current_file);

        // 1. Check `replace` directives in `go.work` and nearest `go.mod` pointing to local dirs.
        for (base_dir, replaces) in &self.work_replace_directives {
            if let Some(dir) = match_local_replace(base_dir, module_spec, replaces)
                && self.go_files_by_dir.contains_key(&dir)
            {
                return Some(dir);
            }
        }

        if let Some(nearest_mod) = self.nearest_module_for_dir(cur_dir)
            && let Some(dir) = match_local_replace(
                &nearest_mod.mod_dir,
                module_spec,
                &nearest_mod.replace_directives,
            )
            && self.go_files_by_dir.contains_key(&dir)
        {
            return Some(dir);
        }

        // 2. Match in-repo `go.mod` module prefixes (longest prefix first).
        for m in &self.modules {
            if module_spec == m.mod_path {
                if self.go_files_by_dir.contains_key(&m.mod_dir) {
                    return Some(m.mod_dir.clone());
                }
            } else if let Some(rest) = module_spec.strip_prefix(&format!("{}/", m.mod_path)) {
                let target_dir = normalize_rel_segments(&join_rel_path(&m.mod_dir, rest));
                if self.go_files_by_dir.contains_key(&target_dir) {
                    return Some(target_dir);
                }
            }
        }

        // 3. Relative `./foo` or `../foo` imports (if any)
        if module_spec.starts_with('.') {
            let target_dir = normalize_rel_segments(&join_rel_path(cur_dir, module_spec));
            if self.go_files_by_dir.contains_key(&target_dir) {
                return Some(target_dir);
            }
        }

        None
    }

    fn nearest_module_for_dir(&self, dir: &str) -> Option<&GoModuleEntry> {
        self.modules
            .iter()
            .filter(|m| {
                m.mod_dir.is_empty()
                    || dir == m.mod_dir
                    || dir.starts_with(&format!("{}/", m.mod_dir))
            })
            .max_by_key(|m| m.mod_dir.len())
    }

    fn external_module_for_import(&self, module_spec: &str) -> String {
        let mut best: Option<&str> = None;
        for ext in &self.external_modules {
            if (module_spec == ext || module_spec.starts_with(&format!("{ext}/")))
                && best.is_none_or(|b| ext.len() > b.len())
            {
                best = Some(ext.as_str());
            }
        }
        best.unwrap_or(module_spec).to_string()
    }
}

fn match_local_replace(
    base_dir: &str,
    module_spec: &str,
    replaces: &BTreeMap<String, String>,
) -> Option<String> {
    let mut best: Option<(&str, &str)> = None;
    for (lhs, rhs) in replaces {
        if !rhs.starts_with('.') {
            continue;
        }
        if (module_spec == lhs || module_spec.starts_with(&format!("{lhs}/")))
            && best.is_none_or(|(b, _)| lhs.len() > b.len())
        {
            best = Some((lhs.as_str(), rhs.as_str()));
        }
    }
    let (lhs, rhs) = best?;
    let suffix = module_spec
        .strip_prefix(lhs)
        .unwrap_or("")
        .trim_start_matches('/');
    let replaced_root = normalize_rel_segments(&join_rel_path(base_dir, rhs));
    Some(normalize_rel_segments(&join_rel_path(
        &replaced_root,
        suffix,
    )))
}

impl LanguagePack for GoLanguagePack {
    fn family(&self) -> &'static str {
        "go"
    }

    fn register_manifest_or_config(
        &self,
        file: &ExtractedFile,
        reg: &mut WorkspaceRegistries<'_>,
        external_set: &mut BTreeSet<ExternalSymbolRecord>,
        record_relation: RelationRecorder<'_>,
    ) {
        if file.kind != FileKind::GoMod {
            return;
        }
        let Some(ref manifest) = file.manifest else {
            return;
        };
        let in_repo_mods: BTreeSet<&str> = reg
            .files_by_path
            .values()
            .filter(|f| f.kind == FileKind::GoMod)
            .filter_map(|f| f.manifest.as_ref()?.package_name.as_deref())
            .collect();

        let mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();
        for dep in &manifest.external_packages {
            if in_repo_mods.contains(dep.as_str()) || manifest.replace_directives.contains_key(dep)
            {
                continue;
            }
            external_set.insert(ExternalSymbolRecord {
                ecosystem: "go".to_string(),
                package: dep.clone(),
                symbol: None,
            });
            let ext_iri = external_symbol_iri("go", dep, None).as_str().to_string();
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
        _relative_level: usize,
        module_spec: &str,
        imported_symbol: Option<&str>,
        reg: &WorkspaceRegistries<'_>,
    ) -> ModuleTarget {
        let idx = GoWorkspaceIndex::from_files_iter(reg.files_by_path.values().copied());

        if let Some(target_dir) = idx.resolve_target_dir(current_file, module_spec)
            && let Some(dir_files) = idx.go_files_by_dir.get(&target_dir)
        {
            let chosen = if let Some(sym) = imported_symbol.filter(|&s| s != "*") {
                dir_files
                    .iter()
                    .find(|f| {
                        !f.is_test_file
                            && f.entities
                                .iter()
                                .any(|e| e.short_name == sym || e.qualified_name == sym)
                    })
                    .or_else(|| dir_files.iter().find(|f| !f.is_test_file))
                    .or_else(|| dir_files.first())
            } else {
                dir_files
                    .iter()
                    .find(|f| !f.is_test_file)
                    .or_else(|| dir_files.first())
            };
            if let Some(target_file) = chosen {
                return ModuleTarget::InRepo {
                    file_path: target_file.repo_rel_path.clone(),
                    trailing_symbol: None,
                };
            }
        }

        if is_go_stdlib(module_spec) {
            return ModuleTarget::StdlibOrIgnored;
        }

        let pkg = idx.external_module_for_import(module_spec);
        ModuleTarget::External {
            ecosystem: "go".to_string(),
            package: pkg,
            subpath_symbol: None,
        }
    }

    fn resolve_unscoped_external(
        &self,
        base: &str,
        member: &str,
        reg: &WorkspaceRegistries<'_>,
    ) -> Option<(String, String, String)> {
        let idx = GoWorkspaceIndex::from_files_iter(reg.files_by_path.values().copied());
        idx.external_by_alias
            .get(base)
            .map(|pkg| ("go".to_string(), pkg.clone(), member.to_string()))
    }
}

/// Resolves Go-specific cross-file semantics across all `ExtractedFile`s:
/// - Same-package directory sibling symbols (calls, type refs, struct embedding `extends`)
/// - Multi-file Go package imports (aliases, blank `_`, dot `.`)
/// - Structural interface satisfaction (`gr:implements`)
/// - `_test.go` `gr:verifies` edges from resolved test->production relations
pub fn resolve_go_supplement(files: &[ExtractedFile]) -> Pass2Output {
    let idx = GoWorkspaceIndex::from_files_iter(files.iter());
    let mut external_set: BTreeSet<ExternalSymbolRecord> = BTreeSet::new();
    let mut relation_map: BTreeMap<(String, &'static str, String), ResolutionConfidence> =
        BTreeMap::new();

    let go_files: Vec<&ExtractedFile> = files.iter().filter(|f| f.kind == FileKind::Go).collect();
    if go_files.is_empty() {
        return Pass2Output::default();
    }

    // Build per-(dir, package_name) symbol index & per-type method index.
    #[derive(Default)]
    struct PackageSymbols {
        non_test_files: Vec<String>,
        symbols_by_name: BTreeMap<String, Vec<(String, EntityKind, String)>>,
        methods_by_type: BTreeMap<String, BTreeMap<String, (String, String)>>,
        types_by_name: BTreeMap<String, (String, String)>,
    }

    let mut pkg_symbols: BTreeMap<(String, String), PackageSymbols> = BTreeMap::new();
    let mut dir_primary_pkg: BTreeMap<String, String> = BTreeMap::new();
    let mut test_entity_iris: BTreeSet<String> = BTreeSet::new();
    let mut test_module_iris: BTreeSet<String> = BTreeSet::new();
    let mut non_module_entity_iris: BTreeSet<String> = BTreeSet::new();

    #[derive(Clone)]
    struct GoInterfaceInfo {
        dir: String,
        iri: String,
        methods: Vec<(String, Option<usize>)>,
    }
    #[derive(Clone)]
    struct GoStructInfo {
        file_path: String,
        dir: String,
        name: String,
        iri: String,
        embedded: Vec<String>,
        own_methods: BTreeMap<String, Option<usize>>,
    }

    let mut interfaces: Vec<GoInterfaceInfo> = Vec::new();
    let mut structs: Vec<GoStructInfo> = Vec::new();

    for file in &go_files {
        let dir = parent_dir(&file.repo_rel_path).to_string();
        let pkg_name = extract_go_package_name(file).unwrap_or("main").to_string();
        if !file.is_test_file && !pkg_name.ends_with("_test") {
            dir_primary_pkg
                .entry(dir.clone())
                .or_insert_with(|| pkg_name.clone());
        }

        let mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();
        if file.is_test_file {
            test_entity_iris.insert(mod_iri.clone());
            test_module_iris.insert(mod_iri);
        }

        let ps = pkg_symbols.entry((dir.clone(), pkg_name)).or_default();
        if !file.is_test_file {
            ps.non_test_files.push(file.repo_rel_path.clone());
        }

        // Collect methods per enclosing type in this file first for struct/interface analysis
        let mut methods_in_file: BTreeMap<String, Vec<&ExtractedEntity>> = BTreeMap::new();
        for ent in &file.entities {
            let ent_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                .as_str()
                .to_string();
            if ent.kind != EntityKind::Module {
                non_module_entity_iris.insert(ent_iri.clone());
            }
            if ent.is_test_entity || file.is_test_file {
                test_entity_iris.insert(ent_iri.clone());
            }

            if let Some(ref enc) = ent.enclosing_type {
                methods_in_file.entry(enc.clone()).or_default().push(ent);
                ps.methods_by_type.entry(enc.clone()).or_default().insert(
                    ent.short_name.clone(),
                    (file.repo_rel_path.clone(), ent_iri),
                );
            } else {
                ps.symbols_by_name
                    .entry(ent.short_name.clone())
                    .or_default()
                    .push((file.repo_rel_path.clone(), ent.kind, ent_iri.clone()));
                if ent.kind == EntityKind::TypeDefinition {
                    ps.types_by_name.insert(
                        ent.short_name.clone(),
                        (file.repo_rel_path.clone(), ent_iri),
                    );
                }
            }
        }

        for ent in &file.entities {
            if ent.kind != EntityKind::TypeDefinition || ent.enclosing_type.is_some() {
                continue;
            }
            let ent_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                .as_str()
                .to_string();
            if is_go_interface_sig(&ent.signature) {
                let iface_methods: Vec<(String, Option<usize>)> = methods_in_file
                    .get(&ent.qualified_name)
                    .map(|list| {
                        list.iter()
                            .map(|m| (m.short_name.clone(), count_go_sig_params(&m.signature)))
                            .collect()
                    })
                    .unwrap_or_default();
                if !iface_methods.is_empty() {
                    interfaces.push(GoInterfaceInfo {
                        dir: dir.clone(),
                        iri: ent_iri,
                        methods: iface_methods,
                    });
                }
            } else if is_go_struct_sig(&ent.signature) {
                let embedded: Vec<String> = ent
                    .inheritances
                    .iter()
                    .filter(|i| i.kind == InheritanceKind::Extends)
                    .map(|i| i.target_name.clone())
                    .collect();
                let mut own_methods = BTreeMap::new();
                if let Some(list) = methods_in_file.get(&ent.qualified_name) {
                    for m in list {
                        own_methods.insert(m.short_name.clone(), count_go_sig_params(&m.signature));
                    }
                }
                structs.push(GoStructInfo {
                    file_path: file.repo_rel_path.clone(),
                    dir: dir.clone(),
                    name: ent.short_name.clone(),
                    iri: ent_iri,
                    embedded,
                    own_methods,
                });
            }
        }
    }

    // Merge methods defined across multiple files in the same package onto struct entries
    let mut pkg_struct_methods: BTreeMap<(String, String), BTreeMap<String, Option<usize>>> =
        BTreeMap::new();
    for st in &structs {
        let entry = pkg_struct_methods
            .entry((st.dir.clone(), st.name.clone()))
            .or_default();
        for (m, arity) in &st.own_methods {
            entry.insert(m.clone(), *arity);
        }
    }

    // Resolve imports, same-package siblings, multi-file package references, and embeddings per file.
    let mut file_imported_dirs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for file in &go_files {
        let cur_dir = parent_dir(&file.repo_rel_path).to_string();
        let pkg_name = extract_go_package_name(file).unwrap_or("main").to_string();
        let file_mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();

        enum GoImportBinding {
            InRepoDir(String),
            External(String),
        }

        let mut alias_map: BTreeMap<String, GoImportBinding> = BTreeMap::new();
        let mut dot_dirs: Vec<String> = Vec::new();
        let imported_dirs = file_imported_dirs
            .entry(file.repo_rel_path.clone())
            .or_default();

        for imp in &file.imports {
            if let Some(target_dir) = idx.resolve_target_dir(&file.repo_rel_path, &imp.module_spec)
            {
                imported_dirs.insert(target_dir.clone());
                if let Some(target_pkg) = dir_primary_pkg.get(&target_dir)
                    && let Some(ps) = pkg_symbols.get(&(target_dir.clone(), target_pkg.clone()))
                    && let Some(primary_file) = ps.non_test_files.first()
                    && primary_file != &file.repo_rel_path
                {
                    record_rel(
                        &mut relation_map,
                        file_mod_iri.clone(),
                        "dependsOn",
                        module_iri(primary_file).as_str().to_string(),
                        ResolutionConfidence::Resolved,
                    );
                }
                if imp.local_alias == "*" {
                    dot_dirs.push(target_dir);
                } else if !imp.local_alias.is_empty() {
                    alias_map.insert(
                        imp.local_alias.clone(),
                        GoImportBinding::InRepoDir(target_dir),
                    );
                }
            } else if !is_go_stdlib(&imp.module_spec) {
                let ext_pkg = idx.external_module_for_import(&imp.module_spec);
                external_set.insert(ExternalSymbolRecord {
                    ecosystem: "go".to_string(),
                    package: ext_pkg.clone(),
                    symbol: None,
                });
                let ext_iri = external_symbol_iri("go", &ext_pkg, None)
                    .as_str()
                    .to_string();
                record_rel(
                    &mut relation_map,
                    file_mod_iri.clone(),
                    "dependsOn",
                    ext_iri,
                    ResolutionConfidence::Resolved,
                );
                if !imp.local_alias.is_empty() && imp.local_alias != "*" {
                    alias_map.insert(imp.local_alias.clone(), GoImportBinding::External(ext_pkg));
                }
            }
        }

        let same_pkg_syms = pkg_symbols.get(&(cur_dir.clone(), pkg_name.clone()));

        let lookup_in_pkg_dir =
            |target_dir: &str, sym: &str| -> Option<(String, EntityKind, String)> {
                let target_pkg = dir_primary_pkg.get(target_dir)?;
                let ps = pkg_symbols.get(&(target_dir.to_string(), target_pkg.clone()))?;
                ps.symbols_by_name.get(sym).and_then(|v| v.first().cloned())
            };

        let lookup_method_in_dir =
            |target_dir: &str, ty_name: &str, member: &str| -> Option<(String, String)> {
                let target_pkg = dir_primary_pkg.get(target_dir)?;
                let ps = pkg_symbols.get(&(target_dir.to_string(), target_pkg.clone()))?;
                ps.methods_by_type
                    .get(ty_name)
                    .and_then(|m| m.get(member))
                    .cloned()
            };

        for ent in &file.entities {
            let ent_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                .as_str()
                .to_string();
            let source_is_callable =
                matches!(ent.kind, EntityKind::Callable | EntityKind::Endpoint);
            let call_kind = |target_kind: EntityKind| -> &'static str {
                if source_is_callable
                    && matches!(target_kind, EntityKind::Callable | EntityKind::Endpoint)
                {
                    "calls"
                } else {
                    "dependsOn"
                }
            };

            let local_vars: BTreeMap<&str, &str> = ent
                .local_var_types
                .iter()
                .map(|(v, t)| (v.as_str(), t.as_str()))
                .collect();

            for raw_ref in &ent.references {
                match raw_ref {
                    RawReference::DirectCall { name } => {
                        let mut hit = same_pkg_syms
                            .and_then(|ps| ps.symbols_by_name.get(name))
                            .and_then(|v| v.first().cloned());
                        if hit.is_none() {
                            for dd in &dot_dirs {
                                if let Some(h) = lookup_in_pkg_dir(dd, name) {
                                    hit = Some(h);
                                    break;
                                }
                            }
                        }
                        if let Some((target_file, kind, target_iri)) = hit {
                            record_rel(
                                &mut relation_map,
                                ent_iri.clone(),
                                call_kind(kind),
                                target_iri,
                                ResolutionConfidence::Resolved,
                            );
                            if target_file != file.repo_rel_path {
                                record_rel(
                                    &mut relation_map,
                                    file_mod_iri.clone(),
                                    "dependsOn",
                                    module_iri(&target_file).as_str().to_string(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                        }
                    }
                    RawReference::SymbolRef { name } => {
                        let mut hit = same_pkg_syms
                            .and_then(|ps| ps.symbols_by_name.get(name))
                            .and_then(|v| v.first().cloned());
                        if hit.is_none() {
                            for dd in &dot_dirs {
                                if let Some(h) = lookup_in_pkg_dir(dd, name) {
                                    hit = Some(h);
                                    break;
                                }
                            }
                        }
                        if let Some((target_file, _kind, target_iri)) = hit {
                            record_rel(
                                &mut relation_map,
                                ent_iri.clone(),
                                "dependsOn",
                                target_iri,
                                ResolutionConfidence::Resolved,
                            );
                            if target_file != file.repo_rel_path {
                                record_rel(
                                    &mut relation_map,
                                    file_mod_iri.clone(),
                                    "dependsOn",
                                    module_iri(&target_file).as_str().to_string(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                        }
                    }
                    RawReference::QualifiedTypeRef { base, member } => {
                        if let Some(binding) = alias_map.get(base) {
                            match binding {
                                GoImportBinding::InRepoDir(target_dir) => {
                                    if let Some((target_file, _kind, target_iri)) =
                                        lookup_in_pkg_dir(target_dir, member)
                                    {
                                        record_rel(
                                            &mut relation_map,
                                            ent_iri.clone(),
                                            "dependsOn",
                                            target_iri,
                                            ResolutionConfidence::Resolved,
                                        );
                                        if target_file != file.repo_rel_path {
                                            record_rel(
                                                &mut relation_map,
                                                file_mod_iri.clone(),
                                                "dependsOn",
                                                module_iri(&target_file).as_str().to_string(),
                                                ResolutionConfidence::Resolved,
                                            );
                                        }
                                    }
                                }
                                GoImportBinding::External(ext_pkg) => {
                                    external_set.insert(ExternalSymbolRecord {
                                        ecosystem: "go".to_string(),
                                        package: ext_pkg.clone(),
                                        symbol: Some(member.clone()),
                                    });
                                    let ext_iri = external_symbol_iri("go", ext_pkg, Some(member))
                                        .as_str()
                                        .to_string();
                                    record_rel(
                                        &mut relation_map,
                                        ent_iri.clone(),
                                        "dependsOn",
                                        ext_iri,
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                            }
                        }
                    }
                    RawReference::MemberCall { base, member, .. } => {
                        let mut resolved = false;
                        // 1. Package-qualified call `pkg.Func(...)`
                        if let Some(binding) = alias_map.get(base) {
                            match binding {
                                GoImportBinding::InRepoDir(target_dir) => {
                                    if let Some((target_file, kind, target_iri)) =
                                        lookup_in_pkg_dir(target_dir, member)
                                    {
                                        record_rel(
                                            &mut relation_map,
                                            ent_iri.clone(),
                                            call_kind(kind),
                                            target_iri,
                                            ResolutionConfidence::Resolved,
                                        );
                                        if target_file != file.repo_rel_path {
                                            record_rel(
                                                &mut relation_map,
                                                file_mod_iri.clone(),
                                                "dependsOn",
                                                module_iri(&target_file).as_str().to_string(),
                                                ResolutionConfidence::Resolved,
                                            );
                                        }
                                        resolved = true;
                                    }
                                }
                                GoImportBinding::External(ext_pkg) => {
                                    external_set.insert(ExternalSymbolRecord {
                                        ecosystem: "go".to_string(),
                                        package: ext_pkg.clone(),
                                        symbol: Some(member.clone()),
                                    });
                                    let ext_iri = external_symbol_iri("go", ext_pkg, Some(member))
                                        .as_str()
                                        .to_string();
                                    if source_is_callable {
                                        record_rel(
                                            &mut relation_map,
                                            ent_iri.clone(),
                                            "calls",
                                            ext_iri.clone(),
                                            ResolutionConfidence::Resolved,
                                        );
                                    }
                                    record_rel(
                                        &mut relation_map,
                                        ent_iri.clone(),
                                        "dependsOn",
                                        ext_iri,
                                        ResolutionConfidence::Resolved,
                                    );
                                    resolved = true;
                                }
                            }
                        }

                        // 2. Typed receiver or struct field call (`s.Method()` or `h.repo.Find()`)
                        if !resolved && let Some(&ty_name) = local_vars.get(base.as_str()) {
                            let hit = if let Some((pkg_alias, short_ty)) = ty_name.split_once('.') {
                                match alias_map.get(pkg_alias) {
                                    Some(GoImportBinding::InRepoDir(target_dir)) => {
                                        lookup_method_in_dir(target_dir, short_ty, member)
                                    }
                                    Some(GoImportBinding::External(ext_pkg)) => {
                                        external_set.insert(ExternalSymbolRecord {
                                            ecosystem: "go".to_string(),
                                            package: ext_pkg.clone(),
                                            symbol: Some(short_ty.to_string()),
                                        });
                                        let ext_iri =
                                            external_symbol_iri("go", ext_pkg, Some(short_ty))
                                                .as_str()
                                                .to_string();
                                        record_rel(
                                            &mut relation_map,
                                            ent_iri.clone(),
                                            "dependsOn",
                                            ext_iri,
                                            ResolutionConfidence::Resolved,
                                        );
                                        None
                                    }
                                    None => None,
                                }
                            } else {
                                same_pkg_syms
                                    .and_then(|ps| ps.methods_by_type.get(ty_name))
                                    .and_then(|m| m.get(member))
                                    .cloned()
                            };
                            if let Some((target_file, method_iri)) = hit {
                                record_rel(
                                    &mut relation_map,
                                    ent_iri.clone(),
                                    if source_is_callable {
                                        "calls"
                                    } else {
                                        "dependsOn"
                                    },
                                    method_iri,
                                    ResolutionConfidence::Resolved,
                                );
                                if target_file != file.repo_rel_path {
                                    record_rel(
                                        &mut relation_map,
                                        file_mod_iri.clone(),
                                        "dependsOn",
                                        module_iri(&target_file).as_str().to_string(),
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                            }
                        }
                    }
                }
            }

            // Struct embedding (`gr:extends`) across same-package & imported packages
            for inh in &ent.inheritances {
                if inh.kind != InheritanceKind::Extends {
                    continue;
                }
                let hit = if let Some((pkg_alias, sym)) = inh.target_name.split_once('.') {
                    match alias_map.get(pkg_alias) {
                        Some(GoImportBinding::InRepoDir(target_dir)) => {
                            lookup_in_pkg_dir(target_dir, sym).map(|(f, _, iri)| (f, iri))
                        }
                        _ => None,
                    }
                } else {
                    same_pkg_syms
                        .and_then(|ps| ps.types_by_name.get(&inh.target_name))
                        .cloned()
                };
                if let Some((_target_file, target_iri)) = hit {
                    record_rel(
                        &mut relation_map,
                        ent_iri.clone(),
                        "extends",
                        target_iri,
                        ResolutionConfidence::Resolved,
                    );
                }
            }
        }
    }

    // Structural Go interface satisfaction (`gr:implements`):
    // A struct implements an interface if its method set (own + embedded structs) covers
    // every method declared by the interface.
    for st in &structs {
        let mut method_set: BTreeMap<String, Option<usize>> = pkg_struct_methods
            .get(&(st.dir.clone(), st.name.clone()))
            .cloned()
            .unwrap_or_default();
        for emb in &st.embedded {
            let emb_leaf = emb.rsplit('.').next().unwrap_or(emb);
            for ((dir, sname), mset) in &pkg_struct_methods {
                if sname == emb_leaf && (dir == &st.dir || !mset.is_empty()) {
                    for (m, arity) in mset {
                        method_set.entry(m.clone()).or_insert(*arity);
                    }
                }
            }
        }
        if method_set.is_empty() {
            continue;
        }

        let st_imports = file_imported_dirs.get(&st.file_path);
        for iface in &interfaces {
            if iface.iri == st.iri {
                continue;
            }
            let same_dir = iface.dir == st.dir;
            let imported_iface = st_imports.is_some_and(|dirs| dirs.contains(&iface.dir));
            let matches_all = iface.methods.iter().all(|(m_name, m_arity)| {
                let Some(st_arity) = method_set.get(m_name) else {
                    return false;
                };
                match (m_arity, st_arity) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                }
            });
            if !matches_all {
                continue;
            }
            // For 1-method interfaces outside same/imported dir, still allow non-trivial custom
            // interfaces while avoiding accidental `String()` / `Error()` matches.
            if iface.methods.len() == 1
                && !same_dir
                && !imported_iface
                && matches!(iface.methods[0].0.as_str(), "String" | "Error" | "Close")
            {
                continue;
            }
            record_rel(
                &mut relation_map,
                st.iri.clone(),
                "implements",
                iface.iri.clone(),
                ResolutionConfidence::Resolved,
            );
        }
    }

    // Derive `gr:verifies` for Go test entities calling/depending on production Go entities
    let mut verifies = Vec::new();
    for ((src, kind, dst), conf) in &relation_map {
        if *conf == ResolutionConfidence::Resolved
            && matches!(*kind, "calls" | "dependsOn")
            && test_entity_iris.contains(src)
            && !test_entity_iris.contains(dst)
            && dst.starts_with("urn:grafr:entity:")
            && (non_module_entity_iris.contains(dst) || test_module_iris.contains(src))
        {
            verifies.push((src.clone(), dst.clone()));
        }
    }
    for (src, dst) in verifies {
        record_rel(
            &mut relation_map,
            src,
            "verifies",
            dst,
            ResolutionConfidence::Resolved,
        );
    }

    build_pass2_output(external_set, relation_map)
}

fn is_go_interface_sig(sig: &str) -> bool {
    sig.contains("interface{") || sig.contains("interface {")
}

fn is_go_struct_sig(sig: &str) -> bool {
    sig.contains("struct{") || sig.contains("struct {")
}

fn count_go_sig_params(sig: &str) -> Option<usize> {
    let open = sig.find('(')?;
    // Skip receiver `(...)` if method declaration `func (r *T) Name(...)`
    let after_func = if sig.trim_start().starts_with("func (") {
        let recv_close = sig[open + 1..].find(')')? + open + 1;
        let rest = &sig[recv_close + 1..];
        let next_open = rest.find('(')?;
        &rest[next_open + 1..]
    } else {
        &sig[open + 1..]
    };
    let close = after_func.find(')')?;
    let inner = after_func[..close].trim();
    if inner.is_empty() {
        return Some(0);
    }
    Some(inner.split(',').filter(|s| !s.trim().is_empty()).count())
}

fn record_rel(
    map: &mut BTreeMap<(String, &'static str, String), ResolutionConfidence>,
    src: String,
    kind: &'static str,
    dst: String,
    conf: ResolutionConfidence,
) {
    if src == dst {
        return;
    }
    map.entry((src, kind, dst))
        .and_modify(|existing| {
            if conf > *existing {
                *existing = conf;
            }
        })
        .or_insert(conf);
}

fn build_pass2_output(
    external_set: BTreeSet<ExternalSymbolRecord>,
    relation_map: BTreeMap<(String, &'static str, String), ResolutionConfidence>,
) -> Pass2Output {
    let mut relations = Vec::with_capacity(relation_map.len());
    let mut resolved_count = 0usize;
    let mut heuristic_count = 0usize;
    for ((source_iri, kind, target_iri), confidence) in relation_map {
        match confidence {
            ResolutionConfidence::Resolved => resolved_count += 1,
            ResolutionConfidence::Heuristic => heuristic_count += 1,
        }
        relations.push(ResolvedRelation {
            source_iri,
            kind,
            target_iri,
            confidence,
        });
    }
    Pass2Output {
        external_symbols: external_set.into_iter().collect(),
        relations,
        resolved_count,
        heuristic_count,
    }
}

pub fn is_go_stdlib(module_spec: &str) -> bool {
    let first = module_spec.split('/').next().unwrap_or(module_spec);
    // Go standard library packages never contain a dot in their first path segment.
    !first.is_empty() && !first.contains('.')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::languages::go::{extract_go_file, parse_go_mod};

    #[test]
    fn resolves_go_same_package_cross_package_interfaces_embeddings_and_tests() {
        let mod_file = parse_go_mod(
            "go.mod",
            "module example.com/acme/orders\ngo 1.23\nrequire github.com/go-chi/chi/v5 v5.0.12\n",
        );
        let repo_go = extract_go_file(
            "internal/orders/repository.go",
            r#"
package orders

type BaseRepo struct{}

func (b *BaseRepo) Ping() error { return nil }

type SqlOrderRepo struct {
    BaseRepo
}

func (r *SqlOrderRepo) SaveOrder(id string) error {
    return nil
}
"#,
        );
        let service_go = extract_go_file(
            "internal/orders/service.go",
            r#"
package orders

import (
    "github.com/go-chi/chi/v5"
    "example.com/acme/orders/internal/ports"
)

type OrderService struct {
    repo *SqlOrderRepo
    pub  ports.Publisher
}

func (s *OrderService) PlaceOrder(id string) error {
    _ = chi.NewRouter()
    if err := s.repo.SaveOrder(id); err != nil {
        return err
    }
    return s.pub.PublishOrder(id)
}
"#,
        );
        let ports_go = extract_go_file(
            "internal/ports/ports.go",
            r#"
package ports

type OrderSaver interface {
    SaveOrder(id string) error
}

type Publisher interface {
    PublishOrder(id string) error
}
"#,
        );
        let test_go = extract_go_file(
            "internal/orders/service_test.go",
            r#"
package orders

import "testing"

func TestPlaceOrder(t *testing.T) {
    svc := &OrderService{}
    _ = svc.PlaceOrder("ord-1")
}
"#,
        );

        let files = vec![mod_file, repo_go, service_go, ports_go, test_go];

        // 1. Test GoLanguagePack directly
        let reg = WorkspaceRegistries::new(&files);
        let pack = GoLanguagePack;
        match pack.resolve_import(
            "internal/orders/service.go",
            0,
            "example.com/acme/orders/internal/ports",
            None,
            &reg,
        ) {
            ModuleTarget::InRepo { file_path, .. } => {
                assert_eq!(file_path, "internal/ports/ports.go");
            }
            other => panic!("expected InRepo target, got {other:?}"),
        }
        match pack.resolve_import(
            "internal/orders/service.go",
            0,
            "github.com/go-chi/chi/v5",
            None,
            &reg,
        ) {
            ModuleTarget::External {
                ecosystem, package, ..
            } => {
                assert_eq!(ecosystem, "go");
                assert_eq!(package, "github.com/go-chi/chi/v5");
            }
            other => panic!("expected External target, got {other:?}"),
        }
        assert!(matches!(
            pack.resolve_import("internal/orders/service_test.go", 0, "testing", None, &reg),
            ModuleTarget::StdlibOrIgnored
        ));

        // 2. Test resolve_go_supplement
        let out = resolve_go_supplement(&files);
        let has_rel = |src: &str, kind: &str, dst: &str| {
            out.relations.iter().any(|r| {
                r.source_iri == src
                    && r.kind == kind
                    && r.target_iri == dst
                    && r.confidence == ResolutionConfidence::Resolved
            })
        };

        // Struct embedding `gr:extends`
        assert!(has_rel(
            "urn:grafr:entity:internal/orders/repository.go#SqlOrderRepo",
            "extends",
            "urn:grafr:entity:internal/orders/repository.go#BaseRepo"
        ));
        // Structural interface satisfaction `gr:implements` (SqlOrderRepo satisfies ports.OrderSaver)
        assert!(has_rel(
            "urn:grafr:entity:internal/orders/repository.go#SqlOrderRepo",
            "implements",
            "urn:grafr:entity:internal/ports/ports.go#OrderSaver"
        ));
        // Same-package struct field receiver call (`s.repo.SaveOrder`)
        assert!(has_rel(
            "urn:grafr:entity:internal/orders/service.go#OrderService::PlaceOrder",
            "calls",
            "urn:grafr:entity:internal/orders/repository.go#SqlOrderRepo::SaveOrder"
        ));
        // Cross-package interface method call (`s.pub.PublishOrder`)
        assert!(has_rel(
            "urn:grafr:entity:internal/orders/service.go#OrderService::PlaceOrder",
            "calls",
            "urn:grafr:entity:internal/ports/ports.go#Publisher::PublishOrder"
        ));
        // `_test.go` `gr:verifies`
        assert!(has_rel(
            "urn:grafr:entity:internal/orders/service_test.go#TestPlaceOrder",
            "verifies",
            "urn:grafr:entity:internal/orders/service.go#OrderService::PlaceOrder"
        ));
    }
}
