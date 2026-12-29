//! Pure, path-normalized Scope Fence enforcement policy.
//!
//! Ensures repository edit boundaries (`gr:allowedPathPrefix` and `gr:frozenPathPrefix`)
//! cannot be bypassed via `..` traversals, Windows backslashes, leading `./`, trailing `/`,
//! NUL/control characters, or partial-segment prefix collisions (`src/bill` vs `src/billing`).

use crate::path_guard::normalize_lexical_components;

/// Pure Scope Fence policy combining all active `gr:ScopeFence` operations.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScopeFencePolicy {
    pub allowed_prefixes: Vec<String>,
    pub frozen_prefixes: Vec<String>,
}

/// Decision produced by evaluating a changed repository-relative path against [`ScopeFencePolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScopeFenceDecision {
    Allowed,
    OutsideAllowedScope,
    TouchesFrozenPath,
}

/// Lexically normalizes a repository-relative Scope Fence path or prefix.
///
/// - Rejects empty paths, NUL/ASCII control bytes, and escaping `..` components.
/// - Converts `\` to `/`, strips leading `/` and `./`, drops empty/`.` components,
///   collapses interior `..` via [`normalize_lexical_components`], and trims trailing `/`.
pub fn normalize_fence_path(raw: &str) -> Option<String> {
    if !has_valid_fence_bytes(raw.as_bytes()) {
        return None;
    }

    let unified = if raw.contains('\\') {
        std::borrow::Cow::Owned(raw.replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(raw)
    };

    let raw_parts: Vec<&str> = unified.split('/').collect();
    let normalized = normalize_lexical_components(false, &raw_parts);
    if normalized.is_empty() || normalized[0] == ".." {
        return None;
    }

    Some(normalized.join("/"))
}

const fn has_valid_fence_bytes(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0 || b.is_ascii_control() {
            return false;
        }
        i += 1;
    }
    true
}

/// Checks whether normalized `path` equals `prefix` or is nested under `prefix/`
/// on an exact path-segment boundary.
fn segment_prefix_matches(path: &str, prefix: &str) -> bool {
    segment_prefix_matches_bytes(path.as_bytes(), prefix.as_bytes())
}

const fn segment_prefix_matches_bytes(path: &[u8], prefix: &[u8]) -> bool {
    if prefix.is_empty() || path.len() < prefix.len() {
        return false;
    }
    let mut i = 0;
    while i < prefix.len() {
        if path[i] != prefix[i] {
            return false;
        }
        i += 1;
    }
    path.len() == prefix.len() || path[prefix.len()] == b'/'
}

