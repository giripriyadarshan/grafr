//! Two-pass polyglot tree-sitter extraction, cross-file symbol resolution,
//! ExternalSymbol minting, and Tier-2 ArchitecturalRole / ContractLink materialization.

pub mod contracts;
pub mod languages;
pub mod manifests;
pub mod model;
pub mod rdf_emit;
pub mod resolve;
pub mod tier2;
pub mod walk;

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use grafr_core::config::{ConfigError, GrafrConfig};
use grafr_core::daemon::protocol::IndexSummary;
use grafr_core::daemon::server::WorktreeIndexer;
use grafr_core::iri::GraphKind;
use grafr_core::store::{GrafrStore, StoreError};
use oxrdf::{GraphNameRef, NamedNodeRef, Quad};
use rayon::prelude::*;
use thiserror::Error;

use crate::languages::c_cpp::extract_c_cpp_with_queries;
use crate::languages::csharp::extract_csharp_with_queries;
use crate::languages::go::extract_go_with_queries;
use crate::languages::java::extract_java_with_queries;
use crate::languages::kotlin::extract_kotlin_with_queries;
use crate::languages::openapi::extract_openapi_file;
use crate::languages::php::extract_php_with_queries;
use crate::languages::protobuf::extract_protobuf_file_with_queries;
use crate::languages::python::extract_python_with_queries;
use crate::languages::queries::{CustomScmQueries, load_custom_scm_queries};
use crate::languages::ruby::extract_ruby_with_queries;
use crate::languages::rust::extract_rust_with_queries;
use crate::languages::sql::extract_sql_with_queries;
use crate::languages::typescript::extract_ts_or_js_with_queries;
use crate::manifests::extract_manifest;
use crate::model::{ExtractedFile, FileKind};
use crate::rdf_emit::{EmittedEntityDigest, emit_actual_quads};
use crate::resolve::resolve_cross_file_graph;
use crate::tier2::{
    compute_tier2_contract_link_quads, compute_tier2_role_quads, has_custom_sparql_queries,
    run_tier2_sparql_materialization,
};
use crate::walk::{DiscoveredFile, discover_worktree_files};

