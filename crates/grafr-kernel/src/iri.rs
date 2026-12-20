//! Pure IRI percent-encoding, repository path normalization, slugging, and sharding rules.

use crate::ENTITY_IRI_PREFIX;

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

const fn is_safe_iri_byte(byte: u8, allow_slash: bool) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(byte, b'-' | b'_' | b'.' | b'~' | b':' | b'@')
        || (allow_slash && byte == b'/')
}

const fn is_slash_or_backslash(byte: u8) -> bool {
    byte == b'/' || byte == b'\\'
}

fn encode_iri_bytes(
    input: &[u8],
    allow_slash: bool,
    unify_backslash: bool,
    out: &mut [u8],
) -> usize {
    let mut len = 0;
    for &raw_byte in input {
        let byte = if unify_backslash && raw_byte == b'\\' {
            b'/'
        } else {
            raw_byte
        };
        if is_safe_iri_byte(byte, allow_slash) {
            out[len] = byte;
            len += 1;
        } else {
            out[len] = b'%';
            out[len + 1] = HEX_UPPER[(byte >> 4) as usize];
            out[len + 2] = HEX_UPPER[(byte & 0x0f) as usize];
            len += 3;
        }
    }
    len
}

/// Percent-encodes bytes outside the RFC 3986 safe subset used by Grafr IRIs
/// (ASCII alphanumeric, `-`, `_`, `.`, `~`, `:`, `@`, and `/` when `allow_slash` is true),
/// emitting uppercase `%XX` escapes for all other bytes.
pub fn encode_iri_segment(input: &str, allow_slash: bool) -> String {
    let mut buf = vec![0u8; input.len() * 3];
    let len = encode_iri_bytes(input.as_bytes(), allow_slash, false, &mut buf);
    buf.truncate(len);
    String::from_utf8(buf).expect("percent-encoded IRI segment is valid ASCII")
}

fn normalize_repo_path_bytes(input: &[u8], out: &mut [u8]) -> usize {
    let mut start = 0;
    let mut end = input.len();
    while start < end {
        if is_slash_or_backslash(input[start]) {
            start += 1;
        } else if start + 1 < end && input[start] == b'.' && is_slash_or_backslash(input[start + 1])
        {
            start += 2;
        } else {
            break;
        }
    }
    while end > start && is_slash_or_backslash(input[end - 1]) {
        end -= 1;
    }
    encode_iri_bytes(&input[start..end], true, true, out)
}

/// Normalizes a repository-relative path by unifying `\` to `/`, stripping leading `"./"`
/// and `'/'` prefixes to a fixpoint, trimming trailing `'/'`, and percent-encoding unsafe bytes.
pub fn normalize_repo_path(repo_rel_path: &str) -> String {
    let input = repo_rel_path.as_bytes();
    let mut buf = vec![0u8; input.len() * 3];
    let len = normalize_repo_path_bytes(input, &mut buf);
    buf.truncate(len);
    String::from_utf8(buf).expect("normalized repo path is valid ASCII")
}

fn slugify_trimmed_bytes(bytes: &[u8], out: &mut [u8]) -> usize {
    let mut len = 0;
    let mut prev_dash = false;
    for &b in bytes {
        if b.is_ascii_alphanumeric() {
            out[len] = b.to_ascii_lowercase();
            len += 1;
            prev_dash = false;
        } else if !prev_dash && len > 0 {
            out[len] = b'-';
            len += 1;
            prev_dash = true;
        }
    }
    while len > 0 && out[len - 1] == b'-' {
        len -= 1;
    }
    len
}

/// Converts arbitrary text into a non-empty canonical lowercase slug using ASCII alphanumerics
/// and single interior `'-'` separators, falling back to `"unnamed"`.
pub fn slugify(input: &str) -> String {
    let trimmed = input.trim().as_bytes();
    let mut buf = vec![0u8; trimmed.len()];
    let len = slugify_trimmed_bytes(trimmed, &mut buf);
    if len == 0 {
        return "unnamed".to_string();
    }
    buf.truncate(len);
    String::from_utf8(buf).expect("slug contains only ASCII alphanumeric and '-'")
}

fn sanitize_shard_bytes(bytes: &[u8], out: &mut [u8]) -> usize {
    let mut len = 0;
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
            out[len] = b.to_ascii_lowercase();
            len += 1;
        } else if b == b'.' && len > 0 {
            out[len] = b'_';
            len += 1;
        }
    }
    let mut start = 0;
    while start < len && out[start] == b'_' {
        start += 1;
    }
    let mut end = len;
    while end > start && out[end - 1] == b'_' {
        end -= 1;
    }
    let final_len = end - start;
    if start > 0 {
        out.copy_within(start..end, 0);
    }
    final_len
}

