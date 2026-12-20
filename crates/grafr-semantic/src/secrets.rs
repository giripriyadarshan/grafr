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
use grafr_kernel::enrichment_guard::EnrichmentProviderKind;

/// Production OS keyring adapter backed by platform-native credential stores
/// (`secret-service` on Linux/Unix, Keychain on macOS, Credential Manager on Windows).
#[derive(Debug, Clone, Default)]
pub struct OsKeyringSecretStore;

impl OsKeyringSecretStore {
    pub fn new() -> Self {
        Self
    }
}

impl SecretStore for OsKeyringSecretStore {
    fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>, SecretStoreError> {
        platform::get_secret(service, account)
    }

    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &str,
    ) -> Result<(), SecretStoreError> {
        platform::set_secret(service, account, secret)
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
        platform::delete_secret(service, account)
    }
}

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
mod platform {
    use std::collections::HashMap;

    use grafr_core::adapters::SecretStoreError;
    use secret_service::EncryptionType;
    use secret_service::Error as SecretServiceError;
    use secret_service::blocking::SecretService;

    fn backend_err(service: &str, account: &str, message: impl ToString) -> SecretStoreError {
        SecretStoreError::Backend {
            service: service.to_string(),
            account: account.to_string(),
            message: message.to_string(),
        }
    }

    fn is_unavailable_on_read(err: &SecretServiceError) -> bool {
        matches!(
            err,
            SecretServiceError::Unavailable
                | SecretServiceError::Zbus(_)
                | SecretServiceError::ZbusFdo(_)
                | SecretServiceError::NoResult
                | SecretServiceError::Locked
                | SecretServiceError::Prompt
                | SecretServiceError::PromptDisconnected
        )
    }

    pub(super) fn get_secret(
        service: &str,
        account: &str,
    ) -> Result<Option<String>, SecretStoreError> {
        // In headless Linux environments without a running D-Bus Secret Service daemon,
        // treat unavailable desktop storage on read as absent so BYOK commands report
        // clean `MissingCredentials` diagnostics.
        let ss = match SecretService::connect(EncryptionType::Dh) {
            Ok(ss) => ss,
            Err(
                SecretServiceError::Unavailable
                | SecretServiceError::Zbus(_)
                | SecretServiceError::ZbusFdo(_)
                | SecretServiceError::NoResult,
            ) => {
                return Ok(None);
            }
            Err(err) => return Err(backend_err(service, account, err)),
        };

        let attrs = HashMap::from([("service", service), ("username", account)]);
        let results = match ss.search_items(attrs) {
            Ok(results) => results,
            Err(
                SecretServiceError::Unavailable
                | SecretServiceError::Zbus(_)
                | SecretServiceError::ZbusFdo(_)
                | SecretServiceError::NoResult,
            ) => {
                return Ok(None);
            }
            Err(err) => return Err(backend_err(service, account, err)),
        };

        let item = if let Some(item) = results.unlocked.into_iter().next() {
            item
        } else if let Some(item) = results.locked.into_iter().next() {
            match item.unlock() {
                Ok(()) => item,
                Err(err) if is_unavailable_on_read(&err) => return Ok(None),
                Err(err) => return Err(backend_err(service, account, err)),
            }
        } else {
            return Ok(None);
        };

        let raw = match item.get_secret() {
            Ok(raw) => raw,
            Err(err) if is_unavailable_on_read(&err) => return Ok(None),
            Err(err) => return Err(backend_err(service, account, err)),
        };

        let secret = String::from_utf8(raw).map_err(|err| backend_err(service, account, err))?;
        if secret.trim().is_empty() {
            Ok(None)
        } else {
            Ok(Some(secret))
        }
    }

    pub(super) fn set_secret(
        service: &str,
        account: &str,
        secret: &str,
    ) -> Result<(), SecretStoreError> {
        let ss = SecretService::connect(EncryptionType::Dh)
            .map_err(|err| backend_err(service, account, err))?;
        let collection = ss
            .get_default_collection()
            .map_err(|err| backend_err(service, account, err))?;
        if collection
            .is_locked()
            .map_err(|err| backend_err(service, account, err))?
        {
            collection
                .unlock()
                .map_err(|err| backend_err(service, account, err))?;
        }
        let label = format!("keyring:{account}@{service}");
        let attrs = HashMap::from([("service", service), ("username", account)]);
        collection
            .create_item(&label, attrs, secret.as_bytes(), true, "text/plain")
            .map_err(|err| backend_err(service, account, err))?;
        Ok(())
    }

