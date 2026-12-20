//! Pure loopback HTTP boundary, origin, route, and constant-time session guards.

use subtle::ConstantTimeEq;

/// Compares two session tokens in constant time using `subtle::ConstantTimeEq`.
pub fn constant_time_token_eq(a: &str, b: &str) -> bool {
    constant_time_bytes_eq(a.as_bytes(), b.as_bytes())
}

fn constant_time_bytes_eq(a: &[u8], b: &[u8]) -> bool {
    a.ct_eq(b).into()
}

/// Parses an exact decimal TCP port with strict ASCII digits only, rejecting empty strings,
/// leading `'0'` (including `"0"`), sign prefixes like `"+7878"`, and out-of-range values.
pub fn parse_exact_port(port_str: &str, expected_port: u16) -> bool {
    parse_exact_port_bytes(port_str.as_bytes(), expected_port)
}

fn parse_exact_port_bytes(bytes: &[u8], expected_port: u16) -> bool {
    if bytes.is_empty() || bytes.len() > 5 || bytes[0] == b'0' {
        return false;
    }
    let mut value: u32 = 0;
    let mut i = 0;
    while i < 5 {
        if i == bytes.len() {
            break;
        }
        let b = bytes[i];
        if !b.is_ascii_digit() {
            return false;
        }
        value = value * 10 + u32::from(b - b'0');
        i += 1;
    }
    value == u32::from(expected_port)
}

fn split_once_byte(bytes: &[u8], needle: u8) -> Option<(&[u8], &[u8])> {
    let mut found = None;
    let mut i = 0;
    while i < bytes.len() {
        if found.is_none() && bytes[i] == needle {
            found = Some(i);
        }
        i += 1;
    }
    let idx = found?;
    Some((&bytes[..idx], &bytes[idx + 1..]))
}

fn split_once_scheme_sep(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    if bytes.len() < 3 {
        return None;
    }
    let mut found = None;
    let mut i = 0;
    while i + 2 < bytes.len() {
        if found.is_none() && bytes[i] == b':' && bytes[i + 1] == b'/' && bytes[i + 2] == b'/' {
            found = Some(i);
        }
        i += 1;
    }
    let idx = found?;
    Some((&bytes[..idx], &bytes[idx + 3..]))
}

/// Checks whether an HTTP authority matches loopback (`127.0.0.1`, ASCII case-insensitive
/// `localhost`, or `[::1]`) for the non-zero `expected_port`, rejecting userinfo (`@`),
/// path/query/fragment delimiters, whitespace, non-loopback hosts, and wrong or zero ports.
pub fn is_loopback_authority_for_port(
    authority: &str,
    expected_port: u16,
    default_port: Option<u16>,
) -> bool {
    is_loopback_authority_bytes(authority.as_bytes(), expected_port, default_port)
}

fn is_ipv4_loopback(bytes: &[u8]) -> bool {
    bytes.len() == 9
        && bytes[0] == b'1'
        && bytes[1] == b'2'
        && bytes[2] == b'7'
        && bytes[3] == b'.'
        && bytes[4] == b'0'
        && bytes[5] == b'.'
        && bytes[6] == b'0'
        && bytes[7] == b'.'
        && bytes[8] == b'1'
}

fn is_localhost_ascii(bytes: &[u8]) -> bool {
    bytes.len() == 9
        && bytes[0].eq_ignore_ascii_case(&b'l')
        && bytes[1].eq_ignore_ascii_case(&b'o')
        && bytes[2].eq_ignore_ascii_case(&b'c')
        && bytes[3].eq_ignore_ascii_case(&b'a')
        && bytes[4].eq_ignore_ascii_case(&b'l')
        && bytes[5].eq_ignore_ascii_case(&b'h')
        && bytes[6].eq_ignore_ascii_case(&b'o')
        && bytes[7].eq_ignore_ascii_case(&b's')
        && bytes[8].eq_ignore_ascii_case(&b't')
}

