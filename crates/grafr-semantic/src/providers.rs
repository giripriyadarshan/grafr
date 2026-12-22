//! Concrete BYOK (`OpenAI`, `Anthropic`, `Gemini`) and zero-credential local `Ollama`
//! `LlmProvider` adapters, structured-output JSON schema, and upfront token/cost estimators.

use std::path::Path;
use std::time::Duration;

use grafr_core::adapters::{
    BoxFuture, DomainConceptProposal, EnrichmentRequest, EnrichmentResponse, GRAFR_KEYRING_SERVICE,
    LlmProvider, LlmProviderError, SecretStore, SemanticBindingProposal, TokenUsage,
    provider_env_var_name,
};
use grafr_kernel::enrichment_guard::{EnrichmentProviderKind, EnrichmentSurface};
use serde::{Deserialize, Serialize};

pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com";
pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";
pub const DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434";

const HTTP_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, Deserialize, Serialize)]
struct StructuredPayload {
    #[serde(default)]
    proposed_concepts: Vec<DomainConceptProposal>,
    #[serde(default)]
    proposed_bindings: Vec<SemanticBindingProposal>,
}

/// Estimates input and output tokens for an `EnrichmentRequest` deterministically prior to any API call.
pub fn estimate_request_tokens(request: &EnrichmentRequest) -> TokenUsage {
    let system_prompt = enrichment_system_prompt();
    let user_prompt = enrichment_user_prompt(request);
    let schema_chars = enrichment_json_schema().to_string().len();

    let total_input_chars = system_prompt.len() + user_prompt.len() + schema_chars;
    let input_tokens = ((total_input_chars as u64).div_ceil(4)).max(1);
    let entity_count = request.entities.len() as u64;
    let output_tokens = if entity_count == 0 {
        32
    } else {
        64 + entity_count * 55
    };

    TokenUsage {
        input_tokens,
        output_tokens,
    }
}

/// Computes an upfront USD cost estimate for a given provider, model, and estimated `TokenUsage`.
///
/// Local `ollama` (and offline test fakes) incur `$0.00`. External BYOK providers use conservative
/// published per-1M-token rates so developers get deterministic spend visibility before invoking an API.
pub fn estimate_cost_usd(provider: &str, model: &str, usage: TokenUsage) -> f64 {
    let prov = provider.trim().to_ascii_lowercase();
    let mdl = model.trim().to_ascii_lowercase();

    // Rates in USD per 1,000,000 tokens: (input_per_1m, output_per_1m)
    let (in_rate, out_rate) = match prov.as_str() {
        "ollama" | "fake-offline" | "claude-cli" | "codex-cli" | "agy" | "agy-cli"
        | "opencode-cli" | "custom-cli" => return 0.0,
        "openai" => {
            if mdl.contains("mini") || mdl.contains("nano") {
                (0.15, 0.60)
            } else {
                (2.50, 10.00)
            }
        }
        "anthropic" => {
            if mdl.contains("haiku") {
                (0.80, 4.00)
            } else if mdl.contains("opus") {
                (15.00, 75.00)
            } else {
                (3.00, 15.00)
            }
        }
        "gemini" | "google" => {
            if mdl.contains("flash") {
                (0.15, 0.60)
            } else {
                (1.25, 5.00)
            }
        }
        _ => (1.00, 4.00),
    };

    let raw = (usage.input_tokens as f64 / 1_000_000.0) * in_rate
        + (usage.output_tokens as f64 / 1_000_000.0) * out_rate;
    // Round to 8 decimal places for stable JSON representation even on small slices.
    (raw * 100_000_000.0).round() / 100_000_000.0
}

pub fn default_model_for_provider(provider: &str) -> &'static str {
    match provider.trim().to_ascii_lowercase().as_str() {
        "openai" => "gpt-4o-mini",
        "anthropic" => "claude-sonnet-4-5",
        "gemini" | "google" => "gemini-2.5-flash",
        "claude-cli" | "codex-cli" | "agy" | "agy-cli" | "opencode-cli" | "custom-cli" => "default",
        _ => "qwen2.5-coder:7b",
    }
}

