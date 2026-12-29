pub mod c_cpp;
pub mod csharp;
pub mod go;
pub mod java_jvm;
pub mod language_pack;
pub mod php;
pub mod python;
pub mod ruby;
pub mod rust;
pub mod sql;
pub mod ts_js;

use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::{code_entity_iri, external_symbol_iri, module_iri};

use crate::model::{
    EntityKind, ExternalSymbolRecord, ExtractedFile, FileKind, InheritanceKind, RawReference,
    ResolutionConfidence, ResolvedRelation,
};
use crate::resolve::c_cpp::{CCppLanguagePack, resolve_c_cpp_supplemental};
use crate::resolve::csharp::CSharpLanguagePack;
use crate::resolve::go::{GoLanguagePack, resolve_go_supplement};
use crate::resolve::java_jvm::{JvmLanguagePack, resolve_jvm_supplement};
use crate::resolve::language_pack::{
    LanguagePack, ModuleTarget, WorkspaceRegistries, join_rel_path, normalize_rel_segments,
    parent_dir,
};
use crate::resolve::php::PhpLanguagePack;
use crate::resolve::python::PythonPack;
use crate::resolve::ruby::RubyLanguagePack;
use crate::resolve::rust::RustPack;
use crate::resolve::sql::SqlPack;
use crate::resolve::ts_js::TsJsPack;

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
enum TransitiveLookupResult {
    Entity {
        file_path: String,
        entity_iri: String,
        kind: EntityKind,
    },
    Module {
        file_path: String,
    },
}

type QualifiedEntityMap = BTreeMap<(String, String), (EntityKind, String)>;
type ShortEntityEntry = (String, EntityKind, String);
type ShortEntityMap = BTreeMap<(String, String), Vec<ShortEntityEntry>>;

pub struct SchemaPack;

impl LanguagePack for SchemaPack {
    fn family(&self) -> &'static str {
        "schema"
    }

    fn resolve_import(
        &self,
        current_file: &str,
        _relative_level: usize,
        module_spec: &str,
        _imported_symbol: Option<&str>,
        reg: &WorkspaceRegistries<'_>,
    ) -> ModuleTarget {
        let raw_spec = module_spec.trim();
        let spec = raw_spec
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_string();
        if spec.is_empty() {
            return ModuleTarget::StdlibOrIgnored;
        }

        if spec.starts_with("google/protobuf/") {
            return ModuleTarget::StdlibOrIgnored;
        }

        let cur_dir = parent_dir(current_file);

        // 1. Check sibling directory / relative path first (`./common.yaml`, `../shared/a.yaml`, `common.proto`).
        let sibling = normalize_rel_segments(&join_rel_path(cur_dir, raw_spec));
        if !sibling.is_empty() && reg.files_by_path.contains_key(&sibling) {
            return ModuleTarget::InRepo {
                file_path: sibling,
                trailing_symbol: None,
            };
        }

        // 2. Walk ancestor directories up to repo root (`""`), handling proto roots such as `proto/`.
        let mut dir_cursor = cur_dir;
        while !dir_cursor.is_empty() {
            dir_cursor = parent_dir(dir_cursor);
            let cand = normalize_rel_segments(&join_rel_path(dir_cursor, &spec));
            if !cand.is_empty() && reg.files_by_path.contains_key(&cand) {
                return ModuleTarget::InRepo {
                    file_path: cand,
                    trailing_symbol: None,
                };
            }
        }

        // 3. Fallback: match unique `.proto` file anywhere in the repo matching the import suffix.
        if spec.ends_with(".proto") {
            let suffix = format!("/{spec}");
            let mut matches = reg
                .files_by_path
                .iter()
                .filter(|(p, f)| {
                    f.kind == FileKind::Protobuf && (*p == &spec || p.ends_with(&suffix))
                })
                .map(|(p, _)| p.clone());
            if let Some(first) = matches.next()
                && matches.next().is_none()
            {
                return ModuleTarget::InRepo {
                    file_path: first,
                    trailing_symbol: None,
                };
            }
            return ModuleTarget::External {
                ecosystem: "protobuf".to_string(),
                package: spec,
                subpath_symbol: None,
            };
        }

        ModuleTarget::StdlibOrIgnored
    }
}

static RUST_PACK: RustPack = RustPack;
static TS_JS_PACK: TsJsPack = TsJsPack;
static PYTHON_PACK: PythonPack = PythonPack;
static SQL_PACK: SqlPack = SqlPack;
static GO_PACK: GoLanguagePack = GoLanguagePack;
static JVM_PACK: JvmLanguagePack = JvmLanguagePack;
static CSHARP_PACK: CSharpLanguagePack = CSharpLanguagePack;
static PHP_PACK: PhpLanguagePack = PhpLanguagePack;
static RUBY_PACK: RubyLanguagePack = RubyLanguagePack;
static C_CPP_PACK: CCppLanguagePack = CCppLanguagePack;
static SCHEMA_PACK: SchemaPack = SchemaPack;

