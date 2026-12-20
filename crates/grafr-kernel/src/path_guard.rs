//! Lexical path normalization, root containment, and SHACL filename validation.

/// Lexically normalizes path components by dropping `""` and `"."` and collapsing `".."`.
///
/// For absolute paths (`is_absolute == true`), `".."` is clamped at the root and never
/// appears in the returned slice. For relative paths, unmatched `".."` components are
/// retained strictly as a leading prefix.
pub fn normalize_lexical_components<'a>(
    is_absolute: bool,
    raw_components: &[&'a str],
) -> Vec<&'a str> {
    let mut out = vec![""; raw_components.len()];
    let len = normalize_lexical_into(
        is_absolute,
        raw_components,
        |c| c.is_empty() || c == ".",
        |c| c == "..",
        &mut out,
    );
    out.truncate(len);
    out
}

fn normalize_lexical_into<T: Copy>(
    is_absolute: bool,
    raw: &[T],
    is_skip: impl Fn(T) -> bool,
    is_parent: impl Fn(T) -> bool,
    out: &mut [T],
) -> usize {
    let mut len = 0;
    for &comp in raw {
        if is_skip(comp) {
            continue;
        }
        if is_parent(comp) {
            if len > 0 {
                if !is_parent(out[len - 1]) {
                    len -= 1;
                } else if !is_absolute {
                    out[len] = comp;
                    len += 1;
                }
            } else if !is_absolute {
                out[len] = comp;
                len += 1;
            }
        } else {
            out[len] = comp;
            len += 1;
        }
    }
    len
}

/// Checks whether `candidate` stays within `root` using strict component-wise prefix matching,
/// avoiding sibling directory prefix confusion (e.g. `["repo2"]` vs `["repo"]`).
pub fn is_components_within_root(candidate: &[&str], root: &[&str]) -> bool {
    is_slice_within_root(candidate, root)
}

fn is_slice_within_root<T: PartialEq>(candidate: &[T], root: &[T]) -> bool {
    if candidate.len() < root.len() {
        return false;
    }
    for i in 0..root.len() {
        if candidate[i] != root[i] {
            return false;
        }
    }
    true
}

/// Validates a single SHACL shape filename intended for `.grafr/shapes/<file>`.
pub fn validate_shape_filename(raw: &str) -> Result<&str, &'static str> {
    let file_name = raw.trim();
    validate_shape_filename_bytes(file_name.as_bytes()).map(|_| file_name)
}

