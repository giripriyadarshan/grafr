//! Repository `.grafr/config.toml` schema, defaults, and secret-hygiene validation.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::rdf::atomic_write_str;

pub const DEFAULT_PREFERRED_PORT: u16 = 7878;
pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 15 * 60;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed reading config file {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("invalid TOML in {path}: {message}")]
    Parse { path: String, message: String },
    #[error(
        "embedded credentials are forbidden in .grafr/config.toml (found key '{key}'); use environment variables or OS keyring"
    )]
    EmbeddedSecretForbidden { key: String },
    #[error("failed writing config file: {0}")]
    Write(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct GrafrConfig {
    #[serde(default)]
    pub project: ProjectConfig,
    #[serde(default)]
    pub daemon: DaemonConfig,
    #[serde(default)]
    pub enrichment: EnrichmentConfig,
    #[serde(default)]
    pub verification: VerificationConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectConfig {
    #[serde(default = "default_languages")]
    pub languages: Vec<String>,
    #[serde(default = "default_excludes")]
    pub exclude: Vec<String>,
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            languages: default_languages(),
            exclude: default_excludes(),
        }
    }
}

fn default_languages() -> Vec<String> {
    vec![
        "rust".to_string(),
        "typescript".to_string(),
        "javascript".to_string(),
        "python".to_string(),
        "sql".to_string(),
    ]
}

fn default_excludes() -> Vec<String> {
    vec![
        "target".to_string(),
        "node_modules".to_string(),
        ".venv".to_string(),
        ".git".to_string(),
    ]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonConfig {
    #[serde(default = "default_preferred_port")]
    pub preferred_port: u16,
    #[serde(default = "default_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout_ms: Option<u64>,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            preferred_port: DEFAULT_PREFERRED_PORT,
            idle_timeout_secs: DEFAULT_IDLE_TIMEOUT_SECS,
            idle_timeout_ms: None,
        }
    }
}

const fn default_preferred_port() -> u16 {
    DEFAULT_PREFERRED_PORT
}

const fn default_idle_timeout_secs() -> u64 {
    DEFAULT_IDLE_TIMEOUT_SECS
}

impl DaemonConfig {
    /// Resolves effective preferred loopback port, honoring `GRAFR_PREFERRED_PORT` when set
    /// and defaulting to `self.preferred_port` (`7878`).
    pub fn effective_preferred_port(&self) -> u16 {
        if let Ok(port_raw) = std::env::var("GRAFR_PREFERRED_PORT")
            && let Ok(port) = port_raw.trim().parse::<u16>()
            && port > 0
        {
            return port;
        }
        if self.preferred_port == 0 {
            DEFAULT_PREFERRED_PORT
        } else {
            self.preferred_port
        }
    }