#[derive(Debug, Error)]
pub enum ExtractError {
    #[error(transparent)]
    Config(#[from] ConfigError),

    #[error(transparent)]
    Store(#[from] StoreError),

    #[error("I/O error during structural extraction: {0}")]
    Io(#[from] std::io::Error),

    #[error("tree-sitter query error: {0}")]
    Query(String),
}

/// Computes a deterministic BLAKE3 **Interface Fingerprint** (`blake3:<32-hex>`) from an entity's
/// normalized public signature and its sorted outbound **Resolved** structural relations.
///
/// Internal implementation body edits and **Heuristic** relations never affect this digest.
pub fn compute_interface_fingerprint(
    signature: &str,
    outbound_resolved_relations: &[String],
) -> String {
    let mut sorted = outbound_resolved_relations.to_vec();
    sorted.sort();
    sorted.dedup();

    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grafr:interface-fingerprint:v1\0");
    hasher.update(signature.as_bytes());
    for rel in &sorted {
        hasher.update(b"\0");
        hasher.update(rel.as_bytes());
    }
    let hex = hasher.finalize().to_hex();
    format!("blake3:{}", &hex[..32])
}

/// Production two-pass polyglot structural extractor and Tier-2 materializer with
/// content-addressed incremental Pass-1 AST caching across live watcher updates.
#[derive(Debug, Default)]
pub struct PolyglotIndexer {
    file_cache: Mutex<BTreeMap<String, (blake3::Hash, ExtractedFile)>>,
    custom_scm_digest: Mutex<String>,
    prev_actual_quads: Mutex<Option<(PathBuf, Vec<Quad>)>>,
}

impl PolyglotIndexer {
    pub fn new() -> Self {
        Self {
            file_cache: Mutex::new(BTreeMap::new()),
            custom_scm_digest: Mutex::new(String::new()),
            prev_actual_quads: Mutex::new(None),
        }
    }

    pub fn index_into_store(
        &self,
        worktree_root: &Path,
        store: &GrafrStore,
    ) -> Result<IndexSummary, ExtractError> {
        let (summary, _digests) = self.index_into_store_with_digests(worktree_root, store)?;
        Ok(summary)
    }

    pub fn index_into_store_with_digests(
        &self,
        worktree_root: &Path,
        store: &GrafrStore,
    ) -> Result<(IndexSummary, Vec<EmittedEntityDigest>), ExtractError> {
        let config_path = worktree_root.join(".grafr/config.toml");
        let config = if config_path.is_file() {
            GrafrConfig::load(&config_path)?
        } else {
            GrafrConfig::default()
        };

        let custom_scm = load_custom_scm_queries(worktree_root)?;
        let prev_cache = {
            let mut prev_digest = self
                .custom_scm_digest
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if *prev_digest != custom_scm.digest {
                *prev_digest = custom_scm.digest.clone();
                BTreeMap::new()
            } else {
                self.file_cache
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone()
            }
        };

        // Pass 1: Parallel (`rayon`) incremental polyglot syntax, manifest, and SQL extraction.
        // Unchanged files reuse their cached Pass-1 AST extraction by BLAKE3 content digest.
        let discovered = discover_worktree_files(worktree_root, &config);

        let parsed_entries: Vec<(String, blake3::Hash, ExtractedFile)> = discovered
            .par_iter()
            .filter_map(|file| {
                let bytes = fs::read(&file.abs_path).ok()?;
                let content_hash = blake3::hash(&bytes);
                if let Some((cached_hash, cached_extracted)) = prev_cache.get(&file.repo_rel_path)
                    && *cached_hash == content_hash
                {
                    return Some((
                        file.repo_rel_path.clone(),
                        content_hash,
                        cached_extracted.clone(),
                    ));
                }
                let source = String::from_utf8(bytes).ok()?;
                let extracted = extract_source_file(file, &source, &custom_scm);
                Some((file.repo_rel_path.clone(), content_hash, extracted))
            })
            .collect();

        let mut next_cache = BTreeMap::new();
        let mut extracted_files = Vec::with_capacity(parsed_entries.len());
        for (rel_path, hash, extracted) in parsed_entries {
            next_cache.insert(rel_path, (hash, extracted.clone()));
            extracted_files.push(extracted);
        }
        *self.file_cache.lock().unwrap_or_else(|p| p.into_inner()) = next_cache;
        extracted_files.sort_by(|a, b| a.repo_rel_path.cmp(&b.repo_rel_path));
        compose_cross_file_router_prefixes(&mut extracted_files);

        let files_indexed = extracted_files.len();

        // Pass 2: Cross-file import & symbol resolution (`resolved` vs `heuristic`) + ExternalSymbol minting.
        let pass2 = resolve_cross_file_graph(&extracted_files);
        let emitted = emit_actual_quads(&extracted_files, &pass2);
        let mut quads = emitted.quads;

        // Tier 2: Deterministic ArchitecturalRole & cross-boundary ContractLink materialization
        // plus custom `.grafr/queries/*.rq` SPARQL overrides.
        quads.extend(compute_tier2_role_quads(&extracted_files, &pass2));
        quads.extend(compute_tier2_contract_link_quads(&extracted_files));

        let has_custom_rq = has_custom_sparql_queries(worktree_root);
        let actual_digest = (!has_custom_rq).then(|| compute_quads_slice_digest(&quads));
        let actual_graph_ref =
            GraphNameRef::NamedNode(NamedNodeRef::new_unchecked(GraphKind::Actual.iri()));
        let store_populated = store
            .raw_store()
            .quads_for_pattern(None, None, None, Some(actual_graph_ref))
            .next()
            .transpose()
            .map_err(StoreError::from)?
            .is_some();

        {
            let mut prev_guard = self
                .prev_actual_quads
                .lock()
                .unwrap_or_else(|p| p.into_inner());

            let applied_incremental = if !has_custom_rq && store_populated {
                if let Some((prev_root, prev_quads)) = prev_guard.as_ref()
                    && prev_root == worktree_root
                    && !prev_quads.is_empty()
                {
                    if *prev_quads == quads {
                        store.apply_incremental_actual_diff(&[], &[], quads.len())?;
                        true
                    } else {
                        let prev_set: HashSet<&Quad> = prev_quads.iter().collect();
                        let next_set: HashSet<&Quad> = quads.iter().collect();
                        let to_remove: Vec<&Quad> =
                            prev_set.difference(&next_set).copied().collect();
                        let to_insert: Vec<&Quad> =
                            next_set.difference(&prev_set).copied().collect();
                        let delta = to_remove.len() + to_insert.len();
                        if delta * 4 < prev_set.len() {
                            store.apply_incremental_actual_diff(
                                &to_remove,
                                &to_insert,
                                next_set.len(),
                            )?;
                            true
                        } else {
                            false
                        }
                    }
                } else if let Some(digest) = actual_digest.as_ref() {
                    store.actual_quads_digest_matches(digest, quads.len())?
                } else {
                    false
                }
            } else {
                false
            };

            if !applied_incremental {
                store.bulk_replace_unique_actual_graph(&quads)?;
                run_tier2_sparql_materialization(worktree_root, store)?;
            }
            if let Some(digest) = actual_digest.as_ref() {
                store.record_actual_quads_digest(digest, quads.len());
            }
            if !has_custom_rq {
                *prev_guard = Some((worktree_root.to_path_buf(), quads));
            } else {
                *prev_guard = None;
            }
        }

        let graphs = store.quad_counts()?;

        Ok((
            IndexSummary {
                files_indexed,
                entities_extracted: emitted.entities_count,
                external_symbols: pass2.external_symbols.len(),
                relations_resolved: pass2.resolved_count,
                relations_heuristic: pass2.heuristic_count,
                parse_error_modules: emitted.parse_error_modules,
                graphs,
                ..IndexSummary::default()
            },
            emitted.entity_digests,
        ))
    }
}

impl WorktreeIndexer for PolyglotIndexer {
    fn index_worktree(
        &self,
        worktree_root: &Path,
        store: &GrafrStore,
    ) -> Result<IndexSummary, String> {
        self.index_into_store(worktree_root, store)
            .map_err(|err| err.to_string())
    }
}

fn compute_quads_slice_digest(quads: &[Quad]) -> [u8; 32] {
    use std::fmt::Write as _;

    let mut xor = [0u8; 32];
    let mut sum = [0u64; 4];
    let mut buf = String::with_capacity(256);

    for quad in quads {
        buf.clear();
        let _ = write!(buf, "{}\0{}\0{}", quad.subject, quad.predicate, quad.object);
        let hash = *blake3::hash(buf.as_bytes()).as_bytes();
        for (acc, byte) in xor.iter_mut().zip(hash.iter()) {
            *acc ^= *byte;
        }
        let (chunks, _) = hash.as_chunks::<8>();
        for (lane, chunk) in sum.iter_mut().zip(chunks) {
            *lane = lane.wrapping_add(u64::from_le_bytes(*chunk));
        }
    }

    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grafr:actual-quads-digest:v1\0");
    hasher.update(&xor);
    for lane in sum {
        hasher.update(&lane.to_le_bytes());
    }
    hasher.update(&(quads.len() as u64).to_le_bytes());
    *hasher.finalize().as_bytes()
}

fn compose_cross_file_router_prefixes(files: &mut [ExtractedFile]) {
    use crate::contracts::{compose_http_route, make_http_contract, parse_http_contract_key};
    use crate::model::{ContractPolarity, EntityKind};
    use crate::resolve::language_pack::{LanguagePack, ModuleTarget, WorkspaceRegistries};
    use crate::resolve::python::PythonPack;
    use crate::resolve::rust::RustPack;
    use crate::resolve::ts_js::TsJsPack;

    let has_any_mounts = files.iter().any(|f| !f.router_mounts.is_empty());
    if !has_any_mounts {
        return;
    }

    let mut prefix_by_target_file: BTreeMap<String, Vec<String>> = BTreeMap::new();
    {
        let mut reg = WorkspaceRegistries::new(files);
        let mut btree_ext_dummy = std::collections::BTreeSet::new();
        let mut noop_rel = |_, _, _, _| {};
        for f in files.iter() {
            if f.kind.is_config_or_manifest() {
                crate::resolve::pack_for_kind(f.kind).register_manifest_or_config(
                    f,
                    &mut reg,
                    &mut btree_ext_dummy,
                    &mut noop_rel,
                );
            }
        }
        RustPack.finalize_workspace(&mut reg, &mut btree_ext_dummy, &mut noop_rel);
        TsJsPack.finalize_workspace(&mut reg, &mut btree_ext_dummy, &mut noop_rel);
        PythonPack.finalize_workspace(&mut reg, &mut btree_ext_dummy, &mut noop_rel);

        for f in files.iter() {
            if f.router_mounts.is_empty() {
                continue;
            }
            let pack = crate::resolve::pack_for_kind(f.kind);
            for mount in &f.router_mounts {
                if mount.prefix.is_empty() || mount.prefix == "/" {
                    continue;
                }
                let ident_leaf = mount
                    .router_ident
                    .rsplit("::")
                    .next()
                    .and_then(|s| s.split('.').next())
                    .unwrap_or(&mount.router_ident);
                for imp in &f.imports {
                    if imp.local_alias != mount.router_ident && imp.local_alias != ident_leaf {
                        continue;
                    }
                    if let ModuleTarget::InRepo {
                        file_path: target_file,
                        ..
                    } = pack.resolve_import(
                        &f.repo_rel_path,
                        imp.relative_level,
                        &imp.module_spec,
                        imp.imported_symbol.as_deref(),
                        &reg,
                    ) && target_file != f.repo_rel_path
                    {
                        let entry = prefix_by_target_file.entry(target_file).or_default();
                        if !entry.contains(&mount.prefix) {
                            entry.push(mount.prefix.clone());
                        }
                    }
                }
            }
        }
    }

    if prefix_by_target_file.is_empty() {
        return;
    }

    for f in files.iter_mut() {
        let Some(prefixes) = prefix_by_target_file.get(&f.repo_rel_path) else {
            continue;
        };
        for ent in &mut f.entities {
            if ent.kind != EntityKind::Endpoint || ent.contracts.is_empty() {
                continue;
            }
            let existing = std::mem::take(&mut ent.contracts);
            for c in existing {
                if c.polarity == ContractPolarity::Provider
                    && let Some((method, path)) = parse_http_contract_key(&c.key)
                {
                    let mut composed_any = false;
                    for prefix in prefixes {
                        let norm_prefix = prefix.trim_end_matches('/');
                        let norm_prefix_lower = norm_prefix.to_ascii_lowercase();
                        if !norm_prefix_lower.is_empty()
                            && (path == norm_prefix_lower
                                || path.starts_with(&format!("{norm_prefix_lower}/")))
                        {
                            continue;
                        }
                        let full = compose_http_route(prefix, path);
                        if let Some(rec) = make_http_contract(method, &full, c.polarity)
                            && !ent.contracts.contains(&rec)
                        {
                            ent.contracts.push(rec);
                            composed_any = true;
                        }
                    }
                    if !composed_any && !ent.contracts.contains(&c) {
                        ent.contracts.push(c);
                    }
                } else if !ent.contracts.contains(&c) {
                    ent.contracts.push(c);
                }
            }
            ent.contracts.sort();
            ent.contracts.dedup();
        }
    }
}

fn extract_source_file(
    file: &DiscoveredFile,
    source: &str,
    custom_scm: &CustomScmQueries,
) -> ExtractedFile {
    let custom = custom_scm.queries_for(file.kind);
    match file.kind {
        FileKind::Rust => extract_rust_with_queries(&file.repo_rel_path, source, custom),
        FileKind::TypeScript | FileKind::Tsx | FileKind::JavaScript => {
            extract_ts_or_js_with_queries(&file.repo_rel_path, file.kind, source, custom)
        }
        FileKind::Python => extract_python_with_queries(&file.repo_rel_path, source, custom),
        FileKind::Sql => extract_sql_with_queries(&file.repo_rel_path, source, custom),
        FileKind::Go => extract_go_with_queries(&file.repo_rel_path, source, custom),
        FileKind::Java => extract_java_with_queries(&file.repo_rel_path, source, custom),
        FileKind::Kotlin => extract_kotlin_with_queries(&file.repo_rel_path, source, custom),
        FileKind::CSharp => extract_csharp_with_queries(&file.repo_rel_path, source, custom),
        FileKind::Php => extract_php_with_queries(&file.repo_rel_path, source, custom),
        FileKind::Ruby => extract_ruby_with_queries(&file.repo_rel_path, source, custom),
        FileKind::C | FileKind::Cpp => {
            extract_c_cpp_with_queries(&file.repo_rel_path, file.kind, source, custom)
        }
        FileKind::Protobuf => {
            extract_protobuf_file_with_queries(&file.repo_rel_path, source, custom)
        }
        FileKind::OpenApi => extract_openapi_file(&file.repo_rel_path, source),
        FileKind::CargoToml
        | FileKind::PackageJson
        | FileKind::PyprojectToml
        | FileKind::TsConfig
        | FileKind::JsConfig
        | FileKind::PnpmWorkspace
        | FileKind::GoMod
        | FileKind::GoWork
        | FileKind::PomXml
        | FileKind::Gradle
        | FileKind::Csproj
        | FileKind::Sln
        | FileKind::DirectoryPackagesProps
        | FileKind::ComposerJson
        | FileKind::Gemfile
        | FileKind::Gemspec
        | FileKind::CMakeLists
        | FileKind::CompileCommands => extract_manifest(&file.repo_rel_path, file.kind, source),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use grafr_core::scaffold::scaffold_worktree;
    use tree_sitter::Parser;

    use crate::languages::queries::{
        bundled_python_query, bundled_rust_query, bundled_sql_query, bundled_typescript_query,
        collect_bundled_query_index,
    };

    struct TempWorktree {
        path: PathBuf,
    }

    impl TempWorktree {
        fn new(prefix: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(1);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "grafr-extract-test-{prefix}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create test repo dir");
            let git_init = Command::new("git")
                .args(["init", "-q"])
                .current_dir(&dir)
                .status()
                .expect("spawn git init");
            assert!(git_init.success(), "git init failed");
            scaffold_worktree(&dir).expect("scaffold worktree");
            Self { path: dir }
        }
    }

    impl Drop for TempWorktree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn actual_quad_strings(store: &GrafrStore) -> Vec<String> {
        let actual_graph_ref =
            GraphNameRef::NamedNode(NamedNodeRef::new_unchecked(GraphKind::Actual.iri()));
        store
            .raw_store()
            .quads_for_pattern(None, None, None, Some(actual_graph_ref))
            .map(|res| res.expect("read actual quad").to_string())
            .collect()
    }

    #[test]
    fn collect_bundled_query_index_captures_spans_and_tags() {
        let rust_src = "use crate::auth::check;\npub fn verify_token() {}\n";
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .expect("rust language");
        let rust_tree = parser.parse(rust_src, None).expect("rust parse");
        let rust_idx =
            collect_bundled_query_index(bundled_rust_query(), rust_tree.root_node(), rust_src);
        assert!(rust_idx.capture_count() > 0);
        assert!(
            rust_idx
                .captures_with_tag("callable")
                .any(|c| &rust_src[c.start_byte..c.end_byte] == "pub fn verify_token() {}")
        );
        assert!(
            rust_idx
                .captures_with_tag("import")
                .any(|c| &rust_src[c.start_byte..c.end_byte] == "use crate::auth::check;")
        );

        let ts_src = "export function renderPanel() {}\nexport class PanelView {}\n";
        parser
            .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            .expect("ts language");
        let ts_tree = parser.parse(ts_src, None).expect("ts parse");
        let ts_idx = collect_bundled_query_index(
            bundled_typescript_query(FileKind::TypeScript),
            ts_tree.root_node(),
            ts_src,
        );
        assert!(
            ts_idx
                .captures_with_tag("class_def")
                .any(|c| &ts_src[c.start_byte..c.end_byte] == "class PanelView {}")
        );
        assert!(
            ts_idx
                .captures_with_tag("callable")
                .any(|c| &ts_src[c.start_byte..c.end_byte] == "function renderPanel() {}")
        );

        let py_src = "def load_user(uid):\n    return uid\n";
        parser
            .set_language(&tree_sitter_python::LANGUAGE.into())
            .expect("py language");
        let py_tree = parser.parse(py_src, None).expect("py parse");
        let py_idx =
            collect_bundled_query_index(bundled_python_query(), py_tree.root_node(), py_src);
        assert!(
            py_idx
                .captures_with_tag("callable")
                .any(|c| py_src[c.start_byte..c.end_byte].starts_with("def load_user"))
        );

        let sql_src = "CREATE TABLE accounts (id INT);\nSELECT id FROM accounts;\n";
        parser
            .set_language(&tree_sitter_sequel::LANGUAGE.into())
            .expect("sql language");
        let sql_tree = parser.parse(sql_src, None).expect("sql parse");
        let sql_idx =
            collect_bundled_query_index(bundled_sql_query(), sql_tree.root_node(), sql_src);
        assert!(
            sql_idx
                .captures_with_tag("ddl")
                .any(|c| sql_src[c.start_byte..c.end_byte].contains("CREATE TABLE accounts"))
        );
        assert!(
            sql_idx
                .captures_with_tag("statement")
                .any(|c| sql_src[c.start_byte..c.end_byte].contains("SELECT id FROM accounts"))
        );
    }

    #[test]
    fn polyglot_indexer_warm_incremental_diff_and_large_diff_fallback() {
        let wt = TempWorktree::new("incremental");
        let src_dir = wt.path.join("src");
        fs::create_dir_all(&src_dir).expect("create src dir");
        fs::write(
            wt.path.join("Cargo.toml"),
            "[package]\nname = \"inc-sample\"\nversion = \"0.1.0\"\n",
        )
        .expect("write Cargo.toml");

        for i in 0..12 {
            fs::write(
                src_dir.join(format!("mod_{i}.rs")),
                format!("pub fn fn_a_{i}() {{}}\npub fn fn_b_{i}() {{ fn_a_{i}(); }}\n"),
            )
            .expect("write rust module");
        }

        let store = GrafrStore::open_worktree(&wt.path).expect("open store");
        let indexer = PolyglotIndexer::new();

        // Cold build: populates prev_actual_quads via bulk_replace_unique_actual_graph.
        let cold = indexer
            .index_into_store(&wt.path, &store)
            .expect("cold index");
        let cold_raw = actual_quad_strings(&store);
        assert_eq!(cold.graphs.actual, cold_raw.len());
        assert!(cold_raw.iter().any(|q| q.contains("#fn_a_0>")));

        // Warm no-op re-index: delta == 0 preserves exact count.
        let noop = indexer
            .index_into_store(&wt.path, &store)
            .expect("noop warm reindex");
        assert_eq!(noop.graphs.actual, cold_raw.len());

        // Small edit (<25% quad delta): triggers incremental transaction path.
        fs::write(
            src_dir.join("mod_0.rs"),
            "pub fn fn_a_0() {}\npub fn added_small_delta() { fn_a_0(); }\n",
        )
        .expect("update mod_0.rs");

        let small = indexer
            .index_into_store(&wt.path, &store)
            .expect("small delta incremental reindex");
        let small_raw = actual_quad_strings(&store);
        assert_eq!(small.graphs.actual, small_raw.len());
        assert_eq!(
            store
                .quad_counts()
                .expect("cached quad counts after small diff")
                .actual,
            small_raw.len()
        );
        assert!(
            small_raw.iter().any(|q| q.contains("#added_small_delta>")),
            "expected incremental insert for added_small_delta"
        );
        assert!(
            !small_raw.iter().any(|q| q.contains("#fn_b_0>")),
            "expected incremental removal for replaced fn_b_0"
        );

        // Large edit (>=25% quad delta): triggers bulk_replace_unique_actual_graph fallback.
        for i in 1..=10 {
            fs::write(
                src_dir.join(format!("mod_{i}.rs")),
                format!("pub fn replaced_{i}() {{}}\npub fn caller_{i}() {{ replaced_{i}(); }}\n"),
            )
            .expect("rewrite rust module");
        }

        let large = indexer
            .index_into_store(&wt.path, &store)
            .expect("large delta bulk replace reindex");
        let large_raw = actual_quad_strings(&store);
        assert_eq!(large.graphs.actual, large_raw.len());
        assert_eq!(
            store
                .quad_counts()
                .expect("cached quad counts after large diff")
                .actual,
            large_raw.len()
        );
        assert!(large_raw.iter().any(|q| q.contains("#replaced_10>")));
        assert!(!large_raw.iter().any(|q| q.contains("#fn_b_10>")));
    }

    fn copy_fixture_into(src_root: &Path, current: &Path, dst_root: &Path) {
        let mut entries: Vec<PathBuf> = fs::read_dir(current)
            .expect("read fixture dir")
            .map(|e| e.expect("dir entry").path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                copy_fixture_into(src_root, &path, dst_root);
            } else {
                let rel = path.strip_prefix(src_root).expect("relative fixture path");
                let target = dst_root.join(rel);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).expect("create target parent");
                }
                fs::copy(&path, &target).expect("copy fixture file");
            }
        }
    }

