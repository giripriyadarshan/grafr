//! Per-repository human trust ledger stored strictly outside the repository tree.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::{SystemTime, UNIX_EPOCH};

use grafr_core::config::{GrafrConfig, VerificationConfig};
use grafr_kernel::governance::{TrustDecision, evaluate_trust_decision};
use grafr_kernel::path_guard::{is_components_within_root, normalize_lexical_components};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::report::VerifyError;

pub const TRUST_STORE_ENV_VAR: &str = "GRAFR_TRUST_STORE_PATH";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustStatusReport {
    pub trusted: bool,
    pub status: String,
    pub worktree: PathBuf,
    pub store_path: PathBuf,
    pub verification_digest: String,
    pub recorded_digest: Option<String>,
    pub commands: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TrustLedgerFile {
    #[serde(default = "default_ledger_version")]
    version: u32,
    #[serde(default)]
    repositories: BTreeMap<String, TrustedRepositoryRecord>,
}

const fn default_ledger_version() -> u32 {
    1
}

impl Default for TrustLedgerFile {
    fn default() -> Self {
        Self {
            version: default_ledger_version(),
            repositories: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TrustedRepositoryRecord {
    worktree: String,
    verification_digest: String,
    commands: Vec<String>,
    trusted_at_unix_secs: u64,
}

/// Inspects Behavioral Gate trust state for `worktree_root` against the external trust ledger.
pub fn trust_status(worktree_root: &Path) -> Result<TrustStatusReport, VerifyError> {
    let (canonical_root, store_path, verification_cfg) = prepare_trust_context(worktree_root)?;
    let current_digest = compute_verification_digest(&verification_cfg);
    let commands = flatten_verification_commands(&verification_cfg);
    let ledger = load_ledger(&store_path)?;
    let key = canonical_root.to_string_lossy().into_owned();

    let recorded_ref = ledger
        .repositories
        .get(&key)
        .map(|record| record.verification_digest.as_str());
    let (trusted, status, recorded_digest) =
        match evaluate_trust_decision(recorded_ref, &current_digest) {
            TrustDecision::Untrusted => (false, "untrusted".to_string(), None),
            TrustDecision::Trusted => (
                true,
                "trusted".to_string(),
                recorded_ref.map(ToOwned::to_owned),
            ),
            TrustDecision::ConfigChanged => (
                false,
                "config_changed".to_string(),
                recorded_ref.map(ToOwned::to_owned),
            ),
        };

    Ok(TrustStatusReport {
        trusted,
        status,
        worktree: canonical_root,
        store_path,
        verification_digest: current_digest,
        recorded_digest,
        commands,
    })
}

/// Records explicit human trust for `worktree_root`'s canonical path and `[verification]` config digest.
pub fn grant_trust(worktree_root: &Path) -> Result<TrustStatusReport, VerifyError> {
    let (canonical_root, store_path, verification_cfg) = prepare_trust_context(worktree_root)?;
    let current_digest = compute_verification_digest(&verification_cfg);
    let commands = flatten_verification_commands(&verification_cfg);

    let mut ledger = load_ledger(&store_path)?;
    let key = canonical_root.to_string_lossy().into_owned();
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    ledger.repositories.insert(
        key.clone(),
        TrustedRepositoryRecord {
            worktree: key,
            verification_digest: current_digest.clone(),
            commands: commands.clone(),
            trusted_at_unix_secs: now_secs,
        },
    );
    write_ledger_0600(&store_path, &ledger)?;

    Ok(TrustStatusReport {
        trusted: true,
        status: "trusted".to_string(),
        worktree: canonical_root,
        store_path,
        verification_digest: current_digest.clone(),
        recorded_digest: Some(current_digest),
        commands,
    })
}

/// Revokes recorded Behavioral Gate trust for `worktree_root` in the external trust ledger.
pub fn revoke_trust(worktree_root: &Path) -> Result<TrustStatusReport, VerifyError> {
    let (canonical_root, store_path, verification_cfg) = prepare_trust_context(worktree_root)?;
    let current_digest = compute_verification_digest(&verification_cfg);
    let commands = flatten_verification_commands(&verification_cfg);

    if store_path.exists() {
        let mut ledger = load_ledger(&store_path)?;
        let key = canonical_root.to_string_lossy().into_owned();
        if ledger.repositories.remove(&key).is_some() {
            write_ledger_0600(&store_path, &ledger)?;
        }
    }

    Ok(TrustStatusReport {
        trusted: false,
        status: "untrusted".to_string(),
        worktree: canonical_root,
        store_path,
        verification_digest: current_digest,
        recorded_digest: None,
        commands,
    })
}

pub fn compute_verification_digest(cfg: &VerificationConfig) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grafr:verification-config:v1\0");
    for (phase, cmds) in [
        ("typecheck", &cfg.typecheck),
        ("lint", &cfg.lint),
        ("test", &cfg.test),
    ] {
        hasher.update(phase.as_bytes());
        hasher.update(b"\0");
        hasher.update(&(cmds.len() as u64).to_le_bytes());
        for cmd in cmds {
            hasher.update(&(cmd.len() as u64).to_le_bytes());
            hasher.update(cmd.as_bytes());
            hasher.update(b"\0");
        }
    }
    if !cfg.scoped.is_empty() {
        hasher.update(b"scoped\0");
        hasher.update(&(cfg.scoped.len() as u64).to_le_bytes());
        for (prefix, cmds) in &cfg.scoped {
            hasher.update(&(prefix.len() as u64).to_le_bytes());
            hasher.update(prefix.as_bytes());
            hasher.update(b"\0");
            hasher.update(&(cmds.len() as u64).to_le_bytes());
            for cmd in cmds {
                hasher.update(&(cmd.len() as u64).to_le_bytes());
                hasher.update(cmd.as_bytes());
                hasher.update(b"\0");
            }
        }
    }
    format!("blake3:{}", hasher.finalize().to_hex())
}

pub fn flatten_verification_commands(cfg: &VerificationConfig) -> Vec<String> {
    let scoped_count: usize = cfg.scoped.values().map(Vec::len).sum();
    let mut out =
        Vec::with_capacity(cfg.typecheck.len() + cfg.lint.len() + cfg.test.len() + scoped_count);
    for cmd in &cfg.typecheck {
        out.push(format!("typecheck: {cmd}"));
    }
    for cmd in &cfg.lint {
        out.push(format!("lint: {cmd}"));
    }
    for cmd in &cfg.test {
        out.push(format!("test: {cmd}"));
    }
    for (prefix, cmds) in &cfg.scoped {
        for cmd in cmds {
            out.push(format!("scoped[{prefix}]: {cmd}"));
        }
    }
    out
}

/// Returns `true` iff `cmd` exactly matches (after trimming outer whitespace) an explicitly
/// configured command in `[verification]` (`typecheck`, `lint`, `test`) or `[verification.scoped]`.
pub fn is_command_explicitly_trusted(cfg: &VerificationConfig, cmd: &str) -> bool {
    let needle = cmd.trim();
    if needle.is_empty() {
        return false;
    }
    cfg.typecheck
        .iter()
        .chain(cfg.lint.iter())
        .chain(cfg.test.iter())
        .chain(cfg.scoped.values().flatten())
        .any(|configured| configured.trim() == needle)
}

fn prepare_trust_context(
    worktree_root: &Path,
) -> Result<(PathBuf, PathBuf, VerificationConfig), VerifyError> {
    let canonical_root =
        fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
    let grafr_dir = canonical_root.join(".grafr");
    if !grafr_dir.join("ontology.ttl").is_file() && !grafr_dir.join("config.toml").is_file() {
        return Err(VerifyError::NotInitialized(
            canonical_root.display().to_string(),
        ));
    }

    let config_path = grafr_dir.join("config.toml");
    let cfg = if config_path.is_file() {
        GrafrConfig::load(&config_path)?
    } else {
        GrafrConfig::default()
    };

    let store_path = resolve_trust_store_path(&canonical_root)?;
    Ok((canonical_root, store_path, cfg.verification))
}

/// Resolves the external trust ledger file path:
/// 1. `GRAFR_TRUST_STORE_PATH` override if set and non-empty
/// 2. Platform user data directory (`$XDG_DATA_HOME/grafr/trust.json` or `$HOME/.local/share/grafr/trust.json`)
///
/// Rejects any path located inside `canonical_worktree` so a repository can never carry its own trust record.
pub fn resolve_trust_store_path(canonical_worktree: &Path) -> Result<PathBuf, VerifyError> {
    let raw_path = if let Ok(explicit) = std::env::var(TRUST_STORE_ENV_VAR)
        && !explicit.trim().is_empty()
    {
        PathBuf::from(explicit.trim())
    } else if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        PathBuf::from(xdg.trim()).join("grafr/trust.json")
    } else if cfg!(target_os = "macos")
        && let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        PathBuf::from(home.trim()).join("Library/Application Support/grafr/trust.json")
    } else if cfg!(target_os = "windows")
        && let Ok(appdata) = std::env::var("LOCALAPPDATA").or_else(|_| std::env::var("APPDATA"))
        && !appdata.trim().is_empty()
    {
        PathBuf::from(appdata.trim()).join("grafr/trust.json")
    } else if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        PathBuf::from(home.trim()).join(".local/share/grafr/trust.json")
    } else {
        return Err(VerifyError::Trust(
            "unable to determine user data directory for Grafr trust ledger (set GRAFR_TRUST_STORE_PATH or HOME)".to_string(),
        ));
    };

    let normalized_candidate = normalize_path_for_containment(&raw_path)?;
    let canon_worktree =
        fs::canonicalize(canonical_worktree).unwrap_or_else(|_| canonical_worktree.to_path_buf());
    let normalized_worktree = if canon_worktree.is_absolute() {
        lexical_normalize_path(&canon_worktree, &[])
    } else {
        normalize_path_for_containment(&canon_worktree)?
    };

    let candidate_keys = path_to_containment_keys(&normalized_candidate);
    let root_keys = path_to_containment_keys(&normalized_worktree);
    let candidate_refs: Vec<&str> = candidate_keys.iter().map(String::as_str).collect();
    let root_refs: Vec<&str> = root_keys.iter().map(String::as_str).collect();

    if is_components_within_root(&candidate_refs, &root_refs) {
        return Err(VerifyError::Trust(format!(
            "trust ledger path '{}' must reside outside repository worktree '{}'",
            normalized_candidate.display(),
            normalized_worktree.display()
        )));
    }

    Ok(raw_path)
}

