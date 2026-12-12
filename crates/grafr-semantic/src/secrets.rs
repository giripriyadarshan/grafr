//! BYOK credential resolution (`EnvAndKeyringSecretStore` & `OsKeyringSecretStore`).
//!
//! Credentials resolve strictly from environment variables (`OPENAI_API_KEY`,
//! `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`) first, falling back to the OS keyring
//! (or an injected `SecretStore` in headless tests). Local `Ollama` uses zero credentials,
//! and `.grafr/config.toml` never supplies secrets.

use std::sync::Arc;

use grafr_core::adapters::{
    GRAFR_KEYRING_SERVICE, SecretStore, SecretStoreError, provider_env_var_name,
};

/// Production OS keyring adapter backed by the cross-platform `keyring` crate.
#[derive(Debug, Clone, Default)]
pub struct OsKeyringSecretStore;

impl OsKeyringSecretStore {
    pub fn new() -> Self {
        Self
    }
}

impl SecretStore for OsKeyringSecretStore {
    fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>, SecretStoreError> {
        let entry =
            keyring::Entry::new(service, account).map_err(|err| SecretStoreError::Backend {
                service: service.to_string(),
                account: account.to_string(),
                message: err.to_string(),
            })?;

        match entry.get_password() {
            Ok(secret) if !secret.trim().is_empty() => Ok(Some(secret)),
            Ok(_) | Err(keyring::Error::NoEntry) => Ok(None),
            // In headless Linux environments without a running D-Bus Secret Service daemon,
            // treat unavailable desktop storage on read as absent so BYOK commands report
            // clean `MissingCredentials` diagnostics.
            Err(keyring::Error::NoStorageAccess(_)) | Err(keyring::Error::PlatformFailure(_)) => {
                Ok(None)
            }
            Err(err) => Err(SecretStoreError::Backend {
                service: service.to_string(),
                account: account.to_string(),
                message: err.to_string(),
            }),
        }
    }

    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &str,
    ) -> Result<(), SecretStoreError> {
        let entry =
            keyring::Entry::new(service, account).map_err(|err| SecretStoreError::Backend {
                service: service.to_string(),
                account: account.to_string(),
                message: err.to_string(),
            })?;
        entry
            .set_password(secret)
            .map_err(|err| SecretStoreError::Backend {
                service: service.to_string(),
                account: account.to_string(),
                message: err.to_string(),
            })
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
        let entry =
            keyring::Entry::new(service, account).map_err(|err| SecretStoreError::Backend {
                service: service.to_string(),
                account: account.to_string(),
                message: err.to_string(),
            })?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(SecretStoreError::Backend {
                service: service.to_string(),
                account: account.to_string(),
                message: err.to_string(),
            }),
        }
    }
}

type EnvLookupFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Composite `SecretStore` resolving provider API keys from environment variables
/// (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`) first, then falling back
/// to an inner keyring `SecretStore`. Local `ollama` always resolves to `Ok(None)`.
#[derive(Clone)]
pub struct EnvAndKeyringSecretStore<S = OsKeyringSecretStore> {
    inner: S,
    env_lookup: EnvLookupFn,
}

impl EnvAndKeyringSecretStore<OsKeyringSecretStore> {
    pub fn default_os() -> Self {
        Self::new(OsKeyringSecretStore::new())
    }
}

impl<S: SecretStore> EnvAndKeyringSecretStore<S> {
    pub fn new(inner: S) -> Self {
        Self::with_env_lookup(inner, |key| std::env::var(key).ok())
    }

    pub fn with_env_lookup<F>(inner: S, env_lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String> + Send + Sync + 'static,
    {
        Self {
            inner,
            env_lookup: Arc::new(env_lookup),
        }
    }

    /// Resolves `(credential, source_kind)` where `source_kind` is `"none"` (Ollama or absent),
    /// `"env"`, or `"keyring"`.
    pub fn resolve_provider_with_source(
        &self,
        provider: &str,
    ) -> Result<(Option<String>, &'static str), SecretStoreError> {
        let normalized = provider.trim().to_ascii_lowercase();
        if normalized == "ollama" {
            return Ok((None, "none"));
        }
        if let Some(env_var) = provider_env_var_name(&normalized)
            && let Some(val) = (self.env_lookup)(env_var)
            && !val.trim().is_empty()
        {
            return Ok((Some(val), "env"));
        }
        match self.inner.get_secret(GRAFR_KEYRING_SERVICE, &normalized)? {
            Some(val) if !val.trim().is_empty() => Ok((Some(val), "keyring")),
            _ => Ok((None, "none")),
        }
    }
}

impl<S: SecretStore> SecretStore for EnvAndKeyringSecretStore<S> {
    fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>, SecretStoreError> {
        let normalized = account.trim().to_ascii_lowercase();
        if normalized == "ollama" {
            return Ok(None);
        }
        if service == GRAFR_KEYRING_SERVICE
            && let Some(env_var) = provider_env_var_name(&normalized)
            && let Some(val) = (self.env_lookup)(env_var)
            && !val.trim().is_empty()
        {
            return Ok(Some(val));
        }
        self.inner.get_secret(service, &normalized)
    }

    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &str,
    ) -> Result<(), SecretStoreError> {
        self.inner
            .set_secret(service, &account.trim().to_ascii_lowercase(), secret)
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
        self.inner
            .delete_secret(service, &account.trim().to_ascii_lowercase())
    }
}
