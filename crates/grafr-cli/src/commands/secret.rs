use std::io::{self, IsTerminal, Write};

use clap::{Args, Subcommand};
use grafr_core::adapters::{GRAFR_KEYRING_SERVICE, SecretStore, provider_env_var_name};
use grafr_kernel::enrichment_guard::EnrichmentProviderKind;
use grafr_semantic::secrets::EnvAndKeyringSecretStore;
use serde::Serialize;

const ALL_PROVIDERS: [&str; 4] = ["openai", "anthropic", "gemini", "ollama"];

#[derive(Debug, Args)]
pub struct SecretArgs {
    #[command(subcommand)]
    pub action: SecretAction,
}

#[derive(Debug, Subcommand)]
pub enum SecretAction {
    /// Store a BYOK LLM provider API key in the OS keyring (reads from stdin or prompt)
    Set {
        /// Provider name (`openai`, `anthropic`, `gemini`)
        provider: String,

        /// Emit machine-readable JSON confirmation (never includes secret material)
        #[arg(long)]
        json: bool,
    },

    /// Delete a stored BYOK LLM provider API key from the OS keyring
    Delete {
        /// Provider name (`openai`, `anthropic`, `gemini`)
        provider: String,

        /// Emit machine-readable JSON confirmation
        #[arg(long)]
        json: bool,
    },

    /// Inspect credential availability across providers (`env`, `keyring`, or `none`)
    Status {
        /// Optional provider filter (`openai`, `anthropic`, `gemini`, `ollama`, `claude-cli`, `codex-cli`, `agy`, `opencode-cli`)
        #[arg(long)]
        provider: Option<String>,

        /// Emit machine-readable JSON status (never includes secret material)
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Serialize)]
struct ProviderSecretStatus {
    provider: String,
    required: bool,
    configured: bool,
    source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    env_var: Option<&'static str>,
}

pub fn run(args: SecretArgs) -> anyhow::Result<()> {
    let store = EnvAndKeyringSecretStore::default_os();
    match args.action {
        SecretAction::Set { provider, json } => run_set(&store, &provider, json),
        SecretAction::Delete { provider, json } => run_delete(&store, &provider, json),
        SecretAction::Status { provider, json } => run_status(&store, provider.as_deref(), json),
    }
}

fn run_set<S: SecretStore>(
    store: &EnvAndKeyringSecretStore<S>,
    raw_provider: &str,
    json: bool,
) -> anyhow::Result<()> {
    let provider = normalize_mutable_provider(raw_provider)?;
    if io::stdin().is_terminal() {
        eprint!("Enter API key for {provider}: ");
        io::stderr().flush()?;
    }

    let mut raw = String::new();
    io::stdin().read_line(&mut raw)?;
    let secret = raw.trim().to_string();
    if secret.is_empty() {
        anyhow::bail!("secret input from stdin was empty; aborting without modifying OS keyring");
    }

    store.set_secret(GRAFR_KEYRING_SERVICE, provider, &secret)?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "provider": provider,
                "stored": true,
                "service": GRAFR_KEYRING_SERVICE,
            }))?
        );
    } else {
        println!("Stored credential for '{provider}' in OS keyring");
    }
    Ok(())
}

fn run_delete<S: SecretStore>(
    store: &EnvAndKeyringSecretStore<S>,
    raw_provider: &str,
    json: bool,
) -> anyhow::Result<()> {
    let provider = normalize_mutable_provider(raw_provider)?;
    store.delete_secret(GRAFR_KEYRING_SERVICE, provider)?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "provider": provider,
                "deleted": true,
                "service": GRAFR_KEYRING_SERVICE,
            }))?
        );
    } else {
        println!("Deleted credential for '{provider}' from OS keyring");
    }
    Ok(())
}

fn run_status<S: SecretStore>(
    store: &EnvAndKeyringSecretStore<S>,
    filter_provider: Option<&str>,
    json: bool,
) -> anyhow::Result<()> {
    let providers: Vec<&'static str> = match filter_provider {
        Some(raw) => vec![normalize_any_provider(raw)?],
        None => ALL_PROVIDERS.to_vec(),
    };

    let mut entries = Vec::with_capacity(providers.len());
    for provider in providers {
        let (cred, source) = store.resolve_provider_with_source(provider)?;
        let required = EnrichmentProviderKind::parse(provider)
            .is_some_and(EnrichmentProviderKind::requires_api_key);
        entries.push(ProviderSecretStatus {
            provider: provider.to_string(),
            required,
            configured: cred.is_some(),
            source,
            env_var: provider_env_var_name(provider),
        });
    }

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "providers": entries }))?
        );
    } else {
        for entry in &entries {
            if !entry.required {
                if EnrichmentProviderKind::parse(&entry.provider)
                    .is_some_and(EnrichmentProviderKind::is_cli_agent)
                {
                    println!("{}: not required (local CLI agent)", entry.provider);
                } else {
                    println!("{}: not required (local)", entry.provider);
                }
            } else if entry.configured {
                println!(
                    "{}: configured (source={}, env_var={})",
                    entry.provider,
                    entry.source,
                    entry.env_var.unwrap_or("-")
                );
            } else {
                println!(
                    "{}: not configured (set {} or run `grafr secret set {}`)",
                    entry.provider,
                    entry.env_var.unwrap_or("API key"),
                    entry.provider
                );
            }
        }
    }
    Ok(())
}

fn normalize_any_provider(raw: &str) -> anyhow::Result<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "openai" => Ok("openai"),
        "anthropic" => Ok("anthropic"),
        "gemini" | "google" => Ok("gemini"),
        "ollama" => Ok("ollama"),
        "claude-cli" => Ok("claude-cli"),
        "codex-cli" => Ok("codex-cli"),
        "agy" | "agy-cli" => Ok("agy"),
        "opencode-cli" => Ok("opencode-cli"),
        other => anyhow::bail!(
            "unsupported provider '{other}'; expected one of: openai, anthropic, gemini, ollama, claude-cli, codex-cli, agy, opencode-cli"
        ),
    }
}

fn normalize_mutable_provider(raw: &str) -> anyhow::Result<&'static str> {
    match normalize_any_provider(raw)? {
        "ollama" => anyhow::bail!("local 'ollama' provider does not use API credentials"),
        p if EnrichmentProviderKind::parse(p).is_some_and(EnrichmentProviderKind::is_cli_agent) => {
            anyhow::bail!(
                "local CLI agent provider '{p}' uses its own CLI authentication, not Grafr API credentials"
            )
        }
        provider => Ok(provider),
    }
}