pub(crate) fn pack_for_kind(kind: FileKind) -> &'static dyn LanguagePack {
    match kind.language_family() {
        "rust" => &RUST_PACK,
        "ts_js" => &TS_JS_PACK,
        "python" => &PYTHON_PACK,
        "go" => &GO_PACK,
        "jvm" => &JVM_PACK,
        "csharp" => &CSHARP_PACK,
        "php" => &PHP_PACK,
        "ruby" => &RUBY_PACK,
        "c_cpp" => &C_CPP_PACK,
        "openapi" | "protobuf" => &SCHEMA_PACK,
        _ => &SQL_PACK,
    }
}

pub(crate) fn all_packs() -> [&'static dyn LanguagePack; 11] {
    [
        &RUST_PACK,
        &TS_JS_PACK,
        &PYTHON_PACK,
        &SQL_PACK,
        &GO_PACK,
        &JVM_PACK,
        &CSHARP_PACK,
        &PHP_PACK,
        &RUBY_PACK,
        &C_CPP_PACK,
        &SCHEMA_PACK,
    ]
}

struct Pass2SymbolIndex<'a> {
    reg: WorkspaceRegistries<'a>,
    entities_by_file_qname: QualifiedEntityMap,
    entities_by_file_short: ShortEntityMap,
    methods_by_type_iri: BTreeMap<String, BTreeMap<String, (String, bool)>>,
    callables_by_family_short: BTreeMap<(&'static str, String), Vec<(String, String)>>,
    test_entity_iris: BTreeSet<String>,
    test_module_iris: BTreeSet<String>,
    non_module_entity_iris: BTreeSet<String>,
    python_protocol_or_abc_iris: BTreeSet<String>,
}

