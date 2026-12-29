use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::{code_entity_iri, external_symbol_iri, module_iri};

use crate::model::{
    EntityKind, ExternalSymbolRecord, ExtractedFile, FileKind, RawReference, ResolutionConfidence,
};
use crate::resolve::language_pack::{
    LanguagePack, ModuleTarget, RelationRecorder, WorkspaceRegistries, join_rel_path,
    normalize_rel_segments, parent_dir,
};

#[derive(Debug, Default)]
pub struct RubyLanguagePack;

impl LanguagePack for RubyLanguagePack {
    fn family(&self) -> &'static str {
        "ruby"
    }

    fn register_manifest_or_config(
        &self,
        file: &ExtractedFile,
        _reg: &mut WorkspaceRegistries<'_>,
        external_set: &mut BTreeSet<ExternalSymbolRecord>,
        record_relation: RelationRecorder<'_>,
    ) {
        if !matches!(file.kind, FileKind::Gemfile | FileKind::Gemspec) {
            return;
        }
        let Some(ref manifest) = file.manifest else {
            return;
        };
        let mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();
        for gem in &manifest.external_packages {
            external_set.insert(ExternalSymbolRecord {
                ecosystem: "rubygems".to_string(),
                package: gem.clone(),
                symbol: None,
            });
            record_relation(
                mod_iri.clone(),
                "dependsOn",
                external_symbol_iri("rubygems", gem, None)
                    .as_str()
                    .to_string(),
                ResolutionConfidence::Resolved,
            );
        }
    }

    fn finalize_workspace(
        &self,
        reg: &mut WorkspaceRegistries<'_>,
        external_set: &mut BTreeSet<ExternalSymbolRecord>,
        record_relation: RelationRecorder<'_>,
    ) {
        let index = build_ruby_workspace_index(reg);
        if index.ruby_files.is_empty() {
            return;
        }

        for file in &index.ruby_files {
            let file_mod_iri = module_iri(&file.repo_rel_path).as_str().to_string();

            // Resolve top-level references (e.g. RSpec `describe Billing::RefundService` blocks)
            if !file.top_level_references.is_empty() {
                let empty_vars = BTreeMap::new();
                resolve_ruby_refs(
                    file,
                    &file_mod_iri,
                    &file_mod_iri,
                    true,
                    &file.top_level_references,
                    &empty_vars,
                    &index,
                    external_set,
                    record_relation,
                );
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
                    if let Some((target_file, target_iri)) =
                        resolve_ruby_constant(&inh.target_name, &file.repo_rel_path, &index)
                    {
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
                    } else if let Some((gem, sym)) =
                        match_ruby_gem_constant(&inh.target_name, &index.gems)
                    {
                        external_set.insert(ExternalSymbolRecord {
                            ecosystem: "rubygems".to_string(),
                            package: gem.clone(),
                            symbol: Some(sym.clone()),
                        });
                        record_relation(
                            ent_iri.clone(),
                            inh.kind.relation_kind(),
                            external_symbol_iri("rubygems", &gem, Some(&sym))
                                .as_str()
                                .to_string(),
                            ResolutionConfidence::Resolved,
                        );
                    }
                }

                resolve_ruby_refs(
                    file,
                    &file_mod_iri,
                    &ent_iri,
                    source_is_callable,
                    &ent.references,
                    &local_vars,
                    &index,
                    external_set,
                    record_relation,
                );
            }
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
        if relative_level > 0 {
            let base_dir = parent_dir(current_file);
            let joined = normalize_rel_segments(&join_rel_path(base_dir, module_spec));
            if let Some(found) = probe_ruby_file(&joined, &reg.files_by_path) {
                return ModuleTarget::InRepo {
                    file_path: found,
                    trailing_symbol: None,
                };
            }
            return ModuleTarget::StdlibOrIgnored;
        }

        // `require 'billing/refund_service'` -> search app/, lib/, repo root
        for root in [
            "",
            "lib",
            "app",
            "app/services",
            "app/models",
            "app/controllers",
            "app/jobs",
        ] {
            let cand = normalize_rel_segments(&join_rel_path(root, module_spec));
            if let Some(found) = probe_ruby_file(&cand, &reg.files_by_path) {
                return ModuleTarget::InRepo {
                    file_path: found,
                    trailing_symbol: None,
                };
            }
        }

        let top = module_spec.split('/').next().unwrap_or(module_spec).trim();
        if top.is_empty() || is_ruby_stdlib(top) {
            return ModuleTarget::StdlibOrIgnored;
        }

        let gems = collect_rubygems_packages(reg);
        let pkg = gems
            .iter()
            .find(|g| {
                g.eq_ignore_ascii_case(top)
                    || g.replace('-', "_").eq_ignore_ascii_case(top)
                    || g.replace('-', "").eq_ignore_ascii_case(top)
            })
            .cloned()
            .unwrap_or_else(|| top.to_string());

        ModuleTarget::External {
            ecosystem: "rubygems".to_string(),
            package: pkg,
            subpath_symbol: None,
        }
    }
}