/// Resolves the effective HTTP base URL for a provider, ignoring the scaffolded Ollama default
/// (`http://127.0.0.1:11434`) when switching to an external BYOK provider unless explicitly overridden.
pub fn resolve_provider_base_url(
    provider: &str,
    explicit_override: Option<&str>,
    config_endpoint: Option<&str>,
) -> String {
    if let Some(url) = explicit_override
        && !url.trim().is_empty()
    {
        return url.trim().trim_end_matches('/').to_string();
    }
    if let Ok(env_url) = std::env::var("GRAFR_LLM_ENDPOINT")
        && !env_url.trim().is_empty()
    {
        return env_url.trim().trim_end_matches('/').to_string();
    }

    let prov = provider.trim().to_ascii_lowercase();
    if let Some(cfg_url) = config_endpoint {
        let trimmed = cfg_url.trim().trim_end_matches('/');
        if !trimmed.is_empty() && (prov == "ollama" || trimmed != DEFAULT_OLLAMA_BASE_URL) {
            return trimmed.to_string();
        }
    }

    match prov.as_str() {
        "openai" => DEFAULT_OPENAI_BASE_URL.to_string(),
        "anthropic" => DEFAULT_ANTHROPIC_BASE_URL.to_string(),
        "gemini" | "google" => DEFAULT_GEMINI_BASE_URL.to_string(),
        _ => DEFAULT_OLLAMA_BASE_URL.to_string(),
    }
}

/// Builds a concrete `LlmProvider` for live execution, validating that credentials exist for
/// external BYOK providers (`OpenAI`, `Anthropic`, `Gemini`) via `secret_store` while requiring
/// zero credentials for local `Ollama`. Defaults to [`EnrichmentSurface::HttpApi`] (fail-closed)
/// so CLI-agent subprocess adapters are rejected here.
pub fn build_live_llm_provider(
    provider: &str,
    model: &str,
    base_url: String,
    secret_store: &dyn SecretStore,
) -> Result<Box<dyn LlmProvider>, LlmProviderError> {
    build_live_llm_provider_for_surface(
        EnrichmentSurface::HttpApi,
        provider,
        model,
        base_url,
        None,
        Path::new("."),
        secret_store,
    )
}

/// Builds a concrete `LlmProvider` for live execution on an explicit [`EnrichmentSurface`].
///
/// Defense in depth: even direct calls cannot construct any CLI-agent subprocess provider unless
/// `surface == EnrichmentSurface::Cli`.
pub fn build_live_llm_provider_for_surface(
    surface: EnrichmentSurface,
    provider: &str,
    model: &str,
    base_url: String,
    cli_command: Option<&str>,
    worktree_root: &Path,
    secret_store: &dyn SecretStore,
) -> Result<Box<dyn LlmProvider>, LlmProviderError> {
    let prov = provider.trim().to_ascii_lowercase();
    if let Some(kind) = EnrichmentProviderKind::parse(&prov)
        && kind.is_cli_agent()
    {
        if surface != EnrichmentSurface::Cli {
            return Err(LlmProviderError::Forbidden {
                provider: kind.as_str().to_string(),
                message: format!(
                    "CLI-agent enrichment provider '{}' is CLI-only for security reasons",
                    kind.as_str()
                ),
            });
        }
        return crate::cli_providers::build_cli_llm_provider(
            kind,
            model,
            cli_command,
            worktree_root,
        );
    }

    let client = build_http_client(&prov)?;

    if prov == "ollama" {
        return Ok(Box::new(OllamaProvider {
            model: model.to_string(),
            base_url,
            client,
        }));
    }

    let credential = secret_store
        .get_secret(GRAFR_KEYRING_SERVICE, &prov)
        .map_err(|err| LlmProviderError::Transport {
            provider: prov.clone(),
            message: err.to_string(),
        })?;

    let Some(api_key) = credential.filter(|s| !s.trim().is_empty()) else {
        let env_hint = provider_env_var_name(&prov).unwrap_or("API key");
        return Err(LlmProviderError::MissingCredentials {
            provider: format!("{prov} (set {env_hint} or store in OS keyring)"),
        });
    };

    match prov.as_str() {
        "openai" => Ok(Box::new(OpenAiProvider {
            model: model.to_string(),
            base_url,
            api_key,
            client,
        })),
        "anthropic" => Ok(Box::new(AnthropicProvider {
            model: model.to_string(),
            base_url,
            api_key,
            client,
        })),
        "gemini" | "google" => Ok(Box::new(GeminiProvider {
            model: model.to_string(),
            base_url,
            api_key,
            client,
        })),
        other => Err(LlmProviderError::Transport {
            provider: other.to_string(),
            message: format!(
                "unsupported LLM provider '{other}'; expected one of: ollama, openai, anthropic, gemini, claude-cli, codex-cli, agy, opencode-cli, custom-cli"
            ),
        }),
    }
}

