//! Typed async HTTP client for `canvas-server` (local or remote):
//! `POST {base}/api/{op}?project={project}` with a JSON body, an optional `X-Canvas-Agent` header,
//! and an optional `Authorization: Bearer <token>` header.

use crate::McpError;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use serde_json::{Value, json};
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

/// Default `canvas-server` address when `NAPKIN_URL` is unset.
pub const DEFAULT_CANVAS_URL: &str = "http://127.0.0.1:4318";

/// Header carrying the calling agent's display name.
pub const AGENT_HEADER: &str = "X-Canvas-Agent";

const LOOPBACK_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const EXPORT_TIMEOUT: Duration = Duration::from_secs(600);
/// Slack on top of a long-poll's own `seconds` before the HTTP call is abandoned.
const WAIT_SLACK: Duration = Duration::from_secs(30);
const MAX_ERROR_CHARS: usize = 500;

/// `NAPKIN_URL` from the environment, else [`DEFAULT_CANVAS_URL`].
pub fn canvas_url_from_env() -> String {
    std::env::var("NAPKIN_URL")
        .ok()
        .map(|url| url.trim().to_string())
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| DEFAULT_CANVAS_URL.to_string())
}

/// `NAPKIN_TOKEN` from the environment, trimmed, when non-empty.
pub fn canvas_token_from_env() -> Option<String> {
    std::env::var("NAPKIN_TOKEN")
        .ok()
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
}

/// True when `url` points at loopback (`http(s)://localhost`, `127.0.0.0/8`, or `[::1]`).
pub fn is_loopback_url(url: &str) -> bool {
    let trimmed = url.trim();
    let rest = if let Some(after) = trimmed
        .get(..8)
        .filter(|prefix| prefix.eq_ignore_ascii_case("https://"))
        .map(|_| &trimmed[8..])
    {
        after
    } else if let Some(after) = trimmed
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("http://"))
        .map(|_| &trimmed[7..])
    {
        after
    } else {
        return false;
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if host_port.is_empty() {
        return false;
    }

    if let Some(after_open) = host_port.strip_prefix('[') {
        let Some((inside, tail)) = after_open.split_once(']') else {
            return false;
        };
        if !tail.is_empty() && !tail.starts_with(':') {
            return false;
        }
        return inside.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback());
    }

    let host = host_port.split_once(':').map_or(host_port, |(h, _)| h);
    let host_lower = host.to_ascii_lowercase();
    let host_trimmed = host_lower.trim_end_matches('.');
    if host_trimmed == "localhost" {
        return true;
    }
    host_trimmed
        .parse::<Ipv4Addr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// Thin, cloneable client for the canvas HTTP API.
#[derive(Clone)]
pub struct CanvasClient {
    http: reqwest::Client,
    base_url: String,
    token: Option<String>,
}

impl fmt::Debug for CanvasClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CanvasClient")
            .field("http", &self.http)
            .field("base_url", &self.base_url)
            .field("token", &self.token.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

impl CanvasClient {
    pub fn new(base_url: String) -> Self {
        Self::with_token(base_url, None)
    }

    pub fn with_token(base_url: String, token: Option<String>) -> Self {
        let trimmed = base_url.trim().trim_end_matches('/');
        let base_url = if trimmed.is_empty() {
            DEFAULT_CANVAS_URL.to_string()
        } else {
            trimmed.to_string()
        };
        let token = token
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let loopback = is_loopback_url(&base_url);
        let connect_timeout = if loopback {
            LOOPBACK_CONNECT_TIMEOUT
        } else {
            CONNECT_TIMEOUT
        };
        // Loopback traffic bypasses HTTP(S)_PROXY; remote HTTPS servers use system/corporate
        // proxies as configured. No global timeout, because long-polls (`mention.wait`,
        // `events.wait`) set their own per request.
        let mut builder = reqwest::Client::builder().connect_timeout(connect_timeout);
        if loopback {
            builder = builder.no_proxy();
        }
        let http = builder.build().unwrap_or_else(|_| reqwest::Client::new());
        Self {
            http,
            base_url,
            token,
        }
    }

    /// Base URL without a trailing slash.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Full endpoint URL for one operation.
    pub fn endpoint(&self, op: &str, project: &str) -> String {
        format!(
            "{}/api/{}?project={}",
            self.base_url,
            encode(op),
            encode(project)
        )
    }

    /// Call one operation. Non-2xx responses become [`McpError::Api`] carrying the server's
    /// `{"error": "..."}` message verbatim (with a hint on generic 401 responses).
    pub async fn call(
        &self,
        op: &str,
        project: &str,
        agent: Option<&str>,
        payload: Value,
    ) -> Result<Value, McpError> {
        let body = serde_json::to_vec(&payload)?;
        let mut request = self
            .http
            .post(self.endpoint(op, project))
            .timeout(request_timeout(op, &payload))
            .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
            .body(body);
        if let Some(token) = &self.token {
            let value = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
                McpError::InvalidParams(
                    "NAPKIN_TOKEN cannot be sent in an HTTP Authorization header".to_string(),
                )
            })?;
            request = request.header(AUTHORIZATION, value);
        }
        if let Some(agent) = agent {
            let value = HeaderValue::from_str(agent).map_err(|_| {
                McpError::InvalidParams(format!(
                    "agent name `{agent}` cannot be sent in an HTTP header"
                ))
            })?;
            request = request.header(AGENT_HEADER, value);
        }

        let response = request
            .send()
            .await
            .map_err(|e| self.transport_error(op, &e))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|e| self.transport_error(op, &e))?;

        if !status.is_success() {
            return Err(McpError::Api {
                status: status.as_u16(),
                message: error_message(status.as_u16(), status.canonical_reason(), &bytes),
            });
        }
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(json!({ "ok": true }));
        }
        Ok(serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned())))
    }

    fn transport_error(&self, op: &str, error: &reqwest::Error) -> McpError {
        if error.is_timeout() {
            McpError::Timeout { op: op.to_string() }
        } else if error.is_connect() {
            McpError::Unreachable {
                base_url: self.base_url.clone(),
                reason: root_cause(error),
            }
        } else {
            McpError::Http(root_cause(error))
        }
    }
}