fn is_http_scheme(bytes: &[u8]) -> bool {
    bytes.len() == 4
        && bytes[0].eq_ignore_ascii_case(&b'h')
        && bytes[1].eq_ignore_ascii_case(&b't')
        && bytes[2].eq_ignore_ascii_case(&b't')
        && bytes[3].eq_ignore_ascii_case(&b'p')
}

fn is_https_scheme(bytes: &[u8]) -> bool {
    bytes.len() == 5
        && bytes[0].eq_ignore_ascii_case(&b'h')
        && bytes[1].eq_ignore_ascii_case(&b't')
        && bytes[2].eq_ignore_ascii_case(&b't')
        && bytes[3].eq_ignore_ascii_case(&b'p')
        && bytes[4].eq_ignore_ascii_case(&b's')
}

fn is_null_origin(bytes: &[u8]) -> bool {
    bytes.len() == 4
        && bytes[0].eq_ignore_ascii_case(&b'n')
        && bytes[1].eq_ignore_ascii_case(&b'u')
        && bytes[2].eq_ignore_ascii_case(&b'l')
        && bytes[3].eq_ignore_ascii_case(&b'l')
}

fn is_loopback_authority_bytes(
    bytes: &[u8],
    expected_port: u16,
    default_port: Option<u16>,
) -> bool {
    if expected_port == 0
        || bytes.is_empty()
        || bytes.iter().any(|&b| {
            !b.is_ascii() || matches!(b, b'@' | b'/' | b'?' | b'#') || b.is_ascii_whitespace()
        })
    {
        return false;
    }
    if let Some(bracketed) = bytes.strip_prefix(b"[") {
        let Some((host, rest)) = split_once_byte(bracketed, b']') else {
            return false;
        };
        if !(host.len() == 3 && host[0] == b':' && host[1] == b':' && host[2] == b'1') {
            return false;
        }
        return match rest.strip_prefix(b":") {
            None => rest.is_empty() && default_port == Some(expected_port),
            Some(port_bytes) => parse_exact_port_bytes(port_bytes, expected_port),
        };
    }
    let (host, opt_port) = match split_once_byte(bytes, b':') {
        Some((h, p)) => (h, Some(p)),
        None => (bytes, None),
    };
    if !(is_ipv4_loopback(host) || is_localhost_ascii(host)) {
        return false;
    }
    match opt_port {
        None => default_port == Some(expected_port),
        Some(port_bytes) => parse_exact_port_bytes(port_bytes, expected_port),
    }
}

/// Validates that there is exactly one `Host` header, that it is valid UTF-8, and that it
/// matches a loopback authority for `expected_port` with HTTP default port `80`.
pub fn is_allowed_loopback_host_headers<'a>(
    mut hosts: impl Iterator<Item = Option<&'a str>>,
    expected_port: u16,
) -> bool {
    let Some(first) = hosts.next() else {
        return false;
    };
    if hosts.next().is_some() {
        return false;
    }
    let Some(host_str) = first else {
        return false;
    };
    let trimmed = host_str.trim();
    !trimmed.is_empty() && is_loopback_authority_for_port(trimmed, expected_port, Some(80))
}

/// Validates and normalizes an explicit Vite dev server origin (`http://` or `https://`
/// origin with no path, query, fragment, or internal whitespace).
pub fn validate_vite_dev_origin(raw: &str) -> Option<&str> {
    let trimmed = raw.trim_ascii();
    let mut end = trimmed.len();
    while end > 0 && trimmed.as_bytes()[end - 1] == b'/' {
        end -= 1;
    }
    let candidate = trimmed.get(..end)?;
    let bytes = candidate.as_bytes();
    if bytes.is_empty() || is_null_origin(bytes) {
        return None;
    }
    let (scheme, rest) = split_once_scheme_sep(bytes)?;
    if !(is_http_scheme(scheme) || is_https_scheme(scheme))
        || rest.is_empty()
        || rest
            .iter()
            .any(|&b| !b.is_ascii() || matches!(b, b'/' | b'?' | b'#') || b.is_ascii_whitespace())
    {
        return None;
    }
    Some(candidate)
}