fn build_http_client(provider: &str) -> Result<reqwest::Client, LlmProviderError> {
    reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|err| LlmProviderError::Transport {
            provider: provider.to_string(),
            message: err.to_string(),
        })
}

pub fn enrichment_system_prompt() -> &'static str {
    "You are Grafr's governed Tier-3 domain semantic analyzer. \
     Map repository Code Entities to business SKOS Domain Concepts. \
     CRITICAL RULES: \
     1. Never invent structural OWL/RDFS metamodel classes; only induce business SKOS Domain Concepts and Semantic Bindings. \
     2. Never wrap the entire repository under one single umbrella root concept; induce 4–10 distinct top-level business capability areas (with focused Level-2 sub-capabilities via `broader_slugs`). \
     3. Always reuse slugs from `existing_concepts` (the suffix after `urn:grafr:concept:`) whenever an existing Domain Concept fits, before proposing any new concept; do not rename or reparent existing concepts. \
     4. Prefer file/module coherence: assign all symbols in the same file to a single primary `DomainConcept` unless the file genuinely hosts multiple distinct user-facing endpoints or workflows (do not split shared type or config files across many concepts). \
     5. Write crisp, jargon-free plain-English `definition`s for each `DomainConcept` that a non-technical project manager can immediately understand. \
     6. Write plain-English `rationale`s on each `SemanticBinding` describing the concrete business responsibility of that specific entity (do not merely repeat the concept label). \
     7. Ground your definitions and rationales in each entity's `doc_summary` (when present) together with its signature and resolved relations. \
     8. Emit a `SemanticBinding` for every `CodeEntity` in `entities`; do not skip or omit any entity. \
     9. Return strictly valid JSON matching the requested structured output schema with `proposed_concepts` and `proposed_bindings`."
}

pub fn enrichment_user_prompt(request: &EnrichmentRequest) -> String {
    serde_json::to_string_pretty(request).unwrap_or_else(|_| "{}".to_string())
}

pub fn enrichment_json_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["proposed_concepts", "proposed_bindings"],
        "properties": {
            "proposed_concepts": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["slug", "pref_label", "alt_labels", "broader_slugs", "definition"],
                    "properties": {
                        "slug": { "type": "string" },
                        "pref_label": { "type": "string" },
                        "alt_labels": { "type": "array", "items": { "type": "string" } },
                        "broader_slugs": { "type": "array", "items": { "type": "string" } },
                        "definition": { "type": ["string", "null"] }
                    }
                }
            },
            "proposed_bindings": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["subject_entity_iri", "concept_slug", "rationale"],
                    "properties": {
                        "subject_entity_iri": { "type": "string" },
                        "concept_slug": { "type": "string" },
                        "rationale": { "type": ["string", "null"] }
                    }
                }
            }
        }
    })
}

pub(crate) fn parse_structured_json(
    provider: &str,
    raw_json: &str,
    usage: TokenUsage,
) -> Result<EnrichmentResponse, LlmProviderError> {
    let trimmed = strip_markdown_code_fence(raw_json);
    let parsed: StructuredPayload =
        serde_json::from_str(trimmed).map_err(|err| LlmProviderError::InvalidOutput {
            provider: provider.to_string(),
            message: format!("failed to parse structured JSON payload: {err}"),
        })?;
    Ok(EnrichmentResponse {
        proposed_concepts: parsed.proposed_concepts,
        proposed_bindings: parsed.proposed_bindings,
        usage,
    })
}

