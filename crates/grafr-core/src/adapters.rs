//! External-world adapter seams (`LlmProvider` and `SecretStore`).
//!
//! Per Grafr's testing architecture (`AGENTS.md` and `spec.md`), these two traits are
//! the only external-world boundaries faked in headless Control-Plane tests.

use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Summary of an existing SKOS `DomainConcept` passed as context to an `LlmProvider`
/// so newly generated `SemanticBinding` proposals reuse established project vocabulary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExistingDomainConcept {
    pub concept_iri: String,
    pub pref_label: String,
    pub alt_labels: Vec<String>,
    pub broader_iris: Vec<String>,
    pub definition: Option<String>,
}

/// Summary of a `CodeEntity` submitted for Tier-3 semantic enrichment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrichmentEntityInput {
    pub entity_iri: String,
    pub entity_kind: String,
    pub repo_path: String,
    pub qualified_name: String,
    pub signature: String,
    pub interface_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_summary: Option<String>,
    pub outbound_resolved_relations: Vec<String>,
}

/// Structured input to `LlmProvider` for Tier-3 `DomainConcept` induction and
/// `SemanticBinding` generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrichmentRequest {
    pub existing_concepts: Vec<ExistingDomainConcept>,
    pub entities: Vec<EnrichmentEntityInput>,
}

/// Structured SKOS `DomainConcept` proposal returned by an `LlmProvider`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainConceptProposal {
    pub slug: String,
    pub pref_label: String,
    #[serde(default)]
    pub alt_labels: Vec<String>,
    #[serde(default)]
    pub broader_slugs: Vec<String>,
    pub definition: Option<String>,
}

/// Structured `SemanticBinding` proposal linking a `CodeEntity` to a `DomainConcept`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticBindingProposal {
    pub subject_entity_iri: String,
    pub concept_slug: String,
    pub rationale: Option<String>,
}

/// Token accounting for upfront dry-run cost estimation and post-call provenance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

impl TokenUsage {
    pub fn total_tokens(self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

/// Structured response from an `LlmProvider` enrichment invocation.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EnrichmentResponse {
    pub proposed_concepts: Vec<DomainConceptProposal>,
    pub proposed_bindings: Vec<SemanticBindingProposal>,
    pub usage: TokenUsage,
}

#[derive(Debug, Error)]
pub enum LlmProviderError {
    #[error("missing credentials for LLM provider '{provider}'")]
    MissingCredentials { provider: String },
    #[error("LLM provider '{provider}' is forbidden on this surface: {message}")]
    Forbidden { provider: String, message: String },
    #[error("LLM provider '{provider}' request failed: {message}")]
    Transport { provider: String, message: String },
    #[error("LLM provider '{provider}' returned invalid structured output: {message}")]
    InvalidOutput { provider: String, message: String },
}

/// External-world seam for Tier-3 `DomainConcept` induction and `SemanticBinding` proposals.
///
/// Scoped strictly to semantic enrichment; external MCP coding agents own all source-code edits.
pub trait LlmProvider: Send + Sync {
    fn provider_name(&self) -> &str;

    fn model_name(&self) -> &str;

    fn estimate_tokens(&self, request: &EnrichmentRequest) -> TokenUsage;

    fn induce_domain_semantics<'a>(
        &'a self,
        request: &'a EnrichmentRequest,
    ) -> BoxFuture<'a, Result<EnrichmentResponse, LlmProviderError>>;
}

#[derive(Debug, Error)]
pub enum SecretStoreError {
    #[error("secret store access failed for service '{service}' account '{account}': {message}")]
    Backend {
        service: String,
        account: String,
        message: String,
    },
}

/// External-world seam for OS keyring credential lookup and storage.
pub trait SecretStore: Send + Sync {
    fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>, SecretStoreError>;

    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &str,
    ) -> Result<(), SecretStoreError>;

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), SecretStoreError>;
}

/// Canonical keyring service name used by Grafr for BYOK credentials.
pub const GRAFR_KEYRING_SERVICE: &str = "grafr";

/// Standard environment variable name for a given BYOK provider (`None` for local `ollama`).
pub fn provider_env_var_name(provider: &str) -> Option<&'static str> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "openai" => Some("OPENAI_API_KEY"),
        "anthropic" => Some("ANTHROPIC_API_KEY"),
        "gemini" | "google" => Some("GEMINI_API_KEY"),
        "ollama" => None,
        _ => None,
    }
}

/// Resolves a provider credential strictly from environment lookup first, then `SecretStore`.
/// Local `ollama` requires zero credentials and returns `Ok(None)`.
pub fn resolve_provider_credential<F>(
    provider: &str,
    env_lookup: F,
    secret_store: &dyn SecretStore,
) -> Result<Option<String>, SecretStoreError>
where
    F: Fn(&str) -> Option<String>,
{
    let normalized = provider.trim().to_ascii_lowercase();
    if normalized == "ollama"
        || grafr_kernel::enrichment_guard::EnrichmentProviderKind::parse(&normalized)
            .is_some_and(|kind| !kind.requires_api_key())
    {
        return Ok(None);
    }

    if let Some(env_key) = provider_env_var_name(&normalized)
        && let Some(val) = env_lookup(env_key)
        && !val.trim().is_empty()
    {
        return Ok(Some(val));
    }

    secret_store.get_secret(GRAFR_KEYRING_SERVICE, &normalized)
}