struct RubyWorkspaceIndex<'a> {
    ruby_files: Vec<&'a ExtractedFile>,
    files_by_path: &'a BTreeMap<String, &'a ExtractedFile>,
    gems: BTreeSet<String>,
    types_by_qname: BTreeMap<String, (String, String)>,
    types_by_short: BTreeMap<String, Vec<(String, String)>>,
    methods_by_type_iri: BTreeMap<String, BTreeMap<String, String>>,
}

fn build_ruby_workspace_index<'a>(reg: &'a WorkspaceRegistries<'a>) -> RubyWorkspaceIndex<'a> {
    let mut ruby_files = Vec::new();
    let mut gems = BTreeSet::new();
    let mut types_by_qname = BTreeMap::new();
    let mut types_by_short: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut methods_by_type_iri: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();

    for file in reg.files_by_path.values() {
        match file.kind {
            FileKind::Gemfile | FileKind::Gemspec => {
                if let Some(ref m) = file.manifest {
                    gems.extend(m.external_packages.iter().cloned());
                }
            }
            FileKind::Ruby => {
                ruby_files.push(*file);
                for ent in &file.entities {
                    let ent_iri = code_entity_iri(&file.repo_rel_path, &ent.qualified_name)
                        .as_str()
                        .to_string();
                    if ent.kind == EntityKind::TypeDefinition {
                        types_by_qname.insert(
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
            _ => {}
        }
    }

    RubyWorkspaceIndex {
        ruby_files,
        files_by_path: &reg.files_by_path,
        gems,
        types_by_qname,
        types_by_short,
        methods_by_type_iri,
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_ruby_refs(
    file: &ExtractedFile,
    file_mod_iri: &str,
    ent_iri: &str,
    source_is_callable: bool,
    references: &[RawReference],
    local_vars: &BTreeMap<&str, &str>,
    index: &RubyWorkspaceIndex<'_>,
    external_set: &mut BTreeSet<ExternalSymbolRecord>,
    record_relation: RelationRecorder<'_>,
) {
    for raw_ref in references {
        match raw_ref {
            RawReference::SymbolRef { name } | RawReference::DirectCall { name } => {
                if let Some((target_file, target_iri)) =
                    resolve_ruby_constant(name, &file.repo_rel_path, index)
                {
                    record_relation(
                        ent_iri.to_string(),
                        "dependsOn",
                        target_iri,
                        ResolutionConfidence::Resolved,
                    );
                    if target_file != file.repo_rel_path {
                        record_relation(
                            file_mod_iri.to_string(),
                            "dependsOn",
                            module_iri(&target_file).as_str().to_string(),
                            ResolutionConfidence::Resolved,
                        );
                    }
                } else if let Some(zeitwerk_file) =
                    resolve_zeitwerk_file_path(name, index.files_by_path)
                {
                    if zeitwerk_file != file.repo_rel_path {
                        let target_mod = module_iri(&zeitwerk_file).as_str().to_string();
                        record_relation(
                            ent_iri.to_string(),
                            "dependsOn",
                            target_mod.clone(),
                            ResolutionConfidence::Resolved,
                        );
                        record_relation(
                            file_mod_iri.to_string(),
                            "dependsOn",
                            target_mod,
                            ResolutionConfidence::Resolved,
                        );
                    }
                } else if let Some((gem, sym)) = match_ruby_gem_constant(name, &index.gems) {
                    external_set.insert(ExternalSymbolRecord {
                        ecosystem: "rubygems".to_string(),
                        package: gem.clone(),
                        symbol: Some(sym.clone()),
                    });
                    record_relation(
                        ent_iri.to_string(),
                        "dependsOn",
                        external_symbol_iri("rubygems", &gem, Some(&sym))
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
                let const_opt = local_vars
                    .get(base.as_str())
                    .copied()
                    .or_else(|| is_static_path.then_some(base.as_str()));
                if let Some(const_name) = const_opt
                    && let Some((target_file, type_iri)) =
                        resolve_ruby_constant(const_name, &file.repo_rel_path, index)
                {
                    if target_file != file.repo_rel_path {
                        record_relation(
                            file_mod_iri.to_string(),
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
                            ent_iri.to_string(),
                            rel,
                            method_iri.clone(),
                            ResolutionConfidence::Resolved,
                        );
                    } else {
                        record_relation(
                            ent_iri.to_string(),
                            "dependsOn",
                            type_iri,
                            ResolutionConfidence::Resolved,
                        );
                    }
                }
            }
            RawReference::QualifiedTypeRef { .. } => {}
        }
    }
}

fn resolve_ruby_constant(
    raw_name: &str,
    current_file: &str,
    index: &RubyWorkspaceIndex<'_>,
) -> Option<(String, String)> {
    let clean = raw_name.trim().trim_start_matches("::");
    if clean.is_empty() {
        return None;
    }
    if let Some(hit) = index.types_by_qname.get(clean) {
        return Some(hit.clone());
    }
    if !clean.contains("::")
        && let Some(hits) = index.types_by_short.get(clean)
    {
        if let Some(same_file) = hits.iter().find(|(fp, _)| fp == current_file) {
            return Some(same_file.clone());
        }
        if hits.len() == 1 {
            return Some(hits[0].clone());
        }
    }
    None
}

/// Maps a CamelCase Ruby constant (`Billing::RefundService`) to Rails Zeitwerk file paths
/// (`app/services/billing/refund_service.rb`, `app/models/...`, `lib/...`, etc.).
pub fn resolve_zeitwerk_file_path(
    const_name: &str,
    files_by_path: &BTreeMap<String, &ExtractedFile>,
) -> Option<String> {
    let rel_snake = const_name
        .trim()
        .trim_start_matches("::")
        .split("::")
        .map(camel_to_snake_case)
        .collect::<Vec<_>>()
        .join("/");
    if rel_snake.is_empty() {
        return None;
    }

    for root in [
        "app/services",
        "app/models",
        "app/controllers",
        "app/jobs",
        "app/workers",
        "app/mailers",
        "app",
        "lib",
        "",
    ] {
        let cand = join_rel_path(root, &rel_snake);
        if let Some(found) = probe_ruby_file(&cand, files_by_path) {
            return Some(found);
        }
    }
    None
}

fn probe_ruby_file(stem: &str, files_by_path: &BTreeMap<String, &ExtractedFile>) -> Option<String> {
    let trimmed = stem.trim_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let rb = if trimmed.ends_with(".rb") {
        trimmed.to_string()
    } else {
        format!("{trimmed}.rb")
    };
    files_by_path.contains_key(&rb).then_some(rb)
}

fn camel_to_snake_case(camel: &str) -> String {
    let mut out = String::new();
    for (idx, ch) in camel.chars().enumerate() {
        if ch.is_uppercase() {
            if idx > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn collect_rubygems_packages(reg: &WorkspaceRegistries<'_>) -> BTreeSet<String> {
    let mut gems = BTreeSet::new();
    for f in reg.files_by_path.values() {
        if matches!(f.kind, FileKind::Gemfile | FileKind::Gemspec)
            && let Some(ref m) = f.manifest
        {
            gems.extend(m.external_packages.iter().cloned());
        }
    }
    gems
}

fn match_ruby_gem_constant(const_name: &str, gems: &BTreeSet<String>) -> Option<(String, String)> {
    let top = const_name.split("::").next().unwrap_or(const_name);
    let sym = const_name.rsplit("::").next().unwrap_or(const_name);
    let top_lower = top.to_ascii_lowercase();
    let snake = camel_to_snake_case(top);
    let mapped_gem = match top {
        "ActiveRecord" | "ApplicationRecord" => Some("activerecord"),
        "ActiveJob" | "ApplicationJob" => Some("activejob"),
        "ActionController" | "ApplicationController" => Some("actionpack"),
        "Sidekiq" => Some("sidekiq"),
        "RSpec" => Some("rspec-rails"),
        _ => None,
    };
    if let Some(candidate) = mapped_gem {
        if gems.contains(candidate) {
            return Some((candidate.to_string(), sym.to_string()));
        }
        if gems.contains("rails") {
            return Some(("rails".to_string(), sym.to_string()));
        }
    }
    for gem in gems {
        let g_norm = gem.replace('-', "_").to_ascii_lowercase();
        let g_flat = gem.replace('-', "").to_ascii_lowercase();
        if g_norm == snake || g_flat == top_lower || g_norm == top_lower {
            return Some((gem.clone(), sym.to_string()));
        }
    }
    None
}

fn is_ruby_stdlib(top: &str) -> bool {
    matches!(
        top,
        "json"
            | "yaml"
            | "time"
            | "date"
            | "uri"
            | "net"
            | "securerandom"
            | "fileutils"
            | "pathname"
            | "logger"
            | "digest"
            | "openssl"
            | "set"
            | "forwardable"
            | "singleton"
            | "optparse"
            | "csv"
            | "erb"
            | "strscan"
            | "minitest"
            | "English"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::languages::blake3_digest;
    use crate::languages::ruby::{extract_ruby_file, parse_gemfile};
    use crate::model::ExtractedFile;

    #[test]
    fn resolves_ruby_zeitwerk_autoload_require_mixins_and_rspec_verifies() {
        let (_, gem_m) = parse_gemfile("gem 'rails'\ngem 'sidekiq'\ngem 'rspec-rails'\n");
        let gemfile = ExtractedFile {
            repo_rel_path: "Gemfile".to_string(),
            kind: FileKind::Gemfile,
            has_parse_error: false,
            is_test_file: false,
            module_signature: "manifest Gemfile".to_string(),
            module_body_digest: blake3_digest("Gemfile"),
            module_doc_summary: None,
            line_count: 1,
            imports: Vec::new(),
            re_exports: Vec::new(),
            inheritances: Vec::new(),
            top_level_references: Vec::new(),
            entities: Vec::new(),
            manifest: gem_m,
            ts_config: None,
            python_all: None,
            router_mounts: Vec::new(),
        };

        let auditable = extract_ruby_file(
            "lib/auditable.rb",
            "module Auditable\n  def audit!; end\nend\n",
        );
        let refund_svc = extract_ruby_file(
            "app/services/billing/refund_service.rb",
            "module Billing\n  class RefundService\n    include Auditable\n    def call(id)\n      true\n    end\n  end\nend\n",
        );
        let checkout_svc = extract_ruby_file(
            "app/services/billing/checkout_service.rb",
            "module Billing\n  class CheckoutService\n    def refund(id)\n      svc = Billing::RefundService.new\n      svc.call(id)\n    end\n  end\nend\n",
        );
        let spec_file = extract_ruby_file(
            "spec/services/billing/refund_service_spec.rb",
            "RSpec.describe Billing::RefundService do\n  it 'refunds' do\n    Billing::RefundService.new.call(1)\n  end\nend\n",
        );

        let files = vec![gemfile, auditable, refund_svc, checkout_svc, spec_file];
        let mut reg = WorkspaceRegistries::new(&files);
        let mut ext = BTreeSet::new();
        let mut rels = Vec::new();
        let pack = RubyLanguagePack;
        let mut rec = |s: String, k: &'static str, d: String, c: ResolutionConfidence| {
            rels.push((s, k, d, c));
        };
        pack.register_manifest_or_config(&files[0], &mut reg, &mut ext, &mut rec);
        pack.finalize_workspace(&mut reg, &mut ext, &mut rec);

        assert_eq!(
            resolve_zeitwerk_file_path("Billing::RefundService", &reg.files_by_path),
            Some("app/services/billing/refund_service.rb".to_string())
        );

        assert!(
            ext.iter()
                .any(|e| e.ecosystem == "rubygems" && e.package == "sidekiq")
        );
        assert!(rels.iter().any(|(s, k, d, c)| {
            s.contains("RefundService")
                && *k == "implements"
                && d.contains("Auditable")
                && *c == ResolutionConfidence::Resolved
        }));
        assert!(rels.iter().any(|(s, k, d, c)| {
            s.contains("CheckoutService")
                && s.contains("refund")
                && *k == "calls"
                && d.contains("RefundService")
                && d.contains("call")
                && *c == ResolutionConfidence::Resolved
        }));
        assert!(rels.iter().any(|(s, _, d, c)| {
            s.contains("refund_service_spec.rb")
                && d.contains("RefundService")
                && *c == ResolutionConfidence::Resolved
        }));
    }

    #[test]
    fn polyglot_ruby_fixture_resolves_end_to_end() {
        use std::path::Path;
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../grafr-cli/tests/fixtures/polyglot_dotnet_php_ruby/ruby");
        assert!(root.is_dir(), "missing ruby fixture at {}", root.display());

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
                    if rel == "Gemfile" {
                        let (_, m) = parse_gemfile(&src);
                        files.push(ExtractedFile {
                            repo_rel_path: rel,
                            kind: FileKind::Gemfile,
                            has_parse_error: false,
                            is_test_file: false,
                            module_signature: "manifest Gemfile".to_string(),
                            module_body_digest: blake3_digest("Gemfile"),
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
                    } else if rel.ends_with(".rb") {
                        files.push(extract_ruby_file(&rel, &src));
                    }
                }
            }
        }

        let mut reg = WorkspaceRegistries::new(&files);
        let mut ext = BTreeSet::new();
        let mut rels = Vec::new();
        let pack = RubyLanguagePack;
        let mut rec = |s: String, k: &'static str, d: String, c: ResolutionConfidence| {
            rels.push((s, k, d, c));
        };
        for f in &files {
            if f.kind.is_config_or_manifest() {
                pack.register_manifest_or_config(f, &mut reg, &mut ext, &mut rec);
            }
        }
        pack.finalize_workspace(&mut reg, &mut ext, &mut rec);

        // Rails routes -> controller action resolution
        assert!(rels.iter().any(|(s, k, d, c)| {
            s.contains("config/routes.rb")
                && *k == "calls"
                && d.contains("OrdersController")
                && d.contains("create")
                && *c == ResolutionConfidence::Resolved
        }));

        // Zeitwerk + ActiveRecord + Sidekiq contract links
        assert!(rels.iter().any(|(s, k, d, c)| {
            s.contains("CheckoutService")
                && *k == "calls"
                && d.contains("RefundService")
                && d.contains("call")
                && *c == ResolutionConfidence::Resolved
        }));

        let contract_quads = crate::tier2::compute_tier2_contract_link_quads(&files);
        assert!(contract_quads.iter().any(|q| {
            q.predicate.as_str().ends_with("#readsFrom")
                && q.subject.to_string().contains("RefundService")
                && q.object.to_string().contains("table::orders")
        }));
        assert!(contract_quads.iter().any(|q| {
            q.predicate.as_str().ends_with("#publishesTo")
                && q.subject.to_string().contains("RefundService")
                && q.object.to_string().contains("ReceiptJob")
        }));
    }
}