fn normalize_path_for_containment(raw_path: &Path) -> Result<PathBuf, VerifyError> {
    const MAX_RESOLUTION_ITERS: usize = 32;

    let mut current = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        std::env::current_dir()?.join(raw_path)
    };

    for _ in 0..MAX_RESOLUTION_ITERS {
        let mut next = None;

        for anc in current.ancestors() {
            let tail: Vec<OsString> = current
                .strip_prefix(anc)
                .map(|rel| rel.components().map(component_to_os_string).collect())
                .unwrap_or_default();

            if anc.exists() {
                let resolved_prefix = fs::canonicalize(anc).unwrap_or_else(|_| anc.to_path_buf());
                next = Some(lexical_normalize_path(&resolved_prefix, &tail));
                break;
            }

            if let Ok(meta) = fs::symlink_metadata(anc)
                && meta.file_type().is_symlink()
            {
                let target = fs::read_link(anc)?;
                let base = if target.is_absolute() {
                    target
                } else {
                    anc.parent().unwrap_or_else(|| Path::new("/")).join(target)
                };
                next = Some(lexical_normalize_path(&base, &tail));
                break;
            }
        }

        let resolved = next.unwrap_or_else(|| lexical_normalize_path(&current, &[]));
        if resolved == current {
            return Ok(resolved);
        }
        current = resolved;
    }

    Err(VerifyError::Trust(format!(
        "trust ledger path '{}' exceeded path canonicalization depth limit",
        raw_path.display()
    )))
}

