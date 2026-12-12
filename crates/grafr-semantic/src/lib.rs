//! Tier-3 semantic drift detection, file-move Semantic Binding relocation,
//! BYOK / local Ollama Domain Concept induction, and governed Curation operations.

pub mod backend;
pub mod curate;
pub mod drift;
pub mod enrich;
pub mod providers;
pub mod relocation;
pub mod secrets;

use std::path::Path;

use grafr_core::adapters::{LlmProviderError, SecretStoreError};
use grafr_core::config::ConfigError;
use grafr_core::daemon::client::DaemonClientError;
use grafr_core::daemon::protocol::IndexSummary;
use grafr_core::daemon::server::WorktreeIndexer;
use grafr_core::rdf::RdfError;
use grafr_core::store::{GrafrStore, StoreError};
use grafr_extract::{ExtractError, PolyglotIndexer};
use thiserror::Error;

use crate::drift::reconcile_semantic_drift;
use crate::relocation::{
    build_cached_digests_from_emitted, persist_post_index_digests,
    relocate_moved_semantic_bindings, snapshot_pre_index_digests,
};

#[derive(Debug, Error)]
pub enum SemanticError {
    #[error(transparent)]
    Config(#[from] ConfigError),

    #[error(transparent)]
    Daemon(#[from] DaemonClientError),

    #[error(transparent)]
    Extract(#[from] ExtractError),

    #[error(transparent)]
    Llm(#[from] LlmProviderError),

    #[error(transparent)]
    Secret(#[from] SecretStoreError),

    #[error(transparent)]
    Store(#[from] StoreError),

    #[error(transparent)]
    Rdf(#[from] RdfError),

    #[error("{0}")]
    InvalidInput(String),

    #[error("curation guard blocked mutation: {0}")]
    CurationProtected(String),
}

/// Worktree indexer combining two-pass polyglot structural extraction (`PolyglotIndexer`)
/// with automatic file-move `SemanticBinding` relocation and `InterfaceFingerprint` drift detection.
#[derive(Debug, Default)]
pub struct SemanticIndexer {
    extractor: PolyglotIndexer,
}

impl SemanticIndexer {
    pub fn new() -> Self {
        Self {
            extractor: PolyglotIndexer::new(),
        }
    }

    pub fn index_and_reconcile(
        &self,
        worktree_root: &Path,
        store: &GrafrStore,
    ) -> Result<IndexSummary, SemanticError> {
        let pre_cache = snapshot_pre_index_digests(worktree_root, store)?;
        let (mut summary, emitted_digests) = self
            .extractor
            .index_into_store_with_digests(worktree_root, store)?;
        let extracted_actual_count = summary.graphs.actual;
        let current_entities = build_cached_digests_from_emitted(emitted_digests);

        let relocation = relocate_moved_semantic_bindings(store, &pre_cache, &current_entities)?;
        let drift = reconcile_semantic_drift(store)?;
        persist_post_index_digests(worktree_root, pre_cache, &current_entities)?;

        summary.graphs = store.quad_counts()?;
        summary.graphs.actual = extracted_actual_count;
        summary.relocated_entities = relocation.relocated_entities;
        summary.rewritten_bindings = relocation.rewritten_bindings;
        summary.drifted_bindings = drift.drifted_bindings;
        summary.newly_drifted_bindings = drift.newly_drifted_bindings;
        summary.restored_bindings = drift.restored_bindings;
        Ok(summary)
    }
}

impl WorktreeIndexer for SemanticIndexer {
    fn index_worktree(
        &self,
        worktree_root: &Path,
        store: &GrafrStore,
    ) -> Result<IndexSummary, String> {
        self.index_and_reconcile(worktree_root, store)
            .map_err(|err| err.to_string())
    }
}