    /// Resolves effective daemon inactivity timeout, honoring `GRAFR_DAEMON_IDLE_TIMEOUT_MS`,
    /// `GRAFR_DAEMON_IDLE_TIMEOUT_SECS`, and optional `idle_timeout_ms` in `config.toml`
    /// before falling back to `idle_timeout_secs` (default 900s / 15 minutes).
    pub fn effective_idle_timeout(&self) -> Duration {
        if let Ok(ms_raw) = std::env::var("GRAFR_DAEMON_IDLE_TIMEOUT_MS")
            && let Ok(ms) = ms_raw.trim().parse::<u64>()
        {
            return Duration::from_millis(ms);
        }
        if let Ok(secs_raw) = std::env::var("GRAFR_DAEMON_IDLE_TIMEOUT_SECS")
            && let Ok(secs) = secs_raw.trim().parse::<u64>()
        {
            return Duration::from_secs(secs);
        }
        if let Some(ms) = self.idle_timeout_ms {
            return Duration::from_millis(ms);
        }
        if self.idle_timeout_secs == 0 {
            return Duration::from_secs(DEFAULT_IDLE_TIMEOUT_SECS);
        }
        Duration::from_secs(self.idle_timeout_secs)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnrichmentConfig {
    #[serde(default = "default_enrichment_provider")]
    pub provider: String,
    #[serde(default = "default_enrichment_model")]
    pub model: String,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(flatten, default, skip_serializing)]
    extra_fields: BTreeMap<String, toml::Value>,
}

impl Default for EnrichmentConfig {
    fn default() -> Self {
        Self {
            provider: default_enrichment_provider(),
            model: default_enrichment_model(),
            endpoint: default_ollama_endpoint(),
            extra_fields: BTreeMap::new(),
        }
    }
}

fn default_enrichment_provider() -> String {
    "ollama".to_string()
}

fn default_enrichment_model() -> String {
    "qwen2.5-coder:7b".to_string()
}

fn default_ollama_endpoint() -> Option<String> {
    Some("http://127.0.0.1:11434".to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct VerificationConfig {
    #[serde(default)]
    pub typecheck: Vec<String>,
    #[serde(default)]
    pub lint: Vec<String>,
    #[serde(default)]
    pub test: Vec<String>,
}

impl GrafrConfig {
    pub fn load(config_path: &Path) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(config_path).map_err(|source| ConfigError::Read {
            path: config_path.display().to_string(),
            source,
        })?;
        Self::parse_toml(&raw, &config_path.display().to_string())
    }

    pub fn parse_toml(raw: &str, path_label: &str) -> Result<Self, ConfigError> {
        let doc: toml::Value = toml::from_str(raw).map_err(|err| ConfigError::Parse {
            path: path_label.to_string(),
            message: err.to_string(),
        })?;
        validate_toml_value_no_secrets(&doc, "")?;
        let cfg: Self = toml::from_str(raw).map_err(|err| ConfigError::Parse {
            path: path_label.to_string(),
            message: err.to_string(),
        })?;
        cfg.validate_no_embedded_secrets()?;
        Ok(cfg)
    }

    pub fn validate_no_embedded_secrets(&self) -> Result<(), ConfigError> {
        for key in self.enrichment.extra_fields.keys() {
            if is_secret_like_key(key) {
                return Err(ConfigError::EmbeddedSecretForbidden { key: key.clone() });
            }
        }
        if let Some(ref endpoint) = self.enrichment.endpoint {
            if let Some((_, rest)) = endpoint.split_once("://") {
                let authority = rest.split('/').next().unwrap_or(rest);
                if authority.contains('@') {
                    return Err(ConfigError::EmbeddedSecretForbidden {
                        key: "enrichment.endpoint (embedded URL userinfo credentials)".to_string(),
                    });
                }
            }
            if let Some((_, query_and_frag)) = endpoint.split_once('?') {
                let query = query_and_frag.split('#').next().unwrap_or(query_and_frag);
                for param in query.split('&') {
                    let name = param
                        .split('=')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    if matches!(
                        name.as_str(),
                        "key"
                            | "api_key"
                            | "api-key"
                            | "apikey"
                            | "token"
                            | "access_token"
                            | "secret"
                            | "password"
                            | "auth"
                    ) {
                        return Err(ConfigError::EmbeddedSecretForbidden {
                            key: format!("enrichment.endpoint (embedded query parameter '{name}')"),
                        });
                    }
                }
            }
        }
        Ok(())
    }

    pub fn to_canonical_toml(&self) -> Result<String, ConfigError> {
        self.validate_no_embedded_secrets()?;
        toml::to_string_pretty(self).map_err(|err| ConfigError::Write(err.to_string()))
    }

    pub fn write_atomic(&self, config_path: &Path) -> Result<(), ConfigError> {
        let rendered = self.to_canonical_toml()?;
        atomic_write_str(config_path, &rendered).map_err(|err| ConfigError::Write(err.to_string()))
    }
}

fn is_secret_like_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("key")
        || lower.contains("secret")
        || lower.contains("token")
        || lower.contains("password")
        || lower.contains("credential")
        || lower.contains("bearer")
        || lower.contains("auth")
}

fn validate_toml_value_no_secrets(val: &toml::Value, path_prefix: &str) -> Result<(), ConfigError> {
    match val {
        toml::Value::Table(table) => {
            for (k, v) in table {
                let full_key = if path_prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{path_prefix}.{k}")
                };
                if is_secret_like_key(k) {
                    return Err(ConfigError::EmbeddedSecretForbidden { key: full_key });
                }
                validate_toml_value_no_secrets(v, &full_key)?;
            }
        }
        toml::Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let item_path = format!("{path_prefix}[{idx}]");
                validate_toml_value_no_secrets(item, &item_path)?;
            }
        }
        _ => {}
    }
    Ok(())
}