/// Per-request timeout: long-polls get their own `seconds` plus slack; PDF export gets extra time.
fn request_timeout(op: &str, payload: &Value) -> Duration {
    match op {
        "mention.wait" | "events.wait" => {
            let seconds = payload
                .get("seconds")
                .and_then(Value::as_u64)
                .unwrap_or(crate::tools::DEFAULT_WAIT_SECONDS)
                .min(crate::tools::MAX_WAIT_SECONDS);
            Duration::from_secs(seconds) + WAIT_SLACK
        }
        "export.pdf" => EXPORT_TIMEOUT,
        _ => REQUEST_TIMEOUT,
    }
}

/// Extract a clean message from an error body: `{"error": "..."}`, `{"error": {"message": ...}}`,
/// `{"message": "..."}`, plain text, or finally `HTTP 404 Not Found`. Generic `401` messages
/// include a hint to configure `NAPKIN_TOKEN`.
pub fn error_message(status: u16, reason: Option<&str>, body: &[u8]) -> String {
    let raw = extract_error_message(status, reason, body);
    if status == 401 && is_generic_unauthorized(&raw) {
        return format!(
            "{raw} — set NAPKIN_TOKEN (or pass --token) to authenticate with this canvas server"
        );
    }
    raw
}

fn extract_error_message(status: u16, reason: Option<&str>, body: &[u8]) -> String {
    if let Ok(value) = serde_json::from_slice::<Value>(body) {
        let candidate = match &value {
            Value::Object(map) => match map.get("error") {
                Some(Value::String(message)) => Some(message.clone()),
                Some(Value::Object(inner)) => inner
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                _ => map
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            },
            Value::String(message) => Some(message.clone()),
            _ => None,
        };
        if let Some(message) = candidate.filter(|m| !m.trim().is_empty()) {
            return message.trim().to_string();
        }
    }
    let text = String::from_utf8_lossy(body);
    let text = text.trim();
    if !text.is_empty() && !text.starts_with('{') && !text.starts_with('<') {
        let mut clipped: String = text.chars().take(MAX_ERROR_CHARS).collect();
        if text.chars().count() > MAX_ERROR_CHARS {
            clipped.push('…');
        }
        return clipped;
    }
    match reason {
        Some(reason) => format!("HTTP {status} {reason}"),
        None => format!("HTTP {status}"),
    }
}

fn is_generic_unauthorized(message: &str) -> bool {
    let lower = message.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "" | "unauthorized"
            | "http 401"
            | "http 401 unauthorized"
            | "authentication required"
            | "invalid credentials"
    )
}

/// Innermost error message (e.g. `Connection refused (os error 61)`).
fn root_cause(error: &(dyn std::error::Error + 'static)) -> String {
    let mut current = error;
    while let Some(source) = current.source() {
        current = source;
    }
    current.to_string()
}

/// Percent-encode everything outside RFC 3986 unreserved characters.
fn encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
