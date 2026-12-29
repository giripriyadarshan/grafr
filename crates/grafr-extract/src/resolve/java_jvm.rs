use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::{code_entity_iri, external_symbol_iri, module_iri};

use crate::languages::java::extract_java_package_name;
use crate::languages::kotlin::extract_kotlin_package_name;
use crate::model::{
    EntityKind, ExternalSymbolRecord, ExtractedFile, FileKind, InheritanceKind, RawReference,
    ResolutionConfidence, ResolvedRelation,
};
use crate::resolve::Pass2Output;
use crate::resolve::language_pack::{
    LanguagePack, ModuleTarget, RelationRecorder, WorkspaceRegistries,
};

pub struct JvmLanguagePack;

#[derive(Debug, Clone)]
pub struct JvmSymbolEntry {
    pub file_path: String,
    pub entity_iri: String,
    pub kind: EntityKind,
    pub is_interface: bool,
    pub short_name: String,
}

#[derive(Debug, Default)]
pub struct JvmSymbolTable {
    pub by_pkg_and_name: BTreeMap<String, BTreeMap<String, Vec<JvmSymbolEntry>>>,
    pub types_by_fqn: BTreeMap<String, JvmSymbolEntry>,
    pub methods_by_type_iri: BTreeMap<String, BTreeMap<String, String>>,
    pub maven_coords: Vec<(String, String)>,
}

impl JvmSymbolTable {
    pub fn from_files(files: &[ExtractedFile]) -> Self {
        Self::from_files_iter(files.iter())
    }