pub(crate) fn strip_markdown_code_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```json")
        && let Some(inner) = rest.strip_suffix("```")
    {
        return inner.trim();
    }
    if let Some(rest) = trimmed.strip_prefix("```")
        && let Some(inner) = rest.strip_suffix("```")
    {
        return inner.trim();
    }
    trimmed
}

/// Zero-credential local Ollama provider (`/api/chat` with structured JSON schema `format`).
pub struct OllamaProvider {
    model: String,
    base_url: String,
    client: reqwest::Client,
}

impl OllamaProvider {
    pub fn new(
        model: impl Into<String>,
        base_url: impl Into<String>,
    ) -> Result<Self, LlmProviderError> {
        Ok(Self {
            model: model.into(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            client: build_http_client("ollama")?,
        })
    }
}

impl LlmProvider for OllamaProvider {
    fn provider_name(&self) -> &str {
        "ollama"
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn estimate_tokens(&self, request: &EnrichmentRequest) -> TokenUsage {
        estimate_request_tokens(request)
    }

    fn induce_domain_semantics<'a>(
        &'a self,
        request: &'a EnrichmentRequest,
    ) -> BoxFuture<'a, Result<EnrichmentResponse, LlmProviderError>> {
        Box::pin(async move {
            let estimated = self.estimate_tokens(request);
            let url = format!("{}/api/chat", self.base_url);
            let body = serde_json::json!({
                "model": self.model,
                "stream": false,
                "format": enrichment_json_schema(),
                "messages": [
                    { "role": "system", "content": enrichment_system_prompt() },
                    { "role": "user", "content": enrichment_user_prompt(request) }
                ]
            });

            let resp = self
                .client
                .post(&url)
                .json(&body)
                .send()
                .await
                .map_err(|err| LlmProviderError::Transport {
                    provider: "ollama".to_string(),
                    message: err.to_string(),
                })?;

            let status = resp.status();
            let resp_json: serde_json::Value =
                resp.json()
                    .await
                    .map_err(|err| LlmProviderError::Transport {
                        provider: "ollama".to_string(),
                        message: format!("HTTP {status}: {err}"),
                    })?;

            if !status.is_success() {
                return Err(LlmProviderError::Transport {
                    provider: "ollama".to_string(),
                    message: format!("HTTP {status}: {resp_json}"),
                });
            }

            let content = resp_json["message"]["content"].as_str().ok_or_else(|| {
                LlmProviderError::InvalidOutput {
                    provider: "ollama".to_string(),
                    message: "missing `message.content` in Ollama response".to_string(),
                }
            })?;

            let usage = TokenUsage {
                input_tokens: resp_json["prompt_eval_count"]
                    .as_u64()
                    .unwrap_or(estimated.input_tokens),
                output_tokens: resp_json["eval_count"]
                    .as_u64()
                    .unwrap_or(estimated.output_tokens),
            };

            parse_structured_json("ollama", content, usage)
        })
    }
}

/// BYOK OpenAI provider (`/v1/chat/completions` with strict `json_schema` `response_format`).
pub struct OpenAiProvider {
    model: String,
    base_url: String,
    api_key: String,
    client: reqwest::Client,
}