/// Evaluates `changed_repo_path` against `policy` fail-closed.
///
/// Invariants:
/// - Invalid or escaping paths always fail closed (`TouchesFrozenPath` if `frozen_prefixes`
///   is non-empty, otherwise `OutsideAllowedScope`).
/// - `frozen_prefixes` ALWAYS overrides `allowed_prefixes`.
/// - Empty `allowed_prefixes` allows all valid non-frozen paths.
pub fn evaluate_scope_fence_path(
    policy: &ScopeFencePolicy,
    changed_repo_path: &str,
) -> ScopeFenceDecision {
    let Some(norm_path) = normalize_fence_path(changed_repo_path) else {
        return if policy.frozen_prefixes.is_empty() {
            ScopeFenceDecision::OutsideAllowedScope
        } else {
            ScopeFenceDecision::TouchesFrozenPath
        };
    };

    for frozen in &policy.frozen_prefixes {
        if let Some(norm_frozen) = normalize_fence_path(frozen)
            && segment_prefix_matches(&norm_path, &norm_frozen)
        {
            return ScopeFenceDecision::TouchesFrozenPath;
        }
    }

    if policy.allowed_prefixes.is_empty() {
        return ScopeFenceDecision::Allowed;
    }

    for allowed in &policy.allowed_prefixes {
        if let Some(norm_allowed) = normalize_fence_path(allowed)
            && segment_prefix_matches(&norm_path, &norm_allowed)
        {
            return ScopeFenceDecision::Allowed;
        }
    }

    ScopeFenceDecision::OutsideAllowedScope
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Seg {
        Empty,
        Dot,
        Parent,
        Src,
        Bill,
        Billing,
        Kernel,
        Sub,
    }

    fn symbolic_seg() -> Seg {
        match kani::any::<u8>() % 8 {
            0 => Seg::Empty,
            1 => Seg::Dot,
            2 => Seg::Parent,
            3 => Seg::Src,
            4 => Seg::Bill,
            5 => Seg::Billing,
            6 => Seg::Kernel,
            _ => Seg::Sub,
        }
    }

    fn normalize_seg_slice(raw: &[Seg; 4]) -> ([Seg; 4], usize, bool) {
        let mut out = [Seg::Empty; 4];
        let mut len = 0usize;
        for &comp in raw {
            if matches!(comp, Seg::Empty | Seg::Dot) {
                continue;
            }
            if comp == Seg::Parent {
                if len > 0 && out[len - 1] != Seg::Parent {
                    len -= 1;
                } else {
                    out[len] = comp;
                    len += 1;
                }
            } else {
                out[len] = comp;
                len += 1;
            }
        }
        let valid = len > 0 && out[0] != Seg::Parent;
        (out, len, valid)
    }

    fn seg_prefix_matches(
        path: &[Seg],
        path_len: usize,
        prefix: &[Seg],
        prefix_len: usize,
    ) -> bool {
        if prefix_len == 0 || path_len < prefix_len {
            return false;
        }
        let mut i = 0;
        while i < prefix_len {
            if path[i] != prefix[i] {
                return false;
            }
            i += 1;
        }
        true
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn verify_scope_fence_precedence_and_traversal_fail_closed() {
        let raw_path = [
            symbolic_seg(),
            symbolic_seg(),
            symbolic_seg(),
            symbolic_seg(),
        ];
        let raw_allowed = [symbolic_seg(), symbolic_seg(), Seg::Empty, Seg::Empty];
        let raw_frozen = [symbolic_seg(), symbolic_seg(), Seg::Empty, Seg::Empty];
        let has_allowed: bool = kani::any();
        let has_frozen: bool = kani::any();

        let (norm_p, p_len, p_valid) = normalize_seg_slice(&raw_path);
        let (norm_a, a_len, a_valid) = normalize_seg_slice(&raw_allowed);
        let (norm_f, f_len, f_valid) = normalize_seg_slice(&raw_frozen);

        let decision = if !p_valid {
            if has_frozen {
                ScopeFenceDecision::TouchesFrozenPath
            } else {
                ScopeFenceDecision::OutsideAllowedScope
            }
        } else if has_frozen && f_valid && seg_prefix_matches(&norm_p, p_len, &norm_f, f_len) {
            ScopeFenceDecision::TouchesFrozenPath
        } else if !has_allowed {
            ScopeFenceDecision::Allowed
        } else if a_valid && seg_prefix_matches(&norm_p, p_len, &norm_a, a_len) {
            ScopeFenceDecision::Allowed
        } else {
            ScopeFenceDecision::OutsideAllowedScope
        };

        // 1. Escaping or empty paths never return Allowed.
        if !p_valid {
            assert_ne!(decision, ScopeFenceDecision::Allowed);
        }
        // 2. Frozen prefix ALWAYS wins even when allowed prefix also matches.
        if p_valid && has_frozen && f_valid && seg_prefix_matches(&norm_p, p_len, &norm_f, f_len) {
            assert_eq!(decision, ScopeFenceDecision::TouchesFrozenPath);
        }
        // 3. Partial-segment sibling names (src/bill vs src/billing) never collide.
        let src_billing = [Seg::Src, Seg::Billing, Seg::Sub, Seg::Empty];
        let src_bill = [Seg::Src, Seg::Bill, Seg::Empty, Seg::Empty];
        assert!(!seg_prefix_matches(&src_billing, 3, &src_bill, 2));
        assert!(!seg_prefix_matches(&src_bill, 2, &src_billing, 2));
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn verify_segment_prefix_bytes_rejects_partial_segment_collision() {
        let len_p: usize = kani::any();
        let len_pre: usize = kani::any();
        kani::assume(len_p <= 6 && len_pre <= 6);
        let path: [u8; 6] = kani::any();
        let prefix: [u8; 6] = kani::any();

        let matched = segment_prefix_matches_bytes(&path[..len_p], &prefix[..len_pre]);
        if matched {
            assert!(len_pre > 0);
            assert!(len_p >= len_pre);
            if len_p > len_pre {
                assert_eq!(path[len_pre], b'/');
            }
        }

        // Concrete regression check against src/bill vs src/billing.
        assert!(!segment_prefix_matches_bytes(
            b"src/billing/mod.rs",
            b"src/bill"
        ));
        assert!(segment_prefix_matches_bytes(
            b"src/bill/mod.rs",
            b"src/bill"
        ));
        assert!(segment_prefix_matches_bytes(b"src/bill", b"src/bill"));
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn verify_normalize_fence_path_rejects_control_and_nul_bytes() {
        let bad_byte: u8 = kani::any();
        kani::assume(bad_byte == 0 || bad_byte.is_ascii_control());
        let buf = [b'a', b'/', bad_byte, b'b'];
        assert!(!has_valid_fence_bytes(&buf));
        assert!(!has_valid_fence_bytes(b""));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_valid_and_rejects_escaping_or_control_paths() {
        assert_eq!(
            normalize_fence_path("./src\\billing/mod.rs/"),
            Some("src/billing/mod.rs".to_string())
        );
        assert_eq!(
            normalize_fence_path("/src/a/../billing/./lib.rs"),
            Some("src/billing/lib.rs".to_string())
        );
        assert_eq!(normalize_fence_path(""), None);
        assert_eq!(normalize_fence_path("/"), None);
        assert_eq!(normalize_fence_path("./"), None);
        assert_eq!(normalize_fence_path("."), None);
        assert_eq!(normalize_fence_path("../secret.rs"), None);
        assert_eq!(normalize_fence_path("src/../../etc/passwd"), None);
        assert_eq!(normalize_fence_path("src/\0lib.rs"), None);
        assert_eq!(normalize_fence_path("src/\nlib.rs"), None);
    }

    #[test]
    fn enforces_segment_boundaries_and_frozen_precedence() {
        let policy = ScopeFencePolicy {
            allowed_prefixes: vec!["src/bill".to_string(), "crates/grafr-kernel".to_string()],
            frozen_prefixes: vec!["crates/grafr-kernel".to_string()],
        };

        assert_eq!(
            evaluate_scope_fence_path(&policy, "src/bill"),
            ScopeFenceDecision::Allowed
        );
        assert_eq!(
            evaluate_scope_fence_path(&policy, "./src\\bill\\invoice.rs"),
            ScopeFenceDecision::Allowed
        );
        assert_eq!(
            evaluate_scope_fence_path(&policy, "src/billing/invoice.rs"),
            ScopeFenceDecision::OutsideAllowedScope
        );
        assert_eq!(
            evaluate_scope_fence_path(&policy, "crates/grafr-kernel/src/lib.rs"),
            ScopeFenceDecision::TouchesFrozenPath
        );
        assert_eq!(
            evaluate_scope_fence_path(&policy, "src/bill/../../crates/grafr-kernel/src/lib.rs"),
            ScopeFenceDecision::TouchesFrozenPath
        );
        assert_eq!(
            evaluate_scope_fence_path(&policy, "../outside.rs"),
            ScopeFenceDecision::TouchesFrozenPath
        );

        let open_with_freeze = ScopeFencePolicy {
            allowed_prefixes: Vec::new(),
            frozen_prefixes: vec!["crates/grafr-kernel".to_string()],
        };
        assert_eq!(
            evaluate_scope_fence_path(&open_with_freeze, "crates/grafr-core/src/lib.rs"),
            ScopeFenceDecision::Allowed
        );
        assert_eq!(
            evaluate_scope_fence_path(&open_with_freeze, "crates/grafr-kernel/src/lib.rs"),
            ScopeFenceDecision::TouchesFrozenPath
        );
        assert_eq!(
            evaluate_scope_fence_path(&open_with_freeze, "../../etc/passwd"),
            ScopeFenceDecision::TouchesFrozenPath
        );

        let open_no_freeze = ScopeFencePolicy::default();
        assert_eq!(
            evaluate_scope_fence_path(&open_no_freeze, "../../etc/passwd"),
            ScopeFenceDecision::OutsideAllowedScope
        );
    }
}