/// Validates `Origin` headers: zero headers are permitted; two or more, non-UTF-8, empty,
/// or `"null"` origins are rejected; an exact match to a valid `dev_origin` is permitted;
/// otherwise the origin must be `http://` or `https://` with an optional trailing `/` and
/// a loopback authority for `expected_port`.
pub fn is_allowed_loopback_origin_headers<'a>(
    mut origins: impl Iterator<Item = Option<&'a str>>,
    expected_port: u16,
    dev_origin: Option<&str>,
) -> bool {
    let Some(first) = origins.next() else {
        return true;
    };
    if origins.next().is_some() {
        return false;
    }
    let Some(origin_str) = first else {
        return false;
    };
    let trimmed = origin_str.trim_ascii();
    let trimmed_bytes = trimmed.as_bytes();
    if trimmed_bytes.is_empty() || is_null_origin(trimmed_bytes) {
        return false;
    }
    if let Some(allowed_dev) = dev_origin.and_then(validate_vite_dev_origin)
        && trimmed == allowed_dev
    {
        return true;
    }
    let Some((scheme, rest)) = split_once_scheme_sep(trimmed_bytes) else {
        return false;
    };
    let default_port = if is_http_scheme(scheme) {
        Some(80)
    } else if is_https_scheme(scheme) {
        Some(443)
    } else {
        return false;
    };
    let authority = if let Some((auth, tail)) = split_once_byte(rest, b'/') {
        if !tail.is_empty() {
            return false;
        }
        auth
    } else {
        rest
    };
    is_loopback_authority_bytes(authority, expected_port, default_port)
}

/// Returns `true` when `path` belongs to the daemon control plane (`/api`, `/api/*`,
/// `/mcp`, `/mcp/*`, `/health`, `/health/*`).
pub fn is_control_plane_path(path: &str) -> bool {
    is_control_plane_path_bytes(path.as_bytes())
}

fn is_control_plane_path_bytes(path: &[u8]) -> bool {
    path == b"/api"
        || path.starts_with(b"/api/")
        || path == b"/mcp"
        || path.starts_with(b"/mcp/")
        || path == b"/health"
        || path.starts_with(b"/health/")
}

/// Returns `true` only for session bootstrap (`POST /api/v1/auth/session`) or safe
/// `GET`/`HEAD` requests outside control-plane paths.
pub fn is_unauthenticated_bootstrap_route(method: &str, path: &str) -> bool {
    (method == "POST" && path == "/api/v1/auth/session")
        || ((method == "GET" || method == "HEAD") && !is_control_plane_path(path))
}

/// Extracts the trimmed bearer token from an `Authorization` header value.
pub fn extract_bearer_token(auth_header: &str) -> Option<&str> {
    auth_header.trim().strip_prefix("Bearer ").map(str::trim)
}

