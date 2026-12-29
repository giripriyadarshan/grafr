//! Pure `--redact-source` portal export validation policy.
//!
//! Ensures executive/client Manager Portal exports strip all raw source snippets,
//! daemon/session metadata, host absolute filesystem paths, and secret/token patterns
//! while preserving repository-relative paths, curated summaries, contracts, and graph topology.

/// Metadata and sampled text fields of a candidate redacted portal snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RedactionCandidate<'a> {
    pub has_source_snippets: bool,
    pub has_abs_host_paths: bool,
    pub has_daemon_tokens: bool,
    pub raw_text_samples: &'a [&'a str],
}

/// Returns `true` iff the exported portal candidate contains zero raw source snippets,
/// zero host absolute paths, zero daemon/session metadata, and zero sensitive text samples.
pub fn is_redacted_snapshot_clean(candidate: &RedactionCandidate<'_>) -> bool {
    if candidate.has_source_snippets || candidate.has_abs_host_paths || candidate.has_daemon_tokens
    {
        return false;
    }
    for sample in candidate.raw_text_samples {
        if contains_sensitive_path_or_secret(sample) {
            return false;
        }
    }
    true
}

/// Checks whether `text` contains host absolute filesystem paths, daemon metadata,
/// private keys, or API/session token patterns.
pub fn contains_sensitive_path_or_secret(text: &str) -> bool {
    contains_sensitive_bytes(text.as_bytes())
}

const fn is_path_boundary(bytes: &[u8], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = bytes[idx - 1];
    if !(prev.is_ascii_alphanumeric()
        || prev == b'_'
        || prev == b'-'
        || prev == b'.'
        || prev == b'/')
    {
        return true;
    }
    // Match `file:///Users/...` or `file:///home/...`
    idx >= 7
        && bytes[idx - 7] == b'f'
        && bytes[idx - 6] == b'i'
        && bytes[idx - 5] == b'l'
        && bytes[idx - 4] == b'e'
        && bytes[idx - 3] == b':'
        && bytes[idx - 2] == b'/'
        && bytes[idx - 1] == b'/'
}

const fn is_token_boundary(bytes: &[u8], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = bytes[idx - 1];
    !(prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'-')
}

const fn starts_with_at(haystack: &[u8], idx: usize, needle: &[u8]) -> bool {
    if idx + needle.len() > haystack.len() {
        return false;
    }
    let mut j = 0;
    while j < needle.len() {
        if haystack[idx + j] != needle[j] {
            return false;
        }
        j += 1;
    }
    true
}

const fn starts_with_ascii_ci_at(haystack: &[u8], idx: usize, needle_lower: &[u8]) -> bool {
    if idx + needle_lower.len() > haystack.len() {
        return false;
    }
    let mut j = 0;
    while j < needle_lower.len() {
        if haystack[idx + j].to_ascii_lowercase() != needle_lower[j] {
            return false;
        }
        j += 1;
    }
    true
}