pub fn resolve_cross_file_graph(files: &[ExtractedFile]) -> Pass2Output {
    let mut reg = WorkspaceRegistries::new(files);
    let mut entities_by_file_qname: QualifiedEntityMap = BTreeMap::new();
    let mut entities_by_file_short: ShortEntityMap = BTreeMap::new();
    let mut methods_by_type_iri: BTreeMap<String, BTreeMap<String, (String, bool)>> =
        BTreeMap::new();
    let mut callables_by_family_short: BTreeMap<(&'static str, String), Vec<(String, String)>> =
        BTreeMap::new();
    let mut test_entity_iris: BTreeSet<String> = BTreeSet::new();
    let mut test_module_iris: BTreeSet<String> = BTreeSet::new();
    let mut non_module_entity_iris: BTreeSet<String> = BTreeSet::new();
    let mut python_protocol_or_abc_iris: BTreeSet<String> = BTreeSet::new();

    let mut external_set: BTreeSet<ExternalSymbolRecord> = BTreeSet::new();
    let mut relation_map: BTreeMap<(String, &'static str, String), ResolutionConfidence> =
        BTreeMap::new();

    let mut record_relation =
        |src: String, kind: &'static str, dst: String, conf: ResolutionConfidence| {
            record_rel_entry(&mut relation_map, src, kind, dst, conf);
        };

    // Phase 1: Register manifests, configs, entities, and test flags.
    for file in files {
        let pack = pack_for_kind(file.kind);
        if file.kind.is_config_or_manifest() {
            pack.register_manifest_or_config(
                file,
                &mut reg,
                &mut external_set,
                &mut record_relation,
            );
        }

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
                test_entity_iris.insert(ent_iri.clone());
            }
            if file.kind == FileKind::Python
                && ent.kind == EntityKind::TypeDefinition
                && ent.inheritances.iter().any(|inh| {
                    matches!(
                        inh.target_name.as_str(),
                        "Protocol" | "typing.Protocol" | "ABC" | "abc.ABC"
                    )
                })
            {
                python_protocol_or_abc_iris.insert(ent_iri.clone());
            }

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

    for pack in all_packs() {
        pack.finalize_workspace(&mut reg, &mut external_set, &mut record_relation);
    }
    drop(record_relation);

    // Merge Go and JVM (Java + Kotlin) Pass-2 supplements before Phase 2's heuristic pass
    // so already-resolved receiver/field calls do not emit spurious Heuristic guesses.
    for sup in [resolve_go_supplement(files), resolve_jvm_supplement(files)] {
        external_set.extend(sup.external_symbols);
        for rel in sup.relations {
            record_rel_entry(
                &mut relation_map,
                rel.source_iri,
                rel.kind,
                rel.target_iri,
                rel.confidence,
            );
        }
    }

    let mut resolved_call_members: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for ((src, kind, dst), conf) in &relation_map {
        if *kind == "calls"
            && *conf == ResolutionConfidence::Resolved
            && let Some(leaf) = dst
                .rsplit("::")
                .next()
                .and_then(|s| s.rsplit('#').next())
                .filter(|s| !s.is_empty())
        {
            resolved_call_members
                .entry(src.clone())
                .or_default()
                .insert(leaf.to_string());
        }
    }

    let mut record_relation =
        |src: String, kind: &'static str, dst: String, conf: ResolutionConfidence| {
            record_rel_entry(&mut relation_map, src, kind, dst, conf);
        };

    let idx = Pass2SymbolIndex {
        reg,
        entities_by_file_qname,
        entities_by_file_short,
        methods_by_type_iri,
        callables_by_family_short,
        test_entity_iris,
        test_module_iris,
        non_module_entity_iris,
        python_protocol_or_abc_iris,
    };

    struct DeferredPythonInheritance {
        repo_rel_path: String,
        child_iri: String,
        target_name: String,
        bound_imports: BTreeMap<String, BoundTarget>,
        wildcard_modules: Vec<String>,
    }

    // Phase 2: Resolve imports, barrel re-exports, calls, type refs, and inheritances.
    let mut deferred_python_inheritances: Vec<DeferredPythonInheritance> = Vec::new();

    for file in files {
        let pack = pack_for_kind(file.kind);
        let file_mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();
        let mut bound_imports: BTreeMap<String, BoundTarget> = BTreeMap::new();
        let mut wildcard_modules: Vec<String> = Vec::new();

        for imp in &file.imports {
            let resolved_mod = pack.resolve_import(
                &file.repo_rel_path,
                imp.relative_level,
                &imp.module_spec,
                imp.imported_symbol.as_deref(),
                &idx.reg,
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
                            let mut visited = BTreeSet::new();
                            match lookup_entity_through_reexports(
                                &target_file,
                                sym,
                                &idx,
                                &mut visited,
                                0,
                            ) {
                                Some(TransitiveLookupResult::Entity {
                                    file_path: impl_file,
                                    entity_iri,
                                    kind,
                                }) => {
                                    if impl_file != file.repo_rel_path {
                                        record_relation(
                                            file_mod_iri.clone(),
                                            "dependsOn",
                                            module_iri(&impl_file).as_str().to_string(),
                                            ResolutionConfidence::Resolved,
                                        );
                                    }
                                    if !imp.local_alias.is_empty() {
                                        bound_imports.insert(
                                            imp.local_alias.clone(),
                                            BoundTarget::InRepoEntity {
                                                file_path: impl_file,
                                                entity_iri,
                                                kind,
                                            },
                                        );
                                    }
                                }
                                Some(TransitiveLookupResult::Module { file_path: sub_mod }) => {
                                    if sub_mod != file.repo_rel_path {
                                        record_relation(
                                            file_mod_iri.clone(),
                                            "dependsOn",
                                            module_iri(&sub_mod).as_str().to_string(),
                                            ResolutionConfidence::Resolved,
                                        );
                                    }
                                    if !imp.local_alias.is_empty() {
                                        bound_imports.insert(
                                            imp.local_alias.clone(),
                                            BoundTarget::InRepoModule { file_path: sub_mod },
                                        );
                                    }
                                }
                                None => {
                                    if !imp.local_alias.is_empty() {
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
                        None => {
                            if file.kind == FileKind::Protobuf && imp.local_alias.is_empty() {
                                wildcard_modules.push(target_file);
                            } else if !imp.local_alias.is_empty() {
                                if pack.allow_default_entity_match() {
                                    let mut visited = BTreeSet::new();
                                    if let Some(TransitiveLookupResult::Entity {
                                        file_path: impl_file,
                                        entity_iri,
                                        kind,
                                    }) = lookup_entity_through_reexports(
                                        &target_file,
                                        &imp.local_alias,
                                        &idx,
                                        &mut visited,
                                        0,
                                    ) {
                                        bound_imports.insert(
                                            imp.local_alias.clone(),
                                            BoundTarget::InRepoEntity {
                                                file_path: impl_file,
                                                entity_iri,
                                                kind,
                                            },
                                        );
                                        continue;
                                    }
                                }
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

        // Resolve top-level references (e.g. Vitest `describe`/`it`/`test` blocks in `.test.ts`)
        if !file.top_level_references.is_empty() {
            let empty_vars = BTreeMap::new();
            resolve_entity_references(
                file,
                pack,
                &file_mod_iri,
                &file_mod_iri,
                None,
                true,
                &file.top_level_references,
                &empty_vars,
                &bound_imports,
                &wildcard_modules,
                &idx,
                &resolved_call_members,
                &mut external_set,
                &mut record_relation,
            );
        }

        for ent in &file.entities {
            let source_is_callable =
                matches!(ent.kind, EntityKind::Callable | EntityKind::Endpoint);
            let ent_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                .as_str()
                .to_string();
            let local_vars: BTreeMap<&str, &str> = ent
                .local_var_types
                .iter()
                .map(|(v, t)| (v.as_str(), t.as_str()))
                .collect();

            resolve_entity_references(
                file,
                pack,
                &file_mod_iri,
                &ent_iri,
                ent.enclosing_type.as_deref(),
                source_is_callable,
                &ent.references,
                &local_vars,
                &bound_imports,
                &wildcard_modules,
                &idx,
                &resolved_call_members,
                &mut external_set,
                &mut record_relation,
            );

            // Resolve entity-level inheritances (`implements` / `extends`)
            for inh in &ent.inheritances {
                if file.kind == FileKind::Python {
                    deferred_python_inheritances.push(DeferredPythonInheritance {
                        repo_rel_path: file.repo_rel_path.clone(),
                        child_iri: ent_iri.clone(),
                        target_name: inh.target_name.clone(),
                        bound_imports: bound_imports.clone(),
                        wildcard_modules: wildcard_modules.clone(),
                    });
                } else if let Some(target_iri) = resolve_inheritance_target(
                    file,
                    pack,
                    &inh.target_name,
                    &bound_imports,
                    &wildcard_modules,
                    &idx,
                    &mut external_set,
                ) {
                    record_relation(
                        ent_iri.clone(),
                        inh.kind.relation_kind(),
                        target_iri,
                        ResolutionConfidence::Resolved,
                    );
                }
            }
        }

        // Resolve file-level inheritances (e.g. Rust `impl Trait for Type`)
        for inh in &file.inheritances {
            let child_iri_opt = lookup_entity_in_file(
                &file.repo_rel_path,
                &inh.child_qname,
                &idx.entities_by_file_qname,
                &idx.entities_by_file_short,
            )
            .map(|(_, iri)| iri)
            .or_else(|| match bound_imports.get(&inh.child_qname) {
                Some(BoundTarget::InRepoEntity { entity_iri, .. }) => Some(entity_iri.clone()),
                _ => None,
            });
            let Some(child_iri) = child_iri_opt else {
                continue;
            };
            if let Some(target_iri) = resolve_inheritance_target(
                file,
                pack,
                &inh.target_name,
                &bound_imports,
                &wildcard_modules,
                &idx,
                &mut external_set,
            ) {
                record_relation(
                    child_iri,
                    inh.kind.relation_kind(),
                    target_iri,
                    ResolutionConfidence::Resolved,
                );
            }
        }
    }

    // Resolve Python class inheritance with transitive Protocol/ABC detection (`gr:implements` vs `gr:extends`).
    let mut resolved_py_edges: Vec<(String, String, String)> = Vec::new();
    for item in deferred_python_inheritances {
        if let Some(file) = idx.reg.files_by_path.get(&item.repo_rel_path).copied()
            && let Some(target_iri) = resolve_inheritance_target(
                file,
                &PYTHON_PACK,
                &item.target_name,
                &item.bound_imports,
                &item.wildcard_modules,
                &idx,
                &mut external_set,
            )
        {
            resolved_py_edges.push((item.child_iri, target_iri, item.target_name));
        }
    }
    drop(record_relation);
    let protocol_iris = &idx.python_protocol_or_abc_iris;
    for (child_iri, target_iri, target_name) in resolved_py_edges {
        let leaf = target_name.rsplit('.').next().unwrap_or(&target_name);
        let is_implements = protocol_iris.contains(&target_iri)
            || leaf.ends_with("Protocol")
            || leaf.ends_with("ABC")
            || leaf.ends_with("Interface");
        let kind = if is_implements {
            InheritanceKind::Implements.relation_kind()
        } else {
            InheritanceKind::Extends.relation_kind()
        };
        record_rel_entry(
            &mut relation_map,
            child_iri,
            kind,
            target_iri,
            ResolutionConfidence::Resolved,
        );
    }

    // Run C/C++ supplemental Pass-2 resolution (header/source pairing, transitive includes,
    // pure-virtual `implements` upgrades, and C/C++ heuristic fallback) before `gr:verifies`.
    resolve_c_cpp_supplemental(files, &idx.reg, &mut relation_map);

    // Phase 3: Derive `gr:verifies` edges from test callables/modules to Resolved production CodeEntities.
    let mut verifies_edges: Vec<(String, String)> = Vec::new();
    for ((src, kind, dst), conf) in &relation_map {
        if *conf != ResolutionConfidence::Resolved
            || !matches!(*kind, "calls" | "dependsOn")
            || !idx.test_entity_iris.contains(src)
            || idx.test_entity_iris.contains(dst)
            || !dst.starts_with("urn:grafr:entity:")
        {
            continue;
        }
        let target_is_non_module = idx.non_module_entity_iris.contains(dst);
        let src_is_test_module = idx.test_module_iris.contains(src);
        if target_is_non_module || src_is_test_module {
            verifies_edges.push((src.clone(), dst.clone()));
        }
    }
    for (src, dst) in verifies_edges {
        record_rel_entry(
            &mut relation_map,
            src,
            "verifies",
            dst,
            ResolutionConfidence::Resolved,
        );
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

#[allow(clippy::too_many_arguments)]
fn resolve_entity_references(
    file: &ExtractedFile,
    pack: &dyn LanguagePack,
    file_mod_iri: &str,
    ent_iri: &str,
    enclosing_type: Option<&str>,
    source_is_callable: bool,
    references: &[RawReference],
    local_vars: &BTreeMap<&str, &str>,
    bound_imports: &BTreeMap<String, BoundTarget>,
    wildcard_modules: &[String],
    idx: &Pass2SymbolIndex<'_>,
    resolved_call_members: &BTreeMap<String, BTreeSet<String>>,
    external_set: &mut BTreeSet<ExternalSymbolRecord>,
    record_relation: &mut impl FnMut(String, &'static str, String, ResolutionConfidence),
) {
    let call_rel_for_target = |target_kind: EntityKind| -> &'static str {
        if source_is_callable && matches!(target_kind, EntityKind::Callable | EntityKind::Endpoint)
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

    for raw_ref in references {
        match raw_ref {
            RawReference::DirectCall { name } => {
                if let Some((kind, target_iri)) = lookup_same_file_callable_or_type(
                    &file.repo_rel_path,
                    enclosing_type,
                    name,
                    &idx.entities_by_file_qname,
                    &idx.entities_by_file_short,
                ) {
                    let rel_kind = call_rel_for_target(kind);
                    record_relation(
                        ent_iri.to_string(),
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
                                ent_iri.to_string(),
                                rel_kind,
                                target_iri.clone(),
                                ResolutionConfidence::Resolved,
                            );
                            if target_file != &file.repo_rel_path {
                                record_relation(
                                    file_mod_iri.to_string(),
                                    "dependsOn",
                                    module_iri(target_file).as_str().to_string(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                        }
                        BoundTarget::InRepoModule {
                            file_path: target_file,
                        } => {
                            let mut visited = BTreeSet::new();
                            if let Some(TransitiveLookupResult::Entity {
                                file_path: impl_file,
                                entity_iri: target_iri,
                                kind,
                            }) = lookup_entity_through_reexports(
                                target_file,
                                name,
                                idx,
                                &mut visited,
                                0,
                            ) {
                                let rel_kind = call_rel_for_target(kind);
                                record_relation(
                                    ent_iri.to_string(),
                                    rel_kind,
                                    target_iri,
                                    ResolutionConfidence::Resolved,
                                );
                                if impl_file != file.repo_rel_path {
                                    record_relation(
                                        file_mod_iri.to_string(),
                                        "dependsOn",
                                        module_iri(&impl_file).as_str().to_string(),
                                        ResolutionConfidence::Resolved,
                                    );
                                }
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
                            let ext_iri = external_symbol_iri(ecosystem, package, Some(sym))
                                .as_str()
                                .to_string();
                            if source_is_callable {
                                record_relation(
                                    ent_iri.to_string(),
                                    "calls",
                                    ext_iri.clone(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                            record_relation(
                                ent_iri.to_string(),
                                "dependsOn",
                                ext_iri,
                                ResolutionConfidence::Resolved,
                            );
                        }
                    }
                } else {
                    for wc_file in wildcard_modules {
                        let mut visited = BTreeSet::new();
                        if let Some(TransitiveLookupResult::Entity {
                            file_path: impl_file,
                            entity_iri: target_iri,
                            kind,
                        }) = lookup_entity_through_reexports(wc_file, name, idx, &mut visited, 0)
                        {
                            let rel_kind = call_rel_for_target(kind);
                            record_relation(
                                ent_iri.to_string(),
                                rel_kind,
                                target_iri,
                                ResolutionConfidence::Resolved,
                            );
                            if impl_file != file.repo_rel_path {
                                record_relation(
                                    file_mod_iri.to_string(),
                                    "dependsOn",
                                    module_iri(&impl_file).as_str().to_string(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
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
                            let mut visited = BTreeSet::new();
                            if let Some(TransitiveLookupResult::Entity {
                                file_path: impl_file,
                                entity_iri: target_iri,
                                ..
                            }) = lookup_entity_through_reexports(
                                target_file,
                                member,
                                idx,
                                &mut visited,
                                0,
                            ) {
                                record_relation(
                                    ent_iri.to_string(),
                                    "dependsOn",
                                    target_iri,
                                    ResolutionConfidence::Resolved,
                                );
                                if impl_file != file.repo_rel_path {
                                    record_relation(
                                        file_mod_iri.to_string(),
                                        "dependsOn",
                                        module_iri(&impl_file).as_str().to_string(),
                                        ResolutionConfidence::Resolved,
                                    );
                                }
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
                            let ext_iri = external_symbol_iri(ecosystem, package, Some(sym))
                                .as_str()
                                .to_string();
                            record_relation(
                                ent_iri.to_string(),
                                "dependsOn",
                                ext_iri,
                                ResolutionConfidence::Resolved,
                            );
                        }
                        BoundTarget::InRepoEntity { .. } => {}
                    }
                } else if let Some((eco, pkg, sym)) =
                    pack.resolve_unscoped_external(base, member, &idx.reg)
                {
                    external_set.insert(ExternalSymbolRecord {
                        ecosystem: eco.clone(),
                        package: pkg.clone(),
                        symbol: None,
                    });
                    external_set.insert(ExternalSymbolRecord {
                        ecosystem: eco.clone(),
                        package: pkg.clone(),
                        symbol: Some(sym.clone()),
                    });
                    let ext_iri = external_symbol_iri(&eco, &pkg, Some(&sym))
                        .as_str()
                        .to_string();
                    if source_is_callable {
                        record_relation(
                            ent_iri.to_string(),
                            "calls",
                            ext_iri.clone(),
                            ResolutionConfidence::Resolved,
                        );
                    }
                    record_relation(
                        ent_iri.to_string(),
                        "dependsOn",
                        ext_iri.clone(),
                        ResolutionConfidence::Resolved,
                    );
                    record_relation(
                        file_mod_iri.to_string(),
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
                    &idx.entities_by_file_qname,
                    &idx.entities_by_file_short,
                ) {
                    record_relation(
                        ent_iri.to_string(),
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
                                ent_iri.to_string(),
                                "dependsOn",
                                target_iri.clone(),
                                ResolutionConfidence::Resolved,
                            );
                            if target_file != &file.repo_rel_path {
                                record_relation(
                                    file_mod_iri.to_string(),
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
                            let ext_iri = external_symbol_iri(ecosystem, package, Some(sym))
                                .as_str()
                                .to_string();
                            if source_is_callable {
                                record_relation(
                                    ent_iri.to_string(),
                                    "calls",
                                    ext_iri.clone(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                            record_relation(
                                ent_iri.to_string(),
                                "dependsOn",
                                ext_iri,
                                ResolutionConfidence::Resolved,
                            );
                        }
                        BoundTarget::InRepoModule { .. } => {}
                    }
                } else {
                    for wc_file in wildcard_modules {
                        let mut visited = BTreeSet::new();
                        if let Some(TransitiveLookupResult::Entity {
                            file_path: impl_file,
                            entity_iri: target_iri,
                            ..
                        }) = lookup_entity_through_reexports(wc_file, name, idx, &mut visited, 0)
                        {
                            record_relation(
                                ent_iri.to_string(),
                                "dependsOn",
                                target_iri,
                                ResolutionConfidence::Resolved,
                            );
                            if impl_file != file.repo_rel_path {
                                record_relation(
                                    file_mod_iri.to_string(),
                                    "dependsOn",
                                    module_iri(&impl_file).as_str().to_string(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                        }
                    }
                }
            }

            RawReference::MemberCall {
                base,
                member,
                is_static_path,
            } => {
                let mut statically_resolved = false;

                if matches!(base.as_str(), "self" | "this" | "Self" | "cls")
                    && let Some(enc) = enclosing_type
                {
                    let qname = format!("{enc}::{member}");
                    if let Some((_, target_iri)) = idx
                        .entities_by_file_qname
                        .get(&(file.repo_rel_path.clone(), qname))
                    {
                        record_relation(
                            ent_iri.to_string(),
                            direct_call_rel,
                            target_iri.clone(),
                            ResolutionConfidence::Resolved,
                        );
                        statically_resolved = true;
                    }
                }

                if !statically_resolved && let Some(&ty_name) = local_vars.get(base.as_str()) {
                    if let Some((_, in_file_type_iri)) = lookup_entity_in_file(
                        &file.repo_rel_path,
                        ty_name,
                        &idx.entities_by_file_qname,
                        &idx.entities_by_file_short,
                    ) {
                        if let Some((method_iri, _)) = idx
                            .methods_by_type_iri
                            .get(&in_file_type_iri)
                            .and_then(|m| m.get(member))
                        {
                            record_relation(
                                ent_iri.to_string(),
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
                                if let Some((method_iri, _)) = idx
                                    .methods_by_type_iri
                                    .get(type_iri)
                                    .and_then(|m| m.get(member))
                                {
                                    record_relation(
                                        ent_iri.to_string(),
                                        direct_call_rel,
                                        method_iri.clone(),
                                        ResolutionConfidence::Resolved,
                                    );
                                    if target_file != &file.repo_rel_path {
                                        record_relation(
                                            file_mod_iri.to_string(),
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
                                let ext_iri = external_symbol_iri(ecosystem, package, Some(sym))
                                    .as_str()
                                    .to_string();
                                record_relation(
                                    ent_iri.to_string(),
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

                if !statically_resolved && let Some(bound) = bound_imports.get(base) {
                    match bound {
                        BoundTarget::InRepoModule {
                            file_path: target_file,
                        } => {
                            let mut visited = BTreeSet::new();
                            if let Some(TransitiveLookupResult::Entity {
                                file_path: impl_file,
                                entity_iri: target_iri,
                                kind,
                            }) = lookup_entity_through_reexports(
                                target_file,
                                member,
                                idx,
                                &mut visited,
                                0,
                            ) {
                                let rel_kind = call_rel_for_target(kind);
                                record_relation(
                                    ent_iri.to_string(),
                                    rel_kind,
                                    target_iri,
                                    ResolutionConfidence::Resolved,
                                );
                                if impl_file != file.repo_rel_path {
                                    record_relation(
                                        file_mod_iri.to_string(),
                                        "dependsOn",
                                        module_iri(&impl_file).as_str().to_string(),
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                                statically_resolved = true;
                            }
                        }
                        BoundTarget::InRepoEntity {
                            file_path: target_file,
                            entity_iri: type_iri,
                            ..
                        } => {
                            if let Some((method_iri, _)) = idx
                                .methods_by_type_iri
                                .get(type_iri)
                                .and_then(|m| m.get(member))
                            {
                                record_relation(
                                    ent_iri.to_string(),
                                    direct_call_rel,
                                    method_iri.clone(),
                                    ResolutionConfidence::Resolved,
                                );
                                if target_file != &file.repo_rel_path {
                                    record_relation(
                                        file_mod_iri.to_string(),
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
                            let ext_iri = external_symbol_iri(ecosystem, package, Some(sym))
                                .as_str()
                                .to_string();
                            if source_is_callable {
                                record_relation(
                                    ent_iri.to_string(),
                                    "calls",
                                    ext_iri.clone(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                            record_relation(
                                ent_iri.to_string(),
                                "dependsOn",
                                ext_iri,
                                ResolutionConfidence::Resolved,
                            );
                            statically_resolved = true;
                        }
                    }
                }

                if !statically_resolved {
                    let qname = format!("{base}::{member}");
                    if let Some((kind, target_iri)) = idx
                        .entities_by_file_qname
                        .get(&(file.repo_rel_path.clone(), qname))
                    {
                        let rel_kind = call_rel_for_target(*kind);
                        record_relation(
                            ent_iri.to_string(),
                            rel_kind,
                            target_iri.clone(),
                            ResolutionConfidence::Resolved,
                        );
                        statically_resolved = true;
                    }
                }

                if !statically_resolved && *is_static_path {
                    for wc_file in wildcard_modules {
                        let qname = format!("{base}::{member}");
                        let mut visited = BTreeSet::new();
                        if let Some(TransitiveLookupResult::Entity {
                            entity_iri: target_iri,
                            kind,
                            ..
                        }) =
                            lookup_entity_through_reexports(wc_file, &qname, idx, &mut visited, 0)
                        {
                            let rel_kind = call_rel_for_target(kind);
                            record_relation(
                                ent_iri.to_string(),
                                rel_kind,
                                target_iri,
                                ResolutionConfidence::Resolved,
                            );
                            statically_resolved = true;
                            break;
                        }
                    }
                }

                if !statically_resolved
                    && *is_static_path
                    && let Some((eco, pkg, sym)) =
                        pack.resolve_unscoped_external(base, member, &idx.reg)
                {
                    external_set.insert(ExternalSymbolRecord {
                        ecosystem: eco.clone(),
                        package: pkg.clone(),
                        symbol: None,
                    });
                    external_set.insert(ExternalSymbolRecord {
                        ecosystem: eco.clone(),
                        package: pkg.clone(),
                        symbol: Some(sym.clone()),
                    });
                    let ext_iri = external_symbol_iri(&eco, &pkg, Some(&sym))
                        .as_str()
                        .to_string();
                    if source_is_callable {
                        record_relation(
                            ent_iri.to_string(),
                            "calls",
                            ext_iri.clone(),
                            ResolutionConfidence::Resolved,
                        );
                    }
                    record_relation(
                        ent_iri.to_string(),
                        "dependsOn",
                        ext_iri.clone(),
                        ResolutionConfidence::Resolved,
                    );
                    record_relation(
                        file_mod_iri.to_string(),
                        "dependsOn",
                        ext_iri,
                        ResolutionConfidence::Resolved,
                    );
                    statically_resolved = true;
                }

                if source_is_callable
                    && !statically_resolved
                    && !*is_static_path
                    && !matches!(file.kind, FileKind::C | FileKind::Cpp)
                    && !resolved_call_members
                        .get(ent_iri)
                        .is_some_and(|members| members.contains(member))
                    && let Some(candidates) = idx
                        .callables_by_family_short
                        .get(&(file.kind.language_family(), member.clone()))
                {
                    for (_cand_file, cand_iri) in candidates {
                        if cand_iri != ent_iri {
                            record_relation(
                                ent_iri.to_string(),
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

fn resolve_inheritance_target(
    file: &ExtractedFile,
    pack: &dyn LanguagePack,
    raw_target: &str,
    bound_imports: &BTreeMap<String, BoundTarget>,
    wildcard_modules: &[String],
    idx: &Pass2SymbolIndex<'_>,
    external_set: &mut BTreeSet<ExternalSymbolRecord>,
) -> Option<String> {
    let target = raw_target.split('<').next().unwrap_or(raw_target).trim();
    if target.is_empty() {
        return None;
    }

    if let Some((_, target_iri)) = lookup_entity_in_file(
        &file.repo_rel_path,
        target,
        &idx.entities_by_file_qname,
        &idx.entities_by_file_short,
    ) {
        return Some(target_iri);
    }

    if let Some(bound) = bound_imports.get(target) {
        return match bound {
            BoundTarget::InRepoEntity { entity_iri, .. } => Some(entity_iri.clone()),
            BoundTarget::External {
                ecosystem,
                package,
                symbol,
            } => {
                let sym = symbol.as_deref().unwrap_or(target);
                external_set.insert(ExternalSymbolRecord {
                    ecosystem: ecosystem.clone(),
                    package: package.clone(),
                    symbol: Some(sym.to_string()),
                });
                Some(
                    external_symbol_iri(ecosystem, package, Some(sym))
                        .as_str()
                        .to_string(),
                )
            }
            BoundTarget::InRepoModule { .. } => None,
        };
    }

    // Qualified path like `traits::Service` or `mod.BaseClass` or `crate::traits::Service`
    if let Some((base, member)) = target.rsplit_once("::").or_else(|| target.rsplit_once('.')) {
        let base_top = base
            .split("::")
            .next()
            .and_then(|s| s.split('.').next())
            .unwrap_or(base)
            .trim();
        let member = member.trim();

        if let Some(bound) = bound_imports
            .get(base)
            .or_else(|| bound_imports.get(base_top))
        {
            match bound {
                BoundTarget::InRepoModule { file_path } => {
                    let mut visited = BTreeSet::new();
                    if let Some(TransitiveLookupResult::Entity { entity_iri, .. }) =
                        lookup_entity_through_reexports(file_path, member, idx, &mut visited, 0)
                    {
                        return Some(entity_iri);
                    }
                }
                BoundTarget::External {
                    ecosystem, package, ..
                } => {
                    external_set.insert(ExternalSymbolRecord {
                        ecosystem: ecosystem.clone(),
                        package: package.clone(),
                        symbol: Some(member.to_string()),
                    });
                    return Some(
                        external_symbol_iri(ecosystem, package, Some(member))
                            .as_str()
                            .to_string(),
                    );
                }
                BoundTarget::InRepoEntity { .. } => {}
            }
        }

        if let ModuleTarget::InRepo {
            file_path,
            trailing_symbol,
        } = pack.resolve_import(&file.repo_rel_path, 0, base, Some(member), &idx.reg)
        {
            let sym = trailing_symbol
                .as_deref()
                .map(|p| format!("{p}::{member}"))
                .unwrap_or_else(|| member.to_string());
            let mut visited = BTreeSet::new();
            if let Some(TransitiveLookupResult::Entity { entity_iri, .. }) =
                lookup_entity_through_reexports(&file_path, &sym, idx, &mut visited, 0)
            {
                return Some(entity_iri);
            }
        }

        if let Some((eco, pkg, sym)) = pack.resolve_unscoped_external(base_top, member, &idx.reg) {
            external_set.insert(ExternalSymbolRecord {
                ecosystem: eco.clone(),
                package: pkg.clone(),
                symbol: Some(sym.clone()),
            });
            return Some(
                external_symbol_iri(&eco, &pkg, Some(&sym))
                    .as_str()
                    .to_string(),
            );
        }
    }

    for wc_file in wildcard_modules {
        let mut visited = BTreeSet::new();
        if let Some(TransitiveLookupResult::Entity { entity_iri, .. }) =
            lookup_entity_through_reexports(wc_file, target, idx, &mut visited, 0)
        {
            return Some(entity_iri);
        }
    }

    None
}

fn lookup_entity_through_reexports(
    target_file: &str,
    sym: &str,
    idx: &Pass2SymbolIndex<'_>,
    visited: &mut BTreeSet<(String, String)>,
    depth: usize,
) -> Option<TransitiveLookupResult> {
    if depth > 16 || !visited.insert((target_file.to_string(), sym.to_string())) {
        return None;
    }

    if let Some((kind, entity_iri)) = lookup_entity_in_file(
        target_file,
        sym,
        &idx.entities_by_file_qname,
        &idx.entities_by_file_short,
    ) {
        return Some(TransitiveLookupResult::Entity {
            file_path: target_file.to_string(),
            entity_iri,
            kind,
        });
    }

    let file = idx.reg.files_by_path.get(target_file).copied()?;
    let pack = pack_for_kind(file.kind);

    // 1. Named re-exports (`export { Foo as Bar } from './x'`, `pub use ...`, `__init__.py`)
    for re in &file.re_exports {
        if re.is_wildcard {
            continue;
        }
        let exposed = re.alias.as_deref().or(re.exported_symbol.as_deref());
        if exposed != Some(sym) {
            continue;
        }
        let target = pack.resolve_import(
            target_file,
            re.relative_level,
            &re.source_module_spec,
            re.exported_symbol.as_deref(),
            &idx.reg,
        );
        if let ModuleTarget::InRepo {
            file_path: next_file,
            trailing_symbol,
        } = target
        {
            if re.exported_symbol.as_deref() == Some("*") {
                return Some(TransitiveLookupResult::Module {
                    file_path: next_file,
                });
            }
            let next_sym = match (&trailing_symbol, &re.exported_symbol) {
                (Some(p), Some(s)) if s != "*" => format!("{p}::{s}"),
                (None, Some(s)) => s.clone(),
                (Some(p), _) => p.clone(),
                _ => sym.to_string(),
            };
            if let Some(found) =
                lookup_entity_through_reexports(&next_file, &next_sym, idx, visited, depth + 1)
            {
                return Some(found);
            }
            // Support `from . import submodule` re-exported in `__init__.py`
            if re.source_module_spec.is_empty() && next_file != target_file {
                return Some(TransitiveLookupResult::Module {
                    file_path: next_file,
                });
            }
        }
    }

    // 2. Wildcard re-exports (`export * from './x'`, `pub use sub::*`, `from .sub import *`)
    let allowed_by_all = file
        .python_all
        .as_ref()
        .is_none_or(|all| all.iter().any(|item| item == sym));
    if allowed_by_all {
        for re in &file.re_exports {
            if !re.is_wildcard {
                continue;
            }
            let target = pack.resolve_import(
                target_file,
                re.relative_level,
                &re.source_module_spec,
                Some("*"),
                &idx.reg,
            );
            if let ModuleTarget::InRepo {
                file_path: next_file,
                trailing_symbol: _,
            } = target
                && let Some(found) =
                    lookup_entity_through_reexports(&next_file, sym, idx, visited, depth + 1)
            {
                return Some(found);
            }
        }
    }

    None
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

fn record_rel_entry(
    relation_map: &mut BTreeMap<(String, &'static str, String), ResolutionConfidence>,
    src: String,
    kind: &'static str,
    dst: String,
    conf: ResolutionConfidence,
) {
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
}
