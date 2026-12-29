use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::{code_entity_iri, external_symbol_iri, module_iri};

use crate::model::{
    EntityKind, ExternalSymbolRecord, ExtractedFile, FileKind, InheritanceKind, RawReference,
    ResolutionConfidence,
};
use crate::resolve::language_pack::{
    LanguagePack, ModuleTarget, RelationRecorder, WorkspaceRegistries, join_rel_path,
    nearest_ancestor_dir, normalize_rel_segments, parent_dir,
};

#[derive(Debug, Default)]
pub struct CSharpLanguagePack;

impl LanguagePack for CSharpLanguagePack {
    fn family(&self) -> &'static str {
        "csharp"
    }

    fn register_manifest_or_config(
        &self,
        file: &ExtractedFile,
        reg: &mut WorkspaceRegistries<'_>,
        external_set: &mut BTreeSet<ExternalSymbolRecord>,
        record_relation: RelationRecorder<'_>,
    ) {
        let dir = parent_dir(&file.repo_rel_path).to_string();
        let mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();

        match file.kind {
            FileKind::Csproj => {
                let Some(ref manifest) = file.manifest else {
                    return;
                };
                for pkg in &manifest.external_packages {
                    external_set.insert(ExternalSymbolRecord {
                        ecosystem: "nuget".to_string(),
                        package: pkg.clone(),
                        symbol: None,
                    });
                    record_relation(
                        mod_iri.clone(),
                        "dependsOn",
                        external_symbol_iri("nuget", pkg, None).as_str().to_string(),
                        ResolutionConfidence::Resolved,
                    );
                }
                for proj_ref in &manifest.project_refs {
                    let target_path = normalize_rel_segments(&join_rel_path(&dir, proj_ref));
                    if reg.files_by_path.contains_key(&target_path) {
                        record_relation(
                            mod_iri.clone(),
                            "dependsOn",
                            module_iri(&target_path).as_str().to_string(),
                            ResolutionConfidence::Resolved,
                        );
                    }
                }
            }
            FileKind::DirectoryPackagesProps => {
                let Some(ref manifest) = file.manifest else {
                    return;
                };
                for pkg in &manifest.external_packages {
                    external_set.insert(ExternalSymbolRecord {
                        ecosystem: "nuget".to_string(),
                        package: pkg.clone(),
                        symbol: None,
                    });
                    record_relation(
                        mod_iri.clone(),
                        "dependsOn",
                        external_symbol_iri("nuget", pkg, None).as_str().to_string(),
                        ResolutionConfidence::Resolved,
                    );
                }
            }
            FileKind::Sln => {
                let Some(ref manifest) = file.manifest else {
                    return;
                };
                for proj_ref in &manifest.project_refs {
                    let target_path = normalize_rel_segments(&join_rel_path(&dir, proj_ref));
                    if reg.files_by_path.contains_key(&target_path) {
                        record_relation(
                            mod_iri.clone(),
                            "dependsOn",
                            module_iri(&target_path).as_str().to_string(),
                            ResolutionConfidence::Resolved,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn finalize_workspace(
        &self,
        reg: &mut WorkspaceRegistries<'_>,
        external_set: &mut BTreeSet<ExternalSymbolRecord>,
        record_relation: RelationRecorder<'_>,
    ) {
        let index = build_csharp_workspace_index(reg);
        if index.cs_files.is_empty() {
            return;
        }

        for file in &index.cs_files {
            let file_mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();
            let proj_dir = nearest_ancestor_dir(&file.repo_rel_path, &index.csproj_dirs);
            let file_namespaces = index
                .namespaces_by_file
                .get(&file.repo_rel_path)
                .cloned()
                .unwrap_or_default();

            let mut imported_namespaces: BTreeSet<String> =
                file_namespaces.iter().cloned().collect();
            let mut aliased_types: BTreeMap<String, String> = BTreeMap::new();

            // Include `global using`s from the same project (or workspace-level if no .csproj)
            let global_usings = index
                .global_usings_by_proj
                .get(&proj_dir)
                .into_iter()
                .flatten()
                .chain(index.global_usings_by_proj.get("").into_iter().flatten());

            for imp in file.imports.iter().chain(global_usings) {
                if imp.imported_symbol.as_deref() == Some("*") {
                    imported_namespaces.insert(imp.module_spec.clone());
                    if let Some(ns_files) = index.files_by_namespace.get(&imp.module_spec) {
                        for target_file in ns_files {
                            if *target_file != file.repo_rel_path {
                                record_relation(
                                    file_mod_iri.clone(),
                                    "dependsOn",
                                    module_iri(target_file).as_str().to_string(),
                                    ResolutionConfidence::Resolved,
                                );
                            }
                        }
                    } else if let Some(pkg) =
                        match_nuget_package(&imp.module_spec, &index.nuget_packages)
                    {
                        external_set.insert(ExternalSymbolRecord {
                            ecosystem: "nuget".to_string(),
                            package: pkg.clone(),
                            symbol: None,
                        });
                        record_relation(
                            file_mod_iri.clone(),
                            "dependsOn",
                            external_symbol_iri("nuget", &pkg, None)
                                .as_str()
                                .to_string(),
                            ResolutionConfidence::Resolved,
                        );
                    }
                } else if !imp.local_alias.is_empty() {
                    aliased_types.insert(imp.local_alias.clone(), imp.module_spec.clone());
                    if let Some((target_file, _, _)) = index.types_by_qname.get(&imp.module_spec)
                        && target_file != &file.repo_rel_path
                    {
                        record_relation(
                            file_mod_iri.clone(),
                            "dependsOn",
                            module_iri(target_file).as_str().to_string(),
                            ResolutionConfidence::Resolved,
                        );
                    }
                }
            }

            // Same-namespace sibling files always emit module-level dependsOn when types are used.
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

                // Inheritances (`gr:implements` vs `gr:extends`)
                for inh in &ent.inheritances {
                    if let Some(target) = resolve_csharp_type(
                        &inh.target_name,
                        &file.repo_rel_path,
                        &imported_namespaces,
                        &aliased_types,
                        &index,
                    ) {
                        let rel_kind =
                            if target.is_interface || inh.kind == InheritanceKind::Implements {
                                "implements"
                            } else {
                                "extends"
                            };
                        record_relation(
                            ent_iri.clone(),
                            rel_kind,
                            target.type_iri.clone(),
                            ResolutionConfidence::Resolved,
                        );
                        if target.file_path != file.repo_rel_path {
                            record_relation(
                                file_mod_iri.clone(),
                                "dependsOn",
                                module_iri(&target.file_path).as_str().to_string(),
                                ResolutionConfidence::Resolved,
                            );
                        }
                    }
                }

                // References (constructor DI, field types, method calls, type refs)
                for raw_ref in &ent.references {
                    match raw_ref {
                        RawReference::SymbolRef { name } | RawReference::DirectCall { name } => {
                            if let Some(target) = resolve_csharp_type(
                                name,
                                &file.repo_rel_path,
                                &imported_namespaces,
                                &aliased_types,
                                &index,
                            ) {
                                record_relation(
                                    ent_iri.clone(),
                                    "dependsOn",
                                    target.type_iri.clone(),
                                    ResolutionConfidence::Resolved,
                                );
                                if target.file_path != file.repo_rel_path {
                                    record_relation(
                                        file_mod_iri.clone(),
                                        "dependsOn",
                                        module_iri(&target.file_path).as_str().to_string(),
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                            }
                        }
                        RawReference::QualifiedTypeRef { base, member } => {
                            let combined = format!("{base}.{member}");
                            if let Some(target) = resolve_csharp_type(
                                &combined,
                                &file.repo_rel_path,
                                &imported_namespaces,
                                &aliased_types,
                                &index,
                            ) {
                                record_relation(
                                    ent_iri.clone(),
                                    "dependsOn",
                                    target.type_iri.clone(),
                                    ResolutionConfidence::Resolved,
                                );
                                if target.file_path != file.repo_rel_path {
                                    record_relation(
                                        file_mod_iri.clone(),
                                        "dependsOn",
                                        module_iri(&target.file_path).as_str().to_string(),
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                            } else if let Some(pkg) =
                                match_nuget_package(&combined, &index.nuget_packages)
                            {
                                external_set.insert(ExternalSymbolRecord {
                                    ecosystem: "nuget".to_string(),
                                    package: pkg.clone(),
                                    symbol: Some(member.clone()),
                                });
                                record_relation(
                                    ent_iri.clone(),
                                    "dependsOn",
                                    external_symbol_iri("nuget", &pkg, Some(member))
                                        .as_str()
                                        .to_string(),
                                    ResolutionConfidence::Resolved,
                                );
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
                                && let Some(target) = resolve_csharp_type(
                                    type_name,
                                    &file.repo_rel_path,
                                    &imported_namespaces,
                                    &aliased_types,
                                    &index,
                                )
                            {
                                if target.file_path != file.repo_rel_path {
                                    record_relation(
                                        file_mod_iri.clone(),
                                        "dependsOn",
                                        module_iri(&target.file_path).as_str().to_string(),
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                                if let Some(method_iri) = index
                                    .methods_by_type_iri
                                    .get(&target.type_iri)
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
                                } else {
                                    record_relation(
                                        ent_iri.clone(),
                                        "dependsOn",
                                        target.type_iri.clone(),
                                        ResolutionConfidence::Resolved,
                                    );
                                }
                            }
                        }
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
        imported_symbol: Option<&str>,
        reg: &WorkspaceRegistries<'_>,
    ) -> ModuleTarget {
        if module_spec.ends_with(".csproj") {
            let dir = parent_dir(current_file);
            let joined = normalize_rel_segments(&join_rel_path(dir, module_spec));
            if reg.files_by_path.contains_key(&joined) {
                return ModuleTarget::InRepo {
                    file_path: joined,
                    trailing_symbol: None,
                };
            }
            return ModuleTarget::StdlibOrIgnored;
        }

        let top = module_spec.split('.').next().unwrap_or(module_spec);
        if top == "System" {
            return ModuleTarget::StdlibOrIgnored;
        }

        // Exact type match (`using Alias = Acme.Billing.OrderService;` or `using static ...`)
        if imported_symbol.is_none() {
            for (path, f) in &reg.files_by_path {
                if f.kind != FileKind::CSharp {
                    continue;
                }
                for ent in &f.entities {
                    if ent.kind == EntityKind::TypeDefinition && ent.qualified_name == module_spec {
                        return ModuleTarget::InRepo {
                            file_path: path.clone(),
                            trailing_symbol: Some(ent.short_name.clone()),
                        };
                    }
                }
            }
        }

        // Namespace match (`using Acme.Billing;`)
        for (path, f) in &reg.files_by_path {
            if f.kind != FileKind::CSharp {
                continue;
            }
            for ent in &f.entities {
                if ent.kind == EntityKind::TypeDefinition
                    && let Some((ns, _)) = csharp_split_namespace(&ent.qualified_name)
                    && ns == module_spec
                {
                    return ModuleTarget::InRepo {
                        file_path: path.clone(),
                        trailing_symbol: None,
                    };
                }
            }
        }

        // Check declared NuGet packages across manifests
        let nuget_pkgs = collect_nuget_packages(reg);
        if let Some(pkg) = match_nuget_package(module_spec, &nuget_pkgs) {
            let sym = if imported_symbol.is_none() {
                module_spec.rsplit('.').next().map(ToOwned::to_owned)
            } else {
                None
            };
            return ModuleTarget::External {
                ecosystem: "nuget".to_string(),
                package: pkg,
                subpath_symbol: sym,
            };
        }

        if top == "Microsoft" {
            return ModuleTarget::StdlibOrIgnored;
        }

        ModuleTarget::StdlibOrIgnored
    }
}

struct CsTypeTarget {
    file_path: String,
    type_iri: String,
    is_interface: bool,
}

type CsTypeEntry = (String, String, bool);
type CsTypeByNsShort = BTreeMap<(String, String), Vec<CsTypeEntry>>;

struct CsWorkspaceIndex<'a> {
    cs_files: Vec<&'a ExtractedFile>,
    csproj_dirs: Vec<String>,
    nuget_packages: BTreeSet<String>,
    global_usings_by_proj: BTreeMap<String, Vec<crate::model::RawImport>>,
    namespaces_by_file: BTreeMap<String, BTreeSet<String>>,
    files_by_namespace: BTreeMap<String, Vec<String>>,
    types_by_ns_short: CsTypeByNsShort,
    types_by_qname: BTreeMap<String, CsTypeEntry>,
    methods_by_type_iri: BTreeMap<String, BTreeMap<String, String>>,
}

fn build_csharp_workspace_index<'a>(reg: &'a WorkspaceRegistries<'a>) -> CsWorkspaceIndex<'a> {
    let mut cs_files = Vec::new();
    let mut csproj_dirs = Vec::new();
    let mut nuget_packages = BTreeSet::new();

    for (path, file) in &reg.files_by_path {
        match file.kind {
            FileKind::Csproj => {
                let dir = parent_dir(path).to_string();
                if !dir.is_empty() {
                    csproj_dirs.push(dir);
                }
                if let Some(ref m) = file.manifest {
                    nuget_packages.extend(m.external_packages.iter().cloned());
                }
            }
            FileKind::DirectoryPackagesProps => {
                if let Some(ref m) = file.manifest {
                    nuget_packages.extend(m.external_packages.iter().cloned());
                }
            }
            FileKind::CSharp => {
                cs_files.push(*file);
            }
            _ => {}
        }
    }

    let mut global_usings_by_proj: BTreeMap<String, Vec<crate::model::RawImport>> = BTreeMap::new();
    let mut namespaces_by_file: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut files_by_namespace: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut types_by_ns_short: CsTypeByNsShort = BTreeMap::new();
    let mut types_by_qname: BTreeMap<String, CsTypeEntry> = BTreeMap::new();
    let mut methods_by_type_iri: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();

    for file in &cs_files {
        let proj_dir = nearest_ancestor_dir(&file.repo_rel_path, &csproj_dirs);
        for imp in &file.imports {
            if imp.relative_level > 0 {
                global_usings_by_proj
                    .entry(proj_dir.clone())
                    .or_default()
                    .push(imp.clone());
            }
        }

        let mut file_ns_set = BTreeSet::new();
        for ent in &file.entities {
            let ent_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                .as_str()
                .to_string();
            if ent.kind == EntityKind::TypeDefinition {
                let is_interface = ent.signature.starts_with("interface ")
                    || ent.signature.contains(" interface ");
                let ns = csharp_split_namespace(&ent.qualified_name)
                    .map(|(n, _)| n.to_string())
                    .unwrap_or_default();
                if !ns.is_empty() {
                    file_ns_set.insert(ns.clone());
                }
                types_by_ns_short
                    .entry((ns, ent.short_name.clone()))
                    .or_default()
                    .push((file.repo_rel_path.clone(), ent_iri.clone(), is_interface));
                types_by_qname.insert(
                    ent.qualified_name.clone(),
                    (file.repo_rel_path.clone(), ent_iri, is_interface),
                );
            } else if let Some(ref enc_type) = ent.enclosing_type {
                let type_iri = code_entity_iri(&file.repo_rel_path, enc_type)
                    .as_str()
                    .to_string();
                methods_by_type_iri
                    .entry(type_iri)
                    .or_default()
                    .entry(ent.short_name.clone())
                    .or_insert(ent_iri);
            }
        }

        for ns in &file_ns_set {
            files_by_namespace
                .entry(ns.clone())
                .or_default()
                .push(file.repo_rel_path.clone());
        }
        namespaces_by_file.insert(file.repo_rel_path.clone(), file_ns_set);
    }

    CsWorkspaceIndex {
        cs_files,
        csproj_dirs,
        nuget_packages,
        global_usings_by_proj,
        namespaces_by_file,
        files_by_namespace,
        types_by_ns_short,
        types_by_qname,
        methods_by_type_iri,
    }
}

fn resolve_csharp_type(
    raw_name: &str,
    current_file: &str,
    imported_namespaces: &BTreeSet<String>,
    aliased_types: &BTreeMap<String, String>,
    index: &CsWorkspaceIndex<'_>,
) -> Option<CsTypeTarget> {
    let clean = raw_name.split('<').next().unwrap_or(raw_name).trim();
    if clean.is_empty() {
        return None;
    }

    if let Some(aliased_qname) = aliased_types.get(clean)
        && let Some((fp, iri, is_iface)) = index.types_by_qname.get(aliased_qname)
    {
        return Some(CsTypeTarget {
            file_path: fp.clone(),
            type_iri: iri.clone(),
            is_interface: *is_iface,
        });
    }

    if let Some((fp, iri, is_iface)) = index.types_by_qname.get(clean) {
        return Some(CsTypeTarget {
            file_path: fp.clone(),
            type_iri: iri.clone(),
            is_interface: *is_iface,
        });
    }

    // Search imported & same-file namespaces (preferring current file, then imported namespaces)
    let mut candidates = Vec::new();
    for ns in imported_namespaces {
        if let Some(hits) = index
            .types_by_ns_short
            .get(&(ns.clone(), clean.to_string()))
        {
            candidates.extend(hits.iter().cloned());
        }
    }
    if let Some(hits) = index
        .types_by_ns_short
        .get(&(String::new(), clean.to_string()))
    {
        candidates.extend(hits.iter().cloned());
    }

    if let Some((fp, iri, is_iface)) = candidates.iter().find(|(fp, _, _)| fp == current_file) {
        return Some(CsTypeTarget {
            file_path: fp.clone(),
            type_iri: iri.clone(),
            is_interface: *is_iface,
        });
    }
    candidates
        .into_iter()
        .next()
        .map(|(fp, iri, is_iface)| CsTypeTarget {
            file_path: fp,
            type_iri: iri,
            is_interface: is_iface,
        })
}

fn csharp_split_namespace(qname: &str) -> Option<(&str, &str)> {
    let top_part = qname.split("::").next().unwrap_or(qname);
    top_part.rsplit_once('.')
}

fn collect_nuget_packages(reg: &WorkspaceRegistries<'_>) -> BTreeSet<String> {
    let mut pkgs = BTreeSet::new();
    for file in reg.files_by_path.values() {
        if matches!(
            file.kind,
            FileKind::Csproj | FileKind::DirectoryPackagesProps
        ) && let Some(ref m) = file.manifest
        {
            pkgs.extend(m.external_packages.iter().cloned());
        }
    }
    pkgs
}

fn match_nuget_package(namespace_or_type: &str, packages: &BTreeSet<String>) -> Option<String> {
    let lower_ns = namespace_or_type.to_ascii_lowercase();
    let mut best: Option<&String> = None;
    for pkg in packages {
        let lower_pkg = pkg.to_ascii_lowercase();
        if (lower_ns == lower_pkg || lower_ns.starts_with(&format!("{lower_pkg}.")))
            && best.is_none_or(|b| pkg.len() > b.len())
        {
            best = Some(pkg);
        }
    }
    best.cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::languages::blake3_digest;
    use crate::languages::csharp::{
        extract_csharp_file, parse_csproj, parse_directory_packages_props, parse_sln,
    };
    use crate::model::ExtractedFile;

    fn manifest_file(
        path: &str,
        kind: FileKind,
        manifest: Option<crate::model::ManifestInfo>,
        imports: Vec<crate::model::RawImport>,
    ) -> ExtractedFile {
        ExtractedFile {
            repo_rel_path: path.to_string(),
            kind,
            has_parse_error: false,
            is_test_file: false,
            module_signature: format!("manifest {path}"),
            module_body_digest: blake3_digest(path),
            module_doc_summary: None,
            line_count: 1,
            imports,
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

    #[test]
    fn resolves_csharp_cross_file_di_inheritance_global_using_and_nuget() {
        let (_, props_m) = parse_directory_packages_props(
            r#"<Project><ItemGroup><PackageVersion Include="MassTransit" Version="8.0" /><PackageVersion Include="xunit" Version="2.7" /></ItemGroup></Project>"#,
        );
        let (_, billing_m, billing_imps) = parse_csproj(
            r#"<Project><PropertyGroup><RootNamespace>Acme.Billing</RootNamespace></PropertyGroup><ItemGroup><PackageReference Include="MassTransit" /></ItemGroup></Project>"#,
        );
        let (_, api_m, api_imps) = parse_csproj(
            r#"<Project><PropertyGroup><RootNamespace>Acme.Api</RootNamespace></PropertyGroup><ItemGroup><ProjectReference Include="..\Acme.Billing\Acme.Billing.csproj" /></ItemGroup></Project>"#,
        );
        let (_, sln_m) = parse_sln(
            r#"Project("{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}") = "Acme.Api", "Acme.Api\Acme.Api.csproj", "{1}"
EndProject"#,
        );

        let files = vec![
            manifest_file(
                "Directory.Packages.props",
                FileKind::DirectoryPackagesProps,
                props_m,
                vec![],
            ),
            manifest_file("Acme.sln", FileKind::Sln, sln_m, vec![]),
            manifest_file(
                "Acme.Billing/Acme.Billing.csproj",
                FileKind::Csproj,
                billing_m,
                billing_imps,
            ),
            manifest_file(
                "Acme.Api/Acme.Api.csproj",
                FileKind::Csproj,
                api_m,
                api_imps,
            ),
            extract_csharp_file(
                "Acme.Billing/IPaymentGateway.cs",
                "namespace Acme.Billing;\npublic interface IPaymentGateway { bool Charge(decimal amount); }\n",
            ),
            extract_csharp_file(
                "Acme.Billing/StripeGateway.cs",
                "namespace Acme.Billing;\npublic class BaseGateway {}\npublic class StripeGateway : BaseGateway, IPaymentGateway { public bool Charge(decimal amount) => true; }\n",
            ),
            extract_csharp_file("Acme.Api/GlobalUsings.cs", "global using Acme.Billing;\n"),
            extract_csharp_file(
                "Acme.Api/OrdersController.cs",
                r#"
namespace Acme.Api;
public class OrdersController
{
    private readonly IPaymentGateway _gateway;
    public OrdersController(IPaymentGateway gateway) { _gateway = gateway; }
    public bool Pay() => _gateway.Charge(10m);
}
"#,
            ),
        ];

        let mut reg = WorkspaceRegistries::new(&files);
        let mut ext = BTreeSet::new();
        let mut rels = Vec::new();
        let pack = CSharpLanguagePack;
        let mut rec = |s: String, k: &'static str, d: String, c: ResolutionConfidence| {
            rels.push((s, k, d, c));
        };
        for f in &files {
            if f.kind.is_config_or_manifest() {
                pack.register_manifest_or_config(f, &mut reg, &mut ext, &mut rec);
            }
        }
        pack.finalize_workspace(&mut reg, &mut ext, &mut rec);

        assert!(
            ext.iter()
                .any(|e| e.ecosystem == "nuget" && e.package == "MassTransit")
        );
        assert!(rels.iter().any(|(s, k, d, c)| {
            s.contains("StripeGateway")
                && *k == "implements"
                && d.contains("IPaymentGateway")
                && *c == ResolutionConfidence::Resolved
        }));
        assert!(rels.iter().any(|(s, k, d, c)| {
            s.contains("StripeGateway")
                && *k == "extends"
                && d.contains("BaseGateway")
                && *c == ResolutionConfidence::Resolved
        }));
        assert!(rels.iter().any(|(s, k, d, c)| {
            s.contains("OrdersController")
                && s.contains("Pay")
                && *k == "calls"
                && d.contains("IPaymentGateway")
                && d.contains("Charge")
                && *c == ResolutionConfidence::Resolved
        }));
    }

    #[test]
    fn polyglot_dotnet_fixture_resolves_end_to_end() {
        use std::path::Path;
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../grafr-cli/tests/fixtures/polyglot_dotnet_php_ruby/dotnet");
        assert!(
            root.is_dir(),
            "missing dotnet fixture at {}",
            root.display()
        );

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
                    if rel.ends_with(".csproj") {
                        let (_, m, imps) = parse_csproj(&src);
                        files.push(manifest_file(&rel, FileKind::Csproj, m, imps));
                    } else if rel == "Directory.Packages.props" {
                        let (_, m) = parse_directory_packages_props(&src);
                        files.push(manifest_file(
                            &rel,
                            FileKind::DirectoryPackagesProps,
                            m,
                            vec![],
                        ));
                    } else if rel.ends_with(".sln") {
                        let (_, m) = parse_sln(&src);
                        files.push(manifest_file(&rel, FileKind::Sln, m, vec![]));
                    } else if rel.ends_with(".cs") {
                        files.push(extract_csharp_file(&rel, &src));
                    }
                }
            }
        }

        let mut reg = WorkspaceRegistries::new(&files);
        let mut ext = BTreeSet::new();
        let mut rels = Vec::new();
        let pack = CSharpLanguagePack;
        let mut rec = |s: String, k: &'static str, d: String, c: ResolutionConfidence| {
            rels.push((s, k, d, c));
        };
        for f in &files {
            if f.kind.is_config_or_manifest() {
                pack.register_manifest_or_config(f, &mut reg, &mut ext, &mut rec);
            }
        }
        pack.finalize_workspace(&mut reg, &mut ext, &mut rec);

        // Minimal APIs + Controller endpoints
        assert!(files.iter().any(|f| {
            f.repo_rel_path.ends_with("OrdersController.cs")
                && f.entities.iter().any(|e| {
                    e.kind == EntityKind::Endpoint
                        && e.contracts
                            .iter()
                            .any(|c| c.key == "http:POST:/api/orders/{}/settle")
                })
        }));
        assert!(files.iter().any(|f| {
            f.repo_rel_path.ends_with("Program.cs")
                && f.entities.iter().any(|e| {
                    e.kind == EntityKind::Endpoint
                        && e.contracts.iter().any(|c| c.key == "http:GET:/api/health")
                })
                && f.entities.iter().any(|e| {
                    e.kind == EntityKind::Endpoint
                        && e.contracts
                            .iter()
                            .any(|c| c.key == "http:POST:/api/orders/quick")
                })
        }));

        // Cross-project DI call resolution
        assert!(rels.iter().any(|(s, k, d, c)| {
            s.contains("OrdersController")
                && s.contains("Settle")
                && *k == "calls"
                && d.contains("OrderBillingService")
                && d.contains("SettleOrder")
                && *c == ResolutionConfidence::Resolved
        }));

        // xUnit test resolves to StripeGateway::Charge
        assert!(rels.iter().any(|(s, k, d, c)| {
            s.contains("GatewayTests")
                && s.contains("StripeGatewayChargesPositiveAmount")
                && *k == "calls"
                && d.contains("StripeGateway")
                && d.contains("Charge")
                && *c == ResolutionConfidence::Resolved
        }));

        // Tier-2 SQL & Messaging contract links
        let contract_quads = crate::tier2::compute_tier2_contract_link_quads(&files);
        assert!(contract_quads.iter().any(|q| {
            q.predicate.as_str().ends_with("#writesTo")
                && q.subject.to_string().contains("SettleOrder")
        }));
        assert!(contract_quads.iter().any(|q| {
            q.predicate.as_str().ends_with("#publishesTo")
                && q.subject.to_string().contains("SettleOrder")
                && q.object.to_string().contains("OrderCreatedConsumer")
        }));
    }
}
