use std::collections::{BTreeMap, BTreeSet, VecDeque};

use grafr_core::iri::{code_entity_iri, external_symbol_iri, module_iri};

use crate::languages::c_cpp::type_has_pure_virtual_marker;
use crate::languages::{blake3_digest, source_line_count};
use crate::model::{
    EntityKind, ExternalSymbolRecord, ExtractedEntity, ExtractedFile, FileKind, ManifestInfo,
    ResolutionConfidence,
};
use crate::resolve::language_pack::{
    LanguagePack, ModuleTarget, RelationRecorder, WorkspaceRegistries, join_rel_path,
    nearest_ancestor_dir, normalize_rel_segments, parent_dir,
};

pub struct CCppLanguagePack;
pub type CCppPack = CCppLanguagePack;

impl LanguagePack for CCppLanguagePack {
    fn family(&self) -> &'static str {
        "c_cpp"
    }

    fn register_manifest_or_config(
        &self,
        file: &ExtractedFile,
        _reg: &mut WorkspaceRegistries<'_>,
        external_set: &mut BTreeSet<ExternalSymbolRecord>,
        record_relation: RelationRecorder<'_>,
    ) {
        if !matches!(file.kind, FileKind::CMakeLists | FileKind::CompileCommands) {
            return;
        }
        let Some(ref manifest) = file.manifest else {
            return;
        };
        let mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();
        for pkg in &manifest.external_packages {
            external_set.insert(ExternalSymbolRecord {
                ecosystem: "cmake".to_string(),
                package: pkg.clone(),
                symbol: None,
            });
            let ext_iri = external_symbol_iri("cmake", pkg, None).as_str().to_string();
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
        _imported_symbol: Option<&str>,
        reg: &WorkspaceRegistries<'_>,
    ) -> ModuleTarget {
        if module_spec.starts_with("__using_ns__::") || module_spec.starts_with("__using_sym__::") {
            return ModuleTarget::StdlibOrIgnored;
        }

        let spec = module_spec
            .trim()
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_string();
        if spec.is_empty() {
            return ModuleTarget::StdlibOrIgnored;
        }

        // 1. Quote `#include "foo/bar.hpp"` searches relative to current_file's directory first.
        if relative_level > 0 {
            let cur_dir = parent_dir(current_file);
            let rel_cand = normalize_rel_segments(&join_rel_path(cur_dir, &spec));
            if reg.files_by_path.contains_key(&rel_cand) {
                return ModuleTarget::InRepo {
                    file_path: rel_cand,
                    trailing_symbol: None,
                };
            }
        }

        // 2. Search configured include roots from `compile_commands.json` and `CMakeLists.txt`.
        let include_roots = collect_ordered_include_roots(current_file, reg);
        for root in &include_roots {
            if let Some(found) = probe_include_root(root, &spec, &reg.files_by_path) {
                return ModuleTarget::InRepo {
                    file_path: found,
                    trailing_symbol: None,
                };
            }
        }

        // 3. Implicit in-repo fallback roots (`<project>/include`, `include`, and for `"..."` also `<project>/src`, root).
        let project_dirs: Vec<String> = reg
            .files_by_path
            .iter()
            .filter(|(_, f)| matches!(f.kind, FileKind::CMakeLists | FileKind::CompileCommands))
            .map(|(p, _)| parent_dir(p).to_string())
            .filter(|d| !d.is_empty())
            .collect();
        let nearest_proj = nearest_ancestor_dir(current_file, &project_dirs);

        let mut fallback_roots = Vec::new();
        if !nearest_proj.is_empty() {
            fallback_roots.push(join_rel_path(&nearest_proj, "include"));
        }
        fallback_roots.push("include".to_string());
        if relative_level > 0 {
            if !nearest_proj.is_empty() {
                fallback_roots.push(join_rel_path(&nearest_proj, "src"));
                fallback_roots.push(nearest_proj);
            }
            fallback_roots.push("src".to_string());
            fallback_roots.push(String::new());
        }

        for root in &fallback_roots {
            let cand = normalize_rel_segments(&join_rel_path(root, &spec));
            if reg.files_by_path.contains_key(&cand) {
                return ModuleTarget::InRepo {
                    file_path: cand,
                    trailing_symbol: None,
                };
            }
        }

        // 4. Filter standard C / C++ / POSIX library headers.
        if is_c_cpp_stdlib_header(&spec) {
            return ModuleTarget::StdlibOrIgnored;
        }

        // 5. Third-party external header -> `urn:grafr:ext:c:<header>`.
        ModuleTarget::External {
            ecosystem: "c".to_string(),
            package: spec,
            subpath_symbol: None,
        }
    }
}

pub fn extract_cmake_manifest(repo_rel_path: &str, source: &str) -> ExtractedFile {
    let (has_parse_error, manifest) = parse_cmake_lists(repo_rel_path, source);
    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::CMakeLists,
        has_parse_error,
        is_test_file: false,
        module_signature: format!("manifest {repo_rel_path}"),
        module_body_digest: blake3_digest(source.trim()),
        module_doc_summary: None,
        line_count: source_line_count(source),
        imports: Vec::new(),
        re_exports: Vec::new(),
        inheritances: Vec::new(),
        top_level_references: Vec::new(),
        entities: Vec::new(),
        manifest,
        ts_config: None,
        python_all: None,
        router_mounts: Vec::new(),
    }
}

pub fn extract_compile_commands_manifest(repo_rel_path: &str, source: &str) -> ExtractedFile {
    let (has_parse_error, manifest) = parse_compile_commands(repo_rel_path, source);
    ExtractedFile {
        repo_rel_path: repo_rel_path.to_string(),
        kind: FileKind::CompileCommands,
        has_parse_error,
        is_test_file: false,
        module_signature: format!("manifest {repo_rel_path}"),
        module_body_digest: blake3_digest(source.trim()),
        module_doc_summary: None,
        line_count: source_line_count(source),
        imports: Vec::new(),
        re_exports: Vec::new(),
        inheritances: Vec::new(),
        top_level_references: Vec::new(),
        entities: Vec::new(),
        manifest,
        ts_config: None,
        python_all: None,
        router_mounts: Vec::new(),
    }
}