/// Sanitizes a single top-level directory segment into a lowercase shard stem containing only
/// ASCII alphanumerics, `'-'`, and interior `'_'` (mapping interior `'.'` to `'_'` and trimming
/// leading/trailing `'_'`).
pub fn sanitize_shard_name(segment: &str) -> String {
    let input = segment.as_bytes();
    let mut buf = vec![0u8; input.len()];
    let len = sanitize_shard_bytes(input, &mut buf);
    buf.truncate(len);
    String::from_utf8(buf).expect("shard stem contains only ASCII lowercase, digit, '-', '_'")
}

fn semantic_shard_bytes(entity_iri: &[u8], out: &mut [u8]) -> usize {
    let Some(rest) = entity_iri.strip_prefix(ENTITY_IRI_PREFIX.as_bytes()) else {
        return 0;
    };
    let mut path_end = rest.len();
    for (i, &b) in rest.iter().enumerate() {
        if b == b'#' {
            path_end = i;
            break;
        }
    }
    let mut start = 0;
    while start < path_end && rest[start] == b'/' {
        start += 1;
    }
    let mut sep = path_end;
    for (i, &b) in rest[start..path_end].iter().enumerate() {
        if b == b'/' {
            sep = start + i;
            break;
        }
    }
    if sep == path_end {
        return 0;
    }
    sanitize_shard_bytes(&rest[start..sep], out)
}

/// Computes the deterministic `.grafr/semantic/<shard>.trig` shard stem for a subject
/// `CodeEntity` IRI based on its top-level repository directory, falling back to `"root"`.
pub fn semantic_shard_for_entity_iri(entity_iri: &str) -> String {
    let mut buf = vec![0u8; entity_iri.len()];
    let len = semantic_shard_bytes(entity_iri.as_bytes(), &mut buf);
    if len == 0 {
        return "root".to_string();
    }
    buf.truncate(len);
    String::from_utf8(buf).expect("shard stem contains only ASCII lowercase, digit, '-', '_'")
}

/// Checks whether `iri` names a concrete in-repo `CodeEntity` (strictly extends
/// `ENTITY_IRI_PREFIX` and contains no ASCII control or whitespace bytes).
pub fn is_concrete_code_entity_iri(iri: &str) -> bool {
    iri.starts_with(ENTITY_IRI_PREFIX)
        && iri.len() > ENTITY_IRI_PREFIX.len()
        && !iri
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
}

#[cfg(kani)]
mod proofs {
    use super::*;

    fn is_upper_hex(byte: u8) -> bool {
        byte.is_ascii_digit() || matches!(byte, b'A'..=b'F')
    }