/// Checks whether a raw `Cookie` header carries `cookie_name` matching `expected_token`
/// in constant time, without short-circuiting on earlier matching cookie entries.
pub fn cookie_header_has_valid_session(
    raw_cookie_header: &str,
    cookie_name: &str,
    expected_token: &str,
) -> bool {
    let mut matched = false;
    for part in raw_cookie_header.split(';') {
        if let Some((name, val)) = part.trim().split_once('=')
            && name.trim() == cookie_name
        {
            matched |= constant_time_token_eq(val.trim(), expected_token);
        }
    }
    matched
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(6)]
    fn verify_constant_time_token_eq_sound_and_complete() {
        let len_a: usize = kani::any();
        let len_b: usize = kani::any();
        kani::assume(len_a <= 4 && len_b <= 4);
        let buf_a: [u8; 4] = kani::any();
        let buf_b: [u8; 4] = kani::any();

        let a = &buf_a[..len_a];
        let b = &buf_b[..len_b];
        let mut ref_eq = len_a == len_b;
        if ref_eq {
            for i in 0..len_a {
                ref_eq &= a[i] == b[i];
            }
        }
        assert_eq!(constant_time_bytes_eq(a, b), ref_eq);
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn verify_parse_exact_port_strict_digits_no_plus_or_leading_zero() {
        let len: usize = kani::any();
        kani::assume(len <= 6);
        let buf: [u8; 6] = kani::any();
        let bytes = &buf[..len];
        let expected: u16 = kani::any();

        if parse_exact_port_bytes(bytes, expected) {
            assert!(!bytes.is_empty());
            assert!(bytes.len() <= 5);
            assert!(bytes[0] != b'0');
            assert!(expected != 0);
            let mut acc: u32 = 0;
            for &b in bytes {
                assert!(b.is_ascii_digit());
                acc = acc * 10 + u32::from(b - b'0');
            }
            assert_eq!(acc, u32::from(expected));
        }

        assert!(!parse_exact_port("", expected));
        assert!(!parse_exact_port("0", expected));
        assert!(!parse_exact_port("080", expected));
        assert!(!parse_exact_port("+80", expected));
        assert!(!parse_exact_port("-80", expected));
        assert!(!parse_exact_port("65536", expected));
    }

    #[kani::proof]
    #[kani::unwind(28)]
    fn verify_loopback_authority_rejects_non_loopback_and_smuggling() {
        let expected_port: u16 = kani::any();
        let default_port: Option<u16> = kani::any();

        // Port 0 is never accepted even for canonical loopback hosts.
        assert!(!is_loopback_authority_for_port("127.0.0.1", 0, Some(0)));
        assert!(!is_loopback_authority_for_port("localhost", 0, Some(0)));
        assert!(!is_loopback_authority_for_port("[::1]", 0, Some(0)));
        assert!(!is_loopback_authority_for_port("127.0.0.1:0", 0, None));
        assert!(!is_loopback_authority_for_port("localhost:0", 0, None));
        assert!(!is_loopback_authority_for_port("[::1]:0", 0, None));

        // Non-loopback and smuggling inputs are rejected for every port/default pair.
        macro_rules! assert_rejected {
            ($($s:literal),* $(,)?) => {
                $(assert!(!is_loopback_authority_for_port($s, expected_port, default_port));)*
            };
        }
        assert_rejected!(
            "",
            "evil.com",
            "evil.com:7878",
            "127.0.0.2:7878",
            "localhost.evil.com:7878",
            "127.0.0.1@evil.com:7878",
            "evil.com@127.0.0.1:7878",
            "127.0.0.1/path",
            "127.0.0.1?q=1",
            "127.0.0.1#frag",
            " 127.0.0.1:7878",
            "127.0.0.1:7878 ",
            "127.0.0.1:+7878",
            "127.0.0.1:07878",
            "[::2]:7878",
            "[0:0:0:0:0:0:0:1]:7878",
            "[::1]extra",
            "[::1]:7878:7878",
        );

        // Valid loopback authorities match only non-zero expected_port.
        assert_eq!(
            is_loopback_authority_for_port("127.0.0.1:7878", expected_port, default_port),
            expected_port == 7878
        );
        assert_eq!(
            is_loopback_authority_for_port("LocalHost:7878", expected_port, default_port),
            expected_port == 7878
        );
        assert_eq!(
            is_loopback_authority_for_port("[::1]:7878", expected_port, default_port),
            expected_port == 7878
        );

        // Host header arity and UTF-8 enforcement.
        assert!(!is_allowed_loopback_host_headers(
            core::iter::empty(),
            expected_port
        ));
        assert!(!is_allowed_loopback_host_headers(
            [None].into_iter(),
            expected_port
        ));
        assert!(!is_allowed_loopback_host_headers(
            [Some("127.0.0.1:7878"), Some("127.0.0.1:7878")].into_iter(),
            expected_port
        ));
    }

    #[kani::proof]
    #[kani::unwind(22)]
    fn verify_origin_headers_reject_null_duplicates_and_bad_schemes() {
        let expected_port: u16 = kani::any();
        let case: u8 = kani::any();
        kani::assume(case < 17);

        let (first, second, dev_origin, expected_ok) = match case {
            0 => (None, None, None, true),
            1 => (Some(None), None, None, false),
            2 => (
                Some(Some("http://127.0.0.1")),
                Some(Some("http://127.0.0.1")),
                None,
                false,
            ),
            3 => (Some(Some("")), None, None, false),
            4 => (Some(Some("null")), None, None, false),
            5 => (Some(Some("NULL")), None, Some("null"), false),
            6 => (Some(Some("ftp://127.0.0.1:8")), None, None, false),
            7 => (Some(Some("javascript:x")), None, None, false),
            8 => (Some(Some("http://evil.com:8")), None, None, false),
            9 => (Some(Some("http://127.0.0.1/p")), None, None, false),
            10 => (Some(Some("http://127.0.0.1?q")), None, None, false),
            11 => (Some(Some("http://127.0.0.1#f")), None, None, false),
            12 => (
                Some(Some("http://127.0.0.1/")),
                None,
                None,
                expected_port == 80,
            ),
            13 => (
                Some(Some("http://127.0.0.1:8")),
                None,
                None,
                expected_port == 8,
            ),
            14 => (
                Some(Some("http://127.0.0.1:8")),
                None,
                Some("http://127.0.0.1:8"),
                true,
            ),
            15 => (
                Some(Some("http://127.0.0.1:8")),
                None,
                Some("ftp://127.0.0.1:8"),
                expected_port == 8,
            ),
            _ => (
                Some(Some("http://127.0.0.1:8")),
                None,
                Some("http://127.0.0.1/p"),
                expected_port == 8,
            ),
        };
        let actual = is_allowed_loopback_origin_headers(
            [first, second].into_iter().flatten(),
            expected_port,
            dev_origin,
        );
        assert_eq!(actual, expected_ok);
    }

    #[kani::proof]
    #[kani::unwind(24)]
    fn verify_control_plane_routes_never_bypass_auth() {
        macro_rules! assert_control {
            ($($p:literal),* $(,)?) => { $(assert!(is_control_plane_path($p));)* };
        }
        macro_rules! assert_public {
            ($($p:literal),* $(,)?) => { $(assert!(!is_control_plane_path($p));)* };
        }
        assert_control!(
            "/api",
            "/api/",
            "/api/v1/graph",
            "/api/v1/auth/session",
            "/api/v1/auth/session/",
            "/mcp",
            "/mcp/",
            "/mcp/tools",
            "/health",
            "/health/",
            "/health/live",
        );
        assert_public!("/", "/index.html", "/apiv2", "/mcp2", "/healthy");

        macro_rules! assert_method {
            ($($m:literal),* $(,)?) => {
                $(
                    assert_eq!(
                        is_unauthenticated_bootstrap_route($m, "/api/v1/auth/session"),
                        $m == "POST"
                    );
                    assert!(!is_unauthenticated_bootstrap_route($m, "/api/v1/graph"));
                    assert!(!is_unauthenticated_bootstrap_route($m, "/mcp/tools"));
                    assert!(!is_unauthenticated_bootstrap_route($m, "/health/live"));
                    assert_eq!(
                        is_unauthenticated_bootstrap_route($m, "/"),
                        $m == "GET" || $m == "HEAD"
                    );
                    assert_eq!(
                        is_unauthenticated_bootstrap_route($m, "/healthy"),
                        $m == "GET" || $m == "HEAD"
                    );
                )*
            };
        }
        assert_method!("GET", "HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS");

        // Any 4-byte suffix under /api/, /mcp/, or /health/ remains a control-plane path.
        let prefix: &[u8] = match kani::any::<u8>() % 3 {
            0 => b"/api/",
            1 => b"/mcp/",
            _ => b"/health/",
        };
        let suffix_len: usize = kani::any();
        kani::assume(suffix_len <= 4);
        let suffix: [u8; 4] = kani::any();
        let mut buf = [0u8; 12];
        for (i, &b) in prefix.iter().enumerate() {
            buf[i] = b;
        }
        for i in 0..suffix_len {
            buf[prefix.len() + i] = suffix[i];
        }
        assert!(is_control_plane_path_bytes(
            &buf[..prefix.len() + suffix_len]
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_and_authority_reject_smuggling() {
        assert!(parse_exact_port("7878", 7878));
        assert!(!parse_exact_port("+7878", 7878));
        assert!(!parse_exact_port("07878", 7878));
        assert!(!parse_exact_port("0", 0));

        assert!(is_loopback_authority_for_port("127.0.0.1:7878", 7878, None));
        assert!(is_loopback_authority_for_port("LocalHost:7878", 7878, None));
        assert!(is_loopback_authority_for_port("[::1]:7878", 7878, None));
        assert!(is_loopback_authority_for_port("localhost", 80, Some(80)));
        assert!(!is_loopback_authority_for_port("localhost", 0, Some(0)));
        assert!(!is_loopback_authority_for_port(
            "127.0.0.1@evil.com:7878",
            7878,
            None
        ));
        assert!(!is_loopback_authority_for_port(
            "127.0.0.1:7878/x",
            7878,
            None
        ));
    }

    #[test]
    fn host_and_origin_headers_enforce_cardinality_and_dev_origin() {
        assert!(is_allowed_loopback_host_headers(
            [Some("127.0.0.1:7878")].into_iter(),
            7878
        ));
        assert!(!is_allowed_loopback_host_headers(
            [Some("127.0.0.1:7878"), Some("localhost:7878")].into_iter(),
            7878
        ));
        assert!(!is_allowed_loopback_host_headers([None].into_iter(), 7878));

        assert_eq!(
            validate_vite_dev_origin(" http://localhost:5173/ "),
            Some("http://localhost:5173")
        );
        assert_eq!(validate_vite_dev_origin("null"), None);
        assert_eq!(validate_vite_dev_origin("http://localhost:5173/app"), None);
        assert_eq!(validate_vite_dev_origin("ftp://localhost:5173"), None);

        assert!(is_allowed_loopback_origin_headers(
            core::iter::empty(),
            7878,
            None
        ));
        assert!(is_allowed_loopback_origin_headers(
            [Some("http://localhost:5173")].into_iter(),
            7878,
            Some("http://localhost:5173")
        ));
        assert!(!is_allowed_loopback_origin_headers(
            [Some("null")].into_iter(),
            7878,
            Some("null")
        ));
    }

    #[test]
    fn routes_bearer_and_cookie_checks() {
        assert!(is_control_plane_path("/api"));
        assert!(is_control_plane_path("/api/v1/graph"));
        assert!(is_control_plane_path("/mcp/tools"));
        assert!(is_control_plane_path("/health/live"));
        assert!(!is_control_plane_path("/healthy"));

        assert!(is_unauthenticated_bootstrap_route(
            "POST",
            "/api/v1/auth/session"
        ));
        assert!(!is_unauthenticated_bootstrap_route(
            "GET",
            "/api/v1/auth/session"
        ));
        assert!(!is_unauthenticated_bootstrap_route("GET", "/health/live"));
        assert!(is_unauthenticated_bootstrap_route("GET", "/"));
        assert!(!is_unauthenticated_bootstrap_route("POST", "/"));

        assert_eq!(extract_bearer_token("  Bearer  abc123  "), Some("abc123"));
        assert_eq!(extract_bearer_token("Basic abc123"), None);

        assert!(constant_time_token_eq("secret", "secret"));
        assert!(!constant_time_token_eq("secret", "secre"));
        assert!(cookie_header_has_valid_session(
            "other=1; grafr_session=wrong; grafr_session=secret",
            "grafr_session",
            "secret"
        ));
        assert!(!cookie_header_has_valid_session(
            "other=secret; grafr_session=wrong",
            "grafr_session",
            "secret"
        ));
    }
}