/// Parses `CMakeLists.txt` for `project(...)`, `find_package(...)`, `include_directories(...)`,
/// `target_include_directories(...)`, `add_library(...)`, and `add_executable(...)`.
pub fn parse_cmake_lists(repo_rel_path: &str, source: &str) -> (bool, Option<ManifestInfo>) {
    let cmake_dir = parent_dir(repo_rel_path);
    let commands = parse_cmake_invocations(source);

    let mut package_name: Option<String> = None;
    let mut external_packages: Vec<String> = Vec::new();
    let mut include_paths: Vec<String> = Vec::new();
    let mut source_roots: Vec<String> = Vec::new();
    let mut workspace_dirs: Vec<String> = Vec::new();
    let mut internal_targets: BTreeSet<String> = BTreeSet::new();

    for (cmd_name, args) in &commands {
        let lower = cmd_name.to_ascii_lowercase();
        match lower.as_str() {
            "project" => {
                if let Some(first) = args.first()
                    && !first.is_empty()
                {
                    package_name = Some(first.clone());
                }
            }
            "find_package" => {
                if let Some(pkg) = args.first()
                    && !pkg.is_empty()
                    && !is_cmake_keyword(pkg)
                {
                    external_packages.push(pkg.clone());
                }
            }
            "include_directories" => {
                for arg in args {
                    if is_cmake_keyword(arg) {
                        continue;
                    }
                    if let Some(resolved) = resolve_cmake_dir_arg(cmake_dir, arg) {
                        include_paths.push(resolved);
                    }
                }
            }
            "target_include_directories" => {
                for arg in args.iter().skip(1) {
                    if is_cmake_keyword(arg) {
                        continue;
                    }
                    if let Some(resolved) = resolve_cmake_dir_arg(cmake_dir, arg) {
                        include_paths.push(resolved);
                    }
                }
            }
            "add_library" | "add_executable" => {
                if let Some(target) = args.first() {
                    internal_targets.insert(target.clone());
                }
                for arg in args.iter().skip(1) {
                    if is_cmake_keyword(arg) || arg.starts_with('$') {
                        continue;
                    }
                    let norm = normalize_rel_segments(&join_rel_path(cmake_dir, arg));
                    if !norm.is_empty() {
                        source_roots.push(norm);
                    }
                }
            }
            "add_subdirectory" => {
                if let Some(sub) = args.first()
                    && !sub.is_empty()
                {
                    let norm = normalize_rel_segments(&join_rel_path(cmake_dir, sub));
                    if !norm.is_empty() {
                        workspace_dirs.push(norm);
                    }
                }
            }
            _ => {}
        }
    }

    // Also inspect `target_link_libraries` for `Pkg::Component` where `Pkg` isn't an internal target.
    for (cmd_name, args) in &commands {
        if cmd_name.eq_ignore_ascii_case("target_link_libraries") {
            for arg in args.iter().skip(1) {
                if is_cmake_keyword(arg) || internal_targets.contains(arg) {
                    continue;
                }
                if let Some((pkg, _comp)) = arg.split_once("::")
                    && !internal_targets.contains(pkg)
                    && !pkg.is_empty()
                {
                    external_packages.push(pkg.to_string());
                }
            }
        }
    }

    external_packages.sort();
    external_packages.dedup();
    include_paths.sort();
    include_paths.dedup();
    source_roots.sort();
    source_roots.dedup();
    workspace_dirs.sort();
    workspace_dirs.dedup();

    (
        false,
        Some(ManifestInfo {
            ecosystem: "cmake".to_string(),
            package_name,
            external_packages,
            workspace_dirs,
            include_paths,
            source_roots,
            ..ManifestInfo::default()
        }),
    )
}

/// Parses `compile_commands.json` (`-I` / `-isystem` include paths globally and per source file).
pub fn parse_compile_commands(repo_rel_path: &str, source: &str) -> (bool, Option<ManifestInfo>) {
    let Ok(entries) = serde_json::from_str::<Vec<serde_json::Value>>(source) else {
        return (true, None);
    };

    let manifest_dir = parent_dir(repo_rel_path);
    let mut all_includes = Vec::new();
    let mut per_file_includes: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let entry_dir = obj
            .get("directory")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim()
            .replace('\\', "/");

        let argv: Vec<String> = if let Some(arr) = obj.get("arguments").and_then(|v| v.as_array()) {
            arr.iter()
                .filter_map(serde_json::Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        } else if let Some(cmd) = obj.get("command").and_then(serde_json::Value::as_str) {
            split_shell_command(cmd)
        } else {
            Vec::new()
        };

        let mut entry_inc_paths = Vec::new();
        let mut i = 0;
        while i < argv.len() {
            let arg = argv[i].trim();
            let raw_inc = if arg == "-I" || arg == "-isystem" || arg == "/I" {
                i += 1;
                argv.get(i).map(String::as_str)
            } else if let Some(rest) = arg.strip_prefix("-I") {
                Some(rest)
            } else if let Some(rest) = arg.strip_prefix("-isystem") {
                Some(rest)
            } else {
                arg.strip_prefix("/I")
            };

            if let Some(inc) = raw_inc {
                let norm = normalize_compile_db_path(manifest_dir, &entry_dir, inc);
                if !norm.is_empty() {
                    if !entry_inc_paths.contains(&norm) {
                        entry_inc_paths.push(norm.clone());
                    }
                    if !all_includes.contains(&norm) {
                        all_includes.push(norm);
                    }
                }
            }
            i += 1;
        }

        if let Some(file_raw) = obj.get("file").and_then(serde_json::Value::as_str) {
            let file_norm = normalize_compile_db_path(manifest_dir, &entry_dir, file_raw);
            if !file_norm.is_empty() && !entry_inc_paths.is_empty() {
                per_file_includes.insert(file_norm, entry_inc_paths);
            }
        }
    }

    all_includes.sort();
    all_includes.dedup();

    (
        false,
        Some(ManifestInfo {
            ecosystem: "c_cpp".to_string(),
            include_paths: all_includes,
            exports: per_file_includes,
            ..ManifestInfo::default()
        }),
    )
}