impl LlmProvider for OpenAiProvider {
    fn provider_name(&self) -> &str {
        "openai"
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn estimate_tokens(&self, request: &EnrichmentRequest) -> TokenUsage {
        estimate_request_tokens(request)
    }

    fn induce_domain_semantics<'a>(
        &'a self,
        request: &'a EnrichmentRequest,
    ) -> BoxFuture<'a, Result<EnrichmentResponse, LlmProviderError>> {
        Box::pin(async move {
            let estimated = self.estimate_tokens(request);
            let root = self.base_url.trim_end_matches("/v1");
            let url = format!("{root}/v1/chat/completions");
            let body = serde_json::json!({
                "model": self.model,
                "messages": [
                    { "role": "system", "content": enrichment_system_prompt() },
                    { "role": "user", "content": enrichment_user_prompt(request) }
                ],
                "response_format": {
                    "type": "json_schema",
                    "json_schema": {
                        "name": "grafr_semantic_enrichment",
                        "strict": true,
                        "schema": enrichment_json_schema()
                    }
                }
            });

            let resp = self
                .client
                .post(&url)
                .bearer_auth(&self.api_key)
                .json(&body)
                .send()
                .await
                .map_err(|err| LlmProviderError::Transport {
                    provider: "openai".to_string(),
                    message: err.to_string(),
                })?;

            let status = resp.status();
            let resp_json: serde_json::Value =
                resp.json()
                    .await
                    .map_err(|err| LlmProviderError::Transport {
                        provider: "openai".to_string(),
                        message: format!("HTTP {status}: {err}"),
                    })?;

            if !status.is_success() {
                return Err(LlmProviderError::Transport {
                    provider: "openai".to_string(),
                    message: format!("HTTP {status}: {resp_json}"),
                });
            }

            let content = resp_json["choices"][0]["message"]["content"]
                .as_str()
                .ok_or_else(|| LlmProviderError::InvalidOutput {
                    provider: "openai".to_string(),
                    message: "missing `choices[0].message.content` in OpenAI response".to_string(),
                })?;

            let usage = TokenUsage {
                input_tokens: resp_json["usage"]["prompt_tokens"]
                    .as_u64()
                    .unwrap_or(estimated.input_tokens),
                output_tokens: resp_json["usage"]["completion_tokens"]
                    .as_u64()
                    .unwrap_or(estimated.output_tokens),
            };

            parse_structured_json("openai", content, usage)
        })
    }
}

/// BYOK Anthropic provider (`/v1/messages` with tool-schema structured output).
pub struct AnthropicProvider {
    model: String,
    base_url: String,
    api_key: String,
    client: reqwest::Client,
}

impl LlmProvider for AnthropicProvider {
    fn provider_name(&self) -> &str {
        "anthropic"
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn estimate_tokens(&self, request: &EnrichmentRequest) -> TokenUsage {
        estimate_request_tokens(request)
    }

    fn induce_domain_semantics<'a>(
        &'a self,
        request: &'a EnrichmentRequest,
    ) -> BoxFuture<'a, Result<EnrichmentResponse, LlmProviderError>> {
        Box::pin(async move {
            let estimated = self.estimate_tokens(request);
            let root = self.base_url.trim_end_matches("/v1");
            let url = format!("{root}/v1/messages");
            let body = serde_json::json!({
                "model": self.model,
                "max_tokens": 8192,
                "system": enrichment_system_prompt(),
                "messages": [
                    { "role": "user", "content": enrichment_user_prompt(request) }
                ],
                "tools": [
                    {
                        "name": "emit_enrichment",
                        "description": "Emit structured SKOS DomainConcept and SemanticBinding proposals",
                        "input_schema": enrichment_json_schema()
                    }
                ],
                "tool_choice": { "type": "tool", "name": "emit_enrichment" }
            });

            let resp = self
                .client
                .post(&url)
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", "2023-06-01")
                .json(&body)
                .send()
                .await
                .map_err(|err| LlmProviderError::Transport {
                    provider: "anthropic".to_string(),
                    message: err.to_string(),
                })?;

            let status = resp.status();
            let resp_json: serde_json::Value =
                resp.json()
                    .await
                    .map_err(|err| LlmProviderError::Transport {
                        provider: "anthropic".to_string(),
                        message: format!("HTTP {status}: {err}"),
                    })?;

            if !status.is_success() {
                return Err(LlmProviderError::Transport {
                    provider: "anthropic".to_string(),
                    message: format!("HTTP {status}: {resp_json}"),
                });
            }

            let usage = TokenUsage {
                input_tokens: resp_json["usage"]["input_tokens"]
                    .as_u64()
                    .unwrap_or(estimated.input_tokens),
                output_tokens: resp_json["usage"]["output_tokens"]
                    .as_u64()
                    .unwrap_or(estimated.output_tokens),
            };

            let blocks =
                resp_json["content"]
                    .as_array()
                    .ok_or_else(|| LlmProviderError::InvalidOutput {
                        provider: "anthropic".to_string(),
                        message: "missing `content` array in Anthropic response".to_string(),
                    })?;

            for block in blocks {
                if block["type"].as_str() == Some("tool_use") && !block["input"].is_null() {
                    let raw = serde_json::to_string(&block["input"]).unwrap_or_default();
                    return parse_structured_json("anthropic", &raw, usage);
                }
                if block["type"].as_str() == Some("text")
                    && let Some(txt) = block["text"].as_str()
                {
                    return parse_structured_json("anthropic", txt, usage);
                }
            }

            Err(LlmProviderError::InvalidOutput {
                provider: "anthropic".to_string(),
                message: "no structured tool_use or JSON text block in Anthropic response"
                    .to_string(),
            })
        })
    }
}