    pub(super) fn delete_secret(service: &str, account: &str) -> Result<(), SecretStoreError> {
        let ss = SecretService::connect(EncryptionType::Dh)
            .map_err(|err| backend_err(service, account, err))?;
        let attrs = HashMap::from([("service", service), ("username", account)]);
        let results = ss
            .search_items(attrs)
            .map_err(|err| backend_err(service, account, err))?;
        for item in results.unlocked {
            item.delete()
                .map_err(|err| backend_err(service, account, err))?;
        }
        for item in results.locked {
            item.unlock()
                .map_err(|err| backend_err(service, account, err))?;
            item.delete()
                .map_err(|err| backend_err(service, account, err))?;
        }
        Ok(())
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod platform {
    use std::sync::LazyLock;

    use grafr_core::adapters::SecretStoreError;

    static INIT_STORE: LazyLock<keyring_core::Result<()>> = LazyLock::new(|| {
        #[cfg(target_os = "macos")]
        let store = apple_native_keyring_store::keychain::Store::new()?;
        #[cfg(target_os = "windows")]
        let store = windows_native_keyring_store::Store::new()?;
        keyring_core::set_default_store(store);
        Ok(())
    });

    fn entry(service: &str, account: &str) -> Result<keyring_core::Entry, SecretStoreError> {
        if let Err(err) = INIT_STORE.as_ref() {
            return Err(SecretStoreError::Backend {
                service: service.to_string(),
                account: account.to_string(),
                message: err.to_string(),
            });
        }
        keyring_core::Entry::new(service, account).map_err(|err| SecretStoreError::Backend {
            service: service.to_string(),
            account: account.to_string(),
            message: err.to_string(),
        })
    }

    pub(super) fn get_secret(
        service: &str,
        account: &str,
    ) -> Result<Option<String>, SecretStoreError> {
        let entry = entry(service, account)?;
        match entry.get_password() {
            Ok(secret) if !secret.trim().is_empty() => Ok(Some(secret)),
            Ok(_) | Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(keyring_core::Error::NoStorageAccess(_))
            | Err(keyring_core::Error::PlatformFailure(_)) => Ok(None),
            Err(err) => Err(SecretStoreError::Backend {
                service: service.to_string(),
                account: account.to_string(),
                message: err.to_string(),
            }),
        }
    }

    pub(super) fn set_secret(
        service: &str,
        account: &str,
        secret: &str,
    ) -> Result<(), SecretStoreError> {
        let entry = entry(service, account)?;
        entry
            .set_password(secret)
            .map_err(|err| SecretStoreError::Backend {
                service: service.to_string(),
                account: account.to_string(),
                message: err.to_string(),
            })
    }

    pub(super) fn delete_secret(service: &str, account: &str) -> Result<(), SecretStoreError> {
        let entry = entry(service, account)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(err) => Err(SecretStoreError::Backend {
                service: service.to_string(),
                account: account.to_string(),
                message: err.to_string(),
            }),
        }
    }
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    )
)))]
mod platform {
    use grafr_core::adapters::SecretStoreError;

    pub(super) fn get_secret(
        _service: &str,
        _account: &str,
    ) -> Result<Option<String>, SecretStoreError> {
        Ok(None)
    }

    pub(super) fn set_secret(
        service: &str,
        account: &str,
        _secret: &str,
    ) -> Result<(), SecretStoreError> {
        Err(SecretStoreError::Backend {
            service: service.to_string(),
            account: account.to_string(),
            message: "OS keyring is not supported on this platform".to_string(),
        })
    }

    pub(super) fn delete_secret(service: &str, account: &str) -> Result<(), SecretStoreError> {
        Err(SecretStoreError::Backend {
            service: service.to_string(),
            account: account.to_string(),
            message: "OS keyring is not supported on this platform".to_string(),
        })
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
        if normalized == "ollama"
            || EnrichmentProviderKind::parse(&normalized)
                .is_some_and(|kind| !kind.requires_api_key())
        {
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
        if normalized == "ollama"
            || EnrichmentProviderKind::parse(&normalized)
                .is_some_and(|kind| !kind.requires_api_key())
        {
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