/// Runs C/C++ Pass-2 augmentation over `files`:
/// 1. Pairs `.cpp`/`.c` out-of-line method definitions (`Class::method`) with their declaring
///    header `TypeDefinition` (`dependsOn`, `Resolved`) and propagates header class field types.
/// 2. Resolves qualified calls (`ns::func()`, `Class::static_fn()`), typed local/field receiver
///    calls (`ledger.record()`, `gateway->charge()`), and direct calls across transitively
///    `#include`d headers (bounded depth, cycle-guarded) preferring concrete `.cpp`/`.c` definitions.
/// 3. Upgrades `extends` -> `implements` when the resolved C++ base class has pure-virtual (`= 0`) methods.
/// 4. Applies `Heuristic` fallback for unresolved dynamic/macro receiver calls.
pub fn resolve_c_cpp_supplemental(
    files: &[ExtractedFile],
    reg: &WorkspaceRegistries<'_>,
    relation_map: &mut BTreeMap<(String, &'static str, String), ResolutionConfidence>,
) {
    let pack = CCppLanguagePack;

    let c_cpp_files: Vec<&ExtractedFile> = files
        .iter()
        .filter(|f| matches!(f.kind, FileKind::C | FileKind::Cpp))
        .collect();
    if c_cpp_files.is_empty() {
        return;
    }

    // 1. Index C/C++ TypeDefinitions, pure-virtual interfaces, Callables (concrete vs decl), and fields.
    let mut type_by_file_qname: BTreeMap<(&str, &str), String> = BTreeMap::new();
    let mut types_by_file_short: BTreeMap<(&str, &str), Vec<(String, String)>> = BTreeMap::new();
    let mut pure_virtual_type_iris: BTreeSet<String> = BTreeSet::new();
    let mut fields_by_type_iri: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

    #[derive(Clone)]
    struct CallableEntry<'a> {
        entity: &'a ExtractedEntity,
        iri: String,
        is_concrete: bool,
    }

    let mut callables_by_file_qname: BTreeMap<(&str, &str), CallableEntry<'_>> = BTreeMap::new();
    let mut callables_by_file_short: BTreeMap<(&str, &str), Vec<CallableEntry<'_>>> =
        BTreeMap::new();
    let mut callables_by_short_global: BTreeMap<&str, Vec<String>> = BTreeMap::new();

    for file in &c_cpp_files {
        for ent in &file.entities {
            let iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                .as_str()
                .to_string();
            match ent.kind {
                EntityKind::TypeDefinition => {
                    type_by_file_qname
                        .insert((&file.repo_rel_path, &ent.qualified_name), iri.clone());
                    types_by_file_short
                        .entry((&file.repo_rel_path, &ent.short_name))
                        .or_default()
                        .push((ent.qualified_name.clone(), iri.clone()));
                    if type_has_pure_virtual_marker(file, &ent.qualified_name) {
                        pure_virtual_type_iris.insert(iri.clone());
                    }
                    if !ent.local_var_types.is_empty() {
                        fields_by_type_iri.insert(iri, ent.local_var_types.clone());
                    }
                }
                EntityKind::Callable | EntityKind::Endpoint => {
                    let is_concrete = !ent.signature.trim_end().ends_with(';')
                        || !ent.references.is_empty()
                        || !ent.contracts.is_empty();
                    let entry = CallableEntry {
                        entity: ent,
                        iri: iri.clone(),
                        is_concrete,
                    };
                    callables_by_file_qname
                        .entry((&file.repo_rel_path, &ent.qualified_name))
                        .and_modify(|existing| {
                            if !existing.is_concrete && entry.is_concrete {
                                *existing = entry.clone();
                            }
                        })
                        .or_insert_with(|| entry.clone());
                    callables_by_file_short
                        .entry((&file.repo_rel_path, &ent.short_name))
                        .or_default()
                        .push(entry);
                    callables_by_short_global
                        .entry(&ent.short_name)
                        .or_default()
                        .push(iri);
                }
                _ => {}
            }
        }
    }

    // 2. Compute transitive `#include` closure per C/C++ file (bounded depth 16, cycle-guarded).
    let mut direct_includes: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for file in &c_cpp_files {
        let mut inc_files = Vec::new();
        for imp in &file.imports {
            if let ModuleTarget::InRepo { file_path, .. } = pack.resolve_import(
                &file.repo_rel_path,
                imp.relative_level,
                &imp.module_spec,
                imp.imported_symbol.as_deref(),
                reg,
            ) && file_path != file.repo_rel_path
                && !inc_files.contains(&file_path)
            {
                inc_files.push(file_path);
            }
        }
        direct_includes.insert(&file.repo_rel_path, inc_files);
    }

    let mut transitive_includes: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for file in &c_cpp_files {
        let mut visited: BTreeSet<String> = BTreeSet::new();
        visited.insert(file.repo_rel_path.clone());
        let mut ordered = Vec::new();
        let mut queue: VecDeque<(String, usize)> = VecDeque::new();
        if let Some(first_hop) = direct_includes.get(file.repo_rel_path.as_str()) {
            for h in first_hop {
                if visited.insert(h.clone()) {
                    queue.push_back((h.clone(), 1));
                }
            }
        }
        while let Some((cur, depth)) = queue.pop_front() {
            ordered.push(cur.clone());
            if depth >= 16 {
                continue;
            }
            if let Some(nexts) = direct_includes.get(cur.as_str()) {
                for nxt in nexts {
                    if visited.insert(nxt.clone()) {
                        queue.push_back((nxt.clone(), depth + 1));
                    }
                }
            }
        }
        transitive_includes.insert(&file.repo_rel_path, ordered);
    }

    // Helper: extract `using namespace` and `using sym` per file.
    let mut using_ns_by_file: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut using_sym_by_file: BTreeMap<&str, BTreeMap<String, String>> = BTreeMap::new();
    for file in &c_cpp_files {
        let mut ns_list = Vec::new();
        let mut sym_map = BTreeMap::new();
        for imp in &file.imports {
            if let Some(ns) = imp.module_spec.strip_prefix("__using_ns__::") {
                ns_list.push(ns.to_string());
            } else if let Some(sym) = imp.module_spec.strip_prefix("__using_sym__::") {
                sym_map.insert(imp.local_alias.clone(), sym.to_string());
            }
        }
        using_ns_by_file.insert(&file.repo_rel_path, ns_list);
        using_sym_by_file.insert(&file.repo_rel_path, sym_map);
    }

    // Helper to look up a TypeDefinition in `target_file` or its transitive includes.
    let resolve_type_in_scope = |origin_file: &str, raw_ty: &str| -> Option<(String, String)> {
        let ty = raw_ty.split('<').next().unwrap_or(raw_ty).trim();
        if ty.is_empty() {
            return None;
        }
        let mut candidates = Vec::new();
        candidates.push(ty.to_string());
        if let Some(mapped) = using_sym_by_file.get(origin_file).and_then(|m| m.get(ty)) {
            candidates.push(mapped.clone());
        }
        if let Some(ns_list) = using_ns_by_file.get(origin_file) {
            for ns in ns_list {
                candidates.push(format!("{ns}::{ty}"));
            }
        }

        let mut search_files: Vec<&str> = Vec::new();
        search_files.push(origin_file);
        if let Some(incs) = transitive_includes.get(origin_file) {
            for inc in incs {
                search_files.push(inc.as_str());
            }
        }

        for cand_file in &search_files {
            for cand in &candidates {
                if let Some(iri) = type_by_file_qname.get(&(*cand_file, cand.as_str())) {
                    return Some(((*cand_file).to_string(), iri.clone()));
                }
            }
        }
        let short = ty.rsplit("::").next().unwrap_or(ty);
        for cand_file in &search_files {
            if let Some(matches) = types_by_file_short.get(&(*cand_file, short))
                && matches.len() == 1
            {
                return Some(((*cand_file).to_string(), matches[0].1.clone()));
            }
        }
        None
    };

    // 3. Pair out-of-line `.cpp`/`.c` methods with declaring header TypeDefinitions,
    //    and pair concrete free-function definitions with header declarations.
    let mut paired_methods_by_type_iri: BTreeMap<String, BTreeMap<String, (String, bool)>> =
        BTreeMap::new();
    let mut concrete_override_by_decl_iri: BTreeMap<String, String> = BTreeMap::new();
    let mut paired_header_type_by_def_iri: BTreeMap<String, String> = BTreeMap::new();

    for file in &c_cpp_files {
        for ent in &file.entities {
            if !matches!(ent.kind, EntityKind::Callable | EntityKind::Endpoint) {
                continue;
            }
            let def_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                .as_str()
                .to_string();
            let is_concrete = !ent.signature.trim_end().ends_with(';')
                || !ent.references.is_empty()
                || !ent.contracts.is_empty();

            if let Some(ref enc) = ent.enclosing_type {
                if let Some((hdr_file, hdr_type_iri)) =
                    resolve_type_in_scope(&file.repo_rel_path, enc)
                {
                    if hdr_file != file.repo_rel_path {
                        insert_rel(
                            relation_map,
                            def_iri.clone(),
                            "dependsOn",
                            hdr_type_iri.clone(),
                            ResolutionConfidence::Resolved,
                        );
                        paired_header_type_by_def_iri.insert(def_iri.clone(), hdr_type_iri.clone());
                    }
                    let methods = paired_methods_by_type_iri.entry(hdr_type_iri).or_default();
                    let replace = match methods.get(&ent.short_name) {
                        None => true,
                        Some((_, existing_concrete)) => !*existing_concrete && is_concrete,
                    };
                    if replace {
                        methods.insert(ent.short_name.clone(), (def_iri.clone(), is_concrete));
                    }
                }
            } else if is_concrete
                && let Some(incs) = transitive_includes.get(file.repo_rel_path.as_str())
            {
                for inc in incs {
                    if let Some(decl) =
                        callables_by_file_qname.get(&(inc.as_str(), ent.qualified_name.as_str()))
                        && !decl.is_concrete
                        && decl.iri != def_iri
                    {
                        concrete_override_by_decl_iri.insert(decl.iri.clone(), def_iri.clone());
                        insert_rel(
                            relation_map,
                            def_iri.clone(),
                            "dependsOn",
                            decl.iri.clone(),
                            ResolutionConfidence::Resolved,
                        );
                    }
                }
            }
        }
    }

    // Also link header declaration -> concrete implementation in `concrete_override_by_decl_iri` for methods.
    for (type_iri, methods) in &paired_methods_by_type_iri {
        let _ = type_iri;
        for (short, (concrete_iri, is_conc)) in methods {
            if !is_conc {
                continue;
            }
            for file in &c_cpp_files {
                if let Some(entries) =
                    callables_by_file_short.get(&(file.repo_rel_path.as_str(), short.as_str()))
                {
                    for entry in entries {
                        if !entry.is_concrete
                            && entry.iri != *concrete_iri
                            && let Some(ref enc) = entry.entity.enclosing_type
                            && let Some((_, tid)) = resolve_type_in_scope(&file.repo_rel_path, enc)
                            && tid == *type_iri
                        {
                            concrete_override_by_decl_iri
                                .insert(entry.iri.clone(), concrete_iri.clone());
                        }
                    }
                }
            }
        }
    }

    // 4. Resolve C/C++ calls across included headers transitively, typed fields/locals, and `using namespace`.
    for file in &c_cpp_files {
        let incs = transitive_includes
            .get(file.repo_rel_path.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let ns_list = using_ns_by_file
            .get(file.repo_rel_path.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let sym_map = using_sym_by_file.get(file.repo_rel_path.as_str());

        for ent in &file.entities {
            if !matches!(ent.kind, EntityKind::Callable | EntityKind::Endpoint) {
                continue;
            }
            let caller_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                .as_str()
                .to_string();

            // Merge local var types + enclosing class fields (from current file AND paired header TypeDefinition).
            let mut merged_vars: BTreeMap<&str, &str> = BTreeMap::new();
            if let Some(ref enc) = ent.enclosing_type {
                if let Some(same_type_iri) =
                    type_by_file_qname.get(&(file.repo_rel_path.as_str(), enc.as_str()))
                    && let Some(fields) = fields_by_type_iri.get(same_type_iri)
                {
                    for (k, v) in fields {
                        merged_vars.insert(k.as_str(), v.as_str());
                    }
                }
                if let Some(hdr_type_iri) = paired_header_type_by_def_iri.get(&caller_iri)
                    && let Some(fields) = fields_by_type_iri.get(hdr_type_iri)
                {
                    for (k, v) in fields {
                        merged_vars.insert(k.as_str(), v.as_str());
                    }
                }
            }
            for (k, v) in &ent.local_var_types {
                merged_vars.insert(k.as_str(), v.as_str());
            }

            // Ancestor namespace/type scope prefixes for the caller entity (e.g. `billing::LedgerService` -> [`billing::LedgerService`, `billing`]).
            let mut enclosing_scopes: Vec<String> = Vec::new();
            let mut cur_prefix = ent.qualified_name.as_str();
            while let Some((parent_scope, _)) = cur_prefix.rsplit_once("::") {
                if !parent_scope.is_empty() && !enclosing_scopes.iter().any(|s| s == parent_scope) {
                    enclosing_scopes.push(parent_scope.to_string());
                }
                cur_prefix = parent_scope;
            }

            for raw_ref in &ent.references {
                match raw_ref {
                    crate::model::RawReference::MemberCall {
                        base,
                        member,
                        is_static_path: false,
                    } => {
                        let resolved_type_opt = if base == "this" {
                            ent.enclosing_type
                                .as_deref()
                                .and_then(|enc| resolve_type_in_scope(&file.repo_rel_path, enc))
                        } else if let Some(&ty) = merged_vars.get(base.as_str()) {
                            resolve_type_in_scope(&file.repo_rel_path, ty)
                        } else {
                            None
                        };

                        let mut resolved_call = false;
                        if let Some((_ty_file, ty_iri)) = resolved_type_opt
                            && let Some((method_iri, _)) = paired_methods_by_type_iri
                                .get(&ty_iri)
                                .and_then(|m| m.get(member.as_str()))
                        {
                            let final_iri = concrete_override_by_decl_iri
                                .get(method_iri)
                                .unwrap_or(method_iri);
                            insert_rel(
                                relation_map,
                                caller_iri.clone(),
                                "calls",
                                final_iri.clone(),
                                ResolutionConfidence::Resolved,
                            );
                            resolved_call = true;
                        }

                        if !resolved_call
                            && let Some(candidates) = callables_by_short_global.get(member.as_str())
                        {
                            for cand_iri in candidates {
                                if *cand_iri != caller_iri {
                                    insert_rel(
                                        relation_map,
                                        caller_iri.clone(),
                                        "calls",
                                        cand_iri.clone(),
                                        ResolutionConfidence::Heuristic,
                                    );
                                }
                            }
                        }
                    }
                    crate::model::RawReference::MemberCall {
                        base,
                        member,
                        is_static_path: true,
                    } => {
                        let mut cand_qnames = vec![format!("{base}::{member}")];
                        if let Some(mapped) = sym_map.and_then(|m| m.get(base.as_str())) {
                            cand_qnames.push(format!("{mapped}::{member}"));
                        }
                        for scope in &enclosing_scopes {
                            cand_qnames.push(format!("{scope}::{base}::{member}"));
                        }
                        for ns in ns_list {
                            cand_qnames.push(format!("{ns}::{base}::{member}"));
                        }

                        let mut found = None;
                        'search_static: for fpath in std::iter::once(file.repo_rel_path.as_str())
                            .chain(incs.iter().map(String::as_str))
                        {
                            for qn in &cand_qnames {
                                if let Some(hit) =
                                    callables_by_file_qname.get(&(fpath, qn.as_str()))
                                {
                                    found = Some(hit.iri.clone());
                                    break 'search_static;
                                }
                            }
                        }
                        if let Some(target_iri) = found {
                            let final_iri = concrete_override_by_decl_iri
                                .get(&target_iri)
                                .unwrap_or(&target_iri);
                            insert_rel(
                                relation_map,
                                caller_iri.clone(),
                                "calls",
                                final_iri.clone(),
                                ResolutionConfidence::Resolved,
                            );
                        }
                    }
                    crate::model::RawReference::DirectCall { name } => {
                        let mut cand_qnames = Vec::new();
                        if let Some(ref enc) = ent.enclosing_type {
                            cand_qnames.push(format!("{enc}::{name}"));
                        }
                        for scope in &enclosing_scopes {
                            cand_qnames.push(format!("{scope}::{name}"));
                        }
                        if let Some(mapped) = sym_map.and_then(|m| m.get(name.as_str())) {
                            cand_qnames.push(mapped.clone());
                        }
                        for ns in ns_list {
                            cand_qnames.push(format!("{ns}::{name}"));
                        }
                        cand_qnames.push(name.clone());

                        let mut found = None;
                        'search_direct: for fpath in std::iter::once(file.repo_rel_path.as_str())
                            .chain(incs.iter().map(String::as_str))
                        {
                            for qn in &cand_qnames {
                                if let Some(hit) =
                                    callables_by_file_qname.get(&(fpath, qn.as_str()))
                                {
                                    found = Some(hit.iri.clone());
                                    break 'search_direct;
                                }
                            }
                        }
                        if let Some(target_iri) = found {
                            let final_iri = concrete_override_by_decl_iri
                                .get(&target_iri)
                                .unwrap_or(&target_iri);
                            insert_rel(
                                relation_map,
                                caller_iri.clone(),
                                "calls",
                                final_iri.clone(),
                                ResolutionConfidence::Resolved,
                            );
                        }
                    }
                    crate::model::RawReference::QualifiedTypeRef { base, member } => {
                        let ty = format!("{base}::{member}");
                        if let Some((ty_file, ty_iri)) =
                            resolve_type_in_scope(&file.repo_rel_path, &ty)
                        {
                            insert_rel(
                                relation_map,
                                caller_iri.clone(),
                                "dependsOn",
                                ty_iri,
                                ResolutionConfidence::Resolved,
                            );
                            if ty_file != file.repo_rel_path {
                                insert_rel(
                                    relation_map,
                                    module_iri(&file.repo_rel_path).as_str().to_string(),
                                    "dependsOn",
                                    module_iri(&ty_file).as_str().to_string(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                        }
                    }
                    crate::model::RawReference::SymbolRef { name } => {
                        if let Some((ty_file, ty_iri)) =
                            resolve_type_in_scope(&file.repo_rel_path, name)
                        {
                            insert_rel(
                                relation_map,
                                caller_iri.clone(),
                                "dependsOn",
                                ty_iri,
                                ResolutionConfidence::Resolved,
                            );
                            if ty_file != file.repo_rel_path {
                                insert_rel(
                                    relation_map,
                                    module_iri(&file.repo_rel_path).as_str().to_string(),
                                    "dependsOn",
                                    module_iri(&ty_file).as_str().to_string(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    // 5. Re-target any `calls` pointing to header declaration IRIs onto paired concrete `.cpp`/`.c` IRIs,
    //    and upgrade `extends` -> `implements` for pure-virtual C++ interfaces.
    let mut upgrades_to_implements: Vec<(String, String)> = Vec::new();
    let mut rewrites: Vec<((String, &'static str, String), String, ResolutionConfidence)> =
        Vec::new();
    for ((src, kind, dst), conf) in relation_map.iter() {
        if *kind == "extends" && pure_virtual_type_iris.contains(dst) {
            upgrades_to_implements.push((src.clone(), dst.clone()));
        } else if *kind == "calls"
            && *conf == ResolutionConfidence::Resolved
            && let Some(concrete) = concrete_override_by_decl_iri.get(dst)
        {
            rewrites.push(((src.clone(), *kind, dst.clone()), concrete.clone(), *conf));
        }
    }

    for (src, dst) in upgrades_to_implements {
        if let Some(conf) = relation_map.remove(&(src.clone(), "extends", dst.clone())) {
            insert_rel(relation_map, src, "implements", dst, conf);
        }
    }
    for (old_key, new_dst, conf) in rewrites {
        relation_map.remove(&old_key);
        insert_rel(relation_map, old_key.0, old_key.1, new_dst, conf);
    }
}

fn insert_rel(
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

fn collect_ordered_include_roots(current_file: &str, reg: &WorkspaceRegistries<'_>) -> Vec<String> {
    let mut roots = Vec::new();

    // 1. Per-file compile_commands.json entries matching `current_file`
    for f in reg.files_by_path.values() {
        if f.kind == FileKind::CompileCommands
            && let Some(ref manifest) = f.manifest
        {
            for (src_file, paths) in &manifest.exports {
                if src_file == current_file
                    || src_file.ends_with(&format!("/{current_file}"))
                    || current_file.ends_with(&format!("/{src_file}"))
                {
                    for p in paths {
                        if !roots.contains(p) {
                            roots.push(p.clone());
                        }
                    }
                }
            }
        }
    }

    // 2. Nearest ancestor CMakeLists.txt include_paths first, then other CMakeLists & CompileCommands include_paths
    let mut cmake_files: Vec<(&str, &ManifestInfo)> = reg
        .files_by_path
        .values()
        .filter(|f| f.kind == FileKind::CMakeLists)
        .filter_map(|f| {
            f.manifest
                .as_ref()
                .map(|m| (parent_dir(&f.repo_rel_path), m))
        })
        .collect();
    let cur_dir = parent_dir(current_file);
    cmake_files.sort_by(|(dir_a, _), (dir_b, _)| {
        let a_anc =
            dir_a.is_empty() || cur_dir == *dir_a || cur_dir.starts_with(&format!("{dir_a}/"));
        let b_anc =
            dir_b.is_empty() || cur_dir == *dir_b || cur_dir.starts_with(&format!("{dir_b}/"));
        b_anc
            .cmp(&a_anc)
            .then_with(|| dir_b.len().cmp(&dir_a.len()))
            .then_with(|| dir_a.cmp(dir_b))
    });
    for (_, manifest) in cmake_files {
        for p in &manifest.include_paths {
            if !roots.contains(p) {
                roots.push(p.clone());
            }
        }
    }

    for f in reg.files_by_path.values() {
        if f.kind == FileKind::CompileCommands
            && let Some(ref manifest) = f.manifest
        {
            for p in &manifest.include_paths {
                if !roots.contains(p) {
                    roots.push(p.clone());
                }
            }
        }
    }

    roots
}

fn probe_include_root(
    root: &str,
    spec: &str,
    files_by_path: &BTreeMap<String, &ExtractedFile>,
) -> Option<String> {
    let direct = normalize_rel_segments(&join_rel_path(root, spec));
    if files_by_path.contains_key(&direct) {
        return Some(direct);
    }

    // Handle absolute include paths from compile_commands.json (e.g. `/workspace/repo/cpp/include`)
    // by probing suffixes (`repo/cpp/include`, `cpp/include`, `include`).
    let clean_root = root.replace('\\', "/");
    if clean_root.starts_with('/') || clean_root.contains(":/") {
        let parts: Vec<&str> = clean_root
            .split('/')
            .filter(|s| !s.is_empty() && !s.ends_with(':'))
            .collect();
        for start in 0..parts.len() {
            let sub_root = parts[start..].join("/");
            let cand = normalize_rel_segments(&join_rel_path(&sub_root, spec));
            if files_by_path.contains_key(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

fn parse_cmake_invocations(source: &str) -> Vec<(String, Vec<String>)> {
    let mut cleaned = String::with_capacity(source.len());
    for line in source.lines() {
        let mut in_str = false;
        let mut comment_pos = None;
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if in_str {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    in_str = false;
                }
            } else if b == b'"' {
                in_str = true;
            } else if b == b'#' {
                comment_pos = Some(i);
                break;
            }
            i += 1;
        }
        cleaned.push_str(&line[..comment_pos.unwrap_or(line.len())]);
        cleaned.push('\n');
    }

    let mut invocations = Vec::new();
    let bytes = cleaned.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
        let name = cleaned[name_start..i].trim();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if !name.is_empty() && i < bytes.len() && bytes[i] == b'(' {
            i += 1;
            let arg_start = i;
            let mut depth = 1usize;
            let mut in_str = false;
            while i < bytes.len() && depth > 0 {
                let b = bytes[i];
                if in_str {
                    if b == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                        continue;
                    }
                    if b == b'"' {
                        in_str = false;
                    }
                } else {
                    match b {
                        b'"' => in_str = true,
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                i += 1;
            }
            let arg_end = i;
            if i < bytes.len() && bytes[i] == b')' {
                i += 1;
            }
            let args = split_cmake_args(&cleaned[arg_start..arg_end]);
            invocations.push((name.to_string(), args));
        } else if i == name_start {
            i += 1;
        }
    }
    invocations
}

fn split_cmake_args(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    let mut gen_depth = 0usize;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_str {
            if ch == '\\'
                && let Some(next_ch) = chars.next()
            {
                cur.push(next_ch);
                continue;
            }
            if ch == '"' {
                in_str = false;
                if !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                }
            } else {
                cur.push(ch);
            }
        } else if ch == '"' {
            in_str = true;
        } else if ch == '$' && chars.peek() == Some(&'<') {
            gen_depth += 1;
            cur.push(ch);
        } else if gen_depth > 0 {
            if ch == '>' {
                gen_depth -= 1;
            }
            cur.push(ch);
        } else if ch.is_whitespace() || ch == ';' {
            if !cur.is_empty() {
                args.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        args.push(cur);
    }
    args
}

fn is_cmake_keyword(arg: &str) -> bool {
    matches!(
        arg.to_ascii_uppercase().as_str(),
        "PUBLIC"
            | "PRIVATE"
            | "INTERFACE"
            | "SYSTEM"
            | "BEFORE"
            | "AFTER"
            | "STATIC"
            | "SHARED"
            | "MODULE"
            | "OBJECT"
            | "REQUIRED"
            | "QUIET"
            | "CONFIG"
            | "COMPONENTS"
            | "OPTIONAL_COMPONENTS"
            | "EXCLUDE_FROM_ALL"
            | "WIN32"
            | "MACOSX_BUNDLE"
            | "IMPORTED"
            | "ALIAS"
    )
}

fn resolve_cmake_dir_arg(cmake_dir: &str, raw: &str) -> Option<String> {
    let mut s = raw.trim().trim_matches('"').to_string();
    // Unwrap `$<BUILD_INTERFACE:path>` or skip `$<INSTALL_INTERFACE:...>`
    if s.starts_with("$<INSTALL_INTERFACE:") {
        return None;
    }
    if let Some(rest) = s
        .strip_prefix("$<BUILD_INTERFACE:")
        .and_then(|r| r.strip_suffix('>'))
    {
        s = rest.trim().to_string();
    }
    for var in [
        "${CMAKE_CURRENT_SOURCE_DIR}",
        "${CMAKE_CURRENT_LIST_DIR}",
        "${PROJECT_SOURCE_DIR}",
        "${CMAKE_SOURCE_DIR}",
    ] {
        if let Some(rest) = s.strip_prefix(var) {
            let sub = rest.trim_start_matches(['/', '\\']);
            let norm = normalize_rel_segments(&join_rel_path(cmake_dir, sub));
            return (!norm.is_empty()).then_some(norm);
        }
    }
    if s.contains('$') {
        return None;
    }
    let norm = normalize_rel_segments(&join_rel_path(cmake_dir, &s));
    (!norm.is_empty()).then_some(norm)
}

fn split_shell_command(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\'
                && q == '"'
                && let Some(nxt) = chars.next()
            {
                cur.push(nxt);
                continue;
            }
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn normalize_compile_db_path(manifest_dir: &str, entry_dir: &str, raw_path: &str) -> String {
    let clean = raw_path.trim().replace('\\', "/");
    if clean.is_empty() {
        return String::new();
    }
    if clean.starts_with('/') || clean.contains(":/") {
        return normalize_abs_path_preserving_root(&clean);
    }
    if entry_dir.starts_with('/') || entry_dir.contains(":/") {
        return normalize_abs_path_preserving_root(&format!("{entry_dir}/{clean}"));
    }
    let base = if entry_dir.is_empty() || entry_dir == "." {
        manifest_dir.to_string()
    } else {
        join_rel_path(manifest_dir, entry_dir)
    };
    normalize_rel_segments(&join_rel_path(&base, &clean))
}

fn normalize_abs_path_preserving_root(abs: &str) -> String {
    let leading_slash = abs.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in abs.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    if leading_slash {
        format!("/{}", stack.join("/"))
    } else {
        stack.join("/")
    }
}

pub fn is_c_cpp_stdlib_header(spec: &str) -> bool {
    let norm = spec.trim().replace('\\', "/");
    let lower = norm.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        // C standard library
        "assert.h"
            | "complex.h"
            | "ctype.h"
            | "errno.h"
            | "fenv.h"
            | "float.h"
            | "inttypes.h"
            | "iso646.h"
            | "limits.h"
            | "locale.h"
            | "math.h"
            | "setjmp.h"
            | "signal.h"
            | "stdalign.h"
            | "stdarg.h"
            | "stdatomic.h"
            | "stdbool.h"
            | "stddef.h"
            | "stdint.h"
            | "stdio.h"
            | "stdlib.h"
            | "stdnoreturn.h"
            | "string.h"
            | "tgmath.h"
            | "threads.h"
            | "time.h"
            | "uchar.h"
            | "wchar.h"
            | "wctype.h"
            // POSIX / OS system headers
            | "unistd.h"
            | "fcntl.h"
            | "pthread.h"
            | "dirent.h"
            | "dlfcn.h"
            | "poll.h"
            | "semaphore.h"
            | "sys/types.h"
            | "sys/stat.h"
            | "sys/socket.h"
            | "sys/time.h"
            | "sys/mman.h"
            | "sys/wait.h"
            | "netinet/in.h"
            | "arpa/inet.h"
            | "netdb.h"
            | "windows.h"
            | "winsock2.h"
            // C++ standard library
            | "algorithm"
            | "any"
            | "array"
            | "atomic"
            | "barrier"
            | "bit"
            | "bitset"
            | "cassert"
            | "cctype"
            | "cerrno"
            | "cfenv"
            | "cfloat"
            | "charconv"
            | "chrono"
            | "cinttypes"
            | "climits"
            | "clocale"
            | "cmath"
            | "codecvt"
            | "compare"
            | "complex"
            | "concepts"
            | "condition_variable"
            | "coroutine"
            | "csetjmp"
            | "csignal"
            | "cstdarg"
            | "cstddef"
            | "cstdint"
            | "cstdio"
            | "cstdlib"
            | "cstring"
            | "ctime"
            | "cuchar"
            | "cwchar"
            | "cwctype"
            | "deque"
            | "exception"
            | "execution"
            | "expected"
            | "filesystem"
            | "flat_map"
            | "flat_set"
            | "format"
            | "forward_list"
            | "fstream"
            | "functional"
            | "future"
            | "generator"
            | "initializer_list"
            | "iomanip"
            | "ios"
            | "iosfwd"
            | "iostream"
            | "istream"
            | "iterator"
            | "latch"
            | "limits"
            | "list"
            | "locale"
            | "map"
            | "mdspan"
            | "memory"
            | "memory_resource"
            | "mutex"
            | "new"
            | "numbers"
            | "numeric"
            | "optional"
            | "ostream"
            | "print"
            | "queue"
            | "random"
            | "ranges"
            | "ratio"
            | "regex"
            | "scoped_allocator"
            | "semaphore"
            | "set"
            | "shared_mutex"
            | "source_location"
            | "span"
            | "spanstream"
            | "sstream"
            | "stack"
            | "stacktrace"
            | "stdexcept"
            | "stdfloat"
            | "stop_token"
            | "streambuf"
            | "string"
            | "string_view"
            | "strstream"
            | "syncstream"
            | "system_error"
            | "thread"
            | "tuple"
            | "type_traits"
            | "typeindex"
            | "typeinfo"
            | "unordered_map"
            | "unordered_set"
            | "utility"
            | "valarray"
            | "variant"
            | "vector"
            | "version"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::languages::c_cpp::{extract_c, extract_cpp};

    #[test]
    fn parses_cmake_lists_and_compile_commands() {
        let cmake = r#"
cmake_minimum_required(VERSION 3.20)
project(billing_core LANGUAGES C CXX)

find_package(OpenSSL REQUIRED)
find_package(GTest REQUIRED)

include_directories(${CMAKE_CURRENT_SOURCE_DIR}/third_party/inc)
add_library(billing
    src/ledger.cpp
    src/ffi.c
)
target_include_directories(billing PUBLIC
    $<BUILD_INTERFACE:${CMAKE_CURRENT_SOURCE_DIR}/include>
    $<INSTALL_INTERFACE:include>
)
target_link_libraries(billing PRIVATE OpenSSL::SSL)
"#;
        let (err, manifest_opt) = parse_cmake_lists("cpp/CMakeLists.txt", cmake);
        assert!(!err);
        let manifest = manifest_opt.expect("cmake manifest");
        assert_eq!(manifest.package_name.as_deref(), Some("billing_core"));
        assert!(manifest.external_packages.contains(&"OpenSSL".to_string()));
        assert!(manifest.external_packages.contains(&"GTest".to_string()));
        assert!(manifest.include_paths.contains(&"cpp/include".to_string()));
        assert!(
            manifest
                .include_paths
                .contains(&"cpp/third_party/inc".to_string())
        );

        let compile_db = r#"[
            {
                "directory": "/workspace/repo/cpp/build",
                "command": "c++ -I../include -isystem /usr/include -c ../src/ledger.cpp",
                "file": "../src/ledger.cpp"
            }
        ]"#;
        let (db_err, db_manifest_opt) =
            parse_compile_commands("cpp/compile_commands.json", compile_db);
        assert!(!db_err);
        let db_manifest = db_manifest_opt.expect("compile_commands manifest");
        assert!(
            db_manifest
                .include_paths
                .iter()
                .any(|p| p.ends_with("/cpp/include"))
        );
    }

    #[test]
    fn resolves_includes_stdlib_external_and_header_source_pairing() {
        let cmake_file = extract_cmake_manifest(
            "cpp/CMakeLists.txt",
            r#"
project(billing)
find_package(OpenSSL REQUIRED)
add_library(billing src/ledger.cpp src/stripe_gateway.cpp)
target_include_directories(billing PUBLIC ${CMAKE_CURRENT_SOURCE_DIR}/include)
"#,
        );
        let gateway_hpp = extract_cpp(
            "cpp/include/billing/gateway.hpp",
            r#"
#pragma once
namespace billing {
class PaymentGateway {
public:
    virtual ~PaymentGateway() = default;
    virtual bool charge(int cents) = 0;
};
}
"#,
        );
        let stripe_hpp = extract_cpp(
            "cpp/include/billing/stripe_gateway.hpp",
            r#"
#pragma once
#include <billing/gateway.hpp>
namespace billing {
class StripeGateway : public PaymentGateway {
public:
    bool charge(int cents) override;
};
}
"#,
        );
        let stripe_cpp = extract_cpp(
            "cpp/src/stripe_gateway.cpp",
            r#"
#include "billing/stripe_gateway.hpp"
#include <openssl/ssl.h>
#include <vector>
namespace billing {
bool StripeGateway::charge(int cents) {
    return cents > 0;
}
}
"#,
        );
        let ledger_hpp = extract_cpp(
            "cpp/include/billing/ledger.hpp",
            r#"
#pragma once
#include <billing/gateway.hpp>
namespace billing {
class LedgerService {
public:
    void record(PaymentGateway* gateway, int cents);
private:
    PaymentGateway* gateway_;
};
}
"#,
        );
        let ledger_cpp = extract_cpp(
            "cpp/src/ledger.cpp",
            r#"
#include <billing/ledger.hpp>
#include <memory>
namespace billing {
void LedgerService::record(PaymentGateway* gateway, int cents) {
    gateway->charge(cents);
    gateway_->charge(cents);
}
}
"#,
        );
        let ffi_c = extract_c(
            "cpp/src/ffi.c",
            r#"
#include <stdio.h>
int c_health_check(void) { return 1; }
"#,
        );

        let files = vec![
            cmake_file,
            gateway_hpp,
            stripe_hpp,
            stripe_cpp,
            ledger_hpp,
            ledger_cpp,
            ffi_c,
        ];
        let mut reg = WorkspaceRegistries::new(&files);
        let mut ext_set = BTreeSet::new();
        let mut rels: BTreeMap<(String, &'static str, String), ResolutionConfidence> =
            BTreeMap::new();
        let pack = CCppLanguagePack;

        for f in &files {
            if f.kind.is_config_or_manifest() {
                pack.register_manifest_or_config(f, &mut reg, &mut ext_set, &mut |s, k, d, c| {
                    insert_rel(&mut rels, s, k, d, c);
                });
            }
        }

        // Check stdlib vs third-party vs in-repo `#include` resolution
        assert!(matches!(
            pack.resolve_import("cpp/src/ledger.cpp", 0, "memory", None, &reg),
            ModuleTarget::StdlibOrIgnored
        ));
        assert!(matches!(
            pack.resolve_import("cpp/src/ffi.c", 0, "stdio.h", None, &reg),
            ModuleTarget::StdlibOrIgnored
        ));
        assert!(matches!(
            pack.resolve_import("cpp/src/stripe_gateway.cpp", 0, "openssl/ssl.h", None, &reg),
            ModuleTarget::External { ecosystem, package, .. } if ecosystem == "c" && package == "openssl/ssl.h"
        ));
        assert!(matches!(
            pack.resolve_import("cpp/src/ledger.cpp", 0, "billing/ledger.hpp", None, &reg),
            ModuleTarget::InRepo { file_path, .. } if file_path == "cpp/include/billing/ledger.hpp"
        ));

        // Simulate base `extends` emission before supplemental pass
        insert_rel(
            &mut rels,
            "urn:grafr:entity:cpp/include/billing/stripe_gateway.hpp#billing::StripeGateway"
                .to_string(),
            "extends",
            "urn:grafr:entity:cpp/include/billing/gateway.hpp#billing::PaymentGateway".to_string(),
            ResolutionConfidence::Resolved,
        );

        resolve_c_cpp_supplemental(&files, &reg, &mut rels);

        // 1. Out-of-line method paired with declaring header TypeDefinition
        assert_eq!(
            rels.get(&(
                "urn:grafr:entity:cpp/src/ledger.cpp#billing::LedgerService::record".to_string(),
                "dependsOn",
                "urn:grafr:entity:cpp/include/billing/ledger.hpp#billing::LedgerService"
                    .to_string(),
            )),
            Some(&ResolutionConfidence::Resolved)
        );
        // 2. Typed receiver call `gateway->charge()` & field call `gateway_->charge()` resolve to header method
        assert_eq!(
            rels.get(&(
                "urn:grafr:entity:cpp/src/ledger.cpp#billing::LedgerService::record".to_string(),
                "calls",
                "urn:grafr:entity:cpp/include/billing/gateway.hpp#billing::PaymentGateway::charge"
                    .to_string(),
            )),
            Some(&ResolutionConfidence::Resolved)
        );
        // 3. Pure-virtual cross-file `extends` upgraded to `implements`
        assert_eq!(
            rels.get(&(
                "urn:grafr:entity:cpp/include/billing/stripe_gateway.hpp#billing::StripeGateway"
                    .to_string(),
                "implements",
                "urn:grafr:entity:cpp/include/billing/gateway.hpp#billing::PaymentGateway"
                    .to_string(),
            )),
            Some(&ResolutionConfidence::Resolved)
        );
        assert!(
            ext_set
                .iter()
                .any(|e| e.ecosystem == "cmake" && e.package == "OpenSSL")
        );
    }

    #[test]
    fn transitive_header_cycle_guard_terminates_cleanly() {
        let a_hpp = extract_cpp("include/a.hpp", "#include \"b.hpp\"\nvoid fn_a() {}\n");
        let b_hpp = extract_cpp("include/b.hpp", "#include \"a.hpp\"\nvoid fn_b() {}\n");
        let main_cpp = extract_cpp(
            "src/main.cpp",
            "#include \"../include/a.hpp\"\nint main() { fn_b(); return 0; }\n",
        );
        let files = vec![a_hpp, b_hpp, main_cpp];
        let reg = WorkspaceRegistries::new(&files);
        let mut rels = BTreeMap::new();
        resolve_c_cpp_supplemental(&files, &reg, &mut rels);
        assert_eq!(
            rels.get(&(
                "urn:grafr:entity:src/main.cpp#main".to_string(),
                "calls",
                "urn:grafr:entity:include/b.hpp#fn_b".to_string(),
            )),
            Some(&ResolutionConfidence::Resolved)
        );
    }

    #[test]
    fn polyglot_c_cpp_fixture_resolves_end_to_end() {
        use std::fs;
        use std::path::Path;

        let fixture_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../grafr-cli/tests/fixtures/polyglot_c_cpp");
        assert!(
            fixture_root.is_dir(),
            "fixture dir missing: {}",
            fixture_root.display()
        );

        let mut raw_files = Vec::new();
        fn collect_files(root: &Path, cur: &Path, out: &mut Vec<(String, String)>) {
            let mut entries: Vec<_> = fs::read_dir(cur)
                .expect("read fixture dir")
                .map(|e| e.expect("entry").path())
                .collect();
            entries.sort();
            for p in entries {
                if p.is_dir() {
                    collect_files(root, &p, out);
                } else {
                    let rel = p
                        .strip_prefix(root)
                        .expect("rel")
                        .to_string_lossy()
                        .replace('\\', "/");
                    let src = fs::read_to_string(&p).expect("read fixture file");
                    out.push((rel, src));
                }
            }
        }
        collect_files(&fixture_root, &fixture_root, &mut raw_files);

        let files: Vec<ExtractedFile> = raw_files
            .iter()
            .map(|(rel, src)| {
                if rel == "CMakeLists.txt" {
                    extract_cmake_manifest(rel, src)
                } else if rel == "compile_commands.json" {
                    extract_compile_commands_manifest(rel, src)
                } else if rel.ends_with(".c") || rel.ends_with(".h") {
                    extract_c(rel, src)
                } else {
                    extract_cpp(rel, src)
                }
            })
            .collect();

        for f in &files {
            assert!(
                !f.has_parse_error,
                "fixture file {} had unexpected parse error",
                f.repo_rel_path
            );
        }

        let mut reg = WorkspaceRegistries::new(&files);
        let mut ext_set = BTreeSet::new();
        let mut rels: BTreeMap<(String, &'static str, String), ResolutionConfidence> =
            BTreeMap::new();
        let pack = CCppLanguagePack;

        for f in &files {
            if f.kind.is_config_or_manifest() {
                pack.register_manifest_or_config(f, &mut reg, &mut ext_set, &mut |s, k, d, c| {
                    insert_rel(&mut rels, s, k, d, c);
                });
            }
            for imp in &f.imports {
                match pack.resolve_import(
                    &f.repo_rel_path,
                    imp.relative_level,
                    &imp.module_spec,
                    imp.imported_symbol.as_deref(),
                    &reg,
                ) {
                    ModuleTarget::InRepo { file_path, .. } => {
                        if file_path != f.repo_rel_path {
                            insert_rel(
                                &mut rels,
                                module_iri(&f.repo_rel_path).as_str().to_string(),
                                "dependsOn",
                                module_iri(&file_path).as_str().to_string(),
                                ResolutionConfidence::Resolved,
                            );
                        }
                    }
                    ModuleTarget::External {
                        ecosystem,
                        package,
                        subpath_symbol,
                    } => {
                        ext_set.insert(ExternalSymbolRecord {
                            ecosystem: ecosystem.clone(),
                            package: package.clone(),
                            symbol: subpath_symbol.clone(),
                        });
                        let ext_iri =
                            external_symbol_iri(&ecosystem, &package, subpath_symbol.as_deref())
                                .as_str()
                                .to_string();
                        insert_rel(
                            &mut rels,
                            module_iri(&f.repo_rel_path).as_str().to_string(),
                            "dependsOn",
                            ext_iri,
                            ResolutionConfidence::Resolved,
                        );
                    }
                    ModuleTarget::StdlibOrIgnored => {}
                }
            }
            for ent in &f.entities {
                let ent_iri = code_entity_iri(&f.repo_rel_path, &ent.qualified_name)
                    .as_str()
                    .to_string();
                for inh in &ent.inheritances {
                    if let Some(target_file) = files.iter().find(|cand| {
                        cand.entities.iter().any(|ce| {
                            ce.kind == EntityKind::TypeDefinition
                                && (ce.qualified_name == inh.target_name
                                    || ce.short_name == inh.target_name)
                        })
                    }) && let Some(target_ent) = target_file.entities.iter().find(|ce| {
                        ce.kind == EntityKind::TypeDefinition
                            && (ce.qualified_name == inh.target_name
                                || ce.short_name == inh.target_name)
                    }) {
                        let target_iri =
                            code_entity_iri(&target_file.repo_rel_path, &target_ent.qualified_name)
                                .as_str()
                                .to_string();
                        insert_rel(
                            &mut rels,
                            ent_iri.clone(),
                            inh.kind.relation_kind(),
                            target_iri,
                            ResolutionConfidence::Resolved,
                        );
                    }
                }
            }
        }

        resolve_c_cpp_supplemental(&files, &reg, &mut rels);

        // Verify stdlib headers were NOT minted as ExternalSymbols
        for stdlib in ["stdio.h", "string", "memory", "vector"] {
            assert!(
                !ext_set.iter().any(|e| e.package == stdlib),
                "stdlib header {stdlib} must not appear in ExternalSymbol set"
            );
        }
        // Verify CMake + third-party C/C++ ExternalSymbols
        for (eco, pkg) in [
            ("cmake", "OpenSSL"),
            ("cmake", "SQLite3"),
            ("cmake", "GTest"),
            ("c", "openssl/ssl.h"),
            ("c", "sqlite3.h"),
            ("c", "httplib.h"),
            ("c", "gtest/gtest.h"),
        ] {
            assert!(
                ext_set
                    .iter()
                    .any(|e| e.ecosystem == eco && e.package == pkg),
                "missing ExternalSymbol ({eco}, {pkg}); got {ext_set:?}"
            );
        }

        // Verify pure-virtual `implements`, out-of-line pairing, typed field calls, and heuristic fallback
        assert_eq!(
            rels.get(&(
                "urn:grafr:entity:include/billing/stripe_gateway.hpp#billing::StripeGateway"
                    .to_string(),
                "implements",
                "urn:grafr:entity:include/billing/gateway.hpp#billing::PaymentGateway".to_string(),
            )),
            Some(&ResolutionConfidence::Resolved)
        );
        assert_eq!(
            rels.get(&(
                "urn:grafr:entity:src/ledger.cpp#billing::LedgerService::record_charge".to_string(),
                "dependsOn",
                "urn:grafr:entity:include/billing/ledger.hpp#billing::LedgerService".to_string(),
            )),
            Some(&ResolutionConfidence::Resolved)
        );
        assert_eq!(
            rels.get(&(
                "urn:grafr:entity:src/ledger.cpp#billing::LedgerService::record_charge".to_string(),
                "calls",
                "urn:grafr:entity:include/billing/gateway.hpp#billing::PaymentGateway::charge"
                    .to_string(),
            )),
            Some(&ResolutionConfidence::Resolved)
        );
        assert_eq!(
            rels.get(&(
                "urn:grafr:entity:src/ledger.cpp#billing::LedgerService::record_charge".to_string(),
                "calls",
                "urn:grafr:entity:src/ledger.cpp#billing::LedgerService::compute_fee_cents"
                    .to_string(),
            )),
            Some(&ResolutionConfidence::Resolved)
        );
        assert_eq!(
            rels.get(&(
                "urn:grafr:entity:src/ledger.cpp#billing::LedgerService::record_charge".to_string(),
                "calls",
                "urn:grafr:entity:src/ledger.cpp#billing::AuditObserver::emit_audit".to_string(),
            )),
            Some(&ResolutionConfidence::Heuristic)
        );

        // Verify GoogleTest entities and resolved calls to production code
        assert_eq!(
            rels.get(&(
                "urn:grafr:entity:tests/ledger_test.cpp#LedgerServiceTest::RecordsValidCharge"
                    .to_string(),
                "calls",
                "urn:grafr:entity:src/ledger.cpp#billing::LedgerService::record_charge".to_string(),
            )),
            Some(&ResolutionConfidence::Resolved)
        );
        assert_eq!(
            rels.get(&(
                "urn:grafr:entity:tests/ledger_test.cpp#LedgerFeeTest::ComputesFeeCents"
                    .to_string(),
                "calls",
                "urn:grafr:entity:src/ledger.cpp#billing::LedgerService::compute_fee_cents"
                    .to_string(),
            )),
            Some(&ResolutionConfidence::Resolved)
        );

        // Verify `extern "C"` FFI contract on `include/billing/ffi.h#billing_ffi_charge`
        let ffi_h = files
            .iter()
            .find(|f| f.repo_rel_path == "include/billing/ffi.h")
            .expect("ffi.h");
        let ffi_decl = ffi_h
            .entities
            .iter()
            .find(|e| e.qualified_name == "billing_ffi_charge")
            .expect("billing_ffi_charge in ffi.h");
        assert!(ffi_decl.contracts.iter().any(|c| {
            c.key == "rpc:ffi.billing_ffi_charge"
                && c.polarity == crate::model::ContractPolarity::Provider
        }));
    }
}
