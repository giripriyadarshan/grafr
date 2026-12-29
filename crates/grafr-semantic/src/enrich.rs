//! Governed Tier-3 BYOK / local Ollama SKOS `DomainConcept` induction and `SemanticBinding`
//! enrichment, dry-run token/cost estimation, structured-output validation, and `Curated` protection.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use grafr_core::adapters::{
    DomainConceptProposal, EnrichmentEntityInput, EnrichmentRequest, EnrichmentResponse,
    ExistingDomainConcept, GRAFR_KEYRING_SERVICE, LlmProvider, LlmProviderError, SecretStore,
    SemanticBindingProposal, TokenUsage,
};
use grafr_core::config::GrafrConfig;
use grafr_core::iri::{
    GR_NAMESPACE, GraphKind, PROV_NAMESPACE, RDF_TYPE_IRI, RDFS_NAMESPACE, SKOS_NAMESPACE,
    domain_concept_iri, gr_node, module_iri, normalize_repo_path, semantic_binding_iri,
};
use grafr_core::rdf::cmp_triples;
use grafr_kernel::curation::{
    CurationState, DriftState, can_automation_modify_concept, can_enrichment_modify_binding,
};
use grafr_kernel::enrichment_guard::{
    EnrichmentPolicyDecision, EnrichmentProviderKind, EnrichmentSurface, evaluate_enrichment_policy,
};
use oxrdf::{Literal, NamedNode, NamedOrBlankNode, Term, Triple};
use serde::{Deserialize, Serialize};

use crate::SemanticError;
use crate::backend::{SemanticBackend, current_utc_xsd_datetime, provenance_agent_iri};
use crate::cli_providers::cli_endpoint_label;
use crate::providers::{
    build_live_llm_provider_for_surface, default_model_for_provider, estimate_cost_usd,
    estimate_request_tokens, resolve_provider_base_url,
};