fn component_to_os_string(comp: Component<'_>) -> OsString {
    match comp {
        Component::Prefix(p) => p.as_os_str().to_os_string(),
        Component::RootDir => OsString::from("/"),
        Component::CurDir => OsString::from("."),
        Component::ParentDir => OsString::from(".."),
        Component::Normal(n) => n.to_os_string(),
    }
}

fn lexical_normalize_path(base: &Path, tail: &[OsString]) -> PathBuf {
    let mut prefix: Option<OsString> = None;
    let mut has_root = false;
    let mut raw_parts: Vec<OsString> = Vec::new();

    for comp in base.components() {
        match comp {
            Component::Prefix(p) => prefix = Some(p.as_os_str().to_os_string()),
            Component::RootDir => has_root = true,
            Component::CurDir => raw_parts.push(OsString::from(".")),
            Component::ParentDir => raw_parts.push(OsString::from("..")),
            Component::Normal(n) => raw_parts.push(n.to_os_string()),
        }
    }
    raw_parts.extend(tail.iter().cloned());

    // Map arbitrary OsString components (including non-UTF-8 Unix names) onto unique ASCII
    // placeholders so `grafr_kernel::path_guard::normalize_lexical_components` runs losslessly.
    let mut os_values: Vec<OsString> = Vec::with_capacity(raw_parts.len());
    let mut tokens: Vec<String> = Vec::with_capacity(raw_parts.len());
    for part in raw_parts {
        if part == "." {
            tokens.push(".".to_string());
        } else if part == ".." {
            tokens.push("..".to_string());
        } else {
            let idx = os_values.len();
            os_values.push(part);
            tokens.push(format!("n{idx}"));
        }
    }

    let token_refs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let normalized_tokens = normalize_lexical_components(has_root, &token_refs);

    let mut out = PathBuf::new();
    if let Some(p) = prefix {
        out.push(p);
    }
    if has_root {
        out.push(Component::RootDir.as_os_str());
    }
    for tok in normalized_tokens {
        if tok == ".." {
            out.push("..");
        } else if let Some(idx_str) = tok.strip_prefix('n')
            && let Ok(idx) = idx_str.parse::<usize>()
            && let Some(val) = os_values.get(idx)
        {
            out.push(val);
        }
    }
    out
}