    fn store_ask_actual(store: &GrafrStore, where_clause: &str) -> bool {
        let query = format!(
            "PREFIX gr: <https://grafr.dev/ontology/core#>\nASK {{ GRAPH <urn:grafr:graph:actual> {{ {where_clause} }} }}"
        );
        let json_str = store
            .execute_query(&query, grafr_core::store::SparqlOutputFormat::Json)
            .expect("execute ASK");
        let parsed: serde_json::Value = serde_json::from_str(&json_str).expect("parse ASK JSON");
        parsed["boolean"].as_bool().expect("boolean field")
    }

    #[test]
    fn custom_scm_queries_load_and_apply_across_wave3_languages() {
        let wt = TempWorktree::new("wave3-scm");
        let queries_dir = wt.path.join(".grafr/queries");
        fs::create_dir_all(&queries_dir).expect("create queries dir");

        fs::write(
            queries_dir.join("go.scm"),
            "(function_declaration name: (identifier) @role.http_handler)\n",
        )
        .unwrap();
        fs::write(
            queries_dir.join("c_sharp.scm"),
            "(method_declaration name: (identifier) @role.repository)\n",
        )
        .unwrap();
        fs::write(
            queries_dir.join("proto.scm"),
            "(rpc (rpc_name) @entity.endpoint)\n",
        )
        .unwrap();

        let scm = load_custom_scm_queries(&wt.path).expect("load custom scm");
        assert_eq!(scm.queries_for(FileKind::Go).len(), 1);
        assert_eq!(scm.queries_for(FileKind::CSharp).len(), 1);
        assert_eq!(scm.queries_for(FileKind::Protobuf).len(), 1);

        fs::write(
            wt.path.join("main.go"),
            "package main\nfunc CustomEntry() {}\n",
        )
        .unwrap();
        fs::write(
            wt.path.join("Repo.cs"),
            "namespace Demo;\npublic class Repo { public void Save() {} }\n",
        )
        .unwrap();

        let store = GrafrStore::open_worktree(&wt.path).expect("open store");
        let summary = PolyglotIndexer::new()
            .index_into_store(&wt.path, &store)
            .expect("index with custom scm");
        assert_eq!(summary.parse_error_modules, 0);

        let go_ent = grafr_core::iri::code_entity_iri("main.go", "CustomEntry");
        assert!(store_ask_actual(
            &store,
            &format!("{} gr:hasRole gr:HttpHandler .", go_ent)
        ));
        let cs_ent = grafr_core::iri::code_entity_iri("Repo.cs", "Demo.Repo::Save")
            .as_str()
            .to_string();
        assert!(store_ask_actual(
            &store,
            &format!("<{cs_ent}> gr:hasRole gr:Repository .")
        ));
    }

