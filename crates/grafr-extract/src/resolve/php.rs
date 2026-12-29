use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::{code_entity_iri, external_symbol_iri, module_iri};

use crate::model::{
    EntityKind, ExternalSymbolRecord, ExtractedFile, FileKind, RawReference, ResolutionConfidence,
};
use crate::resolve::language_pack::{
    LanguagePack, ModuleTarget, RelationRecorder, WorkspaceRegistries, join_rel_path,
    nearest_ancestor_dir, normalize_rel_segments, parent_dir,
};

#[derive(Debug, Default)]
pub struct PhpLanguagePack;

impl LanguagePack for PhpLanguagePack {
    fn family(&self) -> &'static str {
        "php"
    }

    fn allow_default_entity_match(&self) -> bool {
        true
    }

    fn register_manifest_or_config(
        &self,
        file: &ExtractedFile,
        _reg: &mut WorkspaceRegistries<'_>,
        external_set: &mut BTreeSet<ExternalSymbolRecord>,
        record_relation: RelationRecorder<'_>,
    ) {
        if file.kind != FileKind::ComposerJson {
            return;
        }
        let Some(ref manifest) = file.manifest else {
            return;
        };
        let mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();
        for pkg in &manifest.external_packages {
            external_set.insert(ExternalSymbolRecord {
                ecosystem: "composer".to_string(),
                package: pkg.clone(),
                symbol: None,
            });
            record_relation(
                mod_iri.clone(),
                "dependsOn",
                external_symbol_iri("composer", pkg, None)
                    .as_str()
                    .to_string(),
                ResolutionConfidence::Resolved,
            );
        }
    }

    fn finalize_workspace(
        &self,
        reg: &mut WorkspaceRegistries<'_>,
        _external_set: &mut BTreeSet<ExternalSymbolRecord>,
        record_relation: RelationRecorder<'_>,
    ) {
        let index = build_php_workspace_index(reg);
        if index.php_files.is_empty() {
            return;
        }

        for file in &index.php_files {
            let file_mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();
            let file_ns = index
                .namespace_by_file
                .get(&file.repo_rel_path)
                .cloned()
                .unwrap_or_default();

            let mut aliased_fqns: BTreeMap<String, String> = BTreeMap::new();
            for imp in &file.imports {
                if !imp.local_alias.is_empty() {
                    aliased_fqns.insert(imp.local_alias.clone(), imp.module_spec.clone());
                }
            }

            for ent in &file.entities {
                let ent_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                    .as_str()
                    .to_string();
                let source_is_callable =
                    matches!(ent.kind, EntityKind::Callable | EntityKind::Endpoint);
                let local_vars: BTreeMap<&str, &str> = ent
                    .local_var_types
                    .iter()
                    .map(|(v, t)| (v.as_str(), t.as_str()))
                    .collect();

                for inh in &ent.inheritances {
                    if let Some((target_file, target_iri)) = resolve_php_type(
                        &inh.target_name,
                        &file.repo_rel_path,
                        &file_ns,
                        &aliased_fqns,
                        &index,
                    ) {
                        record_relation(
                            ent_iri.clone(),
                            inh.kind.relation_kind(),
                            target_iri,
                            ResolutionConfidence::Resolved,
                        );
                        if target_file != file.repo_rel_path {
                            record_relation(
                                file_mod_iri.clone(),
                                "dependsOn",
                                module_iri(&target_file).as_str().to_string(),
                                ResolutionConfidence::Resolved,
                            );
                        }
                    }
                }

                for raw_ref in &ent.references {
                    match raw_ref {
                        RawReference::SymbolRef { name } | RawReference::DirectCall { name } => {
                            if let Some((target_file, target_iri)) = resolve_php_type(
                                name,
                                &file.repo_rel_path,
                                &file_ns,
                                &aliased_fqns,
                                &index,
                            ) {
                                record_relation(
                                    ent_iri.clone(),
                                    "dependsOn",
                                    target_iri,
                                    ResolutionConfidence::Resolved,
                                );
                                if target_file != file.repo_rel_path {
                                    record_relation(
                                        file_mod_iri.clone(),
                                        "dependsOn",
                                        module_iri(&target_file).as_str().to_string(),
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                            }
                        }
                        RawReference::MemberCall {
                            base,
                            member,
                            is_static_path,
                        } => {
                            let type_name_opt = local_vars
                                .get(base.as_str())
                                .copied()
                                .or_else(|| is_static_path.then_some(base.as_str()));
                            if let Some(type_name) = type_name_opt
                                && let Some((target_file, type_iri)) = resolve_php_type(
                                    type_name,
                                    &file.repo_rel_path,
                                    &file_ns,
                                    &aliased_fqns,
                                    &index,
                                )
                            {
                                if target_file != file.repo_rel_path {
                                    record_relation(
                                        file_mod_iri.clone(),
                                        "dependsOn",
                                        module_iri(&target_file).as_str().to_string(),
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                                if let Some(method_iri) = index
                                    .methods_by_type_iri
                                    .get(&type_iri)
                                    .and_then(|m| m.get(member))
                                {
                                    let rel = if source_is_callable {
                                        "calls"
                                    } else {
                                        "dependsOn"
                                    };
                                    record_relation(
                                        ent_iri.clone(),
                                        rel,
                                        method_iri.clone(),
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                            }
                        }
                        RawReference::QualifiedTypeRef { .. } => {}
                    }
                }
            }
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
        let fqn = module_spec.trim().trim_start_matches('\\');
        if fqn.is_empty() {
            return ModuleTarget::StdlibOrIgnored;
        }

        // 1. PSR-4 autoload resolution from composer.json manifests
        let composer_dirs: Vec<String> = reg
            .files_by_path
            .iter()
            .filter(|(_, f)| f.kind == FileKind::ComposerJson)
            .map(|(p, _)| parent_dir(p).to_string())
            .collect();
        let nearest_dir = nearest_ancestor_dir(current_file, &composer_dirs);

        let mut composer_files: Vec<(&String, &ExtractedFile)> = reg
            .files_by_path
            .iter()
            .filter(|(_, f)| f.kind == FileKind::ComposerJson)
            .map(|(p, f)| (p, *f))
            .collect();
        composer_files.sort_by_key(|(p, _)| {
            let d = parent_dir(p);
            (d != nearest_dir, std::cmp::Reverse(d.len()))
        });

        for (manifest_path, manifest_file) in &composer_files {
            let manifest_dir = parent_dir(manifest_path);
            if let Some(ref manifest) = manifest_file.manifest {
                // Longest PSR-4 namespace prefix match first
                let mut prefixes: Vec<(&String, &Vec<String>)> =
                    manifest.psr4_autoload.iter().collect();
                prefixes.sort_by_key(|a| std::cmp::Reverse(a.0.len()));

                for (ns_prefix, dirs) in prefixes {
                    let norm_prefix = ns_prefix.trim_start_matches('\\');
                    if fqn == norm_prefix.trim_end_matches('\\') || fqn.starts_with(norm_prefix) {
                        let rest = fqn.strip_prefix(norm_prefix).unwrap_or("");
                        let rel_file = format!("{}.php", rest.replace('\\', "/"));
                        for base_dir in dirs {
                            let cand = normalize_rel_segments(&join_rel_path(
                                &join_rel_path(manifest_dir, base_dir),
                                &rel_file,
                            ));
                            if reg.files_by_path.contains_key(&cand) {
                                return ModuleTarget::InRepo {
                                    file_path: cand,
                                    trailing_symbol: None,
                                };
                            }
                        }
                    }
                }
            }
        }

        // 2. Fallback: exact extracted TypeDefinition FQN match across PHP files
        for (path, f) in &reg.files_by_path {
            if f.kind != FileKind::Php {
                continue;
            }
            for ent in &f.entities {
                if ent.kind == EntityKind::TypeDefinition && ent.qualified_name == fqn {
                    return ModuleTarget::InRepo {
                        file_path: path.clone(),
                        trailing_symbol: None,
                    };
                }
            }
        }

        // 3. Match against Composer external packages
        let mut all_composer_pkgs = BTreeSet::new();
        for (_, mf) in &composer_files {
            if let Some(ref m) = mf.manifest {
                all_composer_pkgs.extend(m.external_packages.iter().cloned());
            }
        }
        if let Some(pkg) = match_composer_package(fqn, &all_composer_pkgs) {
            let sym = fqn.rsplit('\\').next().map(ToOwned::to_owned);
            return ModuleTarget::External {
                ecosystem: "composer".to_string(),
                package: pkg,
                subpath_symbol: sym,
            };
        }

        ModuleTarget::StdlibOrIgnored
    }
}

struct PhpWorkspaceIndex<'a> {
    php_files: Vec<&'a ExtractedFile>,
    namespace_by_file: BTreeMap<String, String>,
    types_by_fqn: BTreeMap<String, (String, String)>,
    types_by_short: BTreeMap<String, Vec<(String, String)>>,
    methods_by_type_iri: BTreeMap<String, BTreeMap<String, String>>,
}

fn build_php_workspace_index<'a>(reg: &'a WorkspaceRegistries<'a>) -> PhpWorkspaceIndex<'a> {
    let mut php_files = Vec::new();
    let mut namespace_by_file = BTreeMap::new();
    let mut types_by_fqn = BTreeMap::new();
    let mut types_by_short: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut methods_by_type_iri: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();

    for file in reg.files_by_path.values() {
        if file.kind != FileKind::Php {
            continue;
        }
        php_files.push(*file);
        for ent in &file.entities {
            let ent_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                .as_str()
                .to_string();
            if ent.kind == EntityKind::TypeDefinition {
                if let Some((ns, _)) = ent.qualified_name.rsplit_once('\\') {
                    namespace_by_file
                        .entry(file.repo_rel_path.clone())
                        .or_insert_with(|| ns.to_string());
                }
                types_by_fqn.insert(
                    ent.qualified_name.clone(),
                    (file.repo_rel_path.clone(), ent_iri.clone()),
                );
                types_by_short
                    .entry(ent.short_name.clone())
                    .or_default()
                    .push((file.repo_rel_path.clone(), ent_iri));
            } else if let Some(ref enc) = ent.enclosing_type {
                let type_iri = code_entity_iri(&file.repo_rel_path, enc)
                    .as_str()
                    .to_string();
                methods_by_type_iri
                    .entry(type_iri)
                    .or_default()
                    .entry(ent.short_name.clone())
                    .or_insert(ent_iri);
            }
        }
    }

    PhpWorkspaceIndex {
        php_files,
        namespace_by_file,
        types_by_fqn,
        types_by_short,
        methods_by_type_iri,
    }
}

fn resolve_php_type(
    raw_name: &str,
    current_file: &str,
    file_ns: &str,
    aliased_fqns: &BTreeMap<String, String>,
    index: &PhpWorkspaceIndex<'_>,
) -> Option<(String, String)> {
    let clean = raw_name.trim().trim_start_matches('\\');
    if clean.is_empty() {
        return None;
    }

    if let Some(fqn) = aliased_fqns.get(clean)
        && let Some(hit) = index.types_by_fqn.get(fqn)
    {
        return Some(hit.clone());
    }
    if let Some(hit) = index.types_by_fqn.get(clean) {
        return Some(hit.clone());
    }
    if !file_ns.is_empty() && !clean.contains('\\') {
        let same_ns_fqn = format!("{file_ns}\\{clean}");
        if let Some(hit) = index.types_by_fqn.get(&same_ns_fqn) {
            return Some(hit.clone());
        }
    }
    if let Some(hits) = index.types_by_short.get(clean) {
        if let Some(same_file) = hits.iter().find(|(fp, _)| fp == current_file) {
            return Some(same_file.clone());
        }
        // Only fall back to short name if unique (e.g. Laravel `routes/api.php` referencing `OrderController`)
        if hits.len() == 1 {
            return Some(hits[0].clone());
        }
    }
    None
}

fn match_composer_package(fqn: &str, packages: &BTreeSet<String>) -> Option<String> {
    let lower_fqn = fqn.to_ascii_lowercase();
    let segs: Vec<&str> = lower_fqn.split('\\').collect();
    if segs.is_empty() {
        return None;
    }
    if segs.len() >= 2 {
        let direct = format!("{}/{}", segs[0], segs[1]);
        if packages.contains(&direct) {
            return Some(direct);
        }
    }
    // Framework namespace aliases
    if segs[0] == "illuminate" && packages.contains("laravel/framework") {
        return Some("laravel/framework".to_string());
    }
    if segs[0] == "symfony" {
        for pkg in packages {
            if pkg.starts_with("symfony/") {
                let comp = pkg.strip_prefix("symfony/").unwrap_or("");
                if segs.contains(&comp) {
                    return Some(pkg.clone());
                }
            }
        }
        if packages.contains("symfony/framework-bundle") {
            return Some("symfony/framework-bundle".to_string());
        }
    }
    if segs[0] == "phpunit" && packages.contains("phpunit/phpunit") {
        return Some("phpunit/phpunit".to_string());
    }
    if segs[0] == "doctrine" {
        for pkg in packages {
            if pkg.starts_with("doctrine/") {
                return Some(pkg.clone());
            }
        }
    }
    for pkg in packages {
        if let Some((vendor, _)) = pkg.split_once('/')
            && vendor.eq_ignore_ascii_case(segs[0])
        {
            return Some(pkg.clone());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::languages::blake3_digest;
    use crate::languages::php::{extract_php_file, parse_composer_json};
    use crate::model::ExtractedFile;

    #[test]
    fn resolves_php_psr4_constructor_promotion_di_and_same_namespace_siblings() {
        let (_, comp_m) = parse_composer_json(
            r#"{
              "name": "acme/shop",
              "require": { "laravel/framework": "^11.0" },
              "autoload": { "psr-4": { "App\\": "app/" } }
            }"#,
        );
        let composer = ExtractedFile {
            repo_rel_path: "composer.json".to_string(),
            kind: FileKind::ComposerJson,
            has_parse_error: false,
            is_test_file: false,
            module_signature: "manifest composer.json".to_string(),
            module_body_digest: blake3_digest("composer"),
            module_doc_summary: None,
            line_count: 1,
            imports: Vec::new(),
            re_exports: Vec::new(),
            inheritances: Vec::new(),
            top_level_references: Vec::new(),
            entities: Vec::new(),
            manifest: comp_m,
            ts_config: None,
            python_all: None,
            router_mounts: Vec::new(),
        };

        let ledger = extract_php_file(
            "app/Billing/LedgerService.php",
            "<?php\nnamespace App\\Billing;\nclass LedgerService {\n  public function record(string $id): void {}\n}\n",
        );
        let sibling = extract_php_file(
            "app/Billing/InvoiceService.php",
            "<?php\nnamespace App\\Billing;\nclass InvoiceService {\n  public function __construct(private LedgerService $ledger) {}\n  public function finalize(string $id): void { $this->ledger->record($id); }\n}\n",
        );
        let controller = extract_php_file(
            "app/Http/Controllers/OrderController.php",
            "<?php\nnamespace App\\Http\\Controllers;\nuse App\\Billing\\InvoiceService;\nclass OrderController {\n  public function __construct(private InvoiceService $invoices) {}\n  public function store(): void { $this->invoices->finalize('ord_1'); }\n}\n",
        );

        let files = vec![composer, ledger, sibling, controller];
        let mut reg = WorkspaceRegistries::new(&files);
        let mut ext = BTreeSet::new();
        let mut rels = Vec::new();
        let pack = PhpLanguagePack;
        let mut rec = |s: String, k: &'static str, d: String, c: ResolutionConfidence| {
            rels.push((s, k, d, c));
        };
        pack.register_manifest_or_config(&files[0], &mut reg, &mut ext, &mut rec);
        pack.finalize_workspace(&mut reg, &mut ext, &mut rec);

        // PSR-4 import resolution
        match pack.resolve_import(
            "app/Http/Controllers/OrderController.php",
            0,
            "App\\Billing\\InvoiceService",
            Some("InvoiceService"),
            &reg,
        ) {
            ModuleTarget::InRepo { file_path, .. } => {
                assert_eq!(file_path, "app/Billing/InvoiceService.php");
            }
            other => panic!("expected InRepo PSR-4 target, got {other:?}"),
        }

        // Same-namespace sibling + constructor property promotion DI
        assert!(rels.iter().any(|(s, k, d, c)| {
            s.contains("InvoiceService")
                && s.contains("finalize")
                && *k == "calls"
                && d.contains("LedgerService")
                && d.contains("record")
                && *c == ResolutionConfidence::Resolved
        }));

        // Cross-namespace PSR-4 constructor property promotion DI
        assert!(rels.iter().any(|(s, k, d, c)| {
            s.contains("OrderController")
                && s.contains("store")
                && *k == "calls"
                && d.contains("InvoiceService")
                && d.contains("finalize")
                && *c == ResolutionConfidence::Resolved
        }));
    }

    #[test]
    fn polyglot_php_fixture_resolves_end_to_end() {
        use std::path::Path;
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../grafr-cli/tests/fixtures/polyglot_dotnet_php_ruby/php");
        assert!(root.is_dir(), "missing php fixture at {}", root.display());

        let mut files = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let mut entries: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            entries.sort();
            for path in entries {
                if path.is_dir() {
                    stack.push(path);
                } else {
                    let rel = path
                        .strip_prefix(&root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    let src = std::fs::read_to_string(&path).unwrap();
                    if rel == "composer.json" {
                        let (_, m) = parse_composer_json(&src);
                        files.push(ExtractedFile {
                            repo_rel_path: rel,
                            kind: FileKind::ComposerJson,
                            has_parse_error: false,
                            is_test_file: false,
                            module_signature: "manifest composer.json".to_string(),
                            module_body_digest: blake3_digest("composer"),
                            module_doc_summary: None,
                            line_count: 1,
                            imports: Vec::new(),
                            re_exports: Vec::new(),
                            inheritances: Vec::new(),
                            top_level_references: Vec::new(),
                            entities: Vec::new(),
                            manifest: m,
                            ts_config: None,
                            python_all: None,
                            router_mounts: Vec::new(),
                        });
                    } else if rel.ends_with(".php") {
                        files.push(extract_php_file(&rel, &src));
                    }
                }
            }
        }

        let mut reg = WorkspaceRegistries::new(&files);
        let mut ext = BTreeSet::new();
        let mut rels = Vec::new();
        let pack = PhpLanguagePack;
        let mut rec = |s: String, k: &'static str, d: String, c: ResolutionConfidence| {
            rels.push((s, k, d, c));
        };
        for f in &files {
            if f.kind.is_config_or_manifest() {
                pack.register_manifest_or_config(f, &mut reg, &mut ext, &mut rec);
            }
        }
        pack.finalize_workspace(&mut reg, &mut ext, &mut rec);

        // Laravel route + Symfony attribute routes
        assert!(files.iter().any(|f| {
            f.repo_rel_path == "routes/api.php"
                && f.entities.iter().any(|e| {
                    e.kind == EntityKind::Endpoint
                        && e.contracts
                            .iter()
                            .any(|c| c.key == "http:POST:/api/v1/orders")
                })
        }));
        assert!(rels.iter().any(|(s, k, d, c)| {
            s.contains("routes/api.php")
                && *k == "calls"
                && d.contains("OrderController")
                && d.contains("store")
                && *c == ResolutionConfidence::Resolved
        }));

        // Trait + DI + PHPUnit test call resolution
        assert!(rels.iter().any(|(s, k, d, c)| {
            s.contains("InvoiceService")
                && *k == "implements"
                && d.contains("Auditable")
                && *c == ResolutionConfidence::Resolved
        }));
        assert!(rels.iter().any(|(s, k, d, c)| {
            s.contains("OrderControllerTest")
                && *k == "calls"
                && d.contains("InvoiceService")
                && d.contains("finalize")
                && *c == ResolutionConfidence::Resolved
        }));

        // Tier-2 Eloquent SQL writesTo
        let contract_quads = crate::tier2::compute_tier2_contract_link_quads(&files);
        assert!(contract_quads.iter().any(|q| {
            q.predicate.as_str().ends_with("#writesTo")
                && q.subject.to_string().contains("OrderController")
                && q.object.to_string().contains("table::orders")
        }));
    }
}