/// BYOK Google Gemini provider (`/v1beta/models/{model}:generateContent` with `application/json`).
pub struct GeminiProvider {
    model: String,
    base_url: String,
    api_key: String,
    client: reqwest::Client,
}

impl LlmProvider for GeminiProvider {
    fn provider_name(&self) -> &str {
        "gemini"
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn estimate_tokens(&self, request: &EnrichmentRequest) -> TokenUsage {
        estimate_request_tokens(request)
    }

    fn induce_domain_semantics<'a>(
        &'a self,
        request: &'a EnrichmentRequest,
    ) -> BoxFuture<'a, Result<EnrichmentResponse, LlmProviderError>> {
        Box::pin(async move {
            let estimated = self.estimate_tokens(request);
            let url = format!(
                "{}/v1beta/models/{}:generateContent",
                self.base_url.trim_end_matches('/'),
                self.model
            );
            let gemini_schema = serde_json::json!({
                "type": "OBJECT",
                "required": ["proposed_concepts", "proposed_bindings"],
                "properties": {
                    "proposed_concepts": {
                        "type": "ARRAY",
                        "items": {
                            "type": "OBJECT",
                            "required": ["slug", "pref_label"],
                            "properties": {
                                "slug": { "type": "STRING" },
                                "pref_label": { "type": "STRING" },
                                "alt_labels": { "type": "ARRAY", "items": { "type": "STRING" } },
                                "broader_slugs": { "type": "ARRAY", "items": { "type": "STRING" } },
                                "definition": { "type": "STRING", "nullable": true }
                            }
                        }
                    },
                    "proposed_bindings": {
                        "type": "ARRAY",
                        "items": {
                            "type": "OBJECT",
                            "required": ["subject_entity_iri", "concept_slug"],
                            "properties": {
                                "subject_entity_iri": { "type": "STRING" },
                                "concept_slug": { "type": "STRING" },
                                "rationale": { "type": "STRING", "nullable": true }
                            }
                        }
                    }
                }
            });
            let body = serde_json::json!({
                "systemInstruction": {
                    "parts": [{ "text": enrichment_system_prompt() }]
                },
                "contents": [
                    {
                        "role": "user",
                        "parts": [{ "text": enrichment_user_prompt(request) }]
                    }
                ],
                "generationConfig": {
                    "responseMimeType": "application/json",
                    "responseSchema": gemini_schema
                }
            });

            let resp = self
                .client
                .post(&url)
                .header("x-goog-api-key", &self.api_key)
                .json(&body)
                .send()
                .await
                .map_err(|err| LlmProviderError::Transport {
                    provider: "gemini".to_string(),
                    message: err.to_string(),
                })?;

            let status = resp.status();
            let resp_json: serde_json::Value =
                resp.json()
                    .await
                    .map_err(|err| LlmProviderError::Transport {
                        provider: "gemini".to_string(),
                        message: format!("HTTP {status}: {err}"),
                    })?;

            if !status.is_success() {
                return Err(LlmProviderError::Transport {
                    provider: "gemini".to_string(),
                    message: format!("HTTP {status}: {resp_json}"),
                });
            }

            let text = resp_json["candidates"][0]["content"]["parts"][0]["text"]
                .as_str()
                .ok_or_else(|| LlmProviderError::InvalidOutput {
                    provider: "gemini".to_string(),
                    message: "missing `candidates[0].content.parts[0].text` in Gemini response"
                        .to_string(),
                })?;

            let usage = TokenUsage {
                input_tokens: resp_json["usageMetadata"]["promptTokenCount"]
                    .as_u64()
                    .unwrap_or(estimated.input_tokens),
                output_tokens: resp_json["usageMetadata"]["candidatesTokenCount"]
                    .as_u64()
                    .unwrap_or(estimated.output_tokens),
            };

            parse_structured_json("gemini", text, usage)
        })
    }
}