fn contains_sensitive_bytes(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        // Host absolute POSIX user home paths (`/Users/`, `/home/`) at path boundary.
        if (starts_with_at(bytes, i, b"/Users/") || starts_with_at(bytes, i, b"/home/"))
            && is_path_boundary(bytes, i)
        {
            return true;
        }

        // Windows drive paths (`C:\`, `D:\`, etc.) at token boundary.
        if i + 2 < bytes.len()
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && bytes[i + 2] == b'\\'
            && is_token_boundary(bytes, i)
        {
            return true;
        }

        // Windows UNC / verbatim path prefix (`\\?\` and JSON-escaped `\\\\?\\`).
        if starts_with_at(bytes, i, b"\\\\?\\") || starts_with_at(bytes, i, b"\\\\\\\\?\\\\") {
            return true;
        }

        // Daemon metadata & session/bearer leaks.
        if starts_with_ascii_ci_at(bytes, i, b"daemon.json")
            || starts_with_ascii_ci_at(bytes, i, b"daemon.sock")
            || starts_with_ascii_ci_at(bytes, i, b"daemon.lock")
            || starts_with_at(bytes, i, b"grafr_session=")
            || (starts_with_ascii_ci_at(bytes, i, b"bearer ")
                && is_token_boundary(bytes, i)
                && i + 7 < bytes.len()
                && !bytes[i + 7].is_ascii_whitespace())
        {
            return true;
        }

        // Private keys & API/service secret token prefixes.
        if starts_with_at(bytes, i, b"-----BEGIN ")
            || starts_with_at(bytes, i, b"ghp_")
            || starts_with_at(bytes, i, b"xoxb-")
            || (starts_with_at(bytes, i, b"sk-")
                && is_token_boundary(bytes, i)
                && i + 3 < bytes.len()
                && (bytes[i + 3].is_ascii_alphanumeric() || bytes[i + 3] == b'_'))
        {
            return true;
        }

        i += 1;
    }
    false
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(16)]
    fn verify_redaction_fails_when_any_flag_or_sensitive_pattern_present() {
        let has_source_snippets: bool = kani::any();
        let has_abs_host_paths: bool = kani::any();
        let has_daemon_tokens: bool = kani::any();
        let include_sensitive_sample: bool = kani::any();

        let sensitive_tag: u8 = kani::any();
        kani::assume(sensitive_tag < 10);
        let sample = if include_sensitive_sample {
            match sensitive_tag {
                0 => "/Users/a/b",
                1 => "/home/a/b",
                2 => "C:\\Users\\a",
                3 => "\\\\?\\C:\\w",
                4 => "daemon.json",
                5 => "-----BEGIN K",
                6 => "k=sk-test1",
                7 => "ghp_abc123",
                8 => "xoxb-12345",
                _ => "Bearer tok1",
            }
        } else {
            "src/home/a.rs"
        };

        let samples = [sample];
        let candidate = RedactionCandidate {
            has_source_snippets,
            has_abs_host_paths,
            has_daemon_tokens,
            raw_text_samples: &samples,
        };

        let clean = is_redacted_snapshot_clean(&candidate);
        if has_source_snippets
            || has_abs_host_paths
            || has_daemon_tokens
            || include_sensitive_sample
        {
            assert!(!clean);
        } else {
            assert!(clean);
        }
    }

    #[kani::proof]
    #[kani::unwind(16)]
    fn verify_contains_sensitive_bytes_detects_prefixed_patterns() {
        let prefix: [u8; 2] = kani::any();
        kani::assume(
            !(prefix[1].is_ascii_alphanumeric()
                || prefix[1] == b'_'
                || prefix[1] == b'-'
                || prefix[1] == b'.'
                || prefix[1] == b'/'),
        );
        let mut buf = [0u8; 13];
        buf[0] = prefix[0];
        buf[1] = prefix[1];
        let pattern = b"/home/user/a";
        let mut i = 0;
        while i < 11 {
            buf[2 + i] = pattern[i];
            i += 1;
        }
        assert!(contains_sensitive_bytes(&buf));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_host_paths_daemon_metadata_and_secret_patterns() {
        for bad in [
            "/Users/alice/projects/grafr",
            "file:///home/gp/code/grafr",
            "\"/home/gp/code/grafr\"",
            "C:\\Users\\alice\\repo",
            "\\\\?\\D:\\repo",
            "{\"daemon\":\"daemon.json\"}",
            "Authorization: Bearer abc123",
            "grafr_session=deadbeef",
            "-----BEGIN RSA PRIVATE KEY-----",
            "OPENAI_API_KEY=sk-proj1234",
            "token=ghp_1234567890",
            "slack=xoxb-123-456",
        ] {
            assert!(
                contains_sensitive_path_or_secret(bad),
                "expected sensitive detection for `{bad}`"
            );
            let samples = [bad];
            let candidate = RedactionCandidate {
                has_source_snippets: false,
                has_abs_host_paths: false,
                has_daemon_tokens: false,
                raw_text_samples: &samples,
            };
            assert!(!is_redacted_snapshot_clean(&candidate));
        }
    }

    #[test]
    fn allows_clean_relative_paths_and_english_summaries() {
        for clean in [
            "src/home/index.ts",
            "crates/grafr-core/src/daemon/server.rs",
            "OrderService validates billing payloads and calls task-runner",
            "http:POST:/api/v1/orders",
            "urn:grafr:entity:crates/grafr-kernel/src/lib.rs#ScopeFencePolicy",
        ] {
            assert!(
                !contains_sensitive_path_or_secret(clean),
                "unexpected false positive for `{clean}`"
            );
        }

        let clean_samples = [
            "src/home/index.ts",
            "OrderService validates billing payloads",
        ];
        assert!(is_redacted_snapshot_clean(&RedactionCandidate {
            has_source_snippets: false,
            has_abs_host_paths: false,
            has_daemon_tokens: false,
            raw_text_samples: &clean_samples,
        }));
        assert!(!is_redacted_snapshot_clean(&RedactionCandidate {
            has_source_snippets: true,
            has_abs_host_paths: false,
            has_daemon_tokens: false,
            raw_text_samples: &clean_samples,
        }));
        assert!(!is_redacted_snapshot_clean(&RedactionCandidate {
            has_source_snippets: false,
            has_abs_host_paths: true,
            has_daemon_tokens: false,
            raw_text_samples: &clean_samples,
        }));
        assert!(!is_redacted_snapshot_clean(&RedactionCandidate {
            has_source_snippets: false,
            has_abs_host_paths: false,
            has_daemon_tokens: true,
            raw_text_samples: &clean_samples,
        }));
    }
}