    #[kani::proof]
    #[kani::unwind(24)]
    fn verify_semantic_shard_safe_filename_never_traverses() {
        let prefix = ENTITY_IRI_PREFIX.as_bytes();
        let suffix_len: usize = kani::any();
        kani::assume(suffix_len <= 5);
        let suffix: [u8; 5] = kani::any();

        let mut iri = [0u8; 22];
        for (i, &b) in prefix.iter().enumerate() {
            iri[i] = b;
        }
        for i in 0..suffix_len {
            iri[prefix.len() + i] = suffix[i];
        }

        let mut out = [0u8; 22];
        let len = semantic_shard_bytes(&iri[..prefix.len() + suffix_len], &mut out);
        let shard = if len == 0 {
            b"root".as_slice()
        } else {
            &out[..len]
        };

        assert!(!shard.is_empty());
        assert!(shard != b"." && shard != b"..");
        assert!(shard[0] != b'.');
        for i in 0..shard.len() {
            let b = shard[i];
            assert!(b != b'/' && b != b'\\' && b != 0);
            if i + 1 < shard.len() {
                assert!(!(b == b'.' && shard[i + 1] == b'.'));
            }
            assert!(b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
        }
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn verify_encode_iri_segment_only_emits_rfc3986_safe_bytes() {
        let len: usize = kani::any();
        kani::assume(len <= 3);
        let buf: [u8; 3] = kani::any();
        let allow_slash: bool = kani::any();

        let mut out = [0u8; 9];
        let out_len = encode_iri_bytes(&buf[..len], allow_slash, false, &mut out);
        let encoded = &out[..out_len];

        let mut idx = 0;
        while idx < encoded.len() {
            let b = encoded[idx];
            if b == b'%' {
                assert!(idx + 2 < encoded.len());
                assert!(is_upper_hex(encoded[idx + 1]));
                assert!(is_upper_hex(encoded[idx + 2]));
                idx += 3;
            } else {
                assert!(is_safe_iri_byte(b, allow_slash));
                if !allow_slash {
                    assert!(b != b'/');
                }
                idx += 1;
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn verify_slugify_non_empty_canonical_chars() {
        let len: usize = kani::any();
        kani::assume(len <= 4);
        let buf: [u8; 4] = kani::any();

        let mut out = [0u8; 4];
        let out_len = slugify_trimmed_bytes(&buf[..len], &mut out);
        let slug = if out_len == 0 {
            b"unnamed".as_slice()
        } else {
            &out[..out_len]
        };

        assert!(!slug.is_empty());
        assert!(slug[0] != b'-');
        assert!(slug[slug.len() - 1] != b'-');
        for i in 0..slug.len() {
            let b = slug[i];
            assert!(b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if i + 1 < slug.len() {
                assert!(!(b == b'-' && slug[i + 1] == b'-'));
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(18)]
    fn verify_normalize_repo_path_idempotent_and_no_leading_slash() {
        let len: usize = kani::any();
        kani::assume(len <= 5);
        let buf: [u8; 5] = kani::any();
        let input = &buf[..len];
        let already_safe = input
            .iter()
            .all(|&b| is_safe_iri_byte(b, true) || b == b'\\');

        let mut out1 = [0u8; 15];
        let len1 = normalize_repo_path_bytes(input, &mut out1);
        let norm = &out1[..len1];

        assert!(!norm.starts_with(b"/"));
        assert!(!norm.starts_with(b"./"));
        assert!(!norm.ends_with(b"/"));
        assert!(!norm.contains(&b'\\'));

        if already_safe {
            let mut out2 = [0u8; 15];
            let len2 = normalize_repo_path_bytes(norm, &mut out2);
            assert_eq!(len2, len1);
            for i in 0..len1 {
                assert_eq!(out2[i], out1[i]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_normalizes_repo_paths() {
        assert_eq!(encode_iri_segment("a/b c", false), "a%2Fb%20c");
        assert_eq!(encode_iri_segment("a/b c", true), "a/b%20c");
        assert_eq!(normalize_repo_path("/././src\\lib.rs/"), "src/lib.rs");
        assert_eq!(normalize_repo_path(".///"), "");
        assert_eq!(normalize_repo_path("a\\b\\c"), "a/b/c");
        assert_eq!(
            normalize_repo_path(&normalize_repo_path("/./src/mod.rs/")),
            "src/mod.rs"
        );
    }

    #[test]
    fn slugs_shards_and_entity_iri_validation() {
        assert_eq!(slugify("  Payment Processing!! "), "payment-processing");
        assert_eq!(slugify("---"), "unnamed");

        assert_eq!(sanitize_shard_name("."), "");
        assert_eq!(sanitize_shard_name(".."), "");
        assert_eq!(sanitize_shard_name(".hidden"), "hidden");
        assert_eq!(sanitize_shard_name("Crate.One"), "crate_one");

        assert_eq!(
            semantic_shard_for_entity_iri("urn:grafr:entity:../secret.rs#fn"),
            "root"
        );
        assert_eq!(
            semantic_shard_for_entity_iri("urn:grafr:entity:/./crates/core/lib.rs#foo"),
            "root"
        );
        assert_eq!(
            semantic_shard_for_entity_iri("urn:grafr:entity:crates/core/lib.rs#foo"),
            "crates"
        );
        assert_eq!(
            semantic_shard_for_entity_iri("urn:grafr:entity:lib.rs#foo"),
            "root"
        );

        assert!(is_concrete_code_entity_iri("urn:grafr:entity:src/lib.rs#f"));
        assert!(!is_concrete_code_entity_iri("urn:grafr:entity:"));
        assert!(!is_concrete_code_entity_iri("urn:grafr:entity:src/lib.rs "));
        assert!(!is_concrete_code_entity_iri(
            "urn:grafr:entity:src/\nlib.rs"
        ));
        assert!(!is_concrete_code_entity_iri("urn:grafr:concept:billing"));
    }
}
