//! Token authentication, session cookie helpers, and constant-time comparison for
//! `canvas-server`.

use std::fmt::Write as _;

use axum::http::{HeaderMap, header};
use sha2::{Digest, Sha256};

/// Session cookie name carrying the derived session digest.
pub const SESSION_COOKIE: &str = "canvas_session";
/// Request header carrying the bearer token directly.
pub const TOKEN_HEADER: &str = "x-canvas-token";
/// Domain separator mixed into the session cookie digest.
const SESSION_PREFIX: &[u8] = b"napkin-canvas-session-v1:";
/// Session lifetime in seconds (30 days).
const SESSION_MAX_AGE_SECS: u64 = 2_592_000;

/// Lowercase hexadecimal SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Lowercase hex SHA-256 of `b"napkin-canvas-session-v1:"` concatenated with `token`.
pub fn session_digest(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(SESSION_PREFIX);
    hasher.update(token.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Constant-time byte slice equality (folds XOR without early byte exit).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let diff = a
        .iter()
        .zip(b.iter())
        .fold(0u8, |acc, (&x, &y)| acc | (x ^ y));
    a.len() == b.len() && diff == 0
}

/// Extracts a named cookie value from the `Cookie` request header(s).
pub fn extract_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    for raw in headers.get_all(header::COOKIE) {
        let Ok(text) = raw.to_str() else {
            continue;
        };
        for pair in text.split(';') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            if k.trim() == name {
                let value = v.trim();
                if !value.is_empty() {
                    return Some(value);
                }
            }
        }
    }
    None
}

/// Returns `true` when `headers` carries a valid `Authorization: Bearer <token>`,
/// `X-Canvas-Token: <token>`, or `canvas_session` cookie matching `expected_token`.
pub fn is_authorized(headers: &HeaderMap, expected_token: &str) -> bool {
    let expected_bytes = expected_token.as_bytes();

    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let auth = auth.trim();
        if let Some((scheme, rest)) = auth.split_once(char::is_whitespace)
            && scheme.eq_ignore_ascii_case("bearer")
        {
            let candidate = rest.trim();
            if constant_time_eq(candidate.as_bytes(), expected_bytes) {
                return true;
            }
        }
    }

    if let Some(token) = headers.get(TOKEN_HEADER).and_then(|v| v.to_str().ok())
        && constant_time_eq(token.trim().as_bytes(), expected_bytes)
    {
        return true;
    }

    if let Some(cookie) = extract_cookie(headers, SESSION_COOKIE) {
        let expected_digest = session_digest(expected_token);
        if constant_time_eq(cookie.as_bytes(), expected_digest.as_bytes()) {
            return true;
        }
    }

    false
}

/// Whether the incoming request was served over HTTPS (via `X-Forwarded-Proto`, falling back to
/// `public_url` unless the request arrived directly on a plain loopback `Host`).
pub fn is_https_request(headers: &HeaderMap, public_url: Option<&str>) -> bool {
    if let Some(proto) = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return proto.eq_ignore_ascii_case("https");
    }
    if !headers.contains_key("x-forwarded-host")
        && let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok())
    {
        let bare = if let Some(rest) = host.strip_prefix('[') {
            rest.split(']').next().unwrap_or(rest)
        } else {
            host.rsplit_once(':').map_or(host, |(h, _)| h)
        };
        if crate::is_loopback_host(bare) {
            return false;
        }
    }
    public_url.is_some_and(|u| {
        let trimmed = u.trim();
        trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://")
    })
}

/// Builds the `Set-Cookie` header value establishing a session for `token`.
pub fn build_session_cookie(token: &str, secure: bool) -> String {
    format!(
        "{SESSION_COOKIE}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={SESSION_MAX_AGE_SECS}{}",
        session_digest(token),
        if secure { "; Secure" } else { "" }
    )
}

/// Builds the `Set-Cookie` header value clearing the session cookie.
pub fn clear_session_cookie(secure: bool) -> String {
    format!(
        "{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{}",
        if secure { "; Secure" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn digest_and_constant_time_eq() {
        let d1 = session_digest("secret-token");
        let d2 = session_digest("secret-token");
        let d3 = session_digest("other-token");
        assert_eq!(d1.len(), 64);
        assert!(d1.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
        assert!(constant_time_eq(d1.as_bytes(), d2.as_bytes()));
        assert!(!constant_time_eq(d1.as_bytes(), d3.as_bytes()));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(!constant_time_eq(b"abcd", b"abc"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn cookie_extraction_and_auth_paths() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!(
                "foo=bar; {SESSION_COOKIE}={}; baz=1",
                session_digest("tok")
            ))
            .unwrap(),
        );
        assert_eq!(
            extract_cookie(&headers, SESSION_COOKIE),
            Some(session_digest("tok").as_str())
        );
        assert!(is_authorized(&headers, "tok"));
        assert!(!is_authorized(&headers, "wrong"));

        let mut bearer = HeaderMap::new();
        bearer.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer my-secret"),
        );
        assert!(is_authorized(&bearer, "my-secret"));
        assert!(!is_authorized(&bearer, "nope"));

        let mut xtok = HeaderMap::new();
        xtok.insert(TOKEN_HEADER, HeaderValue::from_static("my-secret"));
        assert!(is_authorized(&xtok, "my-secret"));
        assert!(!is_authorized(&xtok, "nope"));
    }

    #[test]
    fn https_detection_and_cookies() {
        let mut headers = HeaderMap::new();
        assert!(!is_https_request(&headers, None));
        assert!(is_https_request(
            &headers,
            Some("https://canvas.example.com")
        ));
        assert!(!is_https_request(
            &headers,
            Some("http://canvas.example.com")
        ));

        headers.insert("x-forwarded-proto", HeaderValue::from_static("https, http"));
        assert!(is_https_request(&headers, None));

        let c_plain = build_session_cookie("tok", false);
        assert!(c_plain.contains("HttpOnly; SameSite=Lax; Max-Age=2592000"));
        assert!(!c_plain.contains("; Secure"));

        let c_secure = build_session_cookie("tok", true);
        assert!(c_secure.ends_with("; Secure"));

        let cleared = clear_session_cookie(true);
        assert!(cleared.contains("Max-Age=0; Secure"));
    }
}