    #[test]
    fn polyglot_indexer_end_to_end_verification_on_all_wave3_fixtures() {
        let fixtures_root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../grafr-cli/tests/fixtures");

        // 1. polyglot_go_jvm
        {
            let wt = TempWorktree::new("go-jvm-e2e");
            let src = fixtures_root.join("polyglot_go_jvm");
            copy_fixture_into(&src, &src, &wt.path);
            let store = GrafrStore::open_worktree(&wt.path).expect("open store");
            let summary = PolyglotIndexer::new()
                .index_into_store(&wt.path, &store)
                .expect("index go_jvm");
            assert_eq!(summary.parse_error_modules, 0);

            let kotlin_impl = grafr_core::iri::code_entity_iri(
                "jvm_service/src/main/kotlin/com/acme/billing/DefaultLedgerService.kt",
                "DefaultLedgerService",
            )
            .as_str()
            .to_string();
            let java_iface = grafr_core::iri::code_entity_iri(
                "jvm_service/src/main/java/com/acme/billing/LedgerService.java",
                "LedgerService",
            )
            .as_str()
            .to_string();
            assert!(store_ask_actual(
                &store,
                &format!(
                    "?r gr:relationSource <{kotlin_impl}> ; gr:relationKind \"implements\" ; gr:relationTarget <{java_iface}> ; gr:resolutionConfidence \"resolved\" ."
                ),
            ));
        }

        // 2. polyglot_dotnet_php_ruby
        {
            let wt = TempWorktree::new("dotnet-php-ruby-e2e");
            let src = fixtures_root.join("polyglot_dotnet_php_ruby");
            copy_fixture_into(&src, &src, &wt.path);
            let store = GrafrStore::open_worktree(&wt.path).expect("open store");
            let summary = PolyglotIndexer::new()
                .index_into_store(&wt.path, &store)
                .expect("index dotnet_php_ruby");
            assert_eq!(summary.parse_error_modules, 0);

            let cs_test = grafr_core::iri::code_entity_iri(
                "dotnet/Acme.Tests/OrdersControllerTests.cs",
                "Acme.Tests.GatewayTests::StripeGatewayChargesPositiveAmount",
            )
            .as_str()
            .to_string();
            let cs_stripe_charge = grafr_core::iri::code_entity_iri(
                "dotnet/Acme.Billing/StripeGateway.cs",
                "Acme.Billing.StripeGateway::Charge((string orderId, decimal amount))",
            )
            .as_str()
            .to_string();
            assert!(store_ask_actual(
                &store,
                &format!("<{cs_test}> gr:isTestEntity true ; gr:verifies <{cs_stripe_charge}> ."),
            ));

            let php_test = grafr_core::iri::code_entity_iri(
                "php/tests/OrderControllerTest.php",
                r"Tests\OrderControllerTest::testFinalizesInvoice",
            )
            .as_str()
            .to_string();
            let php_finalize = grafr_core::iri::code_entity_iri(
                "php/app/Billing/InvoiceService.php",
                r"App\Billing\InvoiceService::finalize",
            )
            .as_str()
            .to_string();
            assert!(store_ask_actual(
                &store,
                &format!("<{php_test}> gr:isTestEntity true ; gr:verifies <{php_finalize}> ."),
            ));

            let rb_spec =
                grafr_core::iri::module_iri("ruby/spec/services/billing/refund_service_spec.rb")
                    .as_str()
                    .to_string();
            let rb_refund = grafr_core::iri::code_entity_iri(
                "ruby/app/services/billing/refund_service.rb",
                "Billing::RefundService",
            )
            .as_str()
            .to_string();
            assert!(store_ask_actual(
                &store,
                &format!("<{rb_spec}> gr:isTestEntity true ; gr:verifies <{rb_refund}> ."),
            ));
        }

        // 3. polyglot_c_cpp
        {
            let wt = TempWorktree::new("c-cpp-e2e");
            let src = fixtures_root.join("polyglot_c_cpp");
            copy_fixture_into(&src, &src, &wt.path);
            let store = GrafrStore::open_worktree(&wt.path).expect("open store");
            let summary = PolyglotIndexer::new()
                .index_into_store(&wt.path, &store)
                .expect("index c_cpp");
            assert_eq!(summary.parse_error_modules, 0);

            let gtest_record = grafr_core::iri::code_entity_iri(
                "tests/ledger_test.cpp",
                "LedgerServiceTest::RecordsValidCharge",
            )
            .as_str()
            .to_string();
            let cpp_record = grafr_core::iri::code_entity_iri(
                "src/ledger.cpp",
                "billing::LedgerService::record_charge",
            )
            .as_str()
            .to_string();
            assert!(store_ask_actual(
                &store,
                &format!("<{gtest_record}> gr:isTestEntity true ; gr:verifies <{cpp_record}> ."),
            ));
        }

        // 4. polyglot_schema_seams
        {
            let wt = TempWorktree::new("schema-seams-e2e");
            let src = fixtures_root.join("polyglot_schema_seams");
            copy_fixture_into(&src, &src, &wt.path);
            let store = GrafrStore::open_worktree(&wt.path).expect("open store");
            let summary = PolyglotIndexer::new()
                .index_into_store(&wt.path, &store)
                .expect("index schema_seams");
            assert_eq!(summary.parse_error_modules, 0);

            let ts_submit =
                grafr_core::iri::code_entity_iri("frontend/src/ordersClient.ts", "submitOrder")
                    .as_str()
                    .to_string();
            let openapi_create =
                grafr_core::iri::code_entity_iri("specs/orders.openapi.yaml", "createOrder")
                    .as_str()
                    .to_string();
            let go_create =
                grafr_core::iri::code_entity_iri("gateway/main.go", "OrderHandler::CreateOrder")
                    .as_str()
                    .to_string();
            let proto_charge = grafr_core::iri::code_entity_iri(
                "proto/billing.proto",
                "billing.v1.BillingService::Charge",
            )
            .as_str()
            .to_string();
            let java_charge = grafr_core::iri::code_entity_iri(
                "billing-service/src/main/java/com/acme/billing/BillingServiceImpl.java",
                "BillingServiceImpl::charge",
            )
            .as_str()
            .to_string();
            let java_repo_record = grafr_core::iri::code_entity_iri(
                "billing-service/src/main/java/com/acme/billing/OrderRepository.java",
                "OrderRepository::recordCharge",
            )
            .as_str()
            .to_string();
            let sql_orders =
                grafr_core::iri::code_entity_iri("migrations/001_orders.sql", "orders")
                    .as_str()
                    .to_string();

            for (s, p, o) in [
                (&ts_submit, "callsEndpoint", &openapi_create),
                (&openapi_create, "callsEndpoint", &go_create),
                (&go_create, "callsEndpoint", &proto_charge),
                (&proto_charge, "callsEndpoint", &java_charge),
                (&java_repo_record, "writesTo", &sql_orders),
            ] {
                assert!(
                    store_ask_actual(&store, &format!("<{s}> gr:{p} <{o}> .")),
                    "expected ({s} gr:{p} {o})"
                );
            }
        }
    }
}
