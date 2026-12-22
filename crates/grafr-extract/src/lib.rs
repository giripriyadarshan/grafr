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

use crate::languages::python::extract_python_with_queries;
use crate::languages::queries::{CustomScmQueries, load_custom_scm_queries};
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
        FileKind::CargoToml | FileKind::PackageJson | FileKind::PyprojectToml => {
            extract_manifest(&file.repo_rel_path, file.kind, source)
        }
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
}
