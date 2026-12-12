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

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Mutex;

use grafr_core::config::{ConfigError, GrafrConfig};
use grafr_core::daemon::protocol::IndexSummary;
use grafr_core::daemon::server::WorktreeIndexer;
use grafr_core::store::{GrafrStore, StoreError};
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
    compute_tier2_contract_link_quads, compute_tier2_role_quads, run_tier2_sparql_materialization,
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
}

impl PolyglotIndexer {
    pub fn new() -> Self {
        Self {
            file_cache: Mutex::new(BTreeMap::new()),
            custom_scm_digest: Mutex::new(String::new()),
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
        store.bulk_replace_unique_actual_graph(&quads)?;
        run_tier2_sparql_materialization(worktree_root, store)?;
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
