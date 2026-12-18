use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::{code_entity_iri, external_symbol_iri, module_iri};

use crate::manifests::normalize_pypi_name;
use crate::model::{
    EntityKind, ExternalSymbolRecord, ExtractedFile, FileKind, RawReference, ResolutionConfidence,
    ResolvedRelation,
};

#[derive(Debug, Default)]
pub struct Pass2Output {
    pub external_symbols: Vec<ExternalSymbolRecord>,
    pub relations: Vec<ResolvedRelation>,
    pub resolved_count: usize,
    pub heuristic_count: usize,
}

#[derive(Debug, Clone)]
enum BoundTarget {
    InRepoModule {
        file_path: String,
    },
    InRepoEntity {
        file_path: String,
        entity_iri: String,
        kind: EntityKind,
    },
    External {
        ecosystem: String,
        package: String,
        symbol: Option<String>,
    },
}

#[derive(Debug, Clone)]
enum ModuleTarget {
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

type QualifiedEntityMap = BTreeMap<(String, String), (EntityKind, String)>;
type ShortEntityEntry = (String, EntityKind, String);
type ShortEntityMap = BTreeMap<(String, String), Vec<ShortEntityEntry>>;

pub fn resolve_cross_file_graph(files: &[ExtractedFile]) -> Pass2Output {
    let mut files_by_path: BTreeMap<String, &ExtractedFile> = BTreeMap::new();
    let mut entities_by_file_qname: QualifiedEntityMap = BTreeMap::new();
    let mut entities_by_file_short: ShortEntityMap = BTreeMap::new();
    let mut methods_by_type_iri: BTreeMap<String, BTreeMap<String, (String, bool)>> =
        BTreeMap::new();
    let mut callables_by_family_short: BTreeMap<(&'static str, String), Vec<(String, String)>> =
        BTreeMap::new();

    // Workspace & manifest package registries
    let mut cargo_in_repo_crates: BTreeMap<String, String> = BTreeMap::new();
    let mut cargo_internal_names: BTreeSet<String> = BTreeSet::new();
    let mut cargo_manifest_dirs: Vec<String> = Vec::new();
    let mut cargo_external_by_ident: BTreeMap<String, String> = BTreeMap::new();
    let mut cargo_pending_deps: Vec<(String, String)> = Vec::new();

    let mut npm_in_repo_packages: BTreeMap<String, String> = BTreeMap::new();
    let mut npm_manifest_dirs: Vec<String> = Vec::new();

    let mut pypi_manifest_dirs: Vec<String> = Vec::new();
    let mut pypi_external_by_ident: BTreeMap<String, String> = BTreeMap::new();

    let mut external_set: BTreeSet<ExternalSymbolRecord> = BTreeSet::new();
    let mut relation_map: BTreeMap<(String, &'static str, String), ResolutionConfidence> =
        BTreeMap::new();

    let mut record_relation =
        |src: String, kind: &'static str, dst: String, conf: ResolutionConfidence| {
            if src == dst {
                return;
            }
            relation_map
                .entry((src, kind, dst))
                .and_modify(|existing| {
                    if conf > *existing {
                        *existing = conf;
                    }
                })
                .or_insert(conf);
        };

    for file in files {
        files_by_path.insert(file.repo_rel_path.clone(), file);

        if let Some(ref manifest) = file.manifest {
            let dir = parent_dir(&file.repo_rel_path).to_string();
            let mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();

            match file.kind {
                FileKind::CargoToml => {
                    cargo_manifest_dirs.push(dir.clone());
                    if let Some(ref pkg_name) = manifest.package_name {
                        let ident = pkg_name.replace('-', "_");
                        cargo_in_repo_crates.insert(ident.clone(), dir.clone());
                        cargo_internal_names.insert(pkg_name.clone());
                        cargo_internal_names.insert(ident);
                    }
                    for path_dep in &file.imports {
                        let resolved_dir =
                            normalize_rel_segments(&join_rel_path(&dir, &path_dep.local_alias));
                        cargo_internal_names.insert(path_dep.module_spec.clone());
                        let ident = path_dep.module_spec.replace('-', "_");
                        cargo_internal_names.insert(ident.clone());
                        cargo_in_repo_crates
                            .entry(ident)
                            .or_insert_with(|| resolved_dir.clone());
                        if let Some(ref real_pkg) = path_dep.imported_symbol {
                            cargo_internal_names.insert(real_pkg.clone());
                            let real_ident = real_pkg.replace('-', "_");
                            cargo_internal_names.insert(real_ident.clone());
                            cargo_in_repo_crates
                                .entry(real_ident)
                                .or_insert_with(|| resolved_dir.clone());
                        }
                    }
                    for dep in &manifest.external_packages {
                        cargo_pending_deps.push((mod_iri.clone(), dep.clone()));
                    }
                }
                FileKind::PackageJson => {
                    npm_manifest_dirs.push(dir.clone());
                    if let Some(ref pkg_name) = manifest.package_name {
                        npm_in_repo_packages.insert(pkg_name.clone(), dir);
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
                FileKind::PyprojectToml => {
                    pypi_manifest_dirs.push(dir);
                    for dep in &manifest.external_packages {
                        register_pypi_import_aliases(dep, &mut pypi_external_by_ident);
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
                _ => {}
            }
        }

        for ent in &file.entities {
            let ent_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                .as_str()
                .to_string();
            entities_by_file_qname.insert(
                (file.repo_rel_path.clone(), ent.qualified_name.clone()),
                (ent.kind, ent_iri.clone()),
            );
            entities_by_file_short
                .entry((file.repo_rel_path.clone(), ent.short_name.clone()))
                .or_default()
                .push((ent.qualified_name.clone(), ent.kind, ent_iri.clone()));

            if let Some(ref enc_type) = ent.enclosing_type {
                let type_iri = code_entity_iri(&file.repo_rel_path, enc_type)
                    .as_str()
                    .to_string();
                let has_concrete_body = !ent.references.is_empty()
                    || !ent.contracts.is_empty()
                    || !ent.local_var_types.is_empty()
                    || !ent.signature.trim_end().ends_with(';');
                let type_methods = methods_by_type_iri.entry(type_iri).or_default();
                let replace = match type_methods.get(&ent.short_name) {
                    None => true,
                    Some((_, existing_concrete)) => !*existing_concrete && has_concrete_body,
                };
                if replace {
                    type_methods
                        .insert(ent.short_name.clone(), (ent_iri.clone(), has_concrete_body));
                }
            }

            if matches!(ent.kind, EntityKind::Callable | EntityKind::Endpoint) {
                callables_by_family_short
                    .entry((file.kind.language_family(), ent.short_name.clone()))
                    .or_default()
                    .push((file.repo_rel_path.clone(), ent_iri));
            }
        }
    }

    // Exclude internal workspace crates (from any discovered `[package].name` or
    // `[workspace.dependencies]` `path = ...` entry) from `external_set` and external `dependsOn`.
    for (mod_iri, dep) in cargo_pending_deps {
        let ident = dep.replace('-', "_");
        if cargo_internal_names.contains(&dep)
            || cargo_internal_names.contains(&ident)
            || cargo_in_repo_crates.contains_key(&ident)
        {
            continue;
        }
        cargo_external_by_ident.insert(ident, dep.clone());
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

    let ctx = ModuleResolutionContext {
        files_by_path: &files_by_path,
        cargo_in_repo_crates: &cargo_in_repo_crates,
        cargo_internal_names: &cargo_internal_names,
        cargo_manifest_dirs: &cargo_manifest_dirs,
        cargo_external_by_ident: &cargo_external_by_ident,
        npm_in_repo_packages: &npm_in_repo_packages,
        npm_manifest_dirs: &npm_manifest_dirs,
        pypi_manifest_dirs: &pypi_manifest_dirs,
        pypi_external_by_ident: &pypi_external_by_ident,
    };

    for file in files {
        let file_mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();
        let mut bound_imports: BTreeMap<String, BoundTarget> = BTreeMap::new();
        let mut wildcard_modules: Vec<String> = Vec::new();

        // 1. Resolve file-level imports
        for imp in &file.imports {
            let resolved_mod = resolve_import_module(
                file,
                imp.relative_level,
                &imp.module_spec,
                imp.imported_symbol.as_deref(),
                &ctx,
            );
            match resolved_mod {
                ModuleTarget::InRepo {
                    file_path: target_file,
                    trailing_symbol,
                } => {
                    if target_file != file.repo_rel_path {
                        let target_mod_iri = module_iri(&target_file).as_str().to_string();
                        record_relation(
                            file_mod_iri.clone(),
                            "dependsOn",
                            target_mod_iri,
                            ResolutionConfidence::Resolved,
                        );
                    }

                    let effective_sym = match (&trailing_symbol, &imp.imported_symbol) {
                        (Some(_), Some(s)) if s == "*" => Some("*".to_string()),
                        (Some(prefix), Some(s)) => Some(format!("{prefix}::{s}")),
                        (None, Some(s)) => Some(s.clone()),
                        (Some(prefix), None) => Some(prefix.clone()),
                        (None, None) => None,
                    };

                    match effective_sym.as_deref() {
                        Some("*") => {
                            if imp.local_alias == "*" || imp.local_alias.is_empty() {
                                wildcard_modules.push(target_file);
                            } else {
                                bound_imports.insert(
                                    imp.local_alias.clone(),
                                    BoundTarget::InRepoModule {
                                        file_path: target_file,
                                    },
                                );
                            }
                        }
                        Some(sym) => {
                            if let Some((kind, ent_iri)) = lookup_entity_in_file(
                                &target_file,
                                sym,
                                &entities_by_file_qname,
                                &entities_by_file_short,
                            ) {
                                if !imp.local_alias.is_empty() {
                                    bound_imports.insert(
                                        imp.local_alias.clone(),
                                        BoundTarget::InRepoEntity {
                                            file_path: target_file,
                                            entity_iri: ent_iri,
                                            kind,
                                        },
                                    );
                                }
                            } else if !imp.local_alias.is_empty() {
                                bound_imports.insert(
                                    imp.local_alias.clone(),
                                    BoundTarget::InRepoModule {
                                        file_path: target_file,
                                    },
                                );
                            }
                        }
                        None => {
                            if !imp.local_alias.is_empty() {
                                // Default import in TS/JS may match an entity with same name or single exported entity
                                if file.kind != FileKind::Rust
                                    && file.kind != FileKind::Python
                                    && let Some((kind, ent_iri)) = lookup_entity_in_file(
                                        &target_file,
                                        &imp.local_alias,
                                        &entities_by_file_qname,
                                        &entities_by_file_short,
                                    )
                                {
                                    bound_imports.insert(
                                        imp.local_alias.clone(),
                                        BoundTarget::InRepoEntity {
                                            file_path: target_file,
                                            entity_iri: ent_iri,
                                            kind,
                                        },
                                    );
                                } else {
                                    bound_imports.insert(
                                        imp.local_alias.clone(),
                                        BoundTarget::InRepoModule {
                                            file_path: target_file,
                                        },
                                    );
                                }
                            }
                        }
                    }
                }
                ModuleTarget::External {
                    ecosystem,
                    package,
                    subpath_symbol,
                } => {
                    external_set.insert(ExternalSymbolRecord {
                        ecosystem: ecosystem.clone(),
                        package: package.clone(),
                        symbol: None,
                    });

                    let specific_sym = imp
                        .imported_symbol
                        .as_deref()
                        .filter(|&s| s != "*")
                        .map(ToOwned::to_owned)
                        .or(subpath_symbol);

                    if let Some(ref sym) = specific_sym {
                        external_set.insert(ExternalSymbolRecord {
                            ecosystem: ecosystem.clone(),
                            package: package.clone(),
                            symbol: Some(sym.clone()),
                        });
                    }

                    let target_ext_iri =
                        external_symbol_iri(&ecosystem, &package, specific_sym.as_deref())
                            .as_str()
                            .to_string();
                    record_relation(
                        file_mod_iri.clone(),
                        "dependsOn",
                        target_ext_iri,
                        ResolutionConfidence::Resolved,
                    );

                    if !imp.local_alias.is_empty() && imp.local_alias != "*" {
                        bound_imports.insert(
                            imp.local_alias.clone(),
                            BoundTarget::External {
                                ecosystem,
                                package,
                                symbol: specific_sym,
                            },
                        );
                    }
                }
                ModuleTarget::StdlibOrIgnored => {}
            }
        }

        // 2. Resolve entity-level calls, member calls, and type/symbol references
        for ent in &file.entities {
            let source_is_callable =
                matches!(ent.kind, EntityKind::Callable | EntityKind::Endpoint);
            let call_rel_for_target = |target_kind: EntityKind| -> &'static str {
                if source_is_callable
                    && matches!(target_kind, EntityKind::Callable | EntityKind::Endpoint)
                {
                    "calls"
                } else {
                    "dependsOn"
                }
            };
            let direct_call_rel = if source_is_callable {
                "calls"
            } else {
                "dependsOn"
            };
            let ent_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                .as_str()
                .to_string();
            let local_vars: BTreeMap<&str, &str> = ent
                .local_var_types
                .iter()
                .map(|(v, t)| (v.as_str(), t.as_str()))
                .collect();

            for raw_ref in &ent.references {
                match raw_ref {
                    RawReference::DirectCall { name } => {
                        if let Some((kind, target_iri)) = lookup_same_file_callable_or_type(
                            &file.repo_rel_path,
                            ent.enclosing_type.as_deref(),
                            name,
                            &entities_by_file_qname,
                            &entities_by_file_short,
                        ) {
                            let rel_kind = call_rel_for_target(kind);
                            record_relation(
                                ent_iri.clone(),
                                rel_kind,
                                target_iri,
                                ResolutionConfidence::Resolved,
                            );
                        } else if let Some(bound) = bound_imports.get(name) {
                            match bound {
                                BoundTarget::InRepoEntity {
                                    file_path: target_file,
                                    entity_iri: target_iri,
                                    kind,
                                } => {
                                    let rel_kind = call_rel_for_target(*kind);
                                    record_relation(
                                        ent_iri.clone(),
                                        rel_kind,
                                        target_iri.clone(),
                                        ResolutionConfidence::Resolved,
                                    );
                                    if target_file != &file.repo_rel_path {
                                        record_relation(
                                            file_mod_iri.clone(),
                                            "dependsOn",
                                            module_iri(target_file).as_str().to_string(),
                                            ResolutionConfidence::Resolved,
                                        );
                                    }
                                }
                                BoundTarget::InRepoModule {
                                    file_path: target_file,
                                } => {
                                    if let Some((kind, target_iri)) = lookup_entity_in_file(
                                        target_file,
                                        name,
                                        &entities_by_file_qname,
                                        &entities_by_file_short,
                                    ) {
                                        let rel_kind = call_rel_for_target(kind);
                                        record_relation(
                                            ent_iri.clone(),
                                            rel_kind,
                                            target_iri,
                                            ResolutionConfidence::Resolved,
                                        );
                                    }
                                }
                                BoundTarget::External {
                                    ecosystem,
                                    package,
                                    symbol,
                                } => {
                                    let sym = symbol.as_deref().unwrap_or(name.as_str());
                                    external_set.insert(ExternalSymbolRecord {
                                        ecosystem: ecosystem.clone(),
                                        package: package.clone(),
                                        symbol: Some(sym.to_string()),
                                    });
                                    let ext_iri =
                                        external_symbol_iri(ecosystem, package, Some(sym))
                                            .as_str()
                                            .to_string();
                                    if source_is_callable {
                                        record_relation(
                                            ent_iri.clone(),
                                            "calls",
                                            ext_iri.clone(),
                                            ResolutionConfidence::Resolved,
                                        );
                                    }
                                    record_relation(
                                        ent_iri.clone(),
                                        "dependsOn",
                                        ext_iri,
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                            }
                        } else {
                            for wc_file in &wildcard_modules {
                                if let Some((kind, target_iri)) = lookup_entity_in_file(
                                    wc_file,
                                    name,
                                    &entities_by_file_qname,
                                    &entities_by_file_short,
                                ) {
                                    let rel_kind = call_rel_for_target(kind);
                                    record_relation(
                                        ent_iri.clone(),
                                        rel_kind,
                                        target_iri,
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                            }
                        }
                    }

                    RawReference::QualifiedTypeRef { base, member } => {
                        if let Some(bound) = bound_imports.get(base) {
                            match bound {
                                BoundTarget::InRepoModule {
                                    file_path: target_file,
                                } => {
                                    if let Some((_, target_iri)) = lookup_entity_in_file(
                                        target_file,
                                        member,
                                        &entities_by_file_qname,
                                        &entities_by_file_short,
                                    ) {
                                        record_relation(
                                            ent_iri.clone(),
                                            "dependsOn",
                                            target_iri,
                                            ResolutionConfidence::Resolved,
                                        );
                                    }
                                }
                                BoundTarget::External {
                                    ecosystem,
                                    package,
                                    symbol,
                                } => {
                                    let sym = symbol.as_deref().unwrap_or(member.as_str());
                                    external_set.insert(ExternalSymbolRecord {
                                        ecosystem: ecosystem.clone(),
                                        package: package.clone(),
                                        symbol: Some(sym.to_string()),
                                    });
                                    let ext_iri =
                                        external_symbol_iri(ecosystem, package, Some(sym))
                                            .as_str()
                                            .to_string();
                                    record_relation(
                                        ent_iri.clone(),
                                        "dependsOn",
                                        ext_iri,
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                                BoundTarget::InRepoEntity { .. } => {}
                            }
                        } else if file.kind == FileKind::Rust
                            && let Some(pkg) = cargo_external_by_ident.get(base)
                        {
                            external_set.insert(ExternalSymbolRecord {
                                ecosystem: "cargo".to_string(),
                                package: pkg.clone(),
                                symbol: None,
                            });
                            external_set.insert(ExternalSymbolRecord {
                                ecosystem: "cargo".to_string(),
                                package: pkg.clone(),
                                symbol: Some(member.clone()),
                            });
                            let ext_iri = external_symbol_iri("cargo", pkg, Some(member))
                                .as_str()
                                .to_string();
                            if source_is_callable {
                                record_relation(
                                    ent_iri.clone(),
                                    "calls",
                                    ext_iri.clone(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                            record_relation(
                                ent_iri.clone(),
                                "dependsOn",
                                ext_iri.clone(),
                                ResolutionConfidence::Resolved,
                            );
                            record_relation(
                                file_mod_iri.clone(),
                                "dependsOn",
                                ext_iri,
                                ResolutionConfidence::Resolved,
                            );
                        }
                    }

                    RawReference::SymbolRef { name } => {
                        if let Some((_kind, target_iri)) = lookup_entity_in_file(
                            &file.repo_rel_path,
                            name,
                            &entities_by_file_qname,
                            &entities_by_file_short,
                        ) {
                            record_relation(
                                ent_iri.clone(),
                                "dependsOn",
                                target_iri,
                                ResolutionConfidence::Resolved,
                            );
                        } else if let Some(bound) = bound_imports.get(name) {
                            match bound {
                                BoundTarget::InRepoEntity {
                                    file_path: target_file,
                                    entity_iri: target_iri,
                                    ..
                                } => {
                                    record_relation(
                                        ent_iri.clone(),
                                        "dependsOn",
                                        target_iri.clone(),
                                        ResolutionConfidence::Resolved,
                                    );
                                    if target_file != &file.repo_rel_path {
                                        record_relation(
                                            file_mod_iri.clone(),
                                            "dependsOn",
                                            module_iri(target_file).as_str().to_string(),
                                            ResolutionConfidence::Resolved,
                                        );
                                    }
                                }
                                BoundTarget::External {
                                    ecosystem,
                                    package,
                                    symbol,
                                } => {
                                    let sym = symbol.as_deref().unwrap_or(name.as_str());
                                    external_set.insert(ExternalSymbolRecord {
                                        ecosystem: ecosystem.clone(),
                                        package: package.clone(),
                                        symbol: Some(sym.to_string()),
                                    });
                                    let ext_iri =
                                        external_symbol_iri(ecosystem, package, Some(sym))
                                            .as_str()
                                            .to_string();
                                    if source_is_callable {
                                        record_relation(
                                            ent_iri.clone(),
                                            "calls",
                                            ext_iri.clone(),
                                            ResolutionConfidence::Resolved,
                                        );
                                    }
                                    record_relation(
                                        ent_iri.clone(),
                                        "dependsOn",
                                        ext_iri,
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                                BoundTarget::InRepoModule { .. } => {}
                            }
                        }
                    }

                    RawReference::MemberCall {
                        base,
                        member,
                        is_static_path,
                    } => {
                        let mut statically_resolved = false;

                        // A. `self` / `this` / `Self` -> method on enclosing type
                        if matches!(base.as_str(), "self" | "this" | "Self" | "cls")
                            && let Some(ref enc) = ent.enclosing_type
                        {
                            let qname = format!("{enc}::{member}");
                            if let Some((_, target_iri)) =
                                entities_by_file_qname.get(&(file.repo_rel_path.clone(), qname))
                            {
                                record_relation(
                                    ent_iri.clone(),
                                    direct_call_rel,
                                    target_iri.clone(),
                                    ResolutionConfidence::Resolved,
                                );
                                statically_resolved = true;
                            }
                        }

                        // B. Local variable or typed parameter with known concrete type
                        if !statically_resolved
                            && let Some(&ty_name) = local_vars.get(base.as_str())
                        {
                            if let Some((_, in_file_type_iri)) = lookup_entity_in_file(
                                &file.repo_rel_path,
                                ty_name,
                                &entities_by_file_qname,
                                &entities_by_file_short,
                            ) {
                                if let Some((method_iri, _)) = methods_by_type_iri
                                    .get(&in_file_type_iri)
                                    .and_then(|m| m.get(member))
                                {
                                    record_relation(
                                        ent_iri.clone(),
                                        direct_call_rel,
                                        method_iri.clone(),
                                        ResolutionConfidence::Resolved,
                                    );
                                    statically_resolved = true;
                                }
                            } else if let Some(bound_ty) = bound_imports.get(ty_name) {
                                match bound_ty {
                                    BoundTarget::InRepoEntity {
                                        file_path: target_file,
                                        entity_iri: type_iri,
                                        ..
                                    } => {
                                        if let Some((method_iri, _)) = methods_by_type_iri
                                            .get(type_iri)
                                            .and_then(|m| m.get(member))
                                        {
                                            record_relation(
                                                ent_iri.clone(),
                                                direct_call_rel,
                                                method_iri.clone(),
                                                ResolutionConfidence::Resolved,
                                            );
                                            if target_file != &file.repo_rel_path {
                                                record_relation(
                                                    file_mod_iri.clone(),
                                                    "dependsOn",
                                                    module_iri(target_file).as_str().to_string(),
                                                    ResolutionConfidence::Resolved,
                                                );
                                            }
                                            statically_resolved = true;
                                        }
                                    }
                                    BoundTarget::External {
                                        ecosystem,
                                        package,
                                        symbol,
                                    } => {
                                        let sym = symbol.as_deref().unwrap_or(ty_name);
                                        external_set.insert(ExternalSymbolRecord {
                                            ecosystem: ecosystem.clone(),
                                            package: package.clone(),
                                            symbol: Some(sym.to_string()),
                                        });
                                        let ext_iri =
                                            external_symbol_iri(ecosystem, package, Some(sym))
                                                .as_str()
                                                .to_string();
                                        record_relation(
                                            ent_iri.clone(),
                                            "dependsOn",
                                            ext_iri,
                                            ResolutionConfidence::Resolved,
                                        );
                                        statically_resolved = true;
                                    }
                                    BoundTarget::InRepoModule { .. } => {}
                                }
                            }
                        }

                        // C. `base` directly matches an imported module, type, or external package
                        if !statically_resolved && let Some(bound) = bound_imports.get(base) {
                            match bound {
                                BoundTarget::InRepoModule {
                                    file_path: target_file,
                                } => {
                                    if let Some((kind, target_iri)) = lookup_entity_in_file(
                                        target_file,
                                        member,
                                        &entities_by_file_qname,
                                        &entities_by_file_short,
                                    ) {
                                        let rel_kind = call_rel_for_target(kind);
                                        record_relation(
                                            ent_iri.clone(),
                                            rel_kind,
                                            target_iri,
                                            ResolutionConfidence::Resolved,
                                        );
                                        statically_resolved = true;
                                    }
                                }
                                BoundTarget::InRepoEntity {
                                    file_path: target_file,
                                    entity_iri: type_iri,
                                    ..
                                } => {
                                    if let Some((method_iri, _)) = methods_by_type_iri
                                        .get(type_iri)
                                        .and_then(|m| m.get(member))
                                    {
                                        record_relation(
                                            ent_iri.clone(),
                                            direct_call_rel,
                                            method_iri.clone(),
                                            ResolutionConfidence::Resolved,
                                        );
                                        if target_file != &file.repo_rel_path {
                                            record_relation(
                                                file_mod_iri.clone(),
                                                "dependsOn",
                                                module_iri(target_file).as_str().to_string(),
                                                ResolutionConfidence::Resolved,
                                            );
                                        }
                                        statically_resolved = true;
                                    }
                                }
                                BoundTarget::External {
                                    ecosystem,
                                    package,
                                    symbol,
                                } => {
                                    let sym = symbol.as_deref().unwrap_or(member.as_str());
                                    external_set.insert(ExternalSymbolRecord {
                                        ecosystem: ecosystem.clone(),
                                        package: package.clone(),
                                        symbol: Some(sym.to_string()),
                                    });
                                    let ext_iri =
                                        external_symbol_iri(ecosystem, package, Some(sym))
                                            .as_str()
                                            .to_string();
                                    if source_is_callable {
                                        record_relation(
                                            ent_iri.clone(),
                                            "calls",
                                            ext_iri.clone(),
                                            ResolutionConfidence::Resolved,
                                        );
                                    }
                                    record_relation(
                                        ent_iri.clone(),
                                        "dependsOn",
                                        ext_iri,
                                        ResolutionConfidence::Resolved,
                                    );
                                    statically_resolved = true;
                                }
                            }
                        }

                        // D. `base` is an in-file TypeDefinition or inline module (`Type::method(...)`)
                        if !statically_resolved {
                            let qname = format!("{base}::{member}");
                            if let Some((kind, target_iri)) =
                                entities_by_file_qname.get(&(file.repo_rel_path.clone(), qname))
                            {
                                let rel_kind = call_rel_for_target(*kind);
                                record_relation(
                                    ent_iri.clone(),
                                    rel_kind,
                                    target_iri.clone(),
                                    ResolutionConfidence::Resolved,
                                );
                                statically_resolved = true;
                            }
                        }

                        // D2. Rust unscoped external crate path `sqlx::query(...)` without `use sqlx;`
                        if !statically_resolved
                            && *is_static_path
                            && file.kind == FileKind::Rust
                            && let Some(pkg) = cargo_external_by_ident.get(base)
                        {
                            external_set.insert(ExternalSymbolRecord {
                                ecosystem: "cargo".to_string(),
                                package: pkg.clone(),
                                symbol: None,
                            });
                            external_set.insert(ExternalSymbolRecord {
                                ecosystem: "cargo".to_string(),
                                package: pkg.clone(),
                                symbol: Some(member.clone()),
                            });
                            let ext_iri = external_symbol_iri("cargo", pkg, Some(member))
                                .as_str()
                                .to_string();
                            if source_is_callable {
                                record_relation(
                                    ent_iri.clone(),
                                    "calls",
                                    ext_iri.clone(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                            record_relation(
                                ent_iri.clone(),
                                "dependsOn",
                                ext_iri.clone(),
                                ResolutionConfidence::Resolved,
                            );
                            record_relation(
                                file_mod_iri.clone(),
                                "dependsOn",
                                ext_iri,
                                ResolutionConfidence::Resolved,
                            );
                            statically_resolved = true;
                        }

                        // E. Fallback: Unbound receiver method call -> `Heuristic` name match within language family
                        if source_is_callable
                            && !statically_resolved
                            && !*is_static_path
                            && let Some(candidates) = callables_by_family_short
                                .get(&(file.kind.language_family(), member.clone()))
                        {
                            for (_cand_file, cand_iri) in candidates {
                                if cand_iri != &ent_iri {
                                    record_relation(
                                        ent_iri.clone(),
                                        "calls",
                                        cand_iri.clone(),
                                        ResolutionConfidence::Heuristic,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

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

struct ModuleResolutionContext<'a> {
    files_by_path: &'a BTreeMap<String, &'a ExtractedFile>,
    cargo_in_repo_crates: &'a BTreeMap<String, String>,
    cargo_internal_names: &'a BTreeSet<String>,
    cargo_manifest_dirs: &'a [String],
    cargo_external_by_ident: &'a BTreeMap<String, String>,
    npm_in_repo_packages: &'a BTreeMap<String, String>,
    npm_manifest_dirs: &'a [String],
    pypi_manifest_dirs: &'a [String],
    pypi_external_by_ident: &'a BTreeMap<String, String>,
}

fn resolve_import_module(
    file: &ExtractedFile,
    relative_level: usize,
    module_spec: &str,
    imported_symbol: Option<&str>,
    ctx: &ModuleResolutionContext<'_>,
) -> ModuleTarget {
    match file.kind {
        FileKind::Rust => resolve_rust_module(&file.repo_rel_path, module_spec, ctx),
        FileKind::TypeScript | FileKind::Tsx | FileKind::JavaScript => {
            resolve_ts_module(&file.repo_rel_path, module_spec, ctx)
        }
        FileKind::Python => resolve_python_module(
            &file.repo_rel_path,
            relative_level,
            module_spec,
            imported_symbol,
            ctx,
        ),
        _ => ModuleTarget::StdlibOrIgnored,
    }
}

fn resolve_rust_module(
    current_file: &str,
    module_spec: &str,
    ctx: &ModuleResolutionContext<'_>,
) -> ModuleTarget {
    let segments: Vec<&str> = module_spec.split("::").filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return ModuleTarget::StdlibOrIgnored;
    }

    let first = segments[0];
    if matches!(first, "std" | "core" | "alloc" | "proc_macro" | "test") {
        return ModuleTarget::StdlibOrIgnored;
    }

    let crate_dir = nearest_ancestor_dir(current_file, ctx.cargo_manifest_dirs);
    let crate_src_dir = join_rel_path(&crate_dir, "src");

    if first == "crate" {
        return probe_rust_segments(&crate_src_dir, &segments[1..], ctx.files_by_path, true)
            .unwrap_or(ModuleTarget::StdlibOrIgnored);
    }

    if first == "self" {
        let base_dir = rust_submodule_base_dir(current_file);
        return probe_rust_segments(&base_dir, &segments[1..], ctx.files_by_path, true)
            .unwrap_or(ModuleTarget::StdlibOrIgnored);
    }

    if first == "super" {
        let mut base_dir = rust_submodule_base_dir(current_file);
        let mut idx = 0;
        while idx < segments.len() && segments[idx] == "super" {
            base_dir = parent_dir(&base_dir).to_string();
            idx += 1;
        }
        return probe_rust_segments(&base_dir, &segments[idx..], ctx.files_by_path, true)
            .unwrap_or(ModuleTarget::StdlibOrIgnored);
    }

    if let Some(target_crate_dir) = ctx.cargo_in_repo_crates.get(first) {
        let target_src = join_rel_path(target_crate_dir, "src");
        if let Some(found) =
            probe_rust_segments(&target_src, &segments[1..], ctx.files_by_path, true)
        {
            return found;
        }
    }

    if ctx.cargo_internal_names.contains(first) {
        return ModuleTarget::StdlibOrIgnored;
    }

    if let Some(pkg) = ctx.cargo_external_by_ident.get(first) {
        let subpath_symbol = (segments.len() > 1).then(|| segments[segments.len() - 1].to_string());
        return ModuleTarget::External {
            ecosystem: "cargo".to_string(),
            package: pkg.clone(),
            subpath_symbol,
        };
    }

    // Also check explicit sibling submodule files inside crate_src_dir without falling back to lib.rs/main.rs
    if let Some(found) = probe_rust_segments(&crate_src_dir, &segments, ctx.files_by_path, false) {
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

    // Walk from longest file prefix down to shortest so `crate::billing::CheckoutService`
    // resolves `src/billing.rs` with `trailing_symbol = Some("CheckoutService")`.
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

    // Inline item in crate root (`lib.rs` / `main.rs` / `mod.rs`) for crate/self/super/in-repo-crate paths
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

fn resolve_ts_module(
    current_file: &str,
    module_spec: &str,
    ctx: &ModuleResolutionContext<'_>,
) -> ModuleTarget {
    if module_spec.starts_with('.') {
        let base_dir = parent_dir(current_file);
        let joined = normalize_rel_segments(&join_rel_path(base_dir, module_spec));
        if let Some(found) = probe_ts_file(&joined, ctx.files_by_path) {
            return ModuleTarget::InRepo {
                file_path: found,
                trailing_symbol: None,
            };
        }
        return ModuleTarget::StdlibOrIgnored;
    }

    if let Some(alias_rest) = module_spec.strip_prefix("@/") {
        let pkg_dir = nearest_ancestor_dir(current_file, ctx.npm_manifest_dirs);
        for candidate_base in [join_rel_path(&pkg_dir, "src"), "src".to_string(), pkg_dir] {
            let joined = normalize_rel_segments(&join_rel_path(&candidate_base, alias_rest));
            if let Some(found) = probe_ts_file(&joined, ctx.files_by_path) {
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

    if let Some(ws_dir) = ctx.npm_in_repo_packages.get(&pkg_name) {
        let sub = module_spec
            .strip_prefix(&pkg_name)
            .unwrap_or("")
            .trim_start_matches('/');
        let base = if sub.is_empty() {
            join_rel_path(ws_dir, "src/index")
        } else {
            join_rel_path(&join_rel_path(ws_dir, "src"), sub)
        };
        if let Some(found) = probe_ts_file(&base, ctx.files_by_path) {
            return ModuleTarget::InRepo {
                file_path: found,
                trailing_symbol: None,
            };
        }
    }

    ModuleTarget::External {
        ecosystem: "npm".to_string(),
        package: pkg_name,
        subpath_symbol: None,
    }
}

fn probe_ts_file(
    stem_or_path: &str,
    files_by_path: &BTreeMap<String, &ExtractedFile>,
) -> Option<String> {
    if files_by_path.contains_key(stem_or_path) {
        return Some(stem_or_path.to_string());
    }

    let stripped = stem_or_path
        .strip_suffix(".js")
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

fn resolve_python_module(
    current_file: &str,
    relative_level: usize,
    module_spec: &str,
    imported_symbol: Option<&str>,
    ctx: &ModuleResolutionContext<'_>,
) -> ModuleTarget {
    let mod_rel = module_spec.replace('.', "/");

    if relative_level > 0 {
        let mut base = parent_dir(current_file).to_string();
        for _ in 1..relative_level {
            base = parent_dir(&base).to_string();
        }
        // Check `from . import pricing` where `imported_symbol` is actually a submodule file
        if mod_rel.is_empty()
            && let Some(sym) = imported_symbol
            && sym != "*"
        {
            let sub_cand = join_rel_path(&base, sym);
            if let Some(found) = probe_python_file(&sub_cand, ctx.files_by_path) {
                return ModuleTarget::InRepo {
                    file_path: found,
                    trailing_symbol: None,
                };
            }
        }
        let target_stem = join_rel_path(&base, &mod_rel);
        if let Some(found) = probe_python_file(&target_stem, ctx.files_by_path) {
            return ModuleTarget::InRepo {
                file_path: found,
                trailing_symbol: None,
            };
        }
        return ModuleTarget::StdlibOrIgnored;
    }

    // Absolute import: probe in-repo roots first (`""`, nearest `pyproject.toml` dir, `<dir>/src`, `"src"`)
    let py_pkg_dir = nearest_ancestor_dir(current_file, ctx.pypi_manifest_dirs);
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
            if let Some(found) = probe_python_file(&sub_stem, ctx.files_by_path) {
                return ModuleTarget::InRepo {
                    file_path: found,
                    trailing_symbol: None,
                };
            }
        }
        let stem = join_rel_path(root, &mod_rel);
        if let Some(found) = probe_python_file(&stem, ctx.files_by_path) {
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

    let pkg = ctx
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

fn lookup_entity_in_file(
    file_path: &str,
    sym: &str,
    by_qname: &QualifiedEntityMap,
    by_short: &ShortEntityMap,
) -> Option<(EntityKind, String)> {
    if let Some(hit) = by_qname.get(&(file_path.to_string(), sym.to_string())) {
        return Some(hit.clone());
    }
    let candidates = by_short.get(&(file_path.to_string(), sym.to_string()))?;
    // Prefer top-level symbols (no `::`) over nested methods when matching module exports
    if let Some((_, kind, iri)) = candidates.iter().find(|(q, _, _)| !q.contains("::")) {
        return Some((*kind, iri.clone()));
    }
    candidates
        .first()
        .map(|(_, kind, iri)| (*kind, iri.clone()))
}

fn lookup_same_file_callable_or_type(
    file_path: &str,
    enclosing_type: Option<&str>,
    name: &str,
    by_qname: &QualifiedEntityMap,
    by_short: &ShortEntityMap,
) -> Option<(EntityKind, String)> {
    if let Some(enc) = enclosing_type {
        let scoped = format!("{enc}::{name}");
        if let Some(hit) = by_qname.get(&(file_path.to_string(), scoped)) {
            return Some(hit.clone());
        }
    }
    lookup_entity_in_file(file_path, name, by_qname, by_short)
}

fn parent_dir(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((dir, _)) => dir,
        None => "",
    }
}

fn join_rel_path(base: &str, child: &str) -> String {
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

fn normalize_rel_segments(path: &str) -> String {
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

fn nearest_ancestor_dir(file_path: &str, candidate_dirs: &[String]) -> String {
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