    pub fn from_files_iter<'a>(iter: impl Iterator<Item = &'a ExtractedFile>) -> Self {
        let mut tbl = Self::default();
        for file in iter {
            match file.kind {
                FileKind::PomXml | FileKind::Gradle => {
                    if let Some(ref m) = file.manifest {
                        for dep in &m.external_packages {
                            if let Some((grp, art)) = dep.split_once(':') {
                                tbl.maven_coords.push((grp.to_string(), art.to_string()));
                            }
                        }
                    }
                }
                FileKind::Java | FileKind::Kotlin => {
                    let pkg = extract_jvm_package(file).unwrap_or("").to_string();
                    for ent in &file.entities {
                        let ent_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                            .as_str()
                            .to_string();
                        if let Some(ref enc) = ent.enclosing_type {
                            let enc_iri = code_entity_iri(&file.repo_rel_path, enc)
                                .as_str()
                                .to_string();
                            tbl.methods_by_type_iri
                                .entry(enc_iri)
                                .or_default()
                                .entry(ent.short_name.clone())
                                .or_insert(ent_iri);
                        } else {
                            let is_iface = ent.kind == EntityKind::TypeDefinition
                                && (ent.signature.contains("interface ")
                                    || ent.signature.starts_with("interface "));
                            let entry = JvmSymbolEntry {
                                file_path: file.repo_rel_path.clone(),
                                entity_iri: ent_iri,
                                kind: ent.kind,
                                is_interface: is_iface,
                                short_name: ent.short_name.clone(),
                            };
                            tbl.by_pkg_and_name
                                .entry(pkg.clone())
                                .or_default()
                                .entry(ent.short_name.clone())
                                .or_default()
                                .push(entry.clone());
                            if !pkg.is_empty() {
                                tbl.types_by_fqn
                                    .entry(format!("{pkg}.{}", ent.short_name))
                                    .or_insert(entry);
                            } else {
                                tbl.types_by_fqn
                                    .entry(ent.short_name.clone())
                                    .or_insert(entry);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        tbl.maven_coords.sort();
        tbl.maven_coords.dedup();
        tbl
    }

    pub fn lookup_pkg_symbol(&self, pkg: &str, name: &str) -> Option<&JvmSymbolEntry> {
        let map = self.by_pkg_and_name.get(pkg)?;
        let list = map.get(name)?;
        // Prefer non-test production entities first
        list.iter()
            .find(|e| !crate::walk::is_test_or_fixture_path(&e.file_path))
            .or_else(|| list.first())
    }

    pub fn resolve_maven_external(
        &self,
        module_spec: &str,
        sym: Option<&str>,
    ) -> (String, Option<String>) {
        // Match against declared Maven coordinates (`group:artifact`) by longest `group` prefix.
        let mut best: Option<(&str, &str)> = None;
        for (grp, art) in &self.maven_coords {
            if (module_spec == grp || module_spec.starts_with(&format!("{grp}.")))
                && best.is_none_or(|(bg, _)| grp.len() > bg.len())
            {
                best = Some((grp.as_str(), art.as_str()));
            }
        }
        if let Some((grp, art)) = best {
            return (format!("{grp}:{art}"), sym.map(ToOwned::to_owned));
        }

        // Heuristic coordinate fallback from package path (`org.junit.jupiter.api` -> `org.junit:jupiter`)
        let parts: Vec<&str> = module_spec.split('.').filter(|s| !s.is_empty()).collect();
        let pkg = if parts.len() >= 3 {
            format!("{}.{}:{}", parts[0], parts[1], parts[2])
        } else if parts.len() == 2 {
            format!("{}:{}", parts[0], parts[1])
        } else {
            module_spec.to_string()
        };
        (pkg, sym.map(ToOwned::to_owned))
    }
}

pub fn extract_jvm_package(file: &ExtractedFile) -> Option<&str> {
    match file.kind {
        FileKind::Java => extract_java_package_name(file),
        FileKind::Kotlin => extract_kotlin_package_name(file),
        _ => None,
    }
}

impl LanguagePack for JvmLanguagePack {
    fn family(&self) -> &'static str {
        "jvm"
    }

    fn register_manifest_or_config(
        &self,
        file: &ExtractedFile,
        _reg: &mut WorkspaceRegistries<'_>,
        external_set: &mut BTreeSet<ExternalSymbolRecord>,
        record_relation: RelationRecorder<'_>,
    ) {
        if !matches!(file.kind, FileKind::PomXml | FileKind::Gradle) {
            return;
        }
        let Some(ref manifest) = file.manifest else {
            return;
        };
        let mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();
        for dep in &manifest.external_packages {
            external_set.insert(ExternalSymbolRecord {
                ecosystem: "maven".to_string(),
                package: dep.clone(),
                symbol: None,
            });
            let ext_iri = external_symbol_iri("maven", dep, None).as_str().to_string();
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
        _current_file: &str,
        _relative_level: usize,
        module_spec: &str,
        imported_symbol: Option<&str>,
        reg: &WorkspaceRegistries<'_>,
    ) -> ModuleTarget {
        let tbl = JvmSymbolTable::from_files_iter(reg.files_by_path.values().copied());

        // 1. Direct symbol import (`import com.acme.billing.LedgerService;`)
        if let Some(sym) = imported_symbol.filter(|&s| s != "*") {
            if let Some(entry) = tbl.lookup_pkg_symbol(module_spec, sym) {
                return ModuleTarget::InRepo {
                    file_path: entry.file_path.clone(),
                    trailing_symbol: None,
                };
            }
            // Kotlin file facade (`import com.acme.billing.BillingExtensionsKt;`)
            if let Some(stem) = sym.strip_suffix("Kt")
                && let Some(pkg_map) = tbl.by_pkg_and_name.get(module_spec)
            {
                for entries in pkg_map.values() {
                    if let Some(hit) = entries.iter().find(|e| {
                        e.file_path.ends_with(&format!("/{stem}.kt"))
                            || e.file_path == format!("{stem}.kt")
                    }) {
                        return ModuleTarget::InRepo {
                            file_path: hit.file_path.clone(),
                            trailing_symbol: None,
                        };
                    }
                }
            }
            // Static import (`import static com.acme.billing.LedgerService.record;`) -> `module_spec` is FQN of class!
            if let Some(entry) = tbl.types_by_fqn.get(module_spec) {
                return ModuleTarget::InRepo {
                    file_path: entry.file_path.clone(),
                    trailing_symbol: Some(entry.short_name.clone()),
                };
            }
        }

        // 2. Wildcard package import (`import com.acme.billing.*;`)
        if imported_symbol == Some("*")
            && let Some(pkg_map) = tbl.by_pkg_and_name.get(module_spec)
            && let Some(first_entry) = pkg_map.values().flat_map(|v| v.iter()).next()
        {
            return ModuleTarget::InRepo {
                file_path: first_entry.file_path.clone(),
                trailing_symbol: None,
            };
        }

        if is_jvm_stdlib(module_spec) {
            return ModuleTarget::StdlibOrIgnored;
        }

        let sym_opt = imported_symbol.filter(|&s| s != "*");
        let (pkg, sub_sym) = tbl.resolve_maven_external(module_spec, sym_opt);
        ModuleTarget::External {
            ecosystem: "maven".to_string(),
            package: pkg,
            subpath_symbol: sub_sym,
        }
    }

    fn resolve_unscoped_external(
        &self,
        base: &str,
        member: &str,
        reg: &WorkspaceRegistries<'_>,
    ) -> Option<(String, String, String)> {
        let tbl = JvmSymbolTable::from_files_iter(reg.files_by_path.values().copied());
        if base.contains('.') && !is_jvm_stdlib(base) {
            let (pkg, _) = tbl.resolve_maven_external(base, Some(member));
            return Some(("maven".to_string(), pkg, member.to_string()));
        }
        None
    }
}

/// Resolves cross-language Java <-> Kotlin Pass-2 relations across all `ExtractedFile`s:
/// - Same-package sibling classes/functions across `src/main/{java,kotlin}` and `src/test/{java,kotlin}`
/// - Wildcard (`import pkg.*`), explicit, aliased, and static imports
/// - Field & constructor DI receiver calls (`private final LedgerService ledger; ledger.record(...)`)
/// - Kotlin extension function calls (`OrderSummary.formatted()`)
/// - Class vs interface inheritance (`gr:extends` vs `gr:implements`)
/// - JUnit / TestNG / Kotest `gr:verifies` edges
pub fn resolve_jvm_supplement(files: &[ExtractedFile]) -> Pass2Output {
    let tbl = JvmSymbolTable::from_files(files);
    let mut external_set: BTreeSet<ExternalSymbolRecord> = BTreeSet::new();
    let mut relation_map: BTreeMap<(String, &'static str, String), ResolutionConfidence> =
        BTreeMap::new();

    let jvm_files: Vec<&ExtractedFile> = files
        .iter()
        .filter(|f| matches!(f.kind, FileKind::Java | FileKind::Kotlin))
        .collect();
    if jvm_files.is_empty() {
        return Pass2Output::default();
    }

    let mut test_entity_iris: BTreeSet<String> = BTreeSet::new();
    let mut test_module_iris: BTreeSet<String> = BTreeSet::new();
    let mut non_module_entity_iris: BTreeSet<String> = BTreeSet::new();

    for file in &jvm_files {
        let mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();
        if file.is_test_file {
            test_entity_iris.insert(mod_iri.clone());
            test_module_iris.insert(mod_iri);
        }
        for ent in &file.entities {
            let ent_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                .as_str()
                .to_string();
            if ent.kind != EntityKind::Module {
                non_module_entity_iris.insert(ent_iri.clone());
            }
            if ent.is_test_entity || file.is_test_file {
                test_entity_iris.insert(ent_iri);
            }
        }
    }

    for file in &jvm_files {
        let cur_pkg = extract_jvm_package(file).unwrap_or("").to_string();
        let file_mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();

        #[derive(Clone)]
        enum JvmBinding {
            InRepo(JvmSymbolEntry),
            InRepoStaticMember {
                file_path: String,
                entity_iri: String,
                kind: EntityKind,
            },
            External {
                coord: String,
                symbol: Option<String>,
            },
        }

        let mut bindings: BTreeMap<String, JvmBinding> = BTreeMap::new();
        let mut wildcard_pkgs: Vec<String> = Vec::new();
        if !cur_pkg.is_empty() {
            wildcard_pkgs.push(cur_pkg.clone());
        }

        for imp in &file.imports {
            let sym = imp.imported_symbol.as_deref();
            if sym == Some("*") {
                if let Some(pkg_map) = tbl.by_pkg_and_name.get(&imp.module_spec) {
                    wildcard_pkgs.push(imp.module_spec.clone());
                    for entry in pkg_map.values().filter_map(|v| v.first()) {
                        if entry.file_path != file.repo_rel_path {
                            record_rel(
                                &mut relation_map,
                                file_mod_iri.clone(),
                                "dependsOn",
                                module_iri(&entry.file_path).as_str().to_string(),
                                ResolutionConfidence::Resolved,
                            );
                        }
                    }
                } else if !is_jvm_stdlib(&imp.module_spec) {
                    let (coord, _) = tbl.resolve_maven_external(&imp.module_spec, None);
                    external_set.insert(ExternalSymbolRecord {
                        ecosystem: "maven".to_string(),
                        package: coord.clone(),
                        symbol: None,
                    });
                    let ext_iri = external_symbol_iri("maven", &coord, None)
                        .as_str()
                        .to_string();
                    record_rel(
                        &mut relation_map,
                        file_mod_iri.clone(),
                        "dependsOn",
                        ext_iri,
                        ResolutionConfidence::Resolved,
                    );
                }
                continue;
            }

            if let Some(sym_name) = sym {
                if let Some(entry) = tbl.lookup_pkg_symbol(&imp.module_spec, sym_name) {
                    if entry.file_path != file.repo_rel_path {
                        record_rel(
                            &mut relation_map,
                            file_mod_iri.clone(),
                            "dependsOn",
                            module_iri(&entry.file_path).as_str().to_string(),
                            ResolutionConfidence::Resolved,
                        );
                    }
                    bindings.insert(imp.local_alias.clone(), JvmBinding::InRepo(entry.clone()));
                    continue;
                }

                // Static import `import static com.acme.LedgerService.record;`
                if let Some(owner_entry) = tbl.types_by_fqn.get(&imp.module_spec)
                    && let Some(member_iri) = tbl
                        .methods_by_type_iri
                        .get(&owner_entry.entity_iri)
                        .and_then(|m| m.get(sym_name))
                {
                    if owner_entry.file_path != file.repo_rel_path {
                        record_rel(
                            &mut relation_map,
                            file_mod_iri.clone(),
                            "dependsOn",
                            module_iri(&owner_entry.file_path).as_str().to_string(),
                            ResolutionConfidence::Resolved,
                        );
                    }
                    bindings.insert(
                        imp.local_alias.clone(),
                        JvmBinding::InRepoStaticMember {
                            file_path: owner_entry.file_path.clone(),
                            entity_iri: member_iri.clone(),
                            kind: EntityKind::Callable,
                        },
                    );
                    continue;
                }

                if !is_jvm_stdlib(&imp.module_spec) {
                    let (coord, sym_opt) =
                        tbl.resolve_maven_external(&imp.module_spec, Some(sym_name));
                    external_set.insert(ExternalSymbolRecord {
                        ecosystem: "maven".to_string(),
                        package: coord.clone(),
                        symbol: sym_opt.clone(),
                    });
                    let ext_iri = external_symbol_iri("maven", &coord, sym_opt.as_deref())
                        .as_str()
                        .to_string();
                    record_rel(
                        &mut relation_map,
                        file_mod_iri.clone(),
                        "dependsOn",
                        ext_iri,
                        ResolutionConfidence::Resolved,
                    );
                    bindings.insert(
                        imp.local_alias.clone(),
                        JvmBinding::External {
                            coord,
                            symbol: sym_opt,
                        },
                    );
                }
            }
        }

        let lookup_symbol = |name: &str| -> Option<JvmBinding> {
            if let Some(b) = bindings.get(name) {
                return Some(b.clone());
            }
            if let Some((pkg_part, sym_part)) = name.rsplit_once('.')
                && let Some(entry) = tbl.lookup_pkg_symbol(pkg_part, sym_part)
            {
                return Some(JvmBinding::InRepo(entry.clone()));
            }
            for pkg in &wildcard_pkgs {
                if let Some(entry) = tbl.lookup_pkg_symbol(pkg, name) {
                    return Some(JvmBinding::InRepo(entry.clone()));
                }
            }
            None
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
                        if let Some(binding) = lookup_symbol(name) {
                            match binding {
                                JvmBinding::InRepo(entry) => {
                                    record_rel(
                                        &mut relation_map,
                                        ent_iri.clone(),
                                        call_kind(entry.kind),
                                        entry.entity_iri.clone(),
                                        ResolutionConfidence::Resolved,
                                    );
                                    if entry.file_path != file.repo_rel_path {
                                        record_rel(
                                            &mut relation_map,
                                            file_mod_iri.clone(),
                                            "dependsOn",
                                            module_iri(&entry.file_path).as_str().to_string(),
                                            ResolutionConfidence::Resolved,
                                        );
                                    }
                                }
                                JvmBinding::InRepoStaticMember {
                                    file_path,
                                    entity_iri,
                                    kind,
                                } => {
                                    record_rel(
                                        &mut relation_map,
                                        ent_iri.clone(),
                                        call_kind(kind),
                                        entity_iri,
                                        ResolutionConfidence::Resolved,
                                    );
                                    if file_path != file.repo_rel_path {
                                        record_rel(
                                            &mut relation_map,
                                            file_mod_iri.clone(),
                                            "dependsOn",
                                            module_iri(&file_path).as_str().to_string(),
                                            ResolutionConfidence::Resolved,
                                        );
                                    }
                                }
                                JvmBinding::External { coord, symbol } => {
                                    let ext_iri =
                                        external_symbol_iri("maven", &coord, symbol.as_deref())
                                            .as_str()
                                            .to_string();
                                    record_rel(
                                        &mut relation_map,
                                        ent_iri.clone(),
                                        if source_is_callable {
                                            "calls"
                                        } else {
                                            "dependsOn"
                                        },
                                        ext_iri,
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                            }
                        } else if let Some(&this_ty) = local_vars.get("this") {
                            // Kotlin extension function calling method on receiver type `this`
                            if let Some(JvmBinding::InRepo(type_entry)) = lookup_symbol(this_ty)
                                && let Some(method_iri) = tbl
                                    .methods_by_type_iri
                                    .get(&type_entry.entity_iri)
                                    .and_then(|m| m.get(name))
                            {
                                record_rel(
                                    &mut relation_map,
                                    ent_iri.clone(),
                                    "calls",
                                    method_iri.clone(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                        }
                    }
                    RawReference::SymbolRef { name } => {
                        if let Some(JvmBinding::InRepo(entry)) = lookup_symbol(name) {
                            record_rel(
                                &mut relation_map,
                                ent_iri.clone(),
                                "dependsOn",
                                entry.entity_iri.clone(),
                                ResolutionConfidence::Resolved,
                            );
                            if entry.file_path != file.repo_rel_path {
                                record_rel(
                                    &mut relation_map,
                                    file_mod_iri.clone(),
                                    "dependsOn",
                                    module_iri(&entry.file_path).as_str().to_string(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                        } else if let Some(JvmBinding::External { coord, symbol }) =
                            lookup_symbol(name)
                        {
                            let ext_iri = external_symbol_iri("maven", &coord, symbol.as_deref())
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
                    RawReference::QualifiedTypeRef { base, member } => {
                        let fqn = format!("{base}.{member}");
                        if let Some(entry) = tbl.types_by_fqn.get(&fqn) {
                            record_rel(
                                &mut relation_map,
                                ent_iri.clone(),
                                "dependsOn",
                                entry.entity_iri.clone(),
                                ResolutionConfidence::Resolved,
                            );
                            if entry.file_path != file.repo_rel_path {
                                record_rel(
                                    &mut relation_map,
                                    file_mod_iri.clone(),
                                    "dependsOn",
                                    module_iri(&entry.file_path).as_str().to_string(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                        }
                    }
                    RawReference::MemberCall { base, member, .. } => {
                        let mut resolved = false;
                        // 1. Typed receiver / DI field / constructor param (`ledger.record(...)`)
                        if let Some(&ty_name) = local_vars.get(base.as_str())
                            && let Some(JvmBinding::InRepo(type_entry)) = lookup_symbol(ty_name)
                        {
                            if let Some(method_iri) = tbl
                                .methods_by_type_iri
                                .get(&type_entry.entity_iri)
                                .and_then(|m| m.get(member))
                            {
                                record_rel(
                                    &mut relation_map,
                                    ent_iri.clone(),
                                    if source_is_callable {
                                        "calls"
                                    } else {
                                        "dependsOn"
                                    },
                                    method_iri.clone(),
                                    ResolutionConfidence::Resolved,
                                );
                                if type_entry.file_path != file.repo_rel_path {
                                    record_rel(
                                        &mut relation_map,
                                        file_mod_iri.clone(),
                                        "dependsOn",
                                        module_iri(&type_entry.file_path).as_str().to_string(),
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                                resolved = true;
                            } else {
                                // Maybe a Kotlin extension function in same/imported package!
                                if let Some(JvmBinding::InRepo(ext_fn)) = lookup_symbol(member)
                                    && matches!(
                                        ext_fn.kind,
                                        EntityKind::Callable | EntityKind::Endpoint
                                    )
                                {
                                    record_rel(
                                        &mut relation_map,
                                        ent_iri.clone(),
                                        if source_is_callable {
                                            "calls"
                                        } else {
                                            "dependsOn"
                                        },
                                        ext_fn.entity_iri.clone(),
                                        ResolutionConfidence::Resolved,
                                    );
                                    if ext_fn.file_path != file.repo_rel_path {
                                        record_rel(
                                            &mut relation_map,
                                            file_mod_iri.clone(),
                                            "dependsOn",
                                            module_iri(&ext_fn.file_path).as_str().to_string(),
                                            ResolutionConfidence::Resolved,
                                        );
                                    }
                                    resolved = true;
                                }
                            }
                        }

                        // 2. Static / companion object call (`LedgerService.record(...)`)
                        if !resolved
                            && let Some(JvmBinding::InRepo(type_entry)) = lookup_symbol(base)
                            && let Some(method_iri) = tbl
                                .methods_by_type_iri
                                .get(&type_entry.entity_iri)
                                .and_then(|m| m.get(member))
                        {
                            record_rel(
                                &mut relation_map,
                                ent_iri.clone(),
                                if source_is_callable {
                                    "calls"
                                } else {
                                    "dependsOn"
                                },
                                method_iri.clone(),
                                ResolutionConfidence::Resolved,
                            );
                            if type_entry.file_path != file.repo_rel_path {
                                record_rel(
                                    &mut relation_map,
                                    file_mod_iri.clone(),
                                    "dependsOn",
                                    module_iri(&type_entry.file_path).as_str().to_string(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                            resolved = true;
                        }

                        // 3. External imported class static call (`Objects.requireNonNull` / `Assertions.assertEquals`)
                        if !resolved
                            && let Some(JvmBinding::External { coord, .. }) = bindings.get(base)
                        {
                            external_set.insert(ExternalSymbolRecord {
                                ecosystem: "maven".to_string(),
                                package: coord.clone(),
                                symbol: Some(member.clone()),
                            });
                            let ext_iri = external_symbol_iri("maven", coord, Some(member))
                                .as_str()
                                .to_string();
                            record_rel(
                                &mut relation_map,
                                ent_iri.clone(),
                                if source_is_callable {
                                    "calls"
                                } else {
                                    "dependsOn"
                                },
                                ext_iri,
                                ResolutionConfidence::Resolved,
                            );
                        }
                    }
                }
            }

            // Inheritance (`extends` / `implements`), refining Kotlin delegation specifiers via `is_interface`
            for inh in &ent.inheritances {
                if let Some(JvmBinding::InRepo(target_entry)) = lookup_symbol(&inh.target_name) {
                    let kind = if file.kind == FileKind::Kotlin {
                        if target_entry.is_interface {
                            InheritanceKind::Implements.relation_kind()
                        } else {
                            InheritanceKind::Extends.relation_kind()
                        }
                    } else {
                        inh.kind.relation_kind()
                    };
                    record_rel(
                        &mut relation_map,
                        ent_iri.clone(),
                        kind,
                        target_entry.entity_iri.clone(),
                        ResolutionConfidence::Resolved,
                    );
                    if target_entry.file_path != file.repo_rel_path {
                        record_rel(
                            &mut relation_map,
                            file_mod_iri.clone(),
                            "dependsOn",
                            module_iri(&target_entry.file_path).as_str().to_string(),
                            ResolutionConfidence::Resolved,
                        );
                    }
                }
            }
        }
    }

    // Derive `gr:verifies` from JVM test entities to Resolved non-test production entities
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

pub fn is_jvm_stdlib(module_spec: &str) -> bool {
    module_spec == "java"
        || module_spec.starts_with("java.")
        || module_spec == "kotlin"
        || module_spec.starts_with("kotlin.")
        || module_spec == "javax.annotation"
        || module_spec.starts_with("javax.sql.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::languages::java::{extract_java_file, parse_gradle, parse_pom_xml};
    use crate::languages::kotlin::extract_kotlin_file;

    #[test]
    fn resolves_cross_language_java_kotlin_di_inheritance_wildcards_and_verifies() {
        let pom = parse_pom_xml(
            "pom.xml",
            r#"
<project>
  <groupId>com.acme</groupId>
  <artifactId>billing</artifactId>
  <dependencies>
    <dependency>
      <groupId>org.springframework.boot</groupId>
      <artifactId>spring-boot-starter-web</artifactId>
    </dependency>
  </dependencies>
</project>
"#,
        );
        let gradle = parse_gradle(
            "build.gradle.kts",
            "group = \"com.acme\"\ndependencies {\n    implementation(\"org.jetbrains.exposed:exposed-core:0.50.0\")\n}\n",
        );

        let java_iface = extract_java_file(
            "src/main/java/com/acme/billing/LedgerPort.java",
            r#"
package com.acme.billing;

public interface LedgerPort {
    void record(String orderId);
}
"#,
        );
        let kotlin_impl = extract_kotlin_file(
            "src/main/kotlin/com/acme/billing/DefaultLedgerPort.kt",
            r#"
package com.acme.billing

class DefaultLedgerPort : LedgerPort {
    override fun record(orderId: String) {}
}

fun formatCents(cents: Long): String = "${cents}c"
"#,
        );
        let java_controller = extract_java_file(
            "src/main/java/com/acme/web/OrderController.java",
            r#"
package com.acme.web;

import com.acme.billing.*;
import org.springframework.web.bind.annotation.PostMapping;

public class OrderController {
    private final DefaultLedgerPort ledger;

    public OrderController(DefaultLedgerPort ledger) {
        this.ledger = ledger;
    }

    @PostMapping("/orders")
    public void createOrder() {
        ledger.record("ord-1");
    }
}
"#,
        );
        let kotlin_test = extract_kotlin_file(
            "src/test/kotlin/com/acme/billing/LedgerTest.kt",
            r#"
package com.acme.billing

class LedgerTest {
    private val port = DefaultLedgerPort()

    fun testRecord() {
        val label = formatCents(100)
        port.record(label)
    }
}
"#,
        );

        let files = vec![
            pom,
            gradle,
            java_iface,
            kotlin_impl,
            java_controller,
            kotlin_test,
        ];

        // 1. Test JvmLanguagePack
        let reg = WorkspaceRegistries::new(&files);
        let pack = JvmLanguagePack;
        match pack.resolve_import(
            "src/main/java/com/acme/web/OrderController.java",
            0,
            "com.acme.billing",
            Some("*"),
            &reg,
        ) {
            ModuleTarget::InRepo { file_path, .. } => {
                assert!(file_path.contains("com/acme/billing/"));
            }
            other => panic!("expected InRepo wildcard target, got {other:?}"),
        }
        match pack.resolve_import(
            "src/main/java/com/acme/web/OrderController.java",
            0,
            "org.springframework.boot.SpringApplication",
            Some("run"),
            &reg,
        ) {
            ModuleTarget::External {
                ecosystem, package, ..
            } => {
                assert_eq!(ecosystem, "maven");
                assert_eq!(package, "org.springframework.boot:spring-boot-starter-web");
            }
            other => panic!("expected Maven External target, got {other:?}"),
        }

        // 2. Test resolve_jvm_supplement cross-language resolution
        let out = resolve_jvm_supplement(&files);
        let has_rel = |src: &str, kind: &str, dst: &str| {
            out.relations.iter().any(|r| {
                r.source_iri == src
                    && r.kind == kind
                    && r.target_iri == dst
                    && r.confidence == ResolutionConfidence::Resolved
            })
        };

        // Kotlin class implements Java interface (`gr:implements`)
        assert!(has_rel(
            "urn:grafr:entity:src/main/kotlin/com/acme/billing/DefaultLedgerPort.kt#DefaultLedgerPort",
            "implements",
            "urn:grafr:entity:src/main/java/com/acme/billing/LedgerPort.java#LedgerPort"
        ));
        // Java controller DI field calls Kotlin class method (`Resolved`)
        assert!(has_rel(
            "urn:grafr:entity:src/main/java/com/acme/web/OrderController.java#OrderController::createOrder",
            "calls",
            "urn:grafr:entity:src/main/kotlin/com/acme/billing/DefaultLedgerPort.kt#DefaultLedgerPort::record"
        ));
        // Kotlin test calls Kotlin top-level function in same package (`gr:verifies`)
        assert!(has_rel(
            "urn:grafr:entity:src/test/kotlin/com/acme/billing/LedgerTest.kt#LedgerTest::testRecord",
            "verifies",
            "urn:grafr:entity:src/main/kotlin/com/acme/billing/DefaultLedgerPort.kt#formatCents"
        ));
        // Kotlin test calls DefaultLedgerPort::record (`gr:verifies`)
        assert!(has_rel(
            "urn:grafr:entity:src/test/kotlin/com/acme/billing/LedgerTest.kt#LedgerTest::testRecord",
            "verifies",
            "urn:grafr:entity:src/main/kotlin/com/acme/billing/DefaultLedgerPort.kt#DefaultLedgerPort::record"
        ));
    }

    #[test]
    fn polyglot_go_jvm_fixtures_resolve_and_link_across_go_java_kotlin_and_sql() {
        use crate::languages::go::{extract_go_file, parse_go_mod};
        use crate::languages::sql::extract_sql;
        use crate::resolve::go::resolve_go_supplement;
        use crate::tier2::compute_tier2_contract_link_quads;
        use std::path::Path;

        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../grafr-cli/tests/fixtures/polyglot_go_jvm");
        assert!(root.is_dir(), "expected fixture dir at {}", root.display());

        let read = |rel: &str| {
            std::fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
        };

        let files = vec![
            parse_go_mod("go_service/go.mod", &read("go_service/go.mod")),
            extract_go_file(
                "go_service/cmd/server/main.go",
                &read("go_service/cmd/server/main.go"),
            ),
            extract_go_file(
                "go_service/internal/ports/ports.go",
                &read("go_service/internal/ports/ports.go"),
            ),
            extract_go_file(
                "go_service/internal/orders/repository.go",
                &read("go_service/internal/orders/repository.go"),
            ),
            extract_go_file(
                "go_service/internal/orders/service.go",
                &read("go_service/internal/orders/service.go"),
            ),
            extract_go_file(
                "go_service/internal/orders/handler.go",
                &read("go_service/internal/orders/handler.go"),
            ),
            extract_go_file(
                "go_service/internal/events/kafka_publisher.go",
                &read("go_service/internal/events/kafka_publisher.go"),
            ),
            extract_go_file(
                "go_service/internal/orders/service_test.go",
                &read("go_service/internal/orders/service_test.go"),
            ),
            extract_sql(
                "go_service/migrations/001_orders.sql",
                &read("go_service/migrations/001_orders.sql"),
            ),
            parse_gradle(
                "jvm_service/settings.gradle.kts",
                &read("jvm_service/settings.gradle.kts"),
            ),
            parse_gradle(
                "jvm_service/build.gradle.kts",
                &read("jvm_service/build.gradle.kts"),
            ),
            parse_pom_xml("jvm_service/pom.xml", &read("jvm_service/pom.xml")),
            extract_java_file(
                "jvm_service/src/main/java/com/acme/billing/LedgerService.java",
                &read("jvm_service/src/main/java/com/acme/billing/LedgerService.java"),
            ),
            extract_kotlin_file(
                "jvm_service/src/main/kotlin/com/acme/billing/DefaultLedgerService.kt",
                &read("jvm_service/src/main/kotlin/com/acme/billing/DefaultLedgerService.kt"),
            ),
            extract_java_file(
                "jvm_service/src/main/java/com/acme/billing/OrderEntity.java",
                &read("jvm_service/src/main/java/com/acme/billing/OrderEntity.java"),
            ),
            extract_java_file(
                "jvm_service/src/main/java/com/acme/billing/OrderRepository.java",
                &read("jvm_service/src/main/java/com/acme/billing/OrderRepository.java"),
            ),
            extract_java_file(
                "jvm_service/src/main/java/com/acme/billing/OrderController.java",
                &read("jvm_service/src/main/java/com/acme/billing/OrderController.java"),
            ),
            extract_kotlin_file(
                "jvm_service/src/main/kotlin/com/acme/billing/KtorBillingRoutes.kt",
                &read("jvm_service/src/main/kotlin/com/acme/billing/KtorBillingRoutes.kt"),
            ),
            extract_kotlin_file(
                "jvm_service/src/main/kotlin/com/acme/billing/BillingKafkaConsumer.kt",
                &read("jvm_service/src/main/kotlin/com/acme/billing/BillingKafkaConsumer.kt"),
            ),
            extract_java_file(
                "jvm_service/src/test/java/com/acme/billing/OrderControllerTest.java",
                &read("jvm_service/src/test/java/com/acme/billing/OrderControllerTest.java"),
            ),
            extract_kotlin_file(
                "jvm_service/src/test/kotlin/com/acme/billing/DefaultLedgerServiceTest.kt",
                &read("jvm_service/src/test/kotlin/com/acme/billing/DefaultLedgerServiceTest.kt"),
            ),
        ];

        assert!(
            files.iter().all(|f| !f.has_parse_error),
            "expected zero parse errors across polyglot_go_jvm fixtures"
        );

        let go_out = resolve_go_supplement(&files);
        assert!(go_out.relations.iter().any(|r| {
            r.source_iri == "urn:grafr:entity:go_service/internal/orders/repository.go#SqlOrderRepo"
                && r.kind == "implements"
                && r.target_iri == "urn:grafr:entity:go_service/internal/ports/ports.go#OrderStore"
        }));
        assert!(go_out.relations.iter().any(|r| {
            r.source_iri == "urn:grafr:entity:go_service/internal/orders/service_test.go#TestCreateOrder"
                && r.kind == "verifies"
                && r.target_iri == "urn:grafr:entity:go_service/internal/orders/service.go#OrderService::CreateOrder"
        }));

        let jvm_out = resolve_jvm_supplement(&files);
        assert!(jvm_out.relations.iter().any(|r| {
            r.source_iri == "urn:grafr:entity:jvm_service/src/main/kotlin/com/acme/billing/DefaultLedgerService.kt#DefaultLedgerService"
                && r.kind == "implements"
                && r.target_iri == "urn:grafr:entity:jvm_service/src/main/java/com/acme/billing/LedgerService.java#LedgerService"
        }));
        assert!(jvm_out.relations.iter().any(|r| {
            r.source_iri == "urn:grafr:entity:jvm_service/src/main/java/com/acme/billing/OrderController.java#OrderController::recordOrderBilling"
                && r.kind == "calls"
                && r.target_iri == "urn:grafr:entity:jvm_service/src/main/kotlin/com/acme/billing/DefaultLedgerService.kt#DefaultLedgerService::recordEntry"
        }));
        assert!(jvm_out.relations.iter().any(|r| {
            r.source_iri == "urn:grafr:entity:jvm_service/src/test/java/com/acme/billing/OrderControllerTest.java#OrderControllerTest::testRecordOrderBilling"
                && r.kind == "verifies"
                && r.target_iri == "urn:grafr:entity:jvm_service/src/main/kotlin/com/acme/billing/DefaultLedgerService.kt#DefaultLedgerService::recordEntry"
        }));

        let contract_quads = compute_tier2_contract_link_quads(&files);
        let has_quad = |s: &str, p_local: &str, o: &str| {
            contract_quads.iter().any(|q| {
                q.subject.to_string().contains(s)
                    && q.predicate.as_str().ends_with(&format!("#{p_local}"))
                    && q.object.to_string().contains(o)
            })
        };
        // Go KafkaPublisher -> Kotlin BillingKafkaConsumer via events.orders.created
        assert!(has_quad(
            "go_service/internal/events/kafka_publisher.go#KafkaPublisher::PublishOrderCreated",
            "publishesTo",
            "jvm_service/src/main/kotlin/com/acme/billing/BillingKafkaConsumer.kt#BillingKafkaConsumer::onOrderCreated"
        ));
        // Go SqlOrderRepo -> SQL orders table (readsFrom / writesTo)
        assert!(has_quad(
            "go_service/internal/orders/repository.go#SqlOrderRepo::LoadOrder",
            "readsFrom",
            "go_service/migrations/001_orders.sql#orders"
        ));
        assert!(has_quad(
            "go_service/internal/orders/repository.go#SqlOrderRepo::SaveOrder",
            "writesTo",
            "go_service/migrations/001_orders.sql#orders"
        ));
        // Java OrderRepository -> JPA OrderEntity (readsFrom)
        assert!(has_quad(
            "jvm_service/src/main/java/com/acme/billing/OrderRepository.java#OrderRepository::findOrderById",
            "readsFrom",
            "jvm_service/src/main/java/com/acme/billing/OrderEntity.java#OrderEntity"
        ));
    }
}