fn path_to_containment_keys(path: &Path) -> Vec<String> {
    let mut keys = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => keys.push(format!("p:{}", prefix_key(p.kind(), p))),
            Component::RootDir => keys.push("/".to_string()),
            Component::CurDir => keys.push(".".to_string()),
            Component::ParentDir => keys.push("..".to_string()),
            Component::Normal(n) => {
                if let Some(s) = n.to_str() {
                    keys.push(format!("u:{s}"));
                } else {
                    let bytes = n.as_encoded_bytes();
                    let mut hex = String::with_capacity(2 + bytes.len() * 2);
                    hex.push_str("b:");
                    for b in bytes {
                        use std::fmt::Write as _;
                        let _ = write!(hex, "{b:02x}");
                    }
                    keys.push(hex);
                }
            }
        }
    }
    keys
}

fn prefix_key(kind: Prefix<'_>, raw: std::path::PrefixComponent<'_>) -> String {
    match kind {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            format!("disk:{}", (letter as char).to_ascii_lowercase())
        }
        _ => raw.as_os_str().to_string_lossy().into_owned(),
    }
}

fn load_ledger(store_path: &Path) -> Result<TrustLedgerFile, VerifyError> {
    if !store_path.exists() {
        return Ok(TrustLedgerFile::default());
    }
    let raw = fs::read_to_string(store_path)?;
    if raw.trim().is_empty() {
        return Ok(TrustLedgerFile::default());
    }
    let parsed: TrustLedgerFile = serde_json::from_str(&raw)?;
    Ok(parsed)
}

fn write_ledger_0600(store_path: &Path, ledger: &TrustLedgerFile) -> Result<(), VerifyError> {
    let parent = store_path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let mut temp = NamedTempFile::new_in(parent)?;
    set_0600_permissions(temp.path())?;

    let mut encoded = serde_json::to_vec_pretty(ledger)?;
    encoded.push(b'\n');
    temp.write_all(&encoded)?;
    temp.as_file().sync_all()?;
    temp.persist(store_path)
        .map_err(|err| VerifyError::Io(err.error))?;
    set_0600_permissions(store_path)?;
    Ok(())
}

#[cfg(unix)]
fn set_0600_permissions(path: &Path) -> Result<(), std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn set_0600_permissions(_path: &Path) -> Result<(), std::io::Error> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v02_verification_digest_is_preserved_when_scoped_is_empty_and_changes_when_non_empty() {
        let v02 = VerificationConfig {
            typecheck: vec!["cargo check".to_string()],
            lint: vec!["cargo clippy".to_string()],
            test: vec!["cargo test".to_string()],
            scoped: BTreeMap::new(),
        };
        let mut manual = blake3::Hasher::new();
        manual.update(b"grafr:verification-config:v1\0");
        for (phase, cmd) in [
            ("typecheck", "cargo check"),
            ("lint", "cargo clippy"),
            ("test", "cargo test"),
        ] {
            manual.update(phase.as_bytes());
            manual.update(b"\0");
            manual.update(&1u64.to_le_bytes());
            manual.update(&(cmd.len() as u64).to_le_bytes());
            manual.update(cmd.as_bytes());
            manual.update(b"\0");
        }
        let expected_v02 = format!("blake3:{}", manual.finalize().to_hex());
        assert_eq!(compute_verification_digest(&v02), expected_v02);

        let mut v03 = v02.clone();
        v03.scoped.insert(
            "src/billing".to_string(),
            vec!["cargo test -p billing".to_string()],
        );
        assert_ne!(compute_verification_digest(&v03), expected_v02);

        let flattened = flatten_verification_commands(&v03);
        assert!(flattened.contains(&"scoped[src/billing]: cargo test -p billing".to_string()));
        assert!(is_command_explicitly_trusted(&v03, "cargo test -p billing"));
        assert!(is_command_explicitly_trusted(&v03, "cargo test"));
        assert!(!is_command_explicitly_trusted(&v03, "rm -rf /"));
    }
}