fn validate_shape_filename_bytes(bytes: &[u8]) -> Result<&[u8], &'static str> {
    if bytes.is_empty() {
        return Err("shape filename must not be empty");
    }
    if bytes.len() <= 4 {
        return Err("shape filename must have a non-empty stem before '.ttl'");
    }
    if bytes[0] == b'.' {
        return Err("shape filename must not start with '.'");
    }
    for i in 0..bytes.len() {
        let b = bytes[i];
        if b == b'/' || b == b'\\' {
            return Err("shape filename must not contain path separators");
        }
        if b == 0 || b.is_ascii_control() {
            return Err("shape filename must not contain control bytes");
        }
        if i + 1 < bytes.len() && b == b'.' && bytes[i + 1] == b'.' {
            return Err("shape filename must not contain '..'");
        }
    }
    if !bytes.ends_with(b".ttl") {
        return Err("shape filename must end with '.ttl'");
    }
    Ok(bytes)
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Seg {
        Empty,
        Dot,
        Parent,
        Repo,
        Repo2,
        Sub,
    }

    fn symbolic_seg() -> Seg {
        match kani::any::<u8>() % 6 {
            0 => Seg::Empty,
            1 => Seg::Dot,
            2 => Seg::Parent,
            3 => Seg::Repo,
            4 => Seg::Repo2,
            _ => Seg::Sub,
        }
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn verify_lexical_normalization_eliminates_dot_and_parent_segments() {
        let is_absolute: bool = kani::any();
        let raw = [
            symbolic_seg(),
            symbolic_seg(),
            symbolic_seg(),
            symbolic_seg(),
        ];
        let mut out = [Seg::Empty; 4];
        let len = normalize_lexical_into(
            is_absolute,
            &raw,
            |s| matches!(s, Seg::Empty | Seg::Dot),
            |s| s == Seg::Parent,
            &mut out,
        );

        assert!(len <= raw.len());
        let mut seen_non_parent = false;
        for &comp in &out[..len] {
            assert!(comp != Seg::Empty && comp != Seg::Dot);
            if is_absolute {
                assert!(comp != Seg::Parent);
            } else if comp == Seg::Parent {
                assert!(!seen_non_parent);
            } else {
                seen_non_parent = true;
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn verify_containment_immune_to_dotdot_and_sibling_prefix() {
        let raw = [
            symbolic_seg(),
            symbolic_seg(),
            symbolic_seg(),
            symbolic_seg(),
        ];
        let mut out = [Seg::Empty; 4];
        let len = normalize_lexical_into(
            true,
            &raw,
            |s| matches!(s, Seg::Empty | Seg::Dot),
            |s| s == Seg::Parent,
            &mut out,
        );

        let root = [Seg::Repo];
        assert_eq!(
            is_slice_within_root(&out[..len], &root),
            len > 0 && out[0] == Seg::Repo
        );

        let escaped = [Seg::Repo, Seg::Parent, Seg::Repo2, Seg::Sub];
        let esc_len = normalize_lexical_into(
            true,
            &escaped,
            |s| matches!(s, Seg::Empty | Seg::Dot),
            |s| s == Seg::Parent,
            &mut out,
        );
        assert!(!is_slice_within_root(&out[..esc_len], &root));
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn verify_shape_filename_no_traversal_or_control_bytes() {
        let len: usize = kani::any();
        kani::assume(len <= 6);
        let buf: [u8; 6] = kani::any();
        let raw = &buf[..len];

        if let Ok(valid) = validate_shape_filename_bytes(raw) {
            assert!(valid.len() > 4);
            assert!(valid[0] != b'.');
            assert!(valid.ends_with(b".ttl"));
            for i in 0..valid.len() {
                let b = valid[i];
                assert!(b != b'/' && b != b'\\');
                assert!(b != 0 && !b.is_ascii_control());
                if i + 1 < valid.len() {
                    assert!(!(b == b'.' && valid[i + 1] == b'.'));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_absolute_and_relative_components() {
        assert_eq!(
            normalize_lexical_components(true, &["", ".", "a", "..", "..", "b", "c", "."]),
            vec!["b", "c"]
        );
        assert_eq!(
            normalize_lexical_components(false, &["..", "a", "..", "..", "b"]),
            vec!["..", "..", "b"]
        );
    }

    #[test]
    fn containment_rejects_sibling_prefix_and_escape() {
        assert!(is_components_within_root(
            &["a", "repo", "sub"],
            &["a", "repo"]
        ));
        assert!(is_components_within_root(&["a", "repo"], &["a", "repo"]));
        assert!(!is_components_within_root(
            &["a", "repo2", "sub"],
            &["a", "repo"]
        ));
        let escaped = normalize_lexical_components(true, &["a", "repo", "..", "repo2"]);
        assert!(!is_components_within_root(&escaped, &["a", "repo"]));
    }

    #[test]
    fn validates_shape_filenames() {
        assert_eq!(
            validate_shape_filename("  architecture.shacl.ttl "),
            Ok("architecture.shacl.ttl")
        );
        assert_eq!(validate_shape_filename("a.ttl"), Ok("a.ttl"));
        assert!(validate_shape_filename("").is_err());
        assert!(validate_shape_filename(".ttl").is_err());
        assert!(validate_shape_filename(".hidden.ttl").is_err());
        assert!(validate_shape_filename("a..b.ttl").is_err());
        assert!(validate_shape_filename("dir/a.ttl").is_err());
        assert!(validate_shape_filename("dir\\a.ttl").is_err());
        assert!(validate_shape_filename("a\0b.ttl").is_err());
        assert!(validate_shape_filename("a\nb.ttl").is_err());
        assert!(validate_shape_filename("a\x7fb.ttl").is_err());
        assert!(validate_shape_filename("rules.txt").is_err());
    }
}