/// Default maximum number of Code Entities submitted per LLM enrichment batch so large
/// repositories do not silently truncate partway through the alphabet.
pub const DEFAULT_ENRICH_BATCH_SIZE: usize = 60;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EnrichOptions {
    pub provider_override: Option<String>,
    pub model_override: Option<String>,
    pub endpoint_override: Option<String>,
    #[serde(skip)]
    pub cli_command: Option<String>,
    #[serde(skip)]
    pub surface: EnrichmentSurface,
    pub module_prefix: Option<String>,
    pub drifted_only: bool,
    #[serde(default)]
    pub refresh_curated: bool,
    #[serde(default)]
    pub unmapped_only: bool,
    #[serde(default)]
    pub include_tests: bool,
    #[serde(default)]
    pub two_pass: Option<bool>,
    #[serde(default)]
    pub batch_size: Option<usize>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrichProgressEvent {
    pub phase: String,
    pub current_batch: usize,
    pub total_batches: usize,
    pub entities_in_batch: usize,
    pub bindings_written_so_far: usize,
    pub concepts_count: usize,
}

pub type EnrichProgressCallback = Arc<dyn Fn(EnrichProgressEvent) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TokenUsageReport {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
}

impl From<TokenUsage> for TokenUsageReport {
    fn from(u: TokenUsage) -> Self {
        Self {
            input_tokens: u.input_tokens,
            output_tokens: u.output_tokens,
            total_tokens: u.total_tokens(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnrichReport {
    pub dry_run: bool,
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    #[serde(default)]
    pub cli_only: bool,
    pub credential_configured: bool,
    pub entities_count: usize,
    pub existing_concepts_count: usize,
    #[serde(default)]
    pub batches_count: usize,
    #[serde(default)]
    pub unbound_entities_remaining: usize,
    #[serde(default)]
    pub skipped_test_entities: usize,
    #[serde(default)]
    pub skipped_curated_entities: usize,
    #[serde(default)]
    pub dropped_invalid_bindings: usize,
    #[serde(default)]
    pub two_pass_taxonomy_used: bool,
    pub proposed_concepts_written: usize,
    pub proposed_bindings_written: usize,
    pub skipped_curated_concepts: usize,
    pub skipped_curated_bindings: usize,
    pub usage: TokenUsageReport,
    pub estimated_cost_usd: f64,
}

#[derive(Debug, Clone)]
struct PreparedEnrichmentSlice {
    request: EnrichmentRequest,
    all_actual_fingerprints: BTreeMap<String, String>,
    vocab_triples: Vec<Triple>,
    semantic_triples: Vec<Triple>,
    skipped_test_entities: usize,
    skipped_curated_entities: usize,
}

/// Resolves `.grafr/config.toml` (enforcing secret hygiene), computes upfront `--dry-run`
/// token/cost estimates with zero network I/O, or invokes the configured BYOK / local Ollama
/// `LlmProvider` and writes validated `"inferred"` records with W3C PROV-O metadata.
pub async fn run_enrichment(
    worktree_root: &Path,
    backend: &SemanticBackend<'_>,
    options: &EnrichOptions,
    secret_store: &dyn SecretStore,
    injected_provider: Option<&dyn LlmProvider>,
) -> Result<EnrichReport, SemanticError> {
    run_enrichment_with_progress(
        worktree_root,
        backend,
        options,
        secret_store,
        injected_provider,
        None,
    )
    .await
}

/// Runs enrichment with an optional progress callback fired before Pass-1 taxonomy induction
/// and around each Pass-2 classification batch.
pub async fn run_enrichment_with_progress(
    worktree_root: &Path,
    backend: &SemanticBackend<'_>,
    options: &EnrichOptions,
    secret_store: &dyn SecretStore,
    injected_provider: Option<&dyn LlmProvider>,
    progress: Option<EnrichProgressCallback>,
) -> Result<EnrichReport, SemanticError> {
    if options.drifted_only && options.unmapped_only {
        return Err(SemanticError::InvalidInput(
            "`--drifted-only` and `--unmapped-only` cannot be combined".to_string(),
        ));
    }
    if options.refresh_curated && !options.drifted_only {
        return Err(SemanticError::InvalidInput(
            "`--refresh-curated` requires `--drifted-only`".to_string(),
        ));
    }

    let config_path = worktree_root.join(".grafr/config.toml");
    let config = if config_path.is_file() {
        GrafrConfig::load(&config_path)?
    } else {
        GrafrConfig::default()
    };

    let cli_command_trimmed = options
        .cli_command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let provider_override_trimmed = options
        .provider_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if cli_command_trimmed.is_some()
        && options.surface == EnrichmentSurface::Cli
        && let Some(prov_override) = provider_override_trimmed
        && EnrichmentProviderKind::parse(prov_override) != Some(EnrichmentProviderKind::CustomCli)
    {
        return Err(SemanticError::InvalidInput(
            "--command can only be used with --provider custom-cli (or omit --provider)"
                .to_string(),
        ));
    }

    let (requested_provider_raw, provider_from_config) =
        if cli_command_trimmed.is_some() && provider_override_trimmed.is_none() {
            ("custom-cli", false)
        } else if let Some(prov_override) = provider_override_trimmed {
            (prov_override, false)
        } else {
            (config.enrichment.provider.as_str(), true)
        };
    let requested_kind = EnrichmentProviderKind::parse(requested_provider_raw);

    let policy_decision = evaluate_enrichment_policy(
        options.surface,
        requested_kind,
        options.dry_run,
        options.cli_command.is_some(),
        provider_from_config,
    );
    match policy_decision {
        EnrichmentPolicyDecision::DenyCustomCommandOverHttp => {
            return Err(LlmProviderError::Forbidden {
                provider: "custom-cli".to_string(),
                message: "custom CLI enrichment commands are strictly CLI-only and forbidden over the web/HTTP API; run `grafr enrich --command \"...\"` from your terminal instead".to_string(),
            }
            .into());
        }
        EnrichmentPolicyDecision::DenyCliAgentOverHttp => {
            let name = requested_kind
                .map(EnrichmentProviderKind::as_str)
                .unwrap_or(requested_provider_raw);
            return Err(LlmProviderError::Forbidden {
                provider: name.to_string(),
                message: format!(
                    "CLI-agent enrichment provider '{name}' is CLI-only for security reasons; run `grafr enrich --provider {name}` from your terminal instead"
                ),
            }
            .into());
        }
        EnrichmentPolicyDecision::DenyCustomCommandFromConfig => {
            return Err(SemanticError::InvalidInput(
                "provider 'custom-cli' cannot be configured in .grafr/config.toml; pass --command on the CLI".to_string(),
            ));
        }
        EnrichmentPolicyDecision::DenyUnknownProvider if injected_provider.is_none() => {
            return Err(LlmProviderError::Transport {
                provider: requested_provider_raw.to_string(),
                message: format!(
                    "unsupported LLM provider '{requested_provider_raw}'; expected one of: ollama, openai, anthropic, gemini, claude-cli, codex-cli, agy, opencode-cli, custom-cli"
                ),
            }
            .into());
        }
        EnrichmentPolicyDecision::Allow | EnrichmentPolicyDecision::DenyUnknownProvider => {}
    }

    if options.cli_command.is_some() && cli_command_trimmed.is_none() {
        return Err(SemanticError::InvalidInput(
            "--command must not be empty".to_string(),
        ));
    }

    let use_injected = injected_provider
        .filter(|_| !requested_kind.is_some_and(EnrichmentProviderKind::is_cli_agent));

    let config_kind = EnrichmentProviderKind::parse(&config.enrichment.provider);
    let provider_changed = !provider_from_config
        && match (requested_kind, config_kind) {
            (Some(req_k), Some(cfg_k)) => req_k != cfg_k,
            _ => !requested_provider_raw.eq_ignore_ascii_case(&config.enrichment.provider),
        };

    let provider_name = match use_injected {
        Some(p) => p.provider_name().to_string(),
        None => requested_kind
            .map(|k| k.as_str().to_string())
            .unwrap_or_else(|| requested_provider_raw.to_ascii_lowercase()),
    };
    let cli_only =
        use_injected.is_none() && requested_kind.is_some_and(EnrichmentProviderKind::is_cli_agent);

    let model_name = match use_injected {
        Some(p) => p.model_name().to_string(),
        None => match options
            .model_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(m) => m.to_string(),
            None if provider_changed => default_model_for_provider(&provider_name).to_string(),
            None => config
                .enrichment
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| default_model_for_provider(&provider_name).to_string()),
        },
    };

    let endpoint = if cli_only {
        if options
            .endpoint_override
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            return Err(SemanticError::InvalidInput(
                "--endpoint is only supported for HTTP LLM providers, not CLI-agent providers"
                    .to_string(),
            ));
        }
        cli_endpoint_label(
            requested_kind.expect("cli_only requires known kind"),
            cli_command_trimmed,
        )?
    } else {
        resolve_provider_base_url(
            &provider_name,
            options.endpoint_override.as_deref(),
            config.enrichment.endpoint.as_deref(),
        )
    };

    let credential_configured = if cli_only || provider_name == "ollama" || use_injected.is_some() {
        true
    } else {
        secret_store
            .get_secret(GRAFR_KEYRING_SERVICE, &provider_name)
            .map(|c| c.is_some_and(|v| !v.trim().is_empty()))
            .unwrap_or(false)
    };

    let slice = prepare_enrichment_slice(worktree_root, backend, options)?;
    let skipped_test_entities = slice.skipped_test_entities;
    let skipped_curated_entities = slice.skipped_curated_entities;
    let allow_drifted_curated_refresh = options.drifted_only && options.refresh_curated;
    let entities_count = slice.request.entities.len();
    let existing_concepts_count = slice.request.existing_concepts.len();
    let effective_batch_size = options
        .batch_size
        .unwrap_or(DEFAULT_ENRICH_BATCH_SIZE)
        .max(1);
    let batches = partition_enrichment_batches(&slice.request.entities, effective_batch_size);
    let batches_count = batches.len();
    let use_two_pass = match options.two_pass {
        Some(v) => v && !batches.is_empty(),
        None => {
            batches_count > 1
                && entities_count > DEFAULT_ENRICH_BATCH_SIZE
                && slice.request.existing_concepts.is_empty()
        }
    };

    let mut estimated_usage = if batches.is_empty() {
        match use_injected {
            Some(p) => p.estimate_tokens(&slice.request),
            None => estimate_request_tokens(&slice.request),
        }
    } else {
        batches.iter().fold(TokenUsage::default(), |acc, batch| {
            let batch_req = EnrichmentRequest {
                existing_concepts: slice.request.existing_concepts.clone(),
                entities: batch.clone(),
            };
            let usage = match use_injected {
                Some(p) => p.estimate_tokens(&batch_req),
                None => estimate_request_tokens(&batch_req),
            };
            TokenUsage {
                input_tokens: acc.input_tokens.saturating_add(usage.input_tokens),
                output_tokens: acc.output_tokens.saturating_add(usage.output_tokens),
            }
        })
    };
    if use_two_pass {
        let overview_req = build_taxonomy_overview_request(
            &slice.request.entities,
            &slice.request.existing_concepts,
        );
        let pass1_usage = match use_injected {
            Some(p) => p.estimate_tokens(&overview_req),
            None => estimate_request_tokens(&overview_req),
        };
        estimated_usage.input_tokens = estimated_usage
            .input_tokens
            .saturating_add(pass1_usage.input_tokens);
        estimated_usage.output_tokens = estimated_usage
            .output_tokens
            .saturating_add(pass1_usage.output_tokens);
    }
    let estimated_cost = estimate_cost_usd(&provider_name, &model_name, estimated_usage);

    if options.dry_run {
        let unbound_entities_remaining =
            count_unbound_entities(&slice.request.entities, &slice.semantic_triples);
        return Ok(EnrichReport {
            dry_run: true,
            provider: provider_name,
            model: model_name,
            endpoint,
            cli_only,
            credential_configured,
            entities_count,
            existing_concepts_count,
            batches_count,
            unbound_entities_remaining,
            skipped_test_entities,
            skipped_curated_entities,
            dropped_invalid_bindings: 0,
            two_pass_taxonomy_used: use_two_pass,
            proposed_concepts_written: 0,
            proposed_bindings_written: 0,
            skipped_curated_concepts: 0,
            skipped_curated_bindings: 0,
            usage: estimated_usage.into(),
            estimated_cost_usd: estimated_cost,
        });
    }

    let live_provider = if use_injected.is_none() {
        Some(build_live_llm_provider_for_surface(
            options.surface,
            &provider_name,
            &model_name,
            endpoint.clone(),
            cli_command_trimmed,
            worktree_root,
            secret_store,
        )?)
    } else {
        None
    };

    let agent_iri = provenance_agent_iri(&provider_name, &model_name);
    let mut vocab_triples = slice.vocab_triples;
    let mut semantic_triples = slice.semantic_triples;
    let mut existing_concepts = slice.request.existing_concepts.clone();
    let mut total_usage = TokenUsage::default();
    let mut concepts_written = 0usize;
    let mut bindings_written = 0usize;
    let mut skipped_curated_concepts = 0usize;
    let mut skipped_curated_bindings = 0usize;
    let mut dropped_invalid_bindings = 0usize;
    let mut two_pass_taxonomy_used = false;

    if use_two_pass {
        let overview_req =
            build_taxonomy_overview_request(&slice.request.entities, &existing_concepts);
        if options.surface == EnrichmentSurface::Cli {
            eprintln!(
                "[grafr enrich] pass 1/2: inducing global capability taxonomy ({} modules)...",
                overview_req.entities.len()
            );
        }
        if let Some(ref cb) = progress {
            cb(EnrichProgressEvent {
                phase: "taxonomy".to_string(),
                current_batch: 0,
                total_batches: batches_count,
                entities_in_batch: overview_req.entities.len(),
                bindings_written_so_far: 0,
                concepts_count: existing_concepts.len(),
            });
        }
        let pass1_response = if let Some(injected) = use_injected {
            injected.induce_domain_semantics(&overview_req).await?
        } else {
            live_provider
                .as_deref()
                .expect("live_provider built when use_injected is None")
                .induce_domain_semantics(&overview_req)
                .await?
        };
        validate_concept_proposals(&provider_name, &pass1_response.proposed_concepts)?;
        let outcome = apply_inferred_proposals_to_triples_with_options(
            &vocab_triples,
            &semantic_triples,
            &slice.all_actual_fingerprints,
            &pass1_response.proposed_concepts,
            &[],
            &agent_iri,
            true,
            false,
        );
        backend
            .commit_vocabulary_and_semantic(&outcome.vocab_triples, &outcome.semantic_triples)?;
        vocab_triples = outcome.vocab_triples;
        semantic_triples = outcome.semantic_triples;
        existing_concepts = parse_existing_domain_concepts(&vocab_triples);
        total_usage.input_tokens = total_usage
            .input_tokens
            .saturating_add(pass1_response.usage.input_tokens);
        total_usage.output_tokens = total_usage
            .output_tokens
            .saturating_add(pass1_response.usage.output_tokens);
        concepts_written = concepts_written.saturating_add(outcome.concepts_written);
        skipped_curated_concepts =
            skipped_curated_concepts.saturating_add(outcome.skipped_curated_concepts);
        two_pass_taxonomy_used = true;
    }

    if batches.is_empty() {
        if let Some(injected) = use_injected {
            let response = injected.induce_domain_semantics(&slice.request).await?;
            validate_enrichment_response(
                &provider_name,
                &slice.all_actual_fingerprints,
                &existing_concepts,
                &response,
            )?;
            let outcome = apply_inferred_proposals_to_triples_with_options(
                &vocab_triples,
                &semantic_triples,
                &slice.all_actual_fingerprints,
                &response.proposed_concepts,
                &response.proposed_bindings,
                &agent_iri,
                false,
                allow_drifted_curated_refresh,
            );
            backend.commit_vocabulary_and_semantic(
                &outcome.vocab_triples,
                &outcome.semantic_triples,
            )?;
            vocab_triples = outcome.vocab_triples;
            semantic_triples = outcome.semantic_triples;
            total_usage = response.usage;
            concepts_written = outcome.concepts_written;
            bindings_written = outcome.bindings_written;
            skipped_curated_concepts = outcome.skipped_curated_concepts;
            skipped_curated_bindings = outcome.skipped_curated_bindings;
        }
    } else {
        for (batch_idx, batch_entities) in batches.into_iter().enumerate() {
            let batch_len = batch_entities.len();
            if options.surface == EnrichmentSurface::Cli && batches_count > 1 {
                eprintln!(
                    "[grafr enrich] batch {}/{} ({} entities)...",
                    batch_idx + 1,
                    batches_count,
                    batch_len
                );
            }
            if let Some(ref cb) = progress {
                cb(EnrichProgressEvent {
                    phase: "classifying".to_string(),
                    current_batch: batch_idx + 1,
                    total_batches: batches_count,
                    entities_in_batch: batch_len,
                    bindings_written_so_far: bindings_written,
                    concepts_count: existing_concepts.len(),
                });
            }
            let batch_req = EnrichmentRequest {
                existing_concepts: existing_concepts.clone(),
                entities: batch_entities,
            };
            let mut response = if let Some(injected) = use_injected {
                injected.induce_domain_semantics(&batch_req).await?
            } else {
                live_provider
                    .as_deref()
                    .expect("live_provider built when use_injected is None")
                    .induce_domain_semantics(&batch_req)
                    .await?
            };
            let dropped = if batches_count > 1 || use_two_pass {
                let d = sanitize_batch_response(
                    &provider_name,
                    &slice.all_actual_fingerprints,
                    &existing_concepts,
                    &mut response,
                )?;
                if d > 0 && options.surface == EnrichmentSurface::Cli {
                    eprintln!(
                        "[grafr enrich] warning: dropped {d} invalid binding(s) in batch {}/{}",
                        batch_idx + 1,
                        batches_count
                    );
                }
                d
            } else {
                validate_enrichment_response(
                    &provider_name,
                    &slice.all_actual_fingerprints,
                    &existing_concepts,
                    &response,
                )?;
                0
            };
            dropped_invalid_bindings = dropped_invalid_bindings.saturating_add(dropped);
            let preserve_existing_inferred = use_two_pass || (batches_count > 1 && batch_idx > 0);
            let outcome = apply_inferred_proposals_to_triples_with_options(
                &vocab_triples,
                &semantic_triples,
                &slice.all_actual_fingerprints,
                &response.proposed_concepts,
                &response.proposed_bindings,
                &agent_iri,
                preserve_existing_inferred,
                allow_drifted_curated_refresh,
            );
            backend.commit_vocabulary_and_semantic(
                &outcome.vocab_triples,
                &outcome.semantic_triples,
            )?;
            vocab_triples = outcome.vocab_triples;
            semantic_triples = outcome.semantic_triples;
            existing_concepts = parse_existing_domain_concepts(&vocab_triples);
            total_usage.input_tokens = total_usage
                .input_tokens
                .saturating_add(response.usage.input_tokens);
            total_usage.output_tokens = total_usage
                .output_tokens
                .saturating_add(response.usage.output_tokens);
            concepts_written = concepts_written.saturating_add(outcome.concepts_written);
            bindings_written = bindings_written.saturating_add(outcome.bindings_written);
            skipped_curated_concepts =
                skipped_curated_concepts.saturating_add(outcome.skipped_curated_concepts);
            skipped_curated_bindings =
                skipped_curated_bindings.saturating_add(outcome.skipped_curated_bindings);
        }
    }

    let _ = vocab_triples;
    let unbound_entities_remaining =
        count_unbound_entities(&slice.request.entities, &semantic_triples);
    let final_cost = estimate_cost_usd(&provider_name, &model_name, total_usage);
    Ok(EnrichReport {
        dry_run: false,
        provider: provider_name,
        model: model_name,
        endpoint,
        cli_only,
        credential_configured: true,
        entities_count,
        existing_concepts_count,
        batches_count,
        unbound_entities_remaining,
        skipped_test_entities,
        skipped_curated_entities,
        dropped_invalid_bindings,
        two_pass_taxonomy_used,
        proposed_concepts_written: concepts_written,
        proposed_bindings_written: bindings_written,
        skipped_curated_concepts,
        skipped_curated_bindings,
        usage: total_usage.into(),
        estimated_cost_usd: final_cost,
    })
}

/// Reusable entry point for external MCP agents (Ticket 06 `propose_semantic_annotations`)
/// and HTTP REST clients (Ticket 07) to register `"inferred"` SKOS `DomainConcept`s and
/// `SemanticBinding`s with caller provenance while strictly protecting `"curated"` records.
pub fn propose_inferred_semantic_bindings(
    worktree_root: &Path,
    backend: &SemanticBackend<'_>,
    proposed_concepts: &[DomainConceptProposal],
    proposed_bindings: &[SemanticBindingProposal],
    attributed_to: &NamedNode,
) -> Result<AppliedProposalsSummary, SemanticError> {
    backend.sync_worktree(worktree_root)?;
    let vocab_triples = backend.fetch_graph_triples(GraphKind::Vocabulary)?;
    let semantic_triples = backend.fetch_graph_triples(GraphKind::Semantic)?;
    let actual_triples = backend.fetch_graph_triples(GraphKind::Actual)?;

    let existing_concepts = parse_existing_domain_concepts(&vocab_triples);
    let (_, all_actual_fingerprints, _) = parse_actual_enrichment_entities(&actual_triples);

    let synthetic_resp = EnrichmentResponse {
        proposed_concepts: proposed_concepts.to_vec(),
        proposed_bindings: proposed_bindings.to_vec(),
        usage: TokenUsage::default(),
    };
    validate_enrichment_response(
        attributed_to.as_str(),
        &all_actual_fingerprints,
        &existing_concepts,
        &synthetic_resp,
    )?;

    let outcome = apply_inferred_proposals_to_triples(
        &vocab_triples,
        &semantic_triples,
        &all_actual_fingerprints,
        proposed_concepts,
        proposed_bindings,
        attributed_to,
    );
    backend.commit_vocabulary_and_semantic(&outcome.vocab_triples, &outcome.semantic_triples)?;

    Ok(AppliedProposalsSummary {
        concepts_written: outcome.concepts_written,
        bindings_written: outcome.bindings_written,
        skipped_curated_concepts: outcome.skipped_curated_concepts,
        skipped_curated_bindings: outcome.skipped_curated_bindings,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AppliedProposalsSummary {
    pub concepts_written: usize,
    pub bindings_written: usize,
    pub skipped_curated_concepts: usize,
    pub skipped_curated_bindings: usize,
}

/// Parses all existing SKOS `DomainConcept`s from `urn:grafr:graph:vocabulary` triples
/// (reusable directly by Ticket 06 `list_domain_concepts`).
pub fn parse_existing_domain_concepts(vocab_triples: &[Triple]) -> Vec<ExistingDomainConcept> {
    let skos_concept = format!("{SKOS_NAMESPACE}Concept");
    let pref_label_pred = format!("{SKOS_NAMESPACE}prefLabel");
    let alt_label_pred = format!("{SKOS_NAMESPACE}altLabel");
    let broader_pred = format!("{SKOS_NAMESPACE}broader");
    let definition_pred = format!("{SKOS_NAMESPACE}definition");

    #[derive(Default)]
    struct RawConcept {
        is_concept: bool,
        pref_label: Option<String>,
        alt_labels: Vec<String>,
        broader_iris: Vec<String>,
        definition: Option<String>,
    }

    let mut map: BTreeMap<String, RawConcept> = BTreeMap::new();
    for t in vocab_triples {
        let NamedOrBlankNode::NamedNode(subj) = &t.subject else {
            continue;
        };
        let s = subj.as_str().to_string();
        let p = t.predicate.as_str();
        if p == RDF_TYPE_IRI {
            if let Term::NamedNode(obj) = &t.object
                && obj.as_str() == skos_concept
            {
                map.entry(s).or_default().is_concept = true;
            }
        } else if p == pref_label_pred {
            if let Term::Literal(lit) = &t.object {
                let entry = map.entry(s).or_default();
                entry.is_concept = true;
                entry.pref_label = Some(lit.value().to_string());
            }
        } else if p == alt_label_pred {
            if let Term::Literal(lit) = &t.object {
                map.entry(s)
                    .or_default()
                    .alt_labels
                    .push(lit.value().to_string());
            }
        } else if p == broader_pred {
            if let Term::NamedNode(obj) = &t.object {
                map.entry(s)
                    .or_default()
                    .broader_iris
                    .push(obj.as_str().to_string());
            }
        } else if p == definition_pred
            && let Term::Literal(lit) = &t.object
        {
            map.entry(s).or_default().definition = Some(lit.value().to_string());
        }
    }

    let mut out = Vec::new();
    for (iri, mut raw) in map {
        if !raw.is_concept {
            continue;
        }
        raw.alt_labels.sort();
        raw.alt_labels.dedup();
        raw.broader_iris.sort();
        raw.broader_iris.dedup();
        let fallback_label = iri.rsplit(':').next().unwrap_or(&iri).to_string();
        out.push(ExistingDomainConcept {
            concept_iri: iri,
            pref_label: raw.pref_label.unwrap_or(fallback_label),
            alt_labels: raw.alt_labels,
            broader_iris: raw.broader_iris,
            definition: raw.definition,
        });
    }
    out
}

fn prepare_enrichment_slice(
    worktree_root: &Path,
    backend: &SemanticBackend<'_>,
    options: &EnrichOptions,
) -> Result<PreparedEnrichmentSlice, SemanticError> {
    backend.sync_worktree(worktree_root)?;

    let vocab_triples = backend.fetch_graph_triples(GraphKind::Vocabulary)?;
    let semantic_triples = backend.fetch_graph_triples(GraphKind::Semantic)?;
    let actual_triples = backend.fetch_graph_triples(GraphKind::Actual)?;

    let existing_concepts = parse_existing_domain_concepts(&vocab_triples);
    let (mut entities, all_actual_fingerprints, test_entity_iris) =
        parse_actual_enrichment_entities(&actual_triples);

    if let Some(ref raw_prefix) = options.module_prefix {
        let prefix = normalize_repo_path(raw_prefix.trim());
        if !prefix.is_empty() {
            let dir_prefix = format!("{prefix}/");
            entities.retain(|e| e.repo_path == prefix || e.repo_path.starts_with(&dir_prefix));
        }
    }

    let mut skipped_test_entities = 0usize;
    let explicit_test_scope = options
        .module_prefix
        .as_deref()
        .is_some_and(is_test_or_fixture_path);
    if !options.include_tests && !explicit_test_scope {
        let before = entities.len();
        entities.retain(|e| {
            !test_entity_iris.contains(&e.entity_iri) && !is_test_or_fixture_path(&e.repo_path)
        });
        skipped_test_entities = before.saturating_sub(entities.len());
    }

    if options.drifted_only {
        let drifted_entities = collect_drifted_subject_entities(&semantic_triples);
        entities.retain(|e| drifted_entities.contains(&e.entity_iri));
    }

    if options.unmapped_only {
        let bound_entities = collect_bound_subject_entities(&semantic_triples);
        entities.retain(|e| {
            !bound_entities.contains(&e.entity_iri)
                && !bound_entities.contains(module_iri(&e.repo_path).as_str())
        });
    }

    let (verified_curated, drifted_curated) = collect_entity_curated_drift_sets(&semantic_triples);
    let allow_drifted_curated_refresh = options.drifted_only && options.refresh_curated;
    let before_curated_filter = entities.len();
    entities.retain(|e| {
        can_enrichment_modify_binding(
            None,
            None,
            verified_curated.contains(&e.entity_iri),
            drifted_curated.contains(&e.entity_iri),
            allow_drifted_curated_refresh,
        )
    });
    let skipped_curated_entities = before_curated_filter.saturating_sub(entities.len());

    Ok(PreparedEnrichmentSlice {
        request: EnrichmentRequest {
            existing_concepts,
            entities,
        },
        all_actual_fingerprints,
        vocab_triples,
        semantic_triples,
        skipped_test_entities,
        skipped_curated_entities,
    })
}

/// Returns `true` when `repo_path` points to a test suite, fixture, mock, benchmark, or example
/// file so default enrichment maps the actual product architecture rather than test noise.
pub fn is_test_or_fixture_path(repo_path: &str) -> bool {
    grafr_extract::walk::is_test_or_fixture_path(repo_path)
}

fn build_taxonomy_overview_request(
    entities: &[EnrichmentEntityInput],
    existing_concepts: &[ExistingDomainConcept],
) -> EnrichmentRequest {
    let mut by_file: BTreeMap<String, Vec<&EnrichmentEntityInput>> = BTreeMap::new();
    for entity in entities {
        by_file
            .entry(entity.repo_path.clone())
            .or_default()
            .push(entity);
    }

    let mut module_paths: Vec<String> = by_file.keys().cloned().collect();
    let max_overview_modules = 100usize;
    if module_paths.len() > max_overview_modules {
        let total = module_paths.len();
        module_paths = (0..max_overview_modules)
            .map(|i| {
                let idx = (i * (total - 1)) / (max_overview_modules - 1);
                module_paths[idx].clone()
            })
            .collect();
        module_paths.dedup();
    }

    let overview_entities = module_paths
        .into_iter()
        .filter_map(|repo_path| {
            let file_ents = by_file.get(&repo_path)?;
            let mut symbol_names: Vec<&str> = file_ents
                .iter()
                .map(|e| e.qualified_name.as_str())
                .filter(|s| !s.is_empty())
                .take(8)
                .collect();
            symbol_names.sort_unstable();
            symbol_names.dedup();
            let doc_summary = file_ents
                .iter()
                .find_map(|e| {
                    e.doc_summary
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .map(ToOwned::to_owned);
            let sig = if symbol_names.is_empty() {
                format!("module {repo_path}")
            } else {
                format!(
                    "module {repo_path} ({} symbols): {}",
                    file_ents.len(),
                    symbol_names.join(", ")
                )
            };
            Some(EnrichmentEntityInput {
                entity_iri: module_iri(&repo_path).as_str().to_string(),
                entity_kind: "Module".to_string(),
                repo_path: repo_path.clone(),
                qualified_name: repo_path,
                signature: sig,
                interface_fingerprint: String::new(),
                doc_summary,
                outbound_resolved_relations: Vec::new(),
            })
        })
        .collect();

    EnrichmentRequest {
        existing_concepts: existing_concepts.to_vec(),
        entities: overview_entities,
    }
}

fn collect_bound_subject_entities(semantic_triples: &[Triple]) -> BTreeSet<String> {
    let subject_pred = format!("{GR_NAMESPACE}subjectEntity");
    let mut out = BTreeSet::new();
    for t in semantic_triples {
        if t.predicate.as_str() == subject_pred
            && let Term::NamedNode(o) = &t.object
        {
            out.insert(o.as_str().to_string());
        }
    }
    out
}

fn count_unbound_entities(
    entities: &[EnrichmentEntityInput],
    semantic_triples: &[Triple],
) -> usize {
    let bound_entities = collect_bound_subject_entities(semantic_triples);
    entities
        .iter()
        .filter(|e| {
            !bound_entities.contains(&e.entity_iri)
                && !bound_entities.contains(module_iri(&e.repo_path).as_str())
        })
        .count()
}

/// Groups entities by `repo_path` and packs whole files deterministically into batches of at
/// most `max_batch_size` (splitting single files larger than `max_batch_size` into chunks).
pub fn partition_enrichment_batches(
    entities: &[EnrichmentEntityInput],
    max_batch_size: usize,
) -> Vec<Vec<EnrichmentEntityInput>> {
    if entities.is_empty() {
        return Vec::new();
    }
    let limit = max_batch_size.max(1);
    let mut by_file: BTreeMap<String, Vec<EnrichmentEntityInput>> = BTreeMap::new();
    for entity in entities {
        by_file
            .entry(entity.repo_path.clone())
            .or_default()
            .push(entity.clone());
    }

    let mut batches: Vec<Vec<EnrichmentEntityInput>> = Vec::new();
    let mut current: Vec<EnrichmentEntityInput> = Vec::new();
    for (_, mut file_entities) in by_file {
        file_entities.sort_by(|a, b| a.entity_iri.cmp(&b.entity_iri));
        if file_entities.len() > limit {
            if !current.is_empty() {
                batches.push(std::mem::take(&mut current));
            }
            for chunk in file_entities.chunks(limit) {
                batches.push(chunk.to_vec());
            }
            continue;
        }
        if !current.is_empty() && current.len() + file_entities.len() > limit {
            batches.push(std::mem::take(&mut current));
        }
        current.extend(file_entities);
    }
    if !current.is_empty() {
        batches.push(current);
    }
    batches
}

fn collect_entity_curated_drift_sets(
    semantic_triples: &[Triple],
) -> (BTreeSet<String>, BTreeSet<String>) {
    let curation_state_pred = format!("{GR_NAMESPACE}curationState");
    let drift_state_pred = format!("{GR_NAMESPACE}driftState");
    let subject_entity_pred = format!("{GR_NAMESPACE}subjectEntity");

    let mut binding_curation: BTreeMap<String, CurationState> = BTreeMap::new();
    let mut binding_drift: BTreeMap<String, DriftState> = BTreeMap::new();
    let mut binding_subject: BTreeMap<String, String> = BTreeMap::new();

    for t in semantic_triples {
        let NamedOrBlankNode::NamedNode(s) = &t.subject else {
            continue;
        };
        let p = t.predicate.as_str();
        if p == curation_state_pred {
            if let Term::Literal(lit) = &t.object
                && let Some(state) = CurationState::parse(lit.value())
            {
                binding_curation
                    .entry(s.as_str().to_string())
                    .and_modify(|cur| {
                        if state == CurationState::Curated {
                            *cur = state;
                        }
                    })
                    .or_insert(state);
            }
        } else if p == drift_state_pred {
            if let Term::Literal(lit) = &t.object
                && let Some(drift) = DriftState::parse(lit.value())
            {
                binding_drift.insert(s.as_str().to_string(), drift);
            }
        } else if p == subject_entity_pred
            && let Term::NamedNode(o) = &t.object
        {
            binding_subject.insert(s.as_str().to_string(), o.as_str().to_string());
        }
    }

    let mut verified_curated_entities = BTreeSet::new();
    let mut drifted_curated_entities = BTreeSet::new();
    for (b_iri, state) in &binding_curation {
        if *state == CurationState::Curated
            && let Some(ent_iri) = binding_subject.get(b_iri)
        {
            if binding_drift.get(b_iri).copied() == Some(DriftState::Drifted) {
                drifted_curated_entities.insert(ent_iri.clone());
            } else {
                verified_curated_entities.insert(ent_iri.clone());
            }
        }
    }
    (verified_curated_entities, drifted_curated_entities)
}

fn collect_drifted_subject_entities(semantic_triples: &[Triple]) -> BTreeSet<String> {
    let subject_pred = format!("{GR_NAMESPACE}subjectEntity");
    let drift_pred = format!("{GR_NAMESPACE}driftState");

    let mut subj_by_binding: BTreeMap<String, String> = BTreeMap::new();
    let mut drifted_bindings: BTreeSet<String> = BTreeSet::new();

    for t in semantic_triples {
        let NamedOrBlankNode::NamedNode(s) = &t.subject else {
            continue;
        };
        if t.predicate.as_str() == subject_pred {
            if let Term::NamedNode(o) = &t.object {
                subj_by_binding.insert(s.as_str().to_string(), o.as_str().to_string());
            }
        } else if t.predicate.as_str() == drift_pred
            && let Term::Literal(lit) = &t.object
            && lit.value() == "drifted"
        {
            drifted_bindings.insert(s.as_str().to_string());
        }
    }

    drifted_bindings
        .into_iter()
        .filter_map(|b| subj_by_binding.remove(&b))
        .collect()
}

fn parse_actual_enrichment_entities(
    actual_triples: &[Triple],
) -> (
    Vec<EnrichmentEntityInput>,
    BTreeMap<String, String>,
    BTreeSet<String>,
) {
    let code_entity_cls = format!("{GR_NAMESPACE}CodeEntity");
    let module_cls = format!("{GR_NAMESPACE}Module");
    let type_cls = format!("{GR_NAMESPACE}TypeDefinition");
    let callable_cls = format!("{GR_NAMESPACE}Callable");
    let endpoint_cls = format!("{GR_NAMESPACE}Endpoint");
    let datastore_cls = format!("{GR_NAMESPACE}DataStore");
    let structural_rel_cls = format!("{GR_NAMESPACE}StructuralRelation");

    let repo_path_pred = format!("{GR_NAMESPACE}repoPath");
    let qualified_name_pred = format!("{GR_NAMESPACE}qualifiedName");
    let signature_pred = format!("{GR_NAMESPACE}signature");
    let doc_summary_pred = format!("{GR_NAMESPACE}docSummary");
    let fp_pred = format!("{GR_NAMESPACE}interfaceFingerprint");
    let is_test_pred = format!("{GR_NAMESPACE}isTestEntity");
    let rel_source_pred = format!("{GR_NAMESPACE}relationSource");
    let rel_target_pred = format!("{GR_NAMESPACE}relationTarget");
    let rel_kind_pred = format!("{GR_NAMESPACE}relationKind");
    let res_conf_pred = format!("{GR_NAMESPACE}resolutionConfidence");

    #[derive(Default)]
    struct RawEnt {
        is_code_entity: bool,
        is_test_entity: bool,
        types: BTreeSet<String>,
        repo_path: String,
        qualified_name: String,
        signature: String,
        doc_summary: Option<String>,
        fp: String,
    }

    #[derive(Default)]
    struct RawRel {
        is_rel: bool,
        src: Option<String>,
        dst: Option<String>,
        kind: Option<String>,
        conf: Option<String>,
    }

    let mut ents: BTreeMap<String, RawEnt> = BTreeMap::new();
    let mut rels: BTreeMap<String, RawRel> = BTreeMap::new();

    for t in actual_triples {
        let NamedOrBlankNode::NamedNode(subj) = &t.subject else {
            continue;
        };
        let s = subj.as_str().to_string();
        let p = t.predicate.as_str();
        if p == RDF_TYPE_IRI {
            if let Term::NamedNode(obj) = &t.object {
                let o = obj.as_str();
                if o == structural_rel_cls {
                    rels.entry(s).or_default().is_rel = true;
                } else {
                    let e = ents.entry(s).or_default();
                    if o == code_entity_cls {
                        e.is_code_entity = true;
                    }
                    e.types.insert(o.to_string());
                }
            }
        } else if p == repo_path_pred {
            if let Term::Literal(lit) = &t.object {
                ents.entry(s).or_default().repo_path = lit.value().to_string();
            }
        } else if p == qualified_name_pred {
            if let Term::Literal(lit) = &t.object {
                ents.entry(s).or_default().qualified_name = lit.value().to_string();
            }
        } else if p == signature_pred {
            if let Term::Literal(lit) = &t.object {
                ents.entry(s).or_default().signature = lit.value().to_string();
            }
        } else if p == doc_summary_pred {
            if let Term::Literal(lit) = &t.object {
                let text = lit.value().trim();
                if !text.is_empty() {
                    ents.entry(s).or_default().doc_summary = Some(text.to_string());
                }
            }
        } else if p == fp_pred {
            if let Term::Literal(lit) = &t.object {
                ents.entry(s).or_default().fp = lit.value().to_string();
            }
        } else if p == is_test_pred {
            if let Term::Literal(lit) = &t.object {
                ents.entry(s).or_default().is_test_entity = lit.value() == "true";
            }
        } else if p == rel_source_pred {
            if let Term::NamedNode(o) = &t.object {
                rels.entry(s).or_default().src = Some(o.as_str().to_string());
            }
        } else if p == rel_target_pred {
            if let Term::NamedNode(o) = &t.object {
                rels.entry(s).or_default().dst = Some(o.as_str().to_string());
            }
        } else if p == rel_kind_pred {
            if let Term::Literal(lit) = &t.object {
                rels.entry(s).or_default().kind = Some(lit.value().to_string());
            }
        } else if p == res_conf_pred
            && let Term::Literal(lit) = &t.object
        {
            rels.entry(s).or_default().conf = Some(lit.value().to_string());
        }
    }

    let mut outbound_resolved: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in rels.values() {
        if r.is_rel
            && r.conf.as_deref() == Some("resolved")
            && let (Some(src), Some(kind), Some(dst)) = (&r.src, &r.kind, &r.dst)
        {
            outbound_resolved
                .entry(src.clone())
                .or_default()
                .push(format!("{kind}:{dst}"));
        }
    }
    for v in outbound_resolved.values_mut() {
        v.sort();
        v.dedup();
    }

    let mut all_fps = BTreeMap::new();
    let mut test_entity_iris = BTreeSet::new();
    let mut non_module_inputs = Vec::new();
    let mut module_inputs = Vec::new();
    let mut files_with_symbols = BTreeSet::new();

    for (iri, raw) in ents {
        if !raw.is_code_entity {
            continue;
        }
        all_fps.insert(iri.clone(), raw.fp.clone());
        if raw.is_test_entity {
            test_entity_iris.insert(iri.clone());
        }

        let is_module = raw.types.contains(&module_cls);
        let entity_kind = if raw.types.contains(&endpoint_cls) {
            "Endpoint"
        } else if raw.types.contains(&callable_cls) {
            "Callable"
        } else if raw.types.contains(&type_cls) {
            "TypeDefinition"
        } else if raw.types.contains(&datastore_cls) {
            "DataStore"
        } else if is_module {
            "Module"
        } else {
            "CodeEntity"
        }
        .to_string();

        let outbound_rels = outbound_resolved.remove(&iri).unwrap_or_default();
        let input = EnrichmentEntityInput {
            entity_iri: iri,
            entity_kind,
            repo_path: raw.repo_path.clone(),
            qualified_name: raw.qualified_name,
            signature: raw.signature,
            interface_fingerprint: raw.fp,
            doc_summary: raw.doc_summary,
            outbound_resolved_relations: outbound_rels,
        };

        if is_module {
            module_inputs.push(input);
        } else {
            files_with_symbols.insert(raw.repo_path);
            non_module_inputs.push(input);
        }
    }

    for item in module_inputs {
        if !files_with_symbols.contains(&item.repo_path) {
            non_module_inputs.push(item);
        }
    }

    non_module_inputs.sort_by(|a, b| a.entity_iri.cmp(&b.entity_iri));
    (non_module_inputs, all_fps, test_entity_iris)
}

fn validate_enrichment_response(
    provider_name: &str,
    all_actual_fingerprints: &BTreeMap<String, String>,
    existing_concepts: &[ExistingDomainConcept],
    response: &EnrichmentResponse,
) -> Result<(), LlmProviderError> {
    let mut valid_concept_iris: BTreeSet<String> = existing_concepts
        .iter()
        .map(|c| c.concept_iri.clone())
        .collect();

    for concept in &response.proposed_concepts {
        if concept.slug.trim().is_empty() || concept.pref_label.trim().is_empty() {
            return Err(LlmProviderError::InvalidOutput {
                provider: provider_name.to_string(),
                message: "proposed DomainConcept must have non-empty `slug` and `pref_label`"
                    .to_string(),
            });
        }
        let iri = normalize_concept_ref(&concept.slug);
        valid_concept_iris.insert(iri.as_str().to_string());
    }

    for binding in &response.proposed_bindings {
        let subj = binding.subject_entity_iri.trim();
        if subj.is_empty() || !all_actual_fingerprints.contains_key(subj) {
            return Err(LlmProviderError::InvalidOutput {
                provider: provider_name.to_string(),
                message: format!(
                    "proposed SemanticBinding references unknown CodeEntity IRI '{subj}' not present in graph:actual"
                ),
            });
        }
        if binding.concept_slug.trim().is_empty() {
            return Err(LlmProviderError::InvalidOutput {
                provider: provider_name.to_string(),
                message: format!("proposed SemanticBinding for '{subj}' has empty `concept_slug`"),
            });
        }
        let concept_iri = normalize_concept_ref(&binding.concept_slug);
        if !valid_concept_iris.contains(concept_iri.as_str()) {
            return Err(LlmProviderError::InvalidOutput {
                provider: provider_name.to_string(),
                message: format!(
                    "proposed SemanticBinding for '{subj}' references unknown concept '{}' (not in vocabulary.ttl or proposed_concepts)",
                    binding.concept_slug
                ),
            });
        }
    }

    Ok(())
}

fn validate_concept_proposals(
    provider_name: &str,
    proposed_concepts: &[DomainConceptProposal],
) -> Result<(), LlmProviderError> {
    for concept in proposed_concepts {
        if concept.slug.trim().is_empty() || concept.pref_label.trim().is_empty() {
            return Err(LlmProviderError::InvalidOutput {
                provider: provider_name.to_string(),
                message: "proposed DomainConcept must have non-empty `slug` and `pref_label`"
                    .to_string(),
            });
        }
    }
    Ok(())
}

fn sanitize_batch_response(
    provider_name: &str,
    all_actual_fingerprints: &BTreeMap<String, String>,
    existing_concepts: &[ExistingDomainConcept],
    response: &mut EnrichmentResponse,
) -> Result<usize, LlmProviderError> {
    validate_concept_proposals(provider_name, &response.proposed_concepts)?;
    let mut valid_concept_iris: BTreeSet<String> = existing_concepts
        .iter()
        .map(|c| c.concept_iri.clone())
        .collect();
    for concept in &response.proposed_concepts {
        valid_concept_iris.insert(normalize_concept_ref(&concept.slug).as_str().to_string());
    }

    let before = response.proposed_bindings.len();
    response.proposed_bindings.retain(|binding| {
        let subj = binding.subject_entity_iri.trim();
        let slug = binding.concept_slug.trim();
        if subj.is_empty() || !all_actual_fingerprints.contains_key(subj) || slug.is_empty() {
            return false;
        }
        let concept_iri = normalize_concept_ref(slug);
        valid_concept_iris.contains(concept_iri.as_str())
    });
    let dropped = before.saturating_sub(response.proposed_bindings.len());
    if before > 0 && response.proposed_bindings.is_empty() {
        return Err(LlmProviderError::InvalidOutput {
            provider: provider_name.to_string(),
            message: format!(
                "all {before} proposed SemanticBinding(s) in batch referenced unknown CodeEntity IRIs or unknown DomainConcepts"
            ),
        });
    }
    Ok(dropped)
}

#[doc(hidden)]
pub struct AppliedTriplesOutcome {
    pub vocab_triples: Vec<Triple>,
    pub semantic_triples: Vec<Triple>,
    pub concepts_written: usize,
    pub bindings_written: usize,
    pub skipped_curated_concepts: usize,
    pub skipped_curated_bindings: usize,
}

#[doc(hidden)]
pub fn apply_inferred_proposals_to_triples(
    vocab_triples: &[Triple],
    semantic_triples: &[Triple],
    all_actual_fingerprints: &BTreeMap<String, String>,
    proposed_concepts: &[DomainConceptProposal],
    proposed_bindings: &[SemanticBindingProposal],
    attributed_to: &NamedNode,
) -> AppliedTriplesOutcome {
    apply_inferred_proposals_to_triples_with_options(
        vocab_triples,
        semantic_triples,
        all_actual_fingerprints,
        proposed_concepts,
        proposed_bindings,
        attributed_to,
        false,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn apply_inferred_proposals_to_triples_with_options(
    vocab_triples: &[Triple],
    semantic_triples: &[Triple],
    all_actual_fingerprints: &BTreeMap<String, String>,
    proposed_concepts: &[DomainConceptProposal],
    proposed_bindings: &[SemanticBindingProposal],
    attributed_to: &NamedNode,
    preserve_existing_inferred_concepts: bool,
    allow_drifted_curated_refresh: bool,
) -> AppliedTriplesOutcome {
    let curation_state_pred = format!("{GR_NAMESPACE}curationState");
    let drift_state_pred = format!("{GR_NAMESPACE}driftState");
    let subject_entity_pred = format!("{GR_NAMESPACE}subjectEntity");
    let bound_concept_pred = format!("{GR_NAMESPACE}boundConcept");
    let impl_concept_pred = format!("{GR_NAMESPACE}implementsConcept");

    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
    let skos_concept = NamedNode::new_unchecked(format!("{SKOS_NAMESPACE}Concept"));
    let skos_pref_label = NamedNode::new_unchecked(format!("{SKOS_NAMESPACE}prefLabel"));
    let skos_alt_label = NamedNode::new_unchecked(format!("{SKOS_NAMESPACE}altLabel"));
    let skos_broader = NamedNode::new_unchecked(format!("{SKOS_NAMESPACE}broader"));
    let skos_definition = NamedNode::new_unchecked(format!("{SKOS_NAMESPACE}definition"));
    let prov_attributed = NamedNode::new_unchecked(format!("{PROV_NAMESPACE}wasAttributedTo"));
    let prov_generated_at = NamedNode::new_unchecked(format!("{PROV_NAMESPACE}generatedAtTime"));
    let rdfs_comment = NamedNode::new_unchecked(format!("{RDFS_NAMESPACE}comment"));

    let p_curation_state = gr_node("curationState");
    let p_drift_state = gr_node("driftState");
    let p_interface_fp = gr_node("interfaceFingerprint");
    let p_subject_entity = gr_node("subjectEntity");
    let p_bound_concept = gr_node("boundConcept");
    let p_impl_concept = gr_node("implementsConcept");
    let cls_sem_binding = gr_node("SemanticBinding");

    let now_lit = current_utc_xsd_datetime();

    // 1. Identify existing DomainConcept curation states in `vocabulary.ttl`.
    let mut concept_curation: BTreeMap<String, CurationState> = BTreeMap::new();
    for t in vocab_triples {
        if t.predicate.as_str() == curation_state_pred
            && let (NamedOrBlankNode::NamedNode(s), Term::Literal(lit)) = (&t.subject, &t.object)
            && let Some(state) = CurationState::parse(lit.value())
        {
            concept_curation
                .entry(s.as_str().to_string())
                .and_modify(|cur| {
                    if state == CurationState::Curated {
                        *cur = state;
                    }
                })
                .or_insert(state);
        }
    }

    let mut replaced_inferred_concepts: BTreeSet<String> = BTreeSet::new();
    let mut new_concept_triples: Vec<Triple> = Vec::new();
    let mut concepts_written = 0usize;
    let mut skipped_curated_concepts = 0usize;

    for proposal in proposed_concepts {
        let concept_node = normalize_concept_ref(&proposal.slug);
        let existing_state = concept_curation.get(concept_node.as_str()).copied();
        if !can_automation_modify_concept(existing_state) {
            skipped_curated_concepts += 1;
            continue;
        }
        if preserve_existing_inferred_concepts && existing_state.is_some() {
            continue;
        }
        replaced_inferred_concepts.insert(concept_node.as_str().to_string());
        concepts_written += 1;

        new_concept_triples.push(Triple::new(
            concept_node.clone(),
            rdf_type.clone(),
            skos_concept.clone(),
        ));
        new_concept_triples.push(Triple::new(
            concept_node.clone(),
            skos_pref_label.clone(),
            Literal::new_simple_literal(proposal.pref_label.trim()),
        ));
        for alt in &proposal.alt_labels {
            let trimmed = alt.trim();
            if !trimmed.is_empty() && trimmed != proposal.pref_label.trim() {
                new_concept_triples.push(Triple::new(
                    concept_node.clone(),
                    skos_alt_label.clone(),
                    Literal::new_simple_literal(trimmed),
                ));
            }
        }
        for broader_slug in &proposal.broader_slugs {
            let trimmed = broader_slug.trim();
            if !trimmed.is_empty() {
                let broader_node = normalize_concept_ref(trimmed);
                if broader_node != concept_node {
                    new_concept_triples.push(Triple::new(
                        concept_node.clone(),
                        skos_broader.clone(),
                        broader_node,
                    ));
                }
            }
        }
        if let Some(ref def) = proposal.definition {
            let trimmed = def.trim();
            if !trimmed.is_empty() {
                new_concept_triples.push(Triple::new(
                    concept_node.clone(),
                    skos_definition.clone(),
                    Literal::new_simple_literal(trimmed),
                ));
            }
        }
        new_concept_triples.push(Triple::new(
            concept_node.clone(),
            p_curation_state.clone(),
            Literal::new_simple_literal("inferred"),
        ));
        new_concept_triples.push(Triple::new(
            concept_node.clone(),
            prov_attributed.clone(),
            attributed_to.clone(),
        ));
        new_concept_triples.push(Triple::new(
            concept_node,
            prov_generated_at.clone(),
            now_lit.clone(),
        ));
    }

    let mut out_vocab: Vec<Triple> = vocab_triples
        .iter()
        .filter(|t| match &t.subject {
            NamedOrBlankNode::NamedNode(s) => !replaced_inferred_concepts.contains(s.as_str()),
            NamedOrBlankNode::BlankNode(_) => false,
        })
        .cloned()
        .collect();
    out_vocab.extend(new_concept_triples);
    out_vocab.sort_by(cmp_triples);
    out_vocab.dedup();

    // 2. Identify all `"curated"` SemanticBindings (verified vs drifted) and the `CodeEntity` IRIs they protect.
    let mut binding_curation: BTreeMap<String, CurationState> = BTreeMap::new();
    let mut binding_drift: BTreeMap<String, DriftState> = BTreeMap::new();
    let mut binding_subject: BTreeMap<String, String> = BTreeMap::new();
    let mut binding_concept: BTreeMap<String, String> = BTreeMap::new();

    for t in semantic_triples {
        let NamedOrBlankNode::NamedNode(s) = &t.subject else {
            continue;
        };
        let p = t.predicate.as_str();
        if p == curation_state_pred {
            if let Term::Literal(lit) = &t.object
                && let Some(state) = CurationState::parse(lit.value())
            {
                binding_curation
                    .entry(s.as_str().to_string())
                    .and_modify(|cur| {
                        if state == CurationState::Curated {
                            *cur = state;
                        }
                    })
                    .or_insert(state);
            }
        } else if p == drift_state_pred {
            if let Term::Literal(lit) = &t.object
                && let Some(drift) = DriftState::parse(lit.value())
            {
                binding_drift.insert(s.as_str().to_string(), drift);
            }
        } else if p == subject_entity_pred {
            if let Term::NamedNode(o) = &t.object {
                binding_subject.insert(s.as_str().to_string(), o.as_str().to_string());
            }
        } else if p == bound_concept_pred
            && let Term::NamedNode(o) = &t.object
        {
            binding_concept.insert(s.as_str().to_string(), o.as_str().to_string());
        }
    }

    let mut verified_curated_entities: BTreeSet<String> = BTreeSet::new();
    let mut drifted_curated_entities: BTreeSet<String> = BTreeSet::new();
    for (b_iri, state) in &binding_curation {
        if *state == CurationState::Curated
            && let Some(ent_iri) = binding_subject.get(b_iri)
        {
            if binding_drift.get(b_iri).copied() == Some(DriftState::Drifted) {
                drifted_curated_entities.insert(ent_iri.clone());
            } else {
                verified_curated_entities.insert(ent_iri.clone());
            }
        }
    }

    let mut refreshed_entities: BTreeSet<String> = BTreeSet::new();
    let mut new_semantic_triples: Vec<Triple> = Vec::new();
    let mut bindings_written = 0usize;
    let mut skipped_curated_bindings = 0usize;

    for proposal in proposed_bindings {
        let ent_iri = proposal.subject_entity_iri.trim();
        let concept_node = normalize_concept_ref(&proposal.concept_slug);
        let binding_node = semantic_binding_iri(ent_iri, concept_node.as_str());

        if !can_enrichment_modify_binding(
            binding_curation.get(binding_node.as_str()).copied(),
            binding_drift.get(binding_node.as_str()).copied(),
            verified_curated_entities.contains(ent_iri),
            drifted_curated_entities.contains(ent_iri),
            allow_drifted_curated_refresh,
        ) {
            skipped_curated_bindings += 1;
            continue;
        }

        let Some(fp) = all_actual_fingerprints.get(ent_iri) else {
            continue;
        };
        let Ok(ent_node) = NamedNode::new(ent_iri.to_string()) else {
            continue;
        };

        refreshed_entities.insert(ent_iri.to_string());
        bindings_written += 1;

        new_semantic_triples.push(Triple::new(
            binding_node.clone(),
            rdf_type.clone(),
            cls_sem_binding.clone(),
        ));
        new_semantic_triples.push(Triple::new(
            binding_node.clone(),
            p_subject_entity.clone(),
            ent_node.clone(),
        ));
        new_semantic_triples.push(Triple::new(
            binding_node.clone(),
            p_bound_concept.clone(),
            concept_node.clone(),
        ));
        new_semantic_triples.push(Triple::new(
            binding_node.clone(),
            p_interface_fp.clone(),
            Literal::new_simple_literal(fp),
        ));
        new_semantic_triples.push(Triple::new(
            binding_node.clone(),
            p_curation_state.clone(),
            Literal::new_simple_literal("inferred"),
        ));
        new_semantic_triples.push(Triple::new(
            binding_node.clone(),
            p_drift_state.clone(),
            Literal::new_simple_literal("verified"),
        ));
        new_semantic_triples.push(Triple::new(
            binding_node.clone(),
            prov_attributed.clone(),
            attributed_to.clone(),
        ));
        new_semantic_triples.push(Triple::new(
            binding_node.clone(),
            prov_generated_at.clone(),
            now_lit.clone(),
        ));
        if let Some(ref rationale) = proposal.rationale {
            let trimmed = rationale.trim();
            if !trimmed.is_empty() {
                new_semantic_triples.push(Triple::new(
                    binding_node,
                    rdfs_comment.clone(),
                    Literal::new_simple_literal(trimmed),
                ));
            }
        }
        new_semantic_triples.push(Triple::new(ent_node, p_impl_concept.clone(), concept_node));
    }

    // Remove previous `"inferred"` bindings (and, when explicitly authorized, replaced `"curated"` + `"drifted"`
    // bindings) along with their `gr:implementsConcept` triples for entities that just received updated
    // `"inferred"` bindings in this run, strictly preserving all `"verified"` `"curated"` bindings.
    let mut obsolete_inferred_bindings: BTreeSet<String> = BTreeSet::new();
    let mut obsolete_impl_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    for (b_iri, ent_iri) in &binding_subject {
        if refreshed_entities.contains(ent_iri)
            && can_enrichment_modify_binding(
                binding_curation.get(b_iri).copied(),
                binding_drift.get(b_iri).copied(),
                verified_curated_entities.contains(ent_iri),
                drifted_curated_entities.contains(ent_iri),
                allow_drifted_curated_refresh,
            )
        {
            obsolete_inferred_bindings.insert(b_iri.clone());
            if let Some(c_iri) = binding_concept.get(b_iri) {
                obsolete_impl_pairs.insert((ent_iri.clone(), c_iri.clone()));
            }
        }
    }

    let mut out_semantic: Vec<Triple> = semantic_triples
        .iter()
        .filter(|t| {
            let NamedOrBlankNode::NamedNode(s) = &t.subject else {
                return false;
            };
            if obsolete_inferred_bindings.contains(s.as_str()) {
                return false;
            }
            if t.predicate.as_str() == impl_concept_pred
                && let Term::NamedNode(o) = &t.object
                && obsolete_impl_pairs.contains(&(s.as_str().to_string(), o.as_str().to_string()))
            {
                return false;
            }
            true
        })
        .cloned()
        .collect();
    out_semantic.extend(new_semantic_triples);
    out_semantic.sort_by(cmp_triples);
    out_semantic.dedup();

    AppliedTriplesOutcome {
        vocab_triples: out_vocab,
        semantic_triples: out_semantic,
        concepts_written,
        bindings_written,
        skipped_curated_concepts,
        skipped_curated_bindings,
    }
}

pub fn normalize_concept_ref(slug_or_iri: &str) -> NamedNode {
    let trimmed = slug_or_iri.trim();
    if trimmed.starts_with("urn:grafr:concept:")
        && let Ok(node) = NamedNode::new(trimmed.to_string())
    {
        return node;
    }
    domain_concept_iri(trimmed)
}
