//! The Axum router: `POST /api/{op}?project=NAME`, `GET /api/events?project=NAME` (SSE),
//! `GET /media/{project}/{file}` and `GET /health`.
//!
//! Request and response field names match `canvas-mcp`'s tool schemas (camelCase). The calling
//! agent is named by the `X-Canvas-Agent` header (or an `agent` body field); every call it makes
//! refreshes its live presence: status, the card it is on and its cursor.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::convert::Infallible;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use canvas_html::{StylePatch, content_revision, decode_entities, write_atomic};
use canvas_model::{
    AgentStatus, Board, BoardEvent, ByteSpan, Card, CardAddInput, CardKind, CardUpdate, Claim,
    DrawInput, Edge, ElementPin, HumanSelection, ModelError, Point, Rect, areas, artboard_frame,
    extract_mentions, next_sheet_number, now_ms, placement, preset_viewport, safe_name,
    sanitize_agent_name, sheet_code,
};
use canvas_render::PdfCompression;
use futures_util::stream::{self, Stream, StreamExt};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;
use tokio_stream::wrappers::{BroadcastStream, IntervalStream};

use crate::ServerError;
use crate::auth;
use crate::collab::{EVENT_TYPES, ProjectHub, event_json, event_type};
use crate::server::{AppState, artboard_written, is_loopback_host};

/// Header naming the calling agent.
pub const AGENT_HEADER: &str = "x-canvas-agent";

/// Every `POST /api/{op}` operation.
pub const OPERATIONS: &[&str] = &[
    "board.get",
    "card.add",
    "card.update",
    "card.delete",
    "connect",
    "disconnect",
    "board.restore",
    "show",
    "draw",
    "artboard.list",
    "artboard.open",
    "artboard.create",
    "artboard.duplicate",
    "artboard.inspect",
    "artboard.tree",
    "artboard.patch",
    "artboard.shot",
    "export.pdf",
    "fonts.list",
    "font.install",
    "selection.get",
    "selection.set",
    "agents.list",
    "agent.join",
    "agent.cursor",
    "agent.claim",
    "agent.release",
    "agent.broadcast",
    "mentions",
    "mention.reply",
    "mention.done",
    "mention.wait",
    "events.wait",
    "projects.list",
    "projects.create",
    "file.read",
    "file.write",
];

/// Default and longest `mention.wait` / `events.wait` call, in seconds.
pub const DEFAULT_WAIT_SECONDS: u64 = 50;
pub const MAX_WAIT_SECONDS: u64 = 240;
/// Default and allowed claim lease, in seconds.
pub const DEFAULT_CLAIM_TTL_SECONDS: u64 = 300;
/// How often SSE streams send a `ping`.
pub const HEARTBEAT: Duration = Duration::from_secs(15);
/// Largest request body (base64 images for `show`).
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
/// Largest file read or written through `file.read` / `file.write` (20 MB).
const MAX_FILE_BYTES: usize = 20 * 1024 * 1024;
/// Most cards one `show` sheet holds.
const MAX_SHEET: usize = 12;

/// The complete router over `state`.
pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(crate::web::index))
        .route("/app.css", get(crate::web::app_css))
        .route("/app.js", get(crate::web::app_js))
        .route("/health", get(health))
        .route("/api/auth/me", get(auth_me))
        .route("/api/auth/login", post(auth_login))
        .route("/api/auth/logout", post(auth_logout))
        .route("/api/events", get(events_stream))
        .route(
            "/api/{op}",
            post(api).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
        )
        .route("/media/{project}/{file}", get(media))
        .route("/render/{project}/{card_id}", get(render_artboard))
        .route("/export/{project}/{filename}", get(export_project_pdf))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            security_guard,
        ))
        .with_state(state)
}

// ---------------------------------------------------------------------------------------------
// Security guard (DNS rebinding, Origin/CSRF + CORS, token authentication)
// ---------------------------------------------------------------------------------------------

/// `host[:port]` without the port (IPv6 literals keep their brackets stripped).
fn host_name(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    authority
        .rsplit_once(':')
        .map_or(authority, |(host, _)| host)
}

fn public_url_host(public_url: Option<&str>) -> Option<String> {
    let parsed = url::Url::parse(public_url?.trim()).ok()?;
    let host = parsed.host_str()?;
    Some(
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .to_string(),
    )
}

fn public_url_origin(public_url: Option<&str>) -> Option<String> {
    let parsed = url::Url::parse(public_url?.trim()).ok()?;
    let origin = parsed.origin().ascii_serialization();
    (origin != "null").then_some(origin)
}

fn attach_cors_headers(response: &mut Response, origin: &str, preflight: bool) {
    let headers = response.headers_mut();
    if let Ok(val) = HeaderValue::from_str(origin) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, val);
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static("true"),
    );
    headers.append(header::VARY, HeaderValue::from_static("Origin"));
    if preflight {
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Content-Type, Authorization, X-Canvas-Token, X-Canvas-Agent"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, OPTIONS"),
        );
    }
}

fn is_public_path(path: &str) -> bool {
    matches!(
        path,
        "/health"
            | "/"
            | "/app.css"
            | "/app.js"
            | "/api/auth/login"
            | "/api/auth/logout"
            | "/api/auth/me"
    )
}

/// Refuses DNS rebinding on loopback binds, enforces Origin/CSRF and CORS allowlist, and checks
/// bearer token / session cookie authentication when `config.token` is set.
async fn security_guard(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    let headers = request.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::trim)
        .unwrap_or("");

    // 1. DNS rebinding guard on loopback binds (still allowing reverse-proxied public_url hosts).
    if is_loopback_host(&state.config.host) && !host.is_empty() {
        let req_host = host_name(host);
        let matches_public = public_url_host(state.config.public_url.as_deref())
            .is_some_and(|pub_host| req_host.eq_ignore_ascii_case(&pub_host));
        if !is_loopback_host(req_host) && !matches_public {
            return ServerError::Forbidden(format!(
                "This canvas only answers requests addressed to localhost, not {host}"
            ))
            .into_response();
        }
    }

    // 2. Origin / CSRF guard & CORS allowlist.
    let mut cors_origin: Option<String> = None;
    if let Some(origin_header) = headers.get(header::ORIGIN) {
        let Ok(raw_origin) = origin_header.to_str() else {
            return ServerError::Forbidden(
                "Requests from web pages with invalid Origin headers are not accepted".into(),
            )
            .into_response();
        };
        let normalized_origin = raw_origin.trim().trim_end_matches('/');
        let origin_authority = normalized_origin
            .split_once("://")
            .map(|(_, authority)| authority);
        let forwarded_host = headers
            .get("x-forwarded-host")
            .and_then(|h| h.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let matches_host = !host.is_empty()
            && origin_authority.is_some_and(|authority| authority.eq_ignore_ascii_case(host));
        let matches_forwarded = forwarded_host.is_some_and(|fh| {
            origin_authority.is_some_and(|authority| authority.eq_ignore_ascii_case(fh))
        });
        let parsed_origin = url::Url::parse(normalized_origin)
            .ok()
            .map(|u| u.origin().ascii_serialization())
            .filter(|o| o != "null");
        let matches_public =
            public_url_origin(state.config.public_url.as_deref()).is_some_and(|pub_origin| {
                pub_origin.eq_ignore_ascii_case(normalized_origin)
                    || parsed_origin
                        .as_deref()
                        .is_some_and(|o| pub_origin.eq_ignore_ascii_case(o))
            });
        let same_origin = matches_host || matches_forwarded || matches_public;

        let in_allowed_origins = state.config.allowed_origins.iter().any(|allowed| {
            let allowed = allowed.trim().trim_end_matches('/');
            !allowed.is_empty()
                && (allowed == "*" || allowed.eq_ignore_ascii_case(normalized_origin))
        });

        if !same_origin && !in_allowed_origins {
            return ServerError::Forbidden(
                "Requests from web pages are not accepted by the canvas server".into(),
            )
            .into_response();
        }
        if in_allowed_origins {
            cors_origin = Some(raw_origin.trim().to_string());
        }
    }

    // 3. Clean OPTIONS preflight response.
    if request.method() == Method::OPTIONS {
        let mut response = StatusCode::NO_CONTENT.into_response();
        if let Some(origin) = cors_origin.as_deref() {
            attach_cors_headers(&mut response, origin, true);
        }
        return response;
    }

    // 4. Token / session authentication guard.
    if let Some(expected) = state.config.token.as_deref() {
        let path = request.uri().path();
        if !is_public_path(path) && !auth::is_authorized(request.headers(), expected) {
            let mut response = ServerError::unauthorized("Authentication required").into_response();
            if let Some(origin) = cors_origin.as_deref() {
                attach_cors_headers(&mut response, origin, false);
            }
            return response;
        }
    }

    let mut response = next.run(request).await;
    if let Some(origin) = cors_origin.as_deref() {
        attach_cors_headers(&mut response, origin, false);
    }
    response
}

// ---------------------------------------------------------------------------------------------
// Plain routes
// ---------------------------------------------------------------------------------------------

async fn health(State(state): State<Arc<AppState>>) -> Response {
    let mut body = json!({
        "ok": true,
        "service": "napkin-canvas",
        "version": env!("CARGO_PKG_VERSION"),
        "authRequired": state.config.token.is_some(),
    });
    if let Some(public_url) = &state.config.public_url {
        body["publicUrl"] = Value::String(public_url.clone());
    }
    axum::Json(body).into_response()
}

async fn auth_me(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let auth_required = state.config.token.is_some();
    let authenticated = match state.config.token.as_deref() {
        Some(expected) => auth::is_authorized(&headers, expected),
        None => true,
    };
    axum::Json(json!({
        "ok": true,
        "authRequired": auth_required,
        "authenticated": authenticated,
        "defaultProject": state.config.default_project,
        "publicUrl": state.config.public_url,
    }))
    .into_response()
}

#[derive(Debug, Default, Deserialize)]
struct LoginInput {
    #[serde(default)]
    token: String,
}

async fn auth_login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(expected) = state.config.token.as_deref() else {
        return axum::Json(json!({
            "ok": true,
            "authenticated": true,
            "authRequired": false,
        }))
        .into_response();
    };
    let input: LoginInput = match serde_json::from_slice(&body) {
        Ok(input) => input,
        Err(error) => {
            return ServerError::bad_request(format!("Invalid JSON body: {error}")).into_response();
        }
    };
    let candidate = input.token.trim();
    if !auth::constant_time_eq(candidate.as_bytes(), expected.as_bytes()) {
        return ServerError::unauthorized("Invalid token").into_response();
    }
    let secure = auth::is_https_request(&headers, state.config.public_url.as_deref());
    let cookie = auth::build_session_cookie(expected, secure);
    let mut response = axum::Json(json!({
        "ok": true,
        "authenticated": true,
        "authRequired": true,
    }))
    .into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

async fn auth_logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let secure = auth::is_https_request(&headers, state.config.public_url.as_deref());
    let cookie = auth::clear_session_cookie(secure);
    let mut response = axum::Json(json!({
        "ok": true,
        "authenticated": false,
    }))
    .into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

fn project_from(
    query: &HashMap<String, String>,
    body: Option<&Value>,
    state: &AppState,
) -> Result<String, ServerError> {
    let project = query
        .get("project")
        .map(String::as_str)
        .or_else(|| body.and_then(|b| b.get("project")).and_then(Value::as_str))
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .unwrap_or(&state.config.default_project);
    if project.len() > 64 {
        return Err(ServerError::bad_request(
            "project must be at most 64 characters",
        ));
    }
    Ok(safe_name(project)?)
}

fn is_safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn content_type(path: &Path) -> &'static str {
    match extension(path).as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => "application/octet-stream",
    }
}

/// `GET /media/{project}/{file}`: a file from the project's media folder. Scripts never run
/// (sandboxing CSP), and nothing outside the media folder is reachable.
async fn media(
    State(state): State<Arc<AppState>>,
    UrlPath((project, file)): UrlPath<(String, String)>,
) -> Result<Response, ServerError> {
    let project = safe_name(&project)?;
    if !is_safe_file_name(&file) {
        return Err(ServerError::bad_request(format!(
            "Invalid media file name {file:?}"
        )));
    }
    let missing = || ServerError::not_found(format!("No media file {file} in {project}"));
    let dir = state.store.project_dir(&project)?.join("media");
    let dir = tokio::fs::canonicalize(&dir).await.map_err(|_| missing())?;
    let path = tokio::fs::canonicalize(dir.join(&file))
        .await
        .map_err(|_| missing())?;
    if !path.starts_with(&dir) || !path.is_file() {
        return Err(missing());
    }
    let bytes = tokio::fs::read(&path).await.map_err(|_| missing())?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static(content_type(&path)),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(
                    "default-src 'none'; img-src data:; style-src 'unsafe-inline'; sandbox",
                ),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        bytes,
    )
        .into_response())
}

/// `GET /render/{project}/{card_id}?rev=<str>&scale=<f32>`: renders an artboard directly as raw
/// `image/png` bytes with ETag and conditional `304 Not Modified` support.
async fn render_artboard(
    State(state): State<Arc<AppState>>,
    UrlPath((project, card_id)): UrlPath<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response, ServerError> {
    let project = safe_name(&project)?;
    let scale = match query.get("scale") {
        Some(raw) => {
            let parsed = raw
                .trim()
                .parse::<f32>()
                .map_err(|_| ServerError::bad_request(format!("Invalid scale {raw:?}")))?;
            if !parsed.is_finite() {
                return Err(ServerError::bad_request("scale must be a finite number"));
            }
            parsed.clamp(0.25, 2.0)
        }
        None => 1.0,
    };
    let req_rev = query
        .get("rev")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let board = state.board(&project).await?;
    let card = board.find_card(&card_id)?.clone();
    let (_, path, viewport) = artboard_source(card)?;
    let shot = state.worker.shot(path, viewport, None, scale).await?;

    let scale_bits = scale.to_bits();
    let etag = format!("\"{}-{scale_bits}\"", shot.revision);
    let immutable = !shot.revision.is_empty() && req_rev == Some(shot.revision.as_str());
    let cache_control = if immutable {
        "private, max-age=31536000, immutable"
    } else {
        "private, no-cache"
    };

    let matches_etag = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| {
            raw.split(',').any(|part| {
                let part = part.trim();
                let part = part.strip_prefix("W/").unwrap_or(part);
                part == "*" || part == etag
            })
        });

    let etag_header =
        HeaderValue::from_str(&etag).unwrap_or_else(|_| HeaderValue::from_static("\"unknown\""));

    if matches_etag {
        return Ok((
            StatusCode::NOT_MODIFIED,
            [
                (header::ETAG, etag_header),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static(cache_control),
                ),
                (
                    header::X_CONTENT_TYPE_OPTIONS,
                    HeaderValue::from_static("nosniff"),
                ),
            ],
        )
            .into_response());
    }

    let png_bytes = BASE64_STANDARD.decode(&shot.png_base64).map_err(|error| {
        ServerError::internal(format!("Failed to decode rendered PNG: {error}"))
    })?;

    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (header::ETAG, etag_header),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static(cache_control),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        png_bytes,
    )
        .into_response())
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportPdfQuery {
    compression: Option<String>,
    card_ids: Option<String>,
}

fn parse_pdf_compression(raw: Option<&str>) -> Result<PdfCompression, ServerError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(PdfCompression::Original),
        Some(value) => value.parse().map_err(ServerError::bad_request),
    }
}

/// `GET /export/{project}/{filename}`: exports the project's artboards in deck order (or the
/// comma-separated `cardIds` query parameter) as a PDF attachment download. Optional
/// `compression` query parameter: `original` (default), `lossless`, or `share`.
async fn export_project_pdf(
    State(state): State<Arc<AppState>>,
    UrlPath((project, filename)): UrlPath<(String, String)>,
    Query(query): Query<ExportPdfQuery>,
) -> Result<Response, ServerError> {
    let project = safe_name(&project)?;
    if !is_safe_file_name(&filename) || !filename.to_ascii_lowercase().ends_with(".pdf") {
        return Err(ServerError::bad_request(format!(
            "Invalid PDF export filename {filename:?}"
        )));
    }
    let compression = parse_pdf_compression(query.compression.as_deref())?;
    let card_ids: Option<Vec<String>> = query.card_ids.as_deref().map(|raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    });
    let board = state.board(&project).await?;
    let (items, _ids) = collect_pdf_items(&board, card_ids.as_deref())?;
    let exports_dir = state.config.data_dir.join("exports");
    tokio::fs::create_dir_all(&exports_dir)
        .await
        .map_err(|error| {
            ServerError::internal(format!("Cannot create {}: {error}", exports_dir.display()))
        })?;
    let tmp = exports_dir.join(format!("{project}-{}.pdf", uuid::Uuid::new_v4().simple()));
    let export_result = state
        .worker
        .export_pdf_with(items, tmp.clone(), compression)
        .await;
    let (bytes, pages) = match export_result {
        Ok(meta) => {
            let read = tokio::fs::read(&tmp).await;
            let _ = tokio::fs::remove_file(&tmp).await;
            let bytes = read.map_err(|error| {
                ServerError::internal(format!("Cannot read exported PDF: {error}"))
            })?;
            (bytes, meta.pages)
        }
        Err(error) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(error);
        }
    };
    let disposition = format!("attachment; filename=\"{filename}\"");
    let disposition_header = HeaderValue::from_str(&disposition)
        .unwrap_or_else(|_| HeaderValue::from_static("attachment; filename=\"export.pdf\""));
    let bytes_header = HeaderValue::from_str(&bytes.len().to_string())
        .unwrap_or_else(|_| HeaderValue::from_static("0"));
    let pages_header =
        HeaderValue::from_str(&pages.to_string()).unwrap_or_else(|_| HeaderValue::from_static("0"));
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/pdf"),
            ),
            (header::CONTENT_DISPOSITION, disposition_header),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (
                header::HeaderName::from_static("x-canvas-pdf-bytes"),
                bytes_header,
            ),
            (
                header::HeaderName::from_static("x-canvas-pdf-pages"),
                pages_header,
            ),
            (
                header::HeaderName::from_static("x-canvas-pdf-compression"),
                HeaderValue::from_static(compression.as_str()),
            ),
        ],
        bytes,
    )
        .into_response())
}

// ---------------------------------------------------------------------------------------------
// SSE
// ---------------------------------------------------------------------------------------------

fn sse_event(seq: u64, event: &BoardEvent) -> Event {
    let data = serde_json::to_string(&event_json(seq, event)).unwrap_or_else(|_| "{}".into());
    let sse = Event::default().event(event_type(event)).data(data);
    if seq > 0 {
        sse.id(seq.to_string())
    } else {
        sse
    }
}

fn board_event(project: &str, board: &Board) -> BoardEvent {
    BoardEvent::Board {
        project: project.to_string(),
        board: board.clone(),
        areas: areas(board),
    }
}

/// `GET /api/events?project=NAME`: a snapshot (`board`, `presence`, `selection`), then every
/// event as it happens, with a `ping` every 15 s. Reconnecting with `Last-Event-ID` replays
/// what was missed instead of the snapshot.
async fn events_stream(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ServerError> {
    let project = project_from(&query, None, &state)?;
    let hub = state.hub(&project);
    // Subscribe before taking the snapshot so nothing falls in between.
    let live = hub.subscribe();
    let last_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    let mut initial = Vec::new();
    match last_id {
        Some(since) => {
            for (seq, event) in hub.events_since(since, &[]).0 {
                initial.push(sse_event(seq, &event));
            }
        }
        None => {
            let seq = hub.seq();
            let board = state.board(&project).await?;
            initial.push(sse_event(seq, &board_event(&project, &board)));
            initial.push(sse_event(seq, &hub.presence_event()));
            initial.push(sse_event(
                seq,
                &BoardEvent::Selection {
                    project: project.clone(),
                    selection: hub.selection(),
                },
            ));
        }
    }
    let resync_state = Arc::clone(&state);
    let live = BroadcastStream::new(live).filter_map(move |item| {
        let state = Arc::clone(&resync_state);
        let project = project.clone();
        async move {
            match item {
                Ok((seq, event)) => Some(sse_event(seq, &event)),
                // A slow reader missed events: hand it the current board instead.
                Err(BroadcastStreamRecvError::Lagged(_)) => {
                    let board = state.board(&project).await.ok()?;
                    let seq = state.hub(&project).seq();
                    Some(sse_event(seq, &board_event(&project, &board)))
                }
            }
        }
    });
    let pings = IntervalStream::new(tokio::time::interval_at(
        tokio::time::Instant::now() + HEARTBEAT,
        HEARTBEAT,
    ))
    .map(|_| {
        sse_event(
            0,
            &BoardEvent::Ping {
                timestamp_ms: now_ms(),
            },
        )
    });
    let events = stream::iter(initial)
        .chain(stream::select(live, pings))
        .take_until(state.shutdown_signal())
        .map(Ok);
    Ok(Sse::new(events))
}

// ---------------------------------------------------------------------------------------------
// POST /api/{op}
// ---------------------------------------------------------------------------------------------

/// One request's context.
struct Ctx {
    state: Arc<AppState>,
    project: String,
    agent: Option<String>,
    hub: Arc<ProjectHub>,
}

async fn api(
    State(state): State<Arc<AppState>>,
    UrlPath(op): UrlPath<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match handle(state, &op, &query, &headers, &body).await {
        Ok(value) => axum::Json(value).into_response(),
        Err(error) => error.into_response(),
    }
}

fn agent_from(headers: &HeaderMap, body: &Value) -> Result<Option<String>, ServerError> {
    let raw = match headers.get(AGENT_HEADER) {
        Some(value) => Some(value.to_str().map_err(|_| {
            ServerError::bad_request("The X-Canvas-Agent header must be plain ASCII")
        })?),
        None => body.get("agent").and_then(Value::as_str),
    };
    match raw.map(str::trim).filter(|r| !r.is_empty()) {
        None => Ok(None),
        Some(raw) => sanitize_agent_name(raw).map(Some).ok_or_else(|| {
            ServerError::bad_request(format!(
                "Agent name {raw:?} is not usable: use letters, digits, `.`, `_` or `-`"
            ))
        }),
    }
}

async fn handle(
    state: Arc<AppState>,
    op: &str,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<Value, ServerError> {
    if !OPERATIONS.contains(&op) {
        return Err(ServerError::not_found(format!(
            "Unknown operation `{op}`. Operations: {}",
            OPERATIONS.join(", ")
        )));
    }
    let mut body: Value = if body.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        serde_json::from_slice(body)
            .map_err(|error| ServerError::bad_request(format!("Invalid JSON body: {error}")))?
    };
    if !body.is_object() {
        return Err(ServerError::bad_request(
            "The request body must be a JSON object",
        ));
    }
    normalize_presets(&mut body)?;
    let project = project_from(query, Some(&body), &state)?;
    let agent = agent_from(headers, &body)?;
    let hub = state.hub(&project);
    let ctx = Ctx {
        state,
        project,
        agent,
        hub,
    };
    ctx.touch(op);
    dispatch(&ctx, op, body).await
}

async fn dispatch(ctx: &Ctx, op: &str, body: Value) -> Result<Value, ServerError> {
    match op {
        "board.get" => board_get(ctx).await,
        "card.add" => card_add(ctx, parse(body)?).await,
        "card.update" => card_update(ctx, parse(body)?).await,
        "card.delete" => card_delete(ctx, parse(body)?).await,
        "connect" => connect(ctx, parse(body)?).await,
        "disconnect" => disconnect(ctx, parse(body)?).await,
        "board.restore" => board_restore(ctx, parse(body)?).await,
        "show" => show(ctx, parse(body)?).await,
        "draw" => draw(ctx, parse(body)?).await,
        "artboard.list" => artboard_list(ctx).await,
        "artboard.open" => artboard_open(ctx, parse(body)?).await,
        "artboard.create" => artboard_create(ctx, parse(body)?).await,
        "artboard.duplicate" => artboard_duplicate(ctx, parse(body)?).await,
        "artboard.inspect" => artboard_inspect(ctx, parse(body)?).await,
        "artboard.tree" => artboard_tree(ctx, parse(body)?).await,
        "artboard.patch" => artboard_patch(ctx, parse(body)?).await,
        "artboard.shot" => artboard_shot(ctx, parse(body)?).await,
        "export.pdf" => export_pdf(ctx, parse(body)?).await,
        "fonts.list" => fonts_list(ctx, parse(body)?).await,
        "font.install" => font_install(ctx, parse(body)?).await,
        "selection.get" => selection_get(ctx, parse(body)?).await,
        "selection.set" => selection_set(ctx, parse(body)?).await,
        "agents.list" => agents_list(ctx),
        "agent.join" => agent_join(ctx, parse(body)?),
        "agent.cursor" => agent_cursor(ctx, parse(body)?).await,
        "agent.claim" => agent_claim(ctx, parse(body)?).await,
        "agent.release" => agent_release(ctx, parse(body)?).await,
        "agent.broadcast" => agent_broadcast(ctx, parse(body)?).await,
        "mentions" => mentions(ctx, parse(body)?).await,
        "mention.reply" => mention_reply(ctx, parse(body)?).await,
        "mention.done" => mention_done(ctx, parse(body)?).await,
        "mention.wait" => mention_wait(ctx, parse(body)?).await,
        "events.wait" => events_wait(ctx, parse(body)?).await,
        "projects.list" => projects_list(ctx).await,
        "projects.create" => projects_create(ctx, parse(body)?).await,
        "file.read" => file_read(ctx, parse(body)?).await,
        "file.write" => file_write(ctx, parse(body)?).await,
        other => Err(ServerError::not_found(format!(
            "Unknown operation `{other}`"
        ))),
    }
}

fn parse<T: DeserializeOwned>(body: Value) -> Result<T, ServerError> {
    serde_json::from_value(body)
        .map_err(|error| ServerError::bad_request(format!("Invalid input: {error}")))
}

fn to_json(value: impl serde::Serialize) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// `value` (an object) with `extra`'s fields added in front.
fn merged(extra: Value, value: impl serde::Serialize) -> Value {
    let mut out = match extra {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    if let Value::Object(map) = to_json(value) {
        for (key, value) in map {
            out.entry(key).or_insert(value);
        }
    }
    Value::Object(out)
}

/// Turns viewport preset names (`"phone"`) in every `viewport` and `sizes` field into `[w, h]`.
fn normalize_presets(value: &mut Value) -> Result<(), ServerError> {
    let resolve = |name: &str| {
        preset_viewport(name)
            .map(|[w, h]| json!([w, h]))
            .ok_or_else(|| {
                ServerError::bad_request(format!(
                    "Unknown viewport preset `{name}`: use slide, hd, desktop, tablet, phone, a4, square or [w, h]"
                ))
            })
    };
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                match (key.as_str(), &mut *child) {
                    ("viewport", Value::String(name)) => *child = resolve(name)?,
                    ("sizes", Value::Array(items)) => {
                        for item in items.iter_mut() {
                            if let Value::String(name) = item {
                                *item = resolve(name)?;
                            }
                        }
                    }
                    _ => normalize_presets(child)?,
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                normalize_presets(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn check_viewport(viewport: Option<[u32; 2]>) -> Result<(), ServerError> {
    match viewport {
        Some([w, h]) if !(1..=16_384).contains(&w) || !(1..=16_384).contains(&h) => Err(
            ServerError::bad_request(format!("viewport {w}x{h} is out of range (1-16384 px)")),
        ),
        _ => Ok(()),
    }
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn extension(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn is_html(path: &Path) -> bool {
    matches!(extension(path).as_str(), "html" | "htm")
}

fn is_image(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "svg"
    )
}

fn is_url(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path_string(path))
}

impl Ctx {
    fn require_agent(&self) -> Result<&str, ServerError> {
        self.agent.as_deref().ok_or_else(|| {
            ServerError::bad_request(
                "Say which agent you are: pass agent (or the X-Canvas-Agent header)",
            )
        })
    }

    /// Refreshes the calling agent's presence and sets its status from the operation.
    fn touch(&self, op: &str) {
        let Some(agent) = self.agent.as_deref() else {
            return;
        };
        let status = match op {
            "artboard.inspect" | "artboard.tree" | "fonts.list" | "selection.get"
            | "projects.list" | "file.read" => Some(AgentStatus::Inspecting),
            "artboard.patch" | "artboard.create" | "artboard.duplicate" | "font.install"
            | "card.add" | "card.update" | "card.delete" | "connect" | "disconnect"
            | "board.restore" | "show" | "draw" | "artboard.open" | "mention.reply"
            | "mention.done" | "projects.create" | "file.write" => Some(AgentStatus::Editing),
            "artboard.shot" | "export.pdf" => Some(AgentStatus::Rendering),
            "mention.wait" => Some(AgentStatus::WaitingForTag),
            _ => None,
        };
        let keeps_waiting = matches!(op, "events.wait" | "agents.list" | "mentions");
        self.hub.update(|presence, now| {
            let me = presence.upsert(agent, now);
            match status {
                Some(status) => me.status = status,
                None if me.status == AgentStatus::WaitingForTag && !keeps_waiting => {
                    me.status = AgentStatus::Idle;
                }
                None => {}
            }
        });
    }

    /// Puts the calling agent's cursor on `card` (and `selector` inside it).
    fn focus(&self, card: &Card, selector: Option<String>) {
        let Some(agent) = self.agent.as_deref() else {
            return;
        };
        let center = card.rect().center();
        self.hub.update(|presence, now| {
            let me = presence.upsert(agent, now);
            me.card_id = Some(card.id.clone());
            me.element_selector = selector;
            me.cursor = Some(center);
        });
    }

    fn set_status(&self, status: AgentStatus) {
        if let Some(agent) = self.agent.as_deref() {
            self.hub
                .update(|presence, now| presence.upsert(agent, now).status = status);
        }
    }

    async fn board(&self) -> Result<Board, ServerError> {
        self.state.board(&self.project).await
    }

    async fn store<T, E>(
        &self,
        work: impl FnOnce(&canvas_model::Store, &str, Option<&str>) -> Result<T, E> + Send + 'static,
    ) -> Result<T, ServerError>
    where
        T: Send + 'static,
        E: Into<ServerError> + Send + 'static,
    {
        let project = self.project.clone();
        let agent = self.agent.clone();
        self.state
            .run_store(move |store| work(store, &project, agent.as_deref()))
            .await
    }

    /// An existing file: absolute, `~/`-relative, or relative to the project folder.
    fn resolve_file(&self, raw: &str) -> Result<PathBuf, ServerError> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(ServerError::bad_request("The file path is empty"));
        }
        let path = match raw.strip_prefix("~/") {
            Some(rest) => std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(rest),
            None => PathBuf::from(raw),
        };
        let path = if path.is_relative() {
            self.state.project_root(&self.project)?.join(path)
        } else {
            path
        };
        let canonical = std::fs::canonicalize(&path).map_err(|_| {
            ServerError::not_found(format!(
                "No file at {}: write it first, then pass its path",
                path.display()
            ))
        })?;
        if !canonical.is_file() {
            return Err(ServerError::bad_request(format!(
                "{} is not a file",
                canonical.display()
            )));
        }
        Ok(canonical)
    }

    fn html_file(&self, raw: &str) -> Result<PathBuf, ServerError> {
        let file = self.resolve_file(raw)?;
        if !is_html(&file) {
            return Err(ServerError::bad_request(format!(
                "{} is not an .html file",
                file.display()
            )));
        }
        Ok(file)
    }

    /// An image reference for a card: an http(s) URL as is, else an existing local file.
    fn image_ref(&self, raw: &str) -> Result<String, ServerError> {
        if is_url(raw) {
            return Ok(raw.trim().to_string());
        }
        let file = self.resolve_file(raw)?;
        if !is_image(&file) {
            return Err(ServerError::bad_request(format!(
                "{} is not an image (png, jpg, gif, webp, avif or svg)",
                file.display()
            )));
        }
        Ok(path_string(&file))
    }

    /// What an `.html` file says about itself: title, viewport hint, revision.
    fn probe(&self, file: &Path) -> Result<Probe, ServerError> {
        let bytes = std::fs::read(file).map_err(|error| {
            ServerError::internal(format!("Cannot read {}: {error}", file.display()))
        })?;
        let html = String::from_utf8(bytes)
            .map_err(|_| ServerError::bad_request(format!("{} is not UTF-8", file.display())))?;
        let discovered = self
            .state
            .discovered_artboards()
            .into_iter()
            .find(|a| a.path == file);
        Ok(Probe {
            revision: content_revision(&html),
            title: discovered
                .as_ref()
                .map(|a| a.title.clone())
                .or_else(|| html_title(&html)),
            viewport: discovered
                .map(|a| a.viewport)
                .or_else(|| meta_viewport(&html)),
        })
    }

    /// The artboard card `id_or_code`, its source file and viewport.
    async fn artboard(&self, id_or_code: &str) -> Result<(Card, PathBuf, [u32; 2]), ServerError> {
        let board = self.board().await?;
        let card = board.find_card(id_or_code)?.clone();
        artboard_source(card)
    }
}

fn artboard_source(card: Card) -> Result<(Card, PathBuf, [u32; 2]), ServerError> {
    let label = card.code.clone().unwrap_or_else(|| card.id.clone());
    if card.kind != CardKind::Artboard {
        return Err(ServerError::bad_request(format!(
            "{label} is not an HTML artboard"
        )));
    }
    let path = card
        .html_path
        .clone()
        .ok_or_else(|| ServerError::bad_request(format!("Artboard {label} has no htmlPath")))?;
    let viewport = card.viewport_or_default();
    Ok((card, PathBuf::from(path), viewport))
}

struct Probe {
    revision: String,
    title: Option<String>,
    viewport: Option<[u32; 2]>,
}

fn find_ascii_ci(hay: &str, from: usize, needle: &str) -> Option<usize> {
    let hay_bytes = hay.as_bytes();
    let needle = needle.as_bytes();
    (from..hay_bytes.len().saturating_sub(needle.len() - 1))
        .find(|&i| hay_bytes[i..i + needle.len()].eq_ignore_ascii_case(needle))
}

/// `<title>` text, entities decoded, whitespace collapsed.
fn html_title(html: &str) -> Option<String> {
    let open = find_ascii_ci(html, 0, "<title")?;
    let start = html[open..].find('>')? + open + 1;
    let end = find_ascii_ci(html, start, "</title")?;
    let text = decode_entities(&html[start..end]);
    let title = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!title.is_empty()).then_some(title)
}

/// `<meta name="canvas-viewport" content="1920x1080">`.
fn meta_viewport(html: &str) -> Option<[u32; 2]> {
    let at = find_ascii_ci(html, 0, "canvas-viewport")?;
    let tag_end = html[at..].find('>')? + at;
    let tag = &html[at..tag_end];
    let content = find_ascii_ci(tag, 0, "content=")? + "content=".len();
    let value: String = tag[content..]
        .trim_start_matches(['"', '\''])
        .chars()
        .take_while(|c| !matches!(c, '"' | '\''))
        .collect();
    let (w, h) = value.split_once(['x', 'X', '×'])?;
    let size = [w.trim().parse().ok()?, h.trim().parse().ok()?];
    (size[0] > 0 && size[1] > 0 && size[0] <= 16_384 && size[1] <= 16_384).then_some(size)
}

/// Pixel size of a PNG, GIF, JPEG, WebP or SVG image.
fn image_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let be16 = |i: usize| -> Option<u32> {
        Some(u32::from(u16::from_be_bytes(
            bytes.get(i..i + 2)?.try_into().ok()?,
        )))
    };
    let le16 = |i: usize| -> Option<u32> {
        Some(u32::from(u16::from_le_bytes(
            bytes.get(i..i + 2)?.try_into().ok()?,
        )))
    };
    let le24 = |i: usize| -> Option<u32> {
        let b = bytes.get(i..i + 3)?;
        Some(u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16)
    };
    let size = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let w = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
        let h = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
        (w, h)
    } else if bytes.starts_with(b"GIF8") {
        (le16(6)?, le16(8)?)
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        let mut i = 2;
        loop {
            while *bytes.get(i)? != 0xFF {
                i += 1;
            }
            while *bytes.get(i)? == 0xFF {
                i += 1;
            }
            let marker = *bytes.get(i)?;
            if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
                break (be16(i + 6)?, be16(i + 4)?);
            }
            i += 1 + be16(i + 1)? as usize;
        }
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        match bytes.get(12..16)? {
            b"VP8 " => (le16(26)? & 0x3FFF, le16(28)? & 0x3FFF),
            b"VP8L" => {
                let bits = u32::from_le_bytes(bytes.get(21..25)?.try_into().ok()?);
                ((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1)
            }
            b"VP8X" => (le24(24)? + 1, le24(27)? + 1),
            _ => return None,
        }
    } else {
        svg_size(std::str::from_utf8(bytes.get(..bytes.len().min(4096))?).ok()?)?
    };
    (size.0 > 0 && size.1 > 0).then_some(size)
}

fn svg_size(text: &str) -> Option<(u32, u32)> {
    let start = find_ascii_ci(text, 0, "<svg")?;
    let end = text[start..].find('>')? + start;
    let tag = &text[start..end];
    let attr = |name: &str| -> Option<String> {
        let at = find_ascii_ci(tag, 0, &format!(" {name}="))? + name.len() + 2;
        let quote = tag[at..].chars().next()?;
        let rest = &tag[at + quote.len_utf8()..];
        Some(rest[..rest.find(quote)?].to_string())
    };
    let number = |s: &str| -> Option<f64> {
        s.trim()
            .trim_end_matches("px")
            .parse::<f64>()
            .ok()
            .filter(|v| *v > 0.0)
    };
    if let (Some(w), Some(h)) = (
        attr("width").as_deref().and_then(number),
        attr("height").as_deref().and_then(number),
    ) {
        return Some((w.round() as u32, h.round() as u32));
    }
    let view_box = attr("viewBox")?;
    let parts: Vec<f64> = view_box
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .filter_map(|p| p.parse().ok())
        .collect();
    (parts.len() == 4 && parts[2] > 0.0 && parts[3] > 0.0)
        .then(|| (parts[2].round() as u32, parts[3].round() as u32))
}

/// On-board size of an image card: as for artboards, 480 wide (less for tall images).
fn image_frame(size: Option<(u32, u32)>) -> (f64, f64) {
    let (w, h) = size.unwrap_or((320, 240));
    artboard_frame([w, h])
}

// ---------------------------------------------------------------------------------------------
// Board operations
// ---------------------------------------------------------------------------------------------

async fn board_get(ctx: &Ctx) -> Result<Value, ServerError> {
    let board = ctx.board().await?;
    let mentions = extract_mentions(&board, ctx.agent.as_deref(), false);
    let (agents, claims) = ctx.hub.agents_and_claims();
    let mut body = json!({
        "project": ctx.project,
        "areas": areas(&board),
        "cards": board.cards,
        "edges": board.edges,
        "mentions": mentions,
        "agents": agents,
        "claims": claims,
        "selection": ctx.hub.selection(),
    });
    if !board.excluded_artboards.is_empty() {
        body["excludedArtboards"] = json!(board.excluded_artboards);
    }
    Ok(body)
}

async fn card_add(ctx: &Ctx, mut input: CardAddInput) -> Result<Value, ServerError> {
    check_viewport(input.viewport)?;
    match input.kind {
        CardKind::Artboard => {
            let raw = input
                .html_path
                .clone()
                .ok_or_else(|| ServerError::bad_request("An artboard needs htmlPath"))?;
            let file = ctx.html_file(&raw)?;
            let probe = ctx.probe(&file)?;
            input.html_path = Some(path_string(&file));
            input.revision = Some(probe.revision);
            input.viewport = input.viewport.or(probe.viewport).or(Some([1920, 1080]));
            if input.title.is_none() {
                input.title = Some(probe.title.unwrap_or_else(|| file_stem(&file)));
            }
        }
        CardKind::Image => {
            let raw = input.image.clone().ok_or_else(|| {
                ServerError::bad_request("An image card needs image (a path or URL)")
            })?;
            let image = ctx.image_ref(&raw)?;
            if input.w.is_none() && input.h.is_none() && !is_url(&image) {
                let size = std::fs::read(&image).ok().and_then(|b| image_size(&b));
                let (w, h) = image_frame(size);
                input.w = Some(w);
                input.h = Some(h);
            }
            if input.title.is_none() && !is_url(&image) {
                input.title = Some(file_stem(Path::new(&image)));
            }
            input.image = Some(image);
        }
        _ => {}
    }
    let coded = matches!(input.kind, CardKind::Artboard | CardKind::Image) && input.code.is_none();
    let card = ctx
        .store(move |store, project, agent| {
            store.transact(project, |board| {
                if coded {
                    input.code = Some(sheet_code(next_sheet_number(board), 0));
                }
                board.add_card(input, agent)
            })
        })
        .await?;
    ctx.focus(&card, None);
    Ok(to_json(card))
}

async fn card_update(ctx: &Ctx, mut patch: CardUpdate) -> Result<Value, ServerError> {
    check_viewport(patch.viewport)?;
    if let Some(raw) = patch.html_path.clone() {
        let file = ctx.html_file(&raw)?;
        if patch.revision.is_none() {
            patch.revision = Some(ctx.probe(&file)?.revision);
        }
        patch.html_path = Some(path_string(&file));
    }
    if let Some(raw) = patch.image.clone() {
        patch.image = Some(ctx.image_ref(&raw)?);
    }
    let card = ctx
        .store(move |store, project, agent| store.update_card(project, patch, agent))
        .await?;
    ctx.focus(&card, None);
    Ok(to_json(card))
}

#[derive(Debug, Default, Deserialize)]
struct DeleteInput {
    id: Option<String>,
    #[serde(default)]
    ids: Vec<String>,
    kind: Option<CardKind>,
    /// Must be true to delete every card of `kind` (no `id`/`ids` given).
    #[serde(default)]
    all: bool,
}

async fn card_delete(ctx: &Ctx, input: DeleteInput) -> Result<Value, ServerError> {
    let mut ids = input.ids;
    if let Some(id) = input.id {
        ids.insert(0, id);
    }
    let kind = input.kind;
    if ids.is_empty() && kind.is_none() {
        return Err(ServerError::bad_request(
            "Pass at least one of id, ids or kind",
        ));
    }
    // A request that names no card would otherwise take every card of the kind with it. An
    // empty `ids` is easy to send by accident (a lost selection, a retry after a reconnect),
    // so wiping a whole kind has to be asked for in so many words.
    if ids.is_empty() && !input.all {
        return Err(ServerError::bad_request(
            "This would delete every card of that kind. Pass ids to delete specific cards, or \
             \"all\": true to delete them all",
        ));
    }
    ctx.store(move |store, project, agent| {
        store.transact(project, |board| {
            let before = board.clone();
            let gone = board.delete_cards(&ids, kind);
            if gone.is_empty() && !ids.is_empty() && kind.is_none() {
                return Err(ModelError::CardNotFound {
                    name: ids.join(", "),
                    known: "Nothing was deleted.".to_owned(),
                });
            }
            tracing::info!(
                project,
                agent = agent.unwrap_or("-"),
                asked = ?ids,
                kind = ?kind,
                deleted = gone.len(),
                cards_before = before.cards.len(),
                cards_after = board.cards.len(),
                excluded_before = before.excluded_artboards.len(),
                excluded_after = board.excluded_artboards.len(),
                "card.delete"
            );
            let cards: Vec<Card> = before
                .cards
                .into_iter()
                .filter(|card| gone.contains(&card.id))
                .collect();
            let edges: Vec<Edge> = before
                .edges
                .into_iter()
                .filter(|edge| !board.edges.iter().any(|kept| kept.id == edge.id))
                .collect();
            Ok(json!({ "ids": gone, "cards": cards, "edges": edges }))
        })
    })
    .await
}

#[derive(Debug, Deserialize)]
struct ConnectInput {
    from: String,
    to: String,
}

async fn connect(ctx: &Ctx, input: ConnectInput) -> Result<Value, ServerError> {
    let edge = ctx
        .store(move |store, project, _| store.connect(project, &input.from, &input.to))
        .await?;
    Ok(to_json(edge))
}

#[derive(Debug, Deserialize)]
struct DisconnectInput {
    id: String,
}

async fn disconnect(ctx: &Ctx, input: DisconnectInput) -> Result<Value, ServerError> {
    let id = input.id.clone();
    let removed = ctx
        .store(move |store, project, _| store.disconnect(project, &input.id))
        .await?;
    Ok(json!({ "id": id, "removed": removed }))
}

#[derive(Debug, Deserialize)]
struct RestoreInput {
    #[serde(default)]
    cards: Vec<Card>,
    #[serde(default)]
    edges: Vec<Edge>,
    #[serde(default)]
    replace: bool,
    #[serde(default)]
    unlink: Vec<String>,
}

async fn board_restore(ctx: &Ctx, input: RestoreInput) -> Result<Value, ServerError> {
    let restored = ctx
        .store(move |store, project, agent| {
            tracing::info!(
                project,
                agent = agent.unwrap_or("-"),
                cards = input.cards.len(),
                edges = input.edges.len(),
                replace = input.replace,
                unlink = input.unlink.len(),
                "board.restore"
            );
            store.restore(
                project,
                input.cards,
                input.edges,
                input.replace,
                &input.unlink,
            )
        })
        .await?;
    Ok(to_json(restored))
}

async fn draw(ctx: &Ctx, input: DrawInput) -> Result<Value, ServerError> {
    if input.items.is_empty() {
        return Err(ServerError::bad_request("draw needs at least one item"));
    }
    let drawn = ctx
        .store(move |store, project, agent| store.draw_sketch(project, input, agent))
        .await?;
    if let Some(first) = drawn.cards.first() {
        ctx.focus(first, None);
    }
    Ok(to_json(drawn))
}

// ---------------------------------------------------------------------------------------------
// show
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct ShowItem {
    path: Option<String>,
    url: Option<String>,
    data: Option<String>,
    filename: Option<String>,
    label: Option<String>,
    viewport: Option<[u32; 2]>,
    sizes: Option<Vec<[u32; 2]>>,
}

#[derive(Debug, Deserialize)]
struct ShowInput {
    items: Vec<ShowItem>,
    title: Option<String>,
    text: Option<String>,
    #[serde(default)]
    sequence: bool,
    after: Option<String>,
    #[serde(rename = "in")]
    in_area: Option<String>,
    x: Option<f64>,
    y: Option<f64>,
}

#[derive(Debug, Clone)]
enum Media {
    Page {
        html_path: String,
        viewport: [u32; 2],
        revision: String,
    },
    Image {
        image: String,
    },
}

#[derive(Debug, Clone)]
struct Placed {
    media: Media,
    title: String,
    w: f64,
    h: f64,
}

#[derive(Debug)]
struct Sheet {
    items: Vec<Placed>,
    title: Option<String>,
    text: Option<String>,
    sequence: bool,
    after: Option<String>,
    in_area: Option<String>,
    x: Option<f64>,
    y: Option<f64>,
}

/// A short name for a screen size: the preset it matches, else `WxH`.
fn screen_name([w, h]: [u32; 2]) -> String {
    ["phone", "tablet", "desktop", "hd", "slide", "a4", "square"]
        .into_iter()
        .find(|name| preset_viewport(name) == Some([w, h]))
        .map(str::to_string)
        .unwrap_or_else(|| format!("{w}x{h}"))
}

/// A safe media file name: `<8 hex>-<cleaned name>`.
fn media_name(filename: &str) -> Result<String, ServerError> {
    let base = Path::new(filename.trim())
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_start_matches(['.', '-']).replace("..", ".");
    let path = Path::new(&cleaned);
    if cleaned.is_empty() || !(is_image(path) || is_html(path)) {
        return Err(ServerError::bad_request(format!(
            "filename {filename:?} needs an image or .html extension (png, jpg, gif, webp, avif, svg, html)"
        )));
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    Ok(format!("{}-{cleaned}", &id[..8]))
}

/// Resolves every `show` item to a page or an image (writing base64 `data` into the media
/// folder; those files are returned so a failed show can remove them).
fn gather_media(
    ctx: &Ctx,
    items: Vec<ShowItem>,
    written: &mut Vec<PathBuf>,
) -> Result<Vec<(Placed, Option<String>)>, ServerError> {
    let mut out: Vec<(Placed, Option<String>)> = Vec::new();
    for (index, item) in items.into_iter().enumerate() {
        let sources = [item.path.is_some(), item.url.is_some(), item.data.is_some()]
            .into_iter()
            .filter(|&given| given)
            .count();
        if sources != 1 {
            return Err(ServerError::bad_request(format!(
                "items[{index}] needs exactly one of path, url or data"
            )));
        }
        check_viewport(item.viewport)?;
        for size in item.sizes.iter().flatten() {
            check_viewport(Some(*size))?;
        }
        let file = if let Some(url) = &item.url {
            if !is_url(url) {
                return Err(ServerError::bad_request(format!(
                    "items[{index}].url must be an http(s) URL"
                )));
            }
            None
        } else if let Some(data) = &item.data {
            let filename = item.filename.as_deref().ok_or_else(|| {
                ServerError::bad_request(format!("items[{index}].data needs filename"))
            })?;
            let name = media_name(filename)?;
            let payload = data.trim();
            let payload = payload
                .strip_prefix("data:")
                .and_then(|rest| rest.split_once(','))
                .map_or(payload, |(_, b64)| b64);
            let bytes = BASE64_STANDARD
                .decode(payload.split_whitespace().collect::<String>())
                .map_err(|error| {
                    ServerError::bad_request(format!("items[{index}].data is not base64: {error}"))
                })?;
            let dir = ctx.state.store.media_dir(&ctx.project)?;
            let path = dir.join(name);
            std::fs::write(&path, bytes).map_err(|error| {
                ServerError::internal(format!("Cannot store {}: {error}", path.display()))
            })?;
            written.push(path.clone());
            Some(path)
        } else {
            Some(ctx.resolve_file(item.path.as_deref().unwrap_or_default())?)
        };

        let placed = match (&file, &item.url) {
            (Some(file), _) if is_html(file) => {
                let probe = ctx.probe(file)?;
                let viewport = item
                    .sizes
                    .as_ref()
                    .and_then(|s| s.first().copied())
                    .or(item.viewport)
                    .or(probe.viewport)
                    .unwrap_or([1920, 1080]);
                let (w, h) = artboard_frame(viewport);
                Placed {
                    title: probe.title.unwrap_or_else(|| file_stem(file)),
                    media: Media::Page {
                        html_path: path_string(file),
                        viewport,
                        revision: probe.revision,
                    },
                    w,
                    h,
                }
            }
            (Some(file), _) if is_image(file) => {
                let size = std::fs::read(file).ok().and_then(|b| image_size(&b));
                let (w, h) = image_frame(size);
                Placed {
                    title: file_stem(file),
                    media: Media::Image {
                        image: path_string(file),
                    },
                    w,
                    h,
                }
            }
            (Some(file), _) => {
                return Err(ServerError::bad_request(format!(
                    "{} is neither an .html page nor an image (png, jpg, gif, webp, avif, svg)",
                    file.display()
                )));
            }
            (None, Some(url)) => {
                let host = url
                    .split_once("://")
                    .map(|(_, rest)| rest.split('/').next().unwrap_or(rest))
                    .unwrap_or(url)
                    .to_string();
                if is_html(Path::new(url.split(['?', '#']).next().unwrap_or(url))) {
                    return Err(ServerError::bad_request(format!(
                        "items[{index}]: live pages must be files on disk; pass path for {url}"
                    )));
                }
                let (w, h) = image_frame(None);
                Placed {
                    title: host,
                    media: Media::Image {
                        image: url.trim().to_string(),
                    },
                    w,
                    h,
                }
            }
            (None, None) => unreachable!("exactly one source was checked above"),
        };
        match (&placed.media, &item.sizes) {
            (Media::Page { .. }, Some(sizes)) if !sizes.is_empty() => {
                for size in sizes {
                    let (w, h) = artboard_frame(*size);
                    let mut copy = placed.clone();
                    if let Media::Page { viewport, .. } = &mut copy.media {
                        *viewport = *size;
                    }
                    copy.w = w;
                    copy.h = h;
                    let label = match &item.label {
                        Some(label) => format!("{label} · {}", screen_name(*size)),
                        None => screen_name(*size),
                    };
                    out.push((copy, Some(label)));
                }
            }
            (Media::Image { .. }, Some(sizes)) if !sizes.is_empty() => {
                return Err(ServerError::bad_request(format!(
                    "sizes is for .html pages; {} is not one",
                    placed.title
                )));
            }
            _ => out.push((placed, item.label.clone())),
        }
        if out.len() > MAX_SHEET {
            return Err(ServerError::bad_request(format!(
                "A sheet holds at most {MAX_SHEET} cards, and these items and sizes make more"
            )));
        }
    }
    // Pages of different screen sizes are drawn at one scale, so their real sizes compare.
    let pages: Vec<[u32; 2]> = out
        .iter()
        .filter_map(|(p, _)| match p.media {
            Media::Page { viewport, .. } => Some(viewport),
            Media::Image { .. } => None,
        })
        .collect();
    let shapes: HashSet<[u32; 2]> = pages.iter().copied().collect();
    if shapes.len() > 1 {
        let max_w = pages.iter().map(|v| v[0]).max().unwrap_or(1).max(1);
        let max_h = pages.iter().map(|v| v[1]).max().unwrap_or(1).max(1);
        let scale = (480.0 / f64::from(max_w)).min(400.0 / f64::from(max_h));
        for (placed, _) in &mut out {
            if let Media::Page { viewport, .. } = placed.media {
                placed.w = (f64::from(viewport[0]) * scale).round();
                placed.h = (f64::from(viewport[1]) * scale).round();
            }
        }
    }
    Ok(out)
}

const SHEET_GAP: f64 = 20.0;
const SHEET_CAPTION: f64 = 34.0;
const SHEET_BETWEEN: f64 = 24.0;
const SHEET_COLUMNS: usize = 4;
const SHEET_LINKED: f64 = 96.0;

/// Lays a sheet out on the board: a caption note,
/// then the items four across (one row for a sequence, one column after a card), each with a
/// sheet code (`3A`, `3B`, …).
fn place_sheet(
    board: &mut Board,
    sheet: Sheet,
    agent: Option<&str>,
) -> Result<Vec<Card>, ModelError> {
    let source = sheet
        .after
        .as_deref()
        .map(|name| board.find_card(name).cloned())
        .transpose()?;
    let area = sheet
        .in_area
        .as_deref()
        .map(|name| board.find_area(name).cloned())
        .transpose()?;
    let placed_at = sheet.x.is_some() || sheet.y.is_some();
    let inside = if source.is_some() || placed_at {
        None
    } else {
        area
    };
    let count = sheet.items.len();
    let across = if sheet.sequence {
        count
    } else if source.is_some() {
        1
    } else {
        SHEET_COLUMNS
    }
    .max(1);
    let space = if sheet.sequence {
        SHEET_LINKED
    } else {
        SHEET_GAP
    };
    let rows: Vec<&[Placed]> = sheet.items.chunks(across).collect();
    let width = rows
        .iter()
        .map(|row| row.iter().map(|item| item.w + space).sum::<f64>() - space)
        .fold(0.0f64, f64::max);
    let heights: Vec<f64> = rows
        .iter()
        .map(|row| row.iter().map(|item| item.h).fold(0.0f64, f64::max) + SHEET_CAPTION)
        .collect();
    let head = if sheet.title.is_some() || sheet.text.is_some() {
        112.0
    } else {
        0.0
    };
    let tall = head + heights.iter().map(|h| h + SHEET_BETWEEN).sum::<f64>() - SHEET_BETWEEN;
    let next = source.as_ref().map(|source| {
        let edge = source.x + source.w;
        let x = board
            .edges
            .iter()
            .filter(|e| e.from == source.id)
            .filter_map(|e| board.card(&e.to))
            .map(|card| card.x)
            .filter(|&x| x > edge)
            .fold(edge + SHEET_LINKED, f64::min);
        Point::new(x, source.y - head)
    });
    let origin = if let Some(area) = &inside {
        board.room(
            &area.id,
            (width.max(if head > 0.0 { 320.0 } else { 0.0 }), tall),
        )?
    } else {
        let room = placement(
            board,
            Rect::new(
                sheet.x.or(next.map(|p| p.x)).unwrap_or(40.0),
                sheet.y.or(next.map(|p| p.y)).unwrap_or(40.0) - 52.0,
                width,
                52.0 + tall,
            ),
        );
        Point::new(room.x, room.y + 52.0)
    };
    let group = (count > 1 || head > 0.0).then(|| uuid::Uuid::new_v4().to_string());
    let number = next_sheet_number(board);
    let mut cards = Vec::new();
    if head > 0.0 {
        let mut note = CardAddInput::new(CardKind::Note)
            .at(origin.x, origin.y)
            .sized(width.max(320.0), 84.0)
            .exact();
        note.title = sheet.title.clone();
        note.text = sheet.text.clone();
        note.group = group.clone();
        cards.push(board.add_card(note, agent)?);
    }
    let mut shown = Vec::new();
    let mut y = origin.y + head;
    let mut index = 0;
    for (row, height) in rows.iter().zip(&heights) {
        let mut x = origin.x;
        for item in row.iter() {
            let kind = match item.media {
                Media::Page { .. } => CardKind::Artboard,
                Media::Image { .. } => CardKind::Image,
            };
            let mut add = CardAddInput::new(kind)
                .at(x, y)
                .sized(item.w, item.h)
                .exact();
            add.code = Some(sheet_code(number, index));
            add.group = group.clone();
            add.title = Some(item.title.clone());
            match &item.media {
                Media::Page {
                    html_path,
                    viewport,
                    revision,
                } => {
                    add.html_path = Some(html_path.clone());
                    add.viewport = Some(*viewport);
                    add.revision = Some(revision.clone());
                }
                Media::Image { image } => add.image = Some(image.clone()),
            }
            let card = board.add_card(add, agent)?;
            shown.push(card.id.clone());
            cards.push(card);
            index += 1;
            x += item.w + space;
        }
        y += height + SHEET_BETWEEN;
    }
    if sheet.sequence {
        for pair in shown.windows(2) {
            board.connect(&pair[0], &pair[1])?;
        }
    }
    if let Some(source) = &source {
        let targets = if sheet.sequence {
            &shown[..shown.len().min(1)]
        } else {
            &shown[..]
        };
        for target in targets {
            board.connect(&source.id, target)?;
        }
    }
    Ok(cards)
}

async fn show(ctx: &Ctx, input: ShowInput) -> Result<Value, ServerError> {
    if input.items.is_empty() {
        return Err(ServerError::bad_request("show needs at least one item"));
    }
    if input.items.len() > MAX_SHEET {
        return Err(ServerError::bad_request(format!(
            "A sheet holds at most {MAX_SHEET} items"
        )));
    }
    let mut written = Vec::new();
    let gathered = gather_media(ctx, input.items, &mut written);
    let result = match gathered {
        Ok(items) => {
            let sheet = Sheet {
                items: items
                    .into_iter()
                    .map(|(mut placed, label)| {
                        if let Some(label) = label {
                            placed.title = label;
                        }
                        placed
                    })
                    .collect(),
                title: input.title,
                text: input.text,
                sequence: input.sequence,
                after: input.after,
                in_area: input.in_area,
                x: input.x,
                y: input.y,
            };
            ctx.store(move |store, project, agent| {
                store.transact(project, |board| place_sheet(board, sheet, agent))
            })
            .await
        }
        Err(error) => Err(error),
    };
    match result {
        Ok(cards) => {
            if let Some(first) = cards.iter().find(|c| c.code.is_some()) {
                ctx.focus(first, None);
            }
            Ok(json!({ "cards": cards }))
        }
        Err(error) => {
            // No half sheet: drop what this call stored.
            for path in written {
                let _ = std::fs::remove_file(path);
            }
            Err(error)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Artboards
// ---------------------------------------------------------------------------------------------

async fn artboard_list(ctx: &Ctx) -> Result<Value, ServerError> {
    let board = ctx.board().await?;
    let root = ctx.state.project_root(&ctx.project)?;
    let discovered = if ctx.state.is_workspace_project(&ctx.project) {
        ctx.state.discovered_artboards()
    } else {
        let dir = root.clone();
        tokio::task::spawn_blocking(move || canvas_watch::discover_artboards(&dir))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    };
    let on_board = |path: &str| {
        board
            .cards
            .iter()
            .find(|c| c.kind == CardKind::Artboard && c.html_path.as_deref() == Some(path))
    };
    let mut seen = HashSet::new();
    let mut artboards = Vec::new();
    for artboard in &discovered {
        let path = path_string(&artboard.path);
        let card = on_board(&path);
        seen.insert(path.clone());
        artboards.push(json!({
            "path": path,
            "relPath": artboard.rel_path,
            "title": card.and_then(|c| c.title.clone()).unwrap_or_else(|| artboard.title.clone()),
            "viewport": card.and_then(|c| c.viewport).unwrap_or(artboard.viewport),
            "order": card.map_or(Some(artboard.order), |c| c.order),
            "revision": artboard.revision,
            "onBoard": card.is_some(),
            "excluded": card.is_none() && board.is_artboard_excluded(&path),
            "cardId": card.map(|c| c.id.clone()),
            "code": card.and_then(|c| c.code.clone()),
        }));
    }
    for card in board.cards.iter().filter(|c| c.kind == CardKind::Artboard) {
        let Some(path) = card.html_path.as_deref() else {
            continue;
        };
        if !seen.insert(path.to_string()) {
            continue;
        }
        artboards.push(json!({
            "path": path,
            "title": card.title,
            "viewport": card.viewport_or_default(),
            "order": card.order,
            "revision": card.revision,
            "onBoard": true,
            "excluded": false,
            "cardId": card.id,
            "code": card.code,
        }));
    }
    Ok(json!({ "root": path_string(&root), "artboards": artboards }))
}

#[derive(Debug, Deserialize)]
struct OpenInput {
    path: String,
    title: Option<String>,
    viewport: Option<[u32; 2]>,
    order: Option<u32>,
    #[serde(rename = "in")]
    in_area: Option<String>,
    after: Option<String>,
    x: Option<f64>,
    y: Option<f64>,
}

async fn artboard_open(ctx: &Ctx, input: OpenInput) -> Result<Value, ServerError> {
    check_viewport(input.viewport)?;
    let file = ctx.html_file(&input.path)?;
    let probe = ctx.probe(&file)?;
    let html_path = path_string(&file);
    let (card, existing) = ctx
        .store(move |store, project, agent| {
            store.transact(project, |board| {
                let found = board
                    .cards
                    .iter()
                    .find(|c| {
                        c.kind == CardKind::Artboard
                            && c.html_path.as_deref() == Some(html_path.as_str())
                    })
                    .map(|c| c.id.clone());
                if let Some(id) = found {
                    let update = CardUpdate {
                        id,
                        title: input.title,
                        viewport: input.viewport,
                        order: input.order,
                        revision: Some(probe.revision),
                        ..CardUpdate::default()
                    };
                    return Ok((board.update_card(update, agent)?, true));
                }
                let mut add = CardAddInput::new(CardKind::Artboard);
                add.html_path = Some(html_path.clone());
                add.title = input
                    .title
                    .or(probe.title)
                    .or_else(|| Some(file_stem(Path::new(&html_path))));
                add.viewport = input.viewport.or(probe.viewport).or(Some([1920, 1080]));
                add.order = input.order;
                add.revision = Some(probe.revision);
                add.in_area = input.in_area;
                add.after = input.after;
                add.x = input.x;
                add.y = input.y;
                add.code = Some(sheet_code(next_sheet_number(board), 0));
                Ok((board.add_card(add, agent)?, false))
            })
        })
        .await?;
    ctx.focus(&card, None);
    Ok(merged(json!({ "existing": existing }), card))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateInput {
    path: Option<String>,
    title: Option<String>,
    viewport: Option<[u32; 2]>,
    html: Option<String>,
    body: Option<String>,
    stylesheets: Option<Vec<String>>,
    #[serde(rename = "in")]
    in_area: Option<String>,
    after: Option<String>,
    overwrite: Option<bool>,
}

fn escape_html_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_html_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn slash_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn relative_to_root(path: &Path, root: &Path, canon_root: &Path) -> Option<String> {
    if let Ok(rel) = path.strip_prefix(root) {
        return Some(slash_path(rel));
    }
    if let Ok(rel) = path.strip_prefix(canon_root) {
        return Some(slash_path(rel));
    }
    if let Ok(canon) = std::fs::canonicalize(path)
        && let Ok(rel) = canon.strip_prefix(canon_root)
    {
        return Some(slash_path(rel));
    }
    if let Some(parent) = path.parent()
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
        && let Some(file_name) = path.file_name()
    {
        let joined = canon_parent.join(file_name);
        if let Ok(rel) = joined.strip_prefix(canon_root) {
            return Some(slash_path(rel));
        }
    }
    None
}

/// Validates and resolves a new `.html`/`.htm` path strictly inside `root`.
fn resolve_new_html_path(
    root: &Path,
    canon_root: &Path,
    raw: &str,
) -> Result<PathBuf, ServerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ServerError::bad_request("path must not be empty"));
    }
    if trimmed.contains('\0') || trimmed.contains('\\') {
        return Err(ServerError::bad_request(format!(
            "Invalid artboard path {trimmed:?}"
        )));
    }
    let candidate = Path::new(trimmed);
    for comp in candidate.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(ServerError::bad_request(format!(
                "Artboard path {trimmed:?} must not contain `..`"
            )));
        }
    }
    let target = if candidate.is_absolute() {
        let rel = candidate
            .strip_prefix(canon_root)
            .or_else(|_| candidate.strip_prefix(root))
            .map_err(|_| {
                ServerError::bad_request(format!(
                    "Artboard path {trimmed:?} must be inside the project folder {}",
                    canon_root.display()
                ))
            })?;
        canon_root.join(rel)
    } else {
        canon_root.join(candidate)
    };
    if !is_html(&target) {
        return Err(ServerError::bad_request(format!(
            "Artboard path {trimmed:?} must have an .html or .htm extension"
        )));
    }
    // Walk up to the deepest existing ancestor to ensure symlinks cannot escape `canon_root`.
    let mut probe = target.parent();
    while let Some(dir) = probe {
        if dir.exists() {
            let canon_dir = std::fs::canonicalize(dir).map_err(|error| {
                ServerError::internal(format!("Cannot resolve {}: {error}", dir.display()))
            })?;
            if !canon_dir.starts_with(canon_root) {
                return Err(ServerError::bad_request(format!(
                    "Artboard path {trimmed:?} escapes the project folder"
                )));
            }
            break;
        }
        probe = dir.parent();
    }
    if target.exists() {
        let canon_target = std::fs::canonicalize(&target).map_err(|error| {
            ServerError::internal(format!("Cannot resolve {}: {error}", target.display()))
        })?;
        if !canon_target.starts_with(canon_root) {
            return Err(ServerError::bad_request(format!(
                "Artboard path {trimmed:?} escapes the project folder"
            )));
        }
    }
    Ok(target)
}

fn next_auto_artboard_path(dir: &Path) -> PathBuf {
    for n in 1..=10_000u32 {
        let candidate = dir.join(format!("artboard-{n:02}.html"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("artboard-{}.html", uuid::Uuid::new_v4().simple()))
}

fn next_copy_artboard_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}-copy.{ext}"));
    if !first.exists() {
        return first;
    }
    for n in 2..=10_000u32 {
        let candidate = dir.join(format!("{stem}-copy-{n}.{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!(
        "{stem}-copy-{}.{ext}",
        uuid::Uuid::new_v4().simple()
    ))
}

fn build_starter_html(
    title: Option<&str>,
    target: &Path,
    viewport: [u32; 2],
    stylesheets: &[String],
    body: Option<&str>,
) -> String {
    let default_title = file_stem(target);
    let title = title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&default_title);
    let mut out = String::new();
    out.push_str("<!doctype html>\n<html lang=\"en\">\n<head>\n");
    out.push_str("  <meta charset=\"utf-8\">\n");
    out.push_str(&format!(
        "  <meta name=\"canvas-viewport\" content=\"{}x{}\">\n",
        viewport[0], viewport[1]
    ));
    out.push_str(&format!("  <title>{}</title>\n", escape_html_text(title)));
    for href in stylesheets {
        let href = href.trim();
        if !href.is_empty() {
            out.push_str(&format!(
                "  <link rel=\"stylesheet\" href=\"{}\">\n",
                escape_html_attr(href)
            ));
        }
    }
    out.push_str("</head>\n<body>\n");
    if let Some(body) = body
        && !body.is_empty()
    {
        out.push_str(body);
        if !body.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str("</body>\n</html>\n");
    out
}

fn replace_html_title(html: &str, new_title: &str) -> String {
    let Some(open) = find_ascii_ci(html, 0, "<title") else {
        return html.to_string();
    };
    let after_tag = open + "<title".len();
    if let Some(next_byte) = html.as_bytes().get(after_tag)
        && !matches!(next_byte, b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')
    {
        return html.to_string();
    }
    let Some(gt_rel) = html[open..].find('>') else {
        return html.to_string();
    };
    let start = open + gt_rel + 1;
    let Some(end) = find_ascii_ci(html, start, "</title") else {
        return html.to_string();
    };
    let escaped = escape_html_text(new_title);
    let mut out = String::with_capacity(html.len().saturating_sub(end - start) + escaped.len());
    out.push_str(&html[..start]);
    out.push_str(&escaped);
    out.push_str(&html[end..]);
    out
}

async fn artboard_create(ctx: &Ctx, input: CreateInput) -> Result<Value, ServerError> {
    check_viewport(input.viewport)?;
    let root = ctx.state.project_root(&ctx.project)?;
    let canon_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let target = match input.path.as_deref() {
        Some(raw) => resolve_new_html_path(&root, &canon_root, raw)?,
        None => next_auto_artboard_path(&canon_root),
    };
    let existed = target.exists();
    if existed {
        if target.is_dir() {
            return Err(ServerError::bad_request(format!(
                "{} is a directory",
                target.display()
            )));
        }
        if input.overwrite != Some(true) {
            return Err(ServerError::conflict(
                format!(
                    "Artboard file already exists at {}: pass overwrite:true to replace it",
                    target.display()
                ),
                json!({ "path": path_string(&target) }),
            ));
        }
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            ServerError::internal(format!("Cannot create {}: {error}", parent.display()))
        })?;
    }
    let viewport = input.viewport.unwrap_or([1920, 1080]);
    let open_viewport = if input.html.is_some() {
        input.viewport
    } else {
        Some(viewport)
    };
    let stylesheets = input.stylesheets.unwrap_or_default();
    let content = match input.html {
        Some(raw) => raw,
        None => build_starter_html(
            input.title.as_deref(),
            &target,
            viewport,
            &stylesheets,
            input.body.as_deref(),
        ),
    };
    ctx.state.guard.mark_self_write(&target, content.as_bytes());
    let revision = write_atomic(&target, &content)?;
    if existed {
        ctx.state.worker.invalidate(target.clone()).await;
        artboard_written(&ctx.state, &target, revision).await;
    }
    let opened = artboard_open(
        ctx,
        OpenInput {
            path: path_string(&target),
            title: input.title,
            viewport: open_viewport,
            order: None,
            in_area: input.in_area,
            after: input.after,
            x: None,
            y: None,
        },
    )
    .await?;
    let mut extra = json!({ "path": path_string(&target) });
    if let Some(rel) = relative_to_root(&target, &root, &canon_root) {
        extra["relPath"] = Value::String(rel);
    }
    Ok(merged(extra, opened))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DuplicateInput {
    card_id: String,
    path: Option<String>,
    title: Option<String>,
    after: Option<String>,
    #[serde(rename = "in")]
    in_area: Option<String>,
}

async fn artboard_duplicate(ctx: &Ctx, input: DuplicateInput) -> Result<Value, ServerError> {
    let (src_card, src_path, src_viewport) = ctx.artboard(&input.card_id).await?;
    let bytes = std::fs::read(&src_path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            ServerError::not_found(format!("No artboard file at {}", src_path.display()))
        } else {
            ServerError::internal(format!("Cannot read {}: {error}", src_path.display()))
        }
    })?;
    let mut html = String::from_utf8(bytes)
        .map_err(|_| ServerError::bad_request(format!("{} is not UTF-8", src_path.display())))?;
    if let Some(title) = input
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        html = replace_html_title(&html, title);
    }
    let root = ctx.state.project_root(&ctx.project)?;
    let canon_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let target = match input.path.as_deref() {
        Some(raw) => resolve_new_html_path(&root, &canon_root, raw)?,
        None => {
            let canon_src = std::fs::canonicalize(&src_path).unwrap_or_else(|_| src_path.clone());
            let target_dir = canon_src
                .parent()
                .filter(|p| p.starts_with(&canon_root))
                .unwrap_or(&canon_root);
            let stem = file_stem(&src_path);
            let ext = match extension(&src_path).as_str() {
                "htm" => "htm",
                _ => "html",
            };
            next_copy_artboard_path(target_dir, &stem, ext)
        }
    };
    if target.exists() {
        return Err(ServerError::conflict(
            format!("Artboard file already exists at {}", target.display()),
            json!({ "path": path_string(&target) }),
        ));
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            ServerError::internal(format!("Cannot create {}: {error}", parent.display()))
        })?;
    }
    ctx.state.guard.mark_self_write(&target, html.as_bytes());
    write_atomic(&target, &html)?;
    let opened = artboard_open(
        ctx,
        OpenInput {
            path: path_string(&target),
            title: input.title,
            viewport: Some(src_viewport),
            order: None,
            in_area: input.in_area,
            after: input.after.or_else(|| Some(src_card.id.clone())),
            x: None,
            y: None,
        },
    )
    .await?;
    let mut extra = json!({
        "path": path_string(&target),
        "sourceCardId": src_card.id,
    });
    if let Some(rel) = relative_to_root(&target, &root, &canon_root) {
        extra["relPath"] = Value::String(rel);
    }
    Ok(merged(extra, opened))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TreeInput {
    card_id: String,
    max_depth: Option<usize>,
}

async fn artboard_tree(ctx: &Ctx, input: TreeInput) -> Result<Value, ServerError> {
    let (card, path, viewport) = ctx.artboard(&input.card_id).await?;
    let out = ctx
        .state
        .worker
        .tree(path, viewport, input.max_depth)
        .await?;
    ctx.focus(&card, None);
    Ok(merged(json!({ "cardId": card.id, "code": card.code }), out))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InspectInput {
    card_id: String,
    selector: Option<String>,
    x: Option<f64>,
    y: Option<f64>,
    limit: Option<usize>,
    /// Whether each element carries its computed styles. They are more than half of an
    /// element, so a whole-artboard answer leaves them out unless asked.
    styles: Option<bool>,
}

fn point(x: Option<f64>, y: Option<f64>) -> Result<Option<(f64, f64)>, ServerError> {
    match (x, y) {
        (Some(x), Some(y)) if x.is_finite() && y.is_finite() => Ok(Some((x, y))),
        (None, None) => Ok(None),
        _ => Err(ServerError::bad_request(
            "Give both x and y (finite numbers)",
        )),
    }
}

async fn artboard_inspect(ctx: &Ctx, input: InspectInput) -> Result<Value, ServerError> {
    let at = point(input.x, input.y)?;
    let (card, path, viewport) = ctx.artboard(&input.card_id).await?;
    let out = ctx
        .state
        .worker
        .inspect(path, viewport, input.selector.clone(), at, input.limit)
        .await?;
    let narrowed = at.is_some()
        || input
            .selector
            .as_deref()
            .is_some_and(|selector| !selector.trim().is_empty());
    let selector = input
        .selector
        .or_else(|| out.hit.as_ref().map(|hit| hit.selector.clone()));
    ctx.focus(&card, selector);
    let mut out = merged(json!({ "cardId": card.id, "code": card.code }), out);
    if !input.styles.unwrap_or(narrowed) {
        for element in out["elements"].as_array_mut().into_iter().flatten() {
            if let Some(element) = element.as_object_mut() {
                element.remove("styles");
            }
        }
        const NOTE: &str = "Computed styles are left out of a whole-artboard answer: pass a \
                            selector, or styles: true.";
        out["hint"] = match out["hint"].as_str() {
            Some(cut) => json!(format!("{cut} {NOTE}")),
            None => json!(NOTE),
        };
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatchInput {
    card_id: String,
    selector: Option<String>,
    byte_span: Option<ByteSpan>,
    text: Option<String>,
    style: Option<BTreeMap<String, Option<String>>>,
    styles: Option<BTreeMap<String, Option<String>>>,
    nudge: Option<[f64; 2]>,
    resize: Option<[Option<f64>; 2]>,
    visible: Option<bool>,
    delete: Option<bool>,
    revision: Option<String>,
}

fn claim_warning(ctx: &Ctx, card: &Card) -> Option<String> {
    let now = now_ms();
    let claim = ctx.hub.read(|p| p.claim_on(&card.id, now).cloned())?;
    let mine = ctx
        .agent
        .as_deref()
        .is_some_and(|agent| agent.eq_ignore_ascii_case(&claim.agent));
    (!mine).then(|| {
        format!(
            "{} is claimed by {}{}: coordinate before editing it further",
            card.code.as_deref().unwrap_or(&card.id),
            claim.agent,
            claim
                .note
                .as_deref()
                .map(|n| format!(" ({n})"))
                .unwrap_or_default()
        )
    })
}

async fn artboard_patch(ctx: &Ctx, input: PatchInput) -> Result<Value, ServerError> {
    let selector = input
        .selector
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if selector.is_none() && input.byte_span.is_none() {
        return Err(ServerError::bad_request("selector is required"));
    }
    let styles = match (input.style, input.styles) {
        (Some(mut style), Some(styles)) => {
            for (key, value) in styles {
                style.entry(key).or_insert(value);
            }
            Some(style)
        }
        (style, styles) => style.or(styles),
    };
    let patch = StylePatch {
        selector: selector.clone(),
        byte_span: input.byte_span,
        text: input.text,
        styles: styles.filter(|s| !s.is_empty()),
        nudge: input.nudge,
        resize: input.resize,
        visible: input.visible,
        delete: input.delete.filter(|d| *d),
    };
    if patch.text.is_none()
        && patch.styles.is_none()
        && patch.nudge.is_none()
        && patch.resize.is_none()
        && patch.visible.is_none()
        && patch.delete.is_none()
    {
        return Err(ServerError::bad_request(
            "Nothing to change: pass text, style, nudge, resize, visible or delete",
        ));
    }
    let (card, path, viewport) = ctx.artboard(&input.card_id).await?;
    let warning = claim_warning(ctx, &card);
    let out = ctx
        .state
        .worker
        .patch(
            path.clone(),
            viewport,
            patch,
            input.revision,
            Some(ctx.state.guard.clone()),
        )
        .await?;
    if out.changed {
        let file = PathBuf::from(&out.file);
        artboard_written(&ctx.state, &file, out.revision.clone()).await;
        if file != path {
            artboard_written(&ctx.state, &path, out.revision.clone()).await;
        }
    }
    ctx.focus(&card, selector);
    let mut extra = json!({ "cardId": card.id, "code": card.code });
    if let Some(warning) = warning {
        extra["warning"] = Value::String(warning);
    }
    Ok(merged(extra, out))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShotInput {
    card_id: String,
    selector: Option<String>,
    scale: Option<f32>,
}

async fn artboard_shot(ctx: &Ctx, input: ShotInput) -> Result<Value, ServerError> {
    let (card, path, viewport) = ctx.artboard(&input.card_id).await?;
    let out = ctx
        .state
        .worker
        .shot(
            path,
            viewport,
            input.selector.clone(),
            input.scale.unwrap_or(1.0),
        )
        .await?;
    ctx.focus(&card, input.selector);
    Ok(merged(json!({ "cardId": card.id, "code": card.code }), out))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PdfInput {
    card_ids: Option<Vec<String>>,
    out: Option<String>,
    compression: Option<String>,
}

fn collect_pdf_items(
    board: &Board,
    card_ids: Option<&[String]>,
) -> Result<(Vec<(PathBuf, [u32; 2])>, Vec<String>), ServerError> {
    let cards: Vec<Card> = match card_ids {
        Some(ids) if !ids.is_empty() => ids
            .iter()
            .map(|id| board.find_card(id).cloned().map_err(ServerError::from))
            .collect::<Result<_, _>>()?,
        _ => {
            let mut all: Vec<Card> = board
                .cards
                .iter()
                .filter(|c| c.kind == CardKind::Artboard && c.html_path.is_some())
                .cloned()
                .collect();
            all.sort_by(|a, b| {
                (a.order.unwrap_or(u32::MAX), a.y, a.x)
                    .partial_cmp(&(b.order.unwrap_or(u32::MAX), b.y, b.x))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            all
        }
    };
    if cards.is_empty() {
        return Err(ServerError::bad_request("There are no artboards to export"));
    }
    let mut items = Vec::with_capacity(cards.len());
    let mut ids = Vec::with_capacity(cards.len());
    for card in cards {
        let (card, path, viewport) = artboard_source(card)?;
        ids.push(card.id);
        items.push((path, viewport));
    }
    Ok((items, ids))
}

async fn export_pdf(ctx: &Ctx, input: PdfInput) -> Result<Value, ServerError> {
    let compression = parse_pdf_compression(input.compression.as_deref())?;
    let board = ctx.board().await?;
    let (items, ids) = collect_pdf_items(&board, input.card_ids.as_deref())?;
    let out = match input
        .out
        .as_deref()
        .map(str::trim)
        .filter(|o| !o.is_empty())
    {
        Some(raw) => {
            let path = PathBuf::from(raw);
            if path.is_relative() {
                ctx.state.project_root(&ctx.project)?.join(path)
            } else {
                path
            }
        }
        None => ctx
            .state
            .store
            .project_dir(&ctx.project)?
            .join("export")
            .join(format!("{}.pdf", ctx.project)),
    };
    if extension(&out) != "pdf" {
        return Err(ServerError::bad_request(format!(
            "out must be a .pdf file, not {}",
            out.display()
        )));
    }
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            ServerError::internal(format!("Cannot create {}: {error}", parent.display()))
        })?;
    }
    let result = ctx
        .state
        .worker
        .export_pdf_with(items, out, compression)
        .await?;
    Ok(merged(json!({ "cardIds": ids }), result))
}

// ---------------------------------------------------------------------------------------------
// Fonts
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct FontsListInput {
    query: Option<String>,
    source: Option<String>,
    limit: Option<usize>,
}

/// Font families `fonts.list` returns when the caller gives no limit. A Mac has several
/// hundred; the ones cached for this board come first, so they are never the ones cut.
const DEFAULT_FONTS_LIMIT: usize = 60;
const MAX_FONTS_LIMIT: usize = 2000;

async fn fonts_list(ctx: &Ctx, input: FontsListInput) -> Result<Value, ServerError> {
    let source = input
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("all")
        .to_ascii_lowercase();
    if !matches!(source.as_str(), "all" | "system" | "cached") {
        return Err(ServerError::bad_request(format!(
            "Unknown font source `{source}`: use all, system or cached"
        )));
    }
    let fonts_dir = crate::fonts::fonts_dir(&ctx.state.config.data_dir);
    let root = ctx.state.project_root(&ctx.project)?;
    let canon_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let dir_for_task = fonts_dir.clone();
    let query = input.query;
    let listed = tokio::task::spawn_blocking(move || {
        canvas_html::list_fonts(Some(&dir_for_task), query.as_deref())
    })
    .await
    .map_err(|error| ServerError::internal(format!("Font listing task failed: {error}")))?;
    let mut listed: Vec<_> = listed
        .into_iter()
        .filter(|font| source == "all" || font.source == source)
        .collect();
    // Stable: families stay in name order within each source.
    listed.sort_by_key(|font| font.source != "cached");
    let total = listed.len();
    let limit = input
        .limit
        .unwrap_or(DEFAULT_FONTS_LIMIT)
        .clamp(1, MAX_FONTS_LIMIT);
    let fonts: Vec<Value> = listed
        .into_iter()
        .take(limit)
        .map(|font| {
            let mut obj = Map::new();
            obj.insert("family".into(), json!(font.family));
            obj.insert("weights".into(), json!(font.weights));
            obj.insert("styles".into(), json!(font.styles));
            obj.insert("source".into(), json!(font.source));
            if let Some(css_path) = font.css_path {
                if let Some(rel) = relative_to_root(Path::new(&css_path), &root, &canon_root) {
                    obj.insert("cssRelPath".into(), json!(rel));
                }
                obj.insert("cssPath".into(), json!(css_path));
            }
            Value::Object(obj)
        })
        .collect();
    let mut out = json!({
        "fonts": fonts,
        "total": total,
        "truncated": total > fonts.len(),
        "fontsDir": path_string(&fonts_dir),
    });
    if total > fonts.len() {
        out["hint"] = json!(format!(
            "Showing {} of {total} families, cached ones first. Pass query to look for a family \
             by name, or limit (up to {MAX_FONTS_LIMIT}) for more.",
            fonts.len()
        ));
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
struct FontInstallInput {
    family: String,
    weights: Option<Vec<u16>>,
    italic: Option<bool>,
}

async fn font_install(ctx: &Ctx, input: FontInstallInput) -> Result<Value, ServerError> {
    let root = ctx.state.project_root(&ctx.project).ok();
    let weights = input.weights.unwrap_or_default();
    let italic = input.italic.unwrap_or(false);
    let installed = crate::fonts::install_google_font(
        &ctx.state.config.data_dir,
        root.as_deref(),
        &input.family,
        &weights,
        italic,
    )
    .await?;
    Ok(to_json(installed))
}

// ---------------------------------------------------------------------------------------------
// Selection & presence
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct SelectionGetInput {
    #[serde(default)]
    shot: bool,
    scale: Option<f32>,
}

async fn selection_get(ctx: &Ctx, input: SelectionGetInput) -> Result<Value, ServerError> {
    let selection = ctx.hub.selection();
    let board = ctx.board().await?;
    let cards: Vec<&Card> = selection
        .card_ids
        .iter()
        .filter_map(|id| board.card(id))
        .collect();
    let active = selection
        .active_artboard_id
        .as_deref()
        .and_then(|id| board.card(id));
    let mut out = json!({
        "selection": selection,
        "cards": cards,
        "activeArtboard": active,
        "element": selection.element,
    });
    if input.shot {
        let target = if let Some(pin) = &selection.element {
            board.card(&pin.artboard_id).map(|card| {
                (
                    card.clone(),
                    Some(pin.selector.clone()),
                    input.scale.unwrap_or(1.0),
                )
            })
        } else {
            active
                .or_else(|| cards.iter().copied().find(|c| c.kind == CardKind::Artboard))
                .map(|card| (card.clone(), None, input.scale.unwrap_or(0.5)))
        };
        match target
            .map(|(card, selector, scale)| artboard_source(card).map(|s| (s, selector, scale)))
        {
            Some(Ok(((card, path, viewport), selector, scale))) => {
                match ctx
                    .state
                    .worker
                    .shot(path, viewport, selector.clone(), scale)
                    .await
                {
                    Ok(shot) => {
                        out["shot"] = merged(
                            json!({ "cardId": card.id, "code": card.code, "selector": selector }),
                            shot,
                        );
                    }
                    Err(error) => {
                        out["shot"] = Value::Null;
                        out["shotError"] = Value::String(error.to_string());
                    }
                }
            }
            Some(Err(error)) => {
                out["shot"] = Value::Null;
                out["shotError"] = Value::String(error.to_string());
            }
            None => {
                out["shot"] = Value::Null;
                out["shotError"] = Value::String(
                    "Nothing with a picture is selected: the person has no artboard or element selected"
                        .into(),
                );
            }
        }
    }
    Ok(out)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SelectionSetInput {
    #[serde(default)]
    card_ids: Vec<String>,
    active_artboard_id: Option<String>,
    element: Option<ElementPin>,
}

async fn selection_set(ctx: &Ctx, input: SelectionSetInput) -> Result<Value, ServerError> {
    let selection = ctx.hub.set_selection(HumanSelection {
        card_ids: input.card_ids,
        active_artboard_id: input.active_artboard_id,
        element: input.element,
        updated_at_ms: 0,
    });
    Ok(json!({ "selection": selection }))
}

fn agents_list(ctx: &Ctx) -> Result<Value, ServerError> {
    let (agents, claims) = ctx.hub.agents_and_claims();
    Ok(json!({
        "agents": agents,
        "claims": claims,
        "messages": ctx.hub.recent_messages(20),
    }))
}

#[derive(Debug, Default, Deserialize)]
struct JoinInput {
    status: Option<AgentStatus>,
    note: Option<String>,
}

fn agent_join(ctx: &Ctx, input: JoinInput) -> Result<Value, ServerError> {
    let agent = ctx.require_agent()?;
    let me = ctx.hub.update(|presence, now| {
        let me = presence.upsert(agent, now);
        me.status = input.status.unwrap_or(AgentStatus::Idle);
        if let Some(note) = input.note {
            me.note = Some(note);
        }
        me.clone()
    });
    let (agents, claims) = ctx.hub.agents_and_claims();
    let others: Vec<_> = agents
        .into_iter()
        .filter(|a| !a.name.eq_ignore_ascii_case(&me.name))
        .collect();
    Ok(json!({ "agent": me, "agents": others, "claims": claims }))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CursorInput {
    card_id: Option<String>,
    selector: Option<String>,
    x: Option<f64>,
    y: Option<f64>,
    status: Option<AgentStatus>,
    note: Option<String>,
}

async fn agent_cursor(ctx: &Ctx, input: CursorInput) -> Result<Value, ServerError> {
    let agent = ctx.require_agent()?.to_string();
    let mut cursor = point(input.x, input.y)?.map(|(x, y)| Point::new(x, y));
    let mut focus: Option<String> = None;
    if let Some(id) = input.card_id.as_deref() {
        let board = ctx.board().await?;
        let card = board.find_card(id)?.clone();
        if cursor.is_none() {
            cursor = Some(card.rect().center());
            if let (Some(selector), Ok((_, path, viewport))) =
                (input.selector.clone(), artboard_source(card.clone()))
                && let Ok(Some(element)) = ctx.state.worker.element(path, viewport, selector).await
            {
                // Map the element's centre from artboard px onto the card on the board.
                let sx = card.w / f64::from(viewport[0].max(1));
                let sy = card.h / f64::from(viewport[1].max(1));
                let c = element.rect.center();
                cursor = Some(Point::new(card.x + c.x * sx, card.y + c.y * sy));
            }
        }
        focus = Some(card.id);
    }
    let me = ctx.hub.update(|presence, now| {
        let me = presence.upsert(&agent, now);
        if cursor.is_some() {
            me.cursor = cursor;
        }
        if focus.is_some() {
            // A note said about one card does not follow the agent onto the next.
            if me.card_id.is_some() && me.card_id != focus && input.note.is_none() {
                me.note = None;
            }
            me.card_id = focus;
            me.element_selector = input.selector;
        }
        if let Some(status) = input.status {
            me.status = status;
        }
        if let Some(note) = input.note {
            me.note = Some(note);
        }
        me.clone()
    });
    Ok(json!({ "agent": me }))
}

/// A claim target: a card (id or code) or an area (id or name) as its id; anything else (a
/// shared file such as `tokens.css`) as written.
fn claim_target(board: &Board, raw: &str) -> String {
    let raw = raw.trim();
    board
        .find_card(raw)
        .or_else(|_| board.find_area(raw))
        .map(|card| card.id.clone())
        .unwrap_or_else(|_| raw.to_string())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaimInput {
    target_id: String,
    note: Option<String>,
    ttl_seconds: Option<u64>,
}

async fn agent_claim(ctx: &Ctx, input: ClaimInput) -> Result<Value, ServerError> {
    let agent = ctx.require_agent()?.to_string();
    if input.target_id.trim().is_empty() {
        return Err(ServerError::bad_request("targetId must not be empty"));
    }
    let board = ctx.board().await?;
    let target = claim_target(&board, &input.target_id);
    let ttl_ms = input
        .ttl_seconds
        .unwrap_or(DEFAULT_CLAIM_TTL_SECONDS)
        .clamp(10, 3600)
        * 1000;
    let note = input.note;
    let claimed = ctx
        .hub
        .update(|presence, now| presence.claim(&target, &agent, note, ttl_ms, now));
    match claimed {
        Ok(claim) => {
            if let Some(card) = board.card(&target) {
                ctx.focus(card, None);
            }
            let (_, claims) = ctx.hub.agents_and_claims();
            let mut out = json!({ "claim": claim, "claims": claims });
            // A name that is no card or area is claimed as written (a shared file such as
            // `tokens.css`). Said out loud, so a mistyped code is not taken for a card.
            if board.card(&target).is_none() {
                out["warning"] = json!(format!(
                    "No card or area is called {target}, so the name itself is claimed. \
                     To claim a card, use a code or id from board.get."
                ));
            }
            Ok(out)
        }
        Err(ModelError::ClaimHeld { .. }) => {
            let now = now_ms();
            let holder: Option<Claim> = ctx.hub.read(|p| p.claim_on(&target, now).cloned());
            let label = board
                .card(&target)
                .map(|c| {
                    c.code
                        .clone()
                        .or_else(|| c.title.clone())
                        .unwrap_or_else(|| c.id.clone())
                })
                .unwrap_or_else(|| target.clone());
            let (who, left, note) = holder
                .as_ref()
                .map(|h| {
                    (
                        h.agent.clone(),
                        h.expires_at_ms.saturating_sub(now).div_ceil(1000),
                        h.note.clone(),
                    )
                })
                .unwrap_or_default();
            Err(ServerError::conflict(
                format!(
                    "{label} is claimed by {who} for another {left}s{}: pick other work or agent_broadcast to coordinate",
                    note.map(|n| format!(" ({n})")).unwrap_or_default()
                ),
                json!({ "holder": holder }),
            ))
        }
        Err(error) => Err(error.into()),
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseInput {
    target_id: Option<String>,
}

async fn agent_release(ctx: &Ctx, input: ReleaseInput) -> Result<Value, ServerError> {
    let agent = ctx.require_agent()?.to_string();
    let released = match input
        .target_id
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        Some(raw) => {
            let board = ctx.board().await?;
            let target = claim_target(&board, raw);
            usize::from(
                ctx.hub
                    .update(|presence, _| presence.release(&target, &agent)),
            )
        }
        None => ctx.hub.update(|presence, _| presence.release_all(&agent)),
    };
    let (_, claims) = ctx.hub.agents_and_claims();
    Ok(json!({ "released": released, "claims": claims }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BroadcastInput {
    text: String,
    card_id: Option<String>,
}

async fn agent_broadcast(ctx: &Ctx, input: BroadcastInput) -> Result<Value, ServerError> {
    let agent = ctx.require_agent()?.to_string();
    let text = input.text.trim();
    if text.is_empty() {
        return Err(ServerError::bad_request("text must not be empty"));
    }
    if text.chars().count() > 1000 {
        return Err(ServerError::bad_request(
            "text must be at most 1000 characters",
        ));
    }
    let card_id = match input.card_id.as_deref() {
        Some(id) => Some(ctx.board().await?.find_card(id)?.id.clone()),
        None => None,
    };
    let message = ctx.hub.broadcast_message(&agent, text, card_id);
    Ok(json!({ "message": message }))
}

// ---------------------------------------------------------------------------------------------
// Mentions & waits
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct MentionsInput {
    #[serde(default)]
    all: bool,
}

async fn mentions(ctx: &Ctx, input: MentionsInput) -> Result<Value, ServerError> {
    let found = match (input.all, ctx.agent.clone()) {
        (false, Some(agent)) => {
            ctx.store(move |store, project, _| store.claim_mentions(project, &agent))
                .await?
        }
        (all, agent) => extract_mentions(&ctx.board().await?, agent.as_deref(), all),
    };
    Ok(json!({ "mentions": found }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplyInput {
    card_id: String,
    text: String,
}

async fn mention_reply(ctx: &Ctx, input: ReplyInput) -> Result<Value, ServerError> {
    let agent = ctx.require_agent()?.to_string();
    if input.text.trim().is_empty() {
        return Err(ServerError::bad_request("text must not be empty"));
    }
    let reply = ctx
        .store(move |store, project, _| {
            store.reply_mention(project, &input.card_id, &input.text, &agent)
        })
        .await?;
    ctx.focus(&reply, None);
    Ok(to_json(reply))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DoneInput {
    card_id: String,
}

async fn mention_done(ctx: &Ctx, input: DoneInput) -> Result<Value, ServerError> {
    let agent = ctx.require_agent()?.to_string();
    let card = ctx
        .store(move |store, project, _| store.mark_answered(project, &input.card_id, &agent))
        .await?;
    ctx.focus(&card, None);
    Ok(to_json(card))
}

#[derive(Debug, Default, Deserialize)]
struct WaitInput {
    seconds: Option<u64>,
}

fn wait_duration(seconds: Option<u64>) -> Duration {
    Duration::from_secs(
        seconds
            .unwrap_or(DEFAULT_WAIT_SECONDS)
            .min(MAX_WAIT_SECONDS),
    )
}

/// `mention.wait`: claims the agent's open mentions right away when there are any, otherwise
/// waits for a board save that creates one (or the timeout).
async fn mention_wait(ctx: &Ctx, input: WaitInput) -> Result<Value, ServerError> {
    let agent = ctx.require_agent()?.to_string();
    let deadline = tokio::time::Instant::now() + wait_duration(input.seconds);
    let stop = ctx.state.shutdown_signal();
    tokio::pin!(stop);
    // Subscribe before the first check so a mention written in between is not missed.
    let mut events = ctx.hub.subscribe();
    loop {
        let me = agent.clone();
        let found = ctx
            .store(move |store, project, _| store.claim_mentions(project, &me))
            .await?;
        if !found.is_empty() {
            ctx.set_status(AgentStatus::Idle);
            if let Ok(board) = ctx.board().await
                && let Some(card) = board.card(&found[0].card_id)
            {
                ctx.focus(card, None);
            }
            return Ok(json!({ "mentions": found, "timedOut": false }));
        }
        // Only a board save can create a mention.
        loop {
            let next = tokio::select! {
                next = tokio::time::timeout_at(deadline, events.recv()) => next,
                () = &mut stop => return Ok(json!({ "mentions": [], "timedOut": true })),
            };
            match next {
                Err(_) => return Ok(json!({ "mentions": [], "timedOut": true })),
                Ok(Ok((_, BoardEvent::Board { .. })))
                | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => break,
                Ok(Ok(_)) => continue,
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                    return Ok(json!({ "mentions": [], "timedOut": true }));
                }
            }
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct EventsWaitInput {
    since: Option<u64>,
    #[serde(default)]
    types: Vec<String>,
    seconds: Option<u64>,
}

async fn events_wait(ctx: &Ctx, input: EventsWaitInput) -> Result<Value, ServerError> {
    if let Some(bad) = input
        .types
        .iter()
        .find(|t| !EVENT_TYPES.contains(&t.as_str()))
    {
        return Err(ServerError::bad_request(format!(
            "Unknown event type `{bad}`: use {}",
            EVENT_TYPES.join(", ")
        )));
    }
    let wait = ctx
        .hub
        .wait_events(input.since, &input.types, wait_duration(input.seconds));
    let stop = ctx.state.shutdown_signal();
    let out = tokio::select! {
        out = wait => to_json(out),
        () = stop => json!({ "events": [], "next": ctx.hub.seq(), "timedOut": true }),
    };
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Cloud / multi-project & workspace file operations
// ---------------------------------------------------------------------------------------------

async fn projects_list(ctx: &Ctx) -> Result<Value, ServerError> {
    let default_project = ctx.state.config.default_project.clone();
    let projects = ctx
        .state
        .run_store(move |store| -> Result<Vec<Value>, ModelError> {
            let mut names = BTreeSet::new();
            names.insert(default_project.clone());
            if let Ok(entries) = std::fs::read_dir(store.root().join("projects")) {
                for entry in entries.flatten() {
                    if !entry.path().is_dir() {
                        continue;
                    }
                    if let Some(name) = entry.file_name().to_str()
                        && safe_name(name).is_ok()
                    {
                        names.insert(name.to_string());
                    }
                }
            }
            let mut out = Vec::with_capacity(names.len());
            for name in names {
                let board = store.get(&name)?;
                let card_count = board.cards.len();
                let artboard_count = board
                    .cards
                    .iter()
                    .filter(|c| c.kind == CardKind::Artboard)
                    .count();
                out.push(json!({
                    "name": name,
                    "isDefault": name == default_project,
                    "cardCount": card_count,
                    "artboardCount": artboard_count,
                }));
            }
            Ok(out)
        })
        .await?;
    Ok(json!({ "projects": projects }))
}

#[derive(Debug, Deserialize)]
struct ProjectCreateInput {
    name: String,
}

async fn projects_create(ctx: &Ctx, input: ProjectCreateInput) -> Result<Value, ServerError> {
    let raw = input.name.trim();
    if raw.len() > 64 {
        return Err(ServerError::bad_request(
            "name must be at most 64 characters",
        ));
    }
    let name = safe_name(raw)?;
    let created = ctx
        .state
        .run_store({
            let name = name.clone();
            move |store| -> Result<bool, ModelError> {
                let dir = store.project_dir(&name)?;
                let board_path = store.board_path(&name)?;
                let existed = dir.is_dir() && board_path.is_file();
                if !existed {
                    std::fs::create_dir_all(&dir)?;
                    let board = store.get(&name)?;
                    store.save(&name, &board)?;
                }
                Ok(!existed)
            }
        })
        .await?;
    Ok(json!({
        "ok": true,
        "name": name,
        "created": created,
    }))
}

fn is_forbidden_project_path(rel: &Path, for_write: bool) -> Option<&'static str> {
    let mut comps = rel.components();
    let first = comps.next().and_then(|c| c.as_os_str().to_str());
    let file_name = rel.file_name().and_then(|n| n.to_str());
    if for_write {
        if first == Some(".canvas-data") {
            return Some("Writing inside .canvas-data/ is not allowed");
        }
        if file_name == Some("board.json") && rel.parent().is_none_or(|p| p.as_os_str().is_empty())
        {
            return Some("Writing board.json directly is not allowed");
        }
    } else {
        if file_name == Some("board.json") {
            return Some("Reading board.json directly is not allowed");
        }
        if first == Some(".canvas-data") {
            let second = comps.next().and_then(|c| c.as_os_str().to_str());
            if second != Some("fonts") {
                return Some("Reading internal .canvas-data/ files is not allowed");
            }
        }
    }
    None
}

/// Validates and resolves a file path strictly inside `root`, returning `(target_path, rel_path)`.
fn resolve_project_file_path(
    root: &Path,
    canon_root: &Path,
    raw: &str,
    for_write: bool,
) -> Result<(PathBuf, String), ServerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ServerError::bad_request("path must not be empty"));
    }
    if trimmed.contains('\0') || trimmed.contains('\\') {
        return Err(ServerError::bad_request(format!(
            "Invalid path {trimmed:?}"
        )));
    }
    let candidate = Path::new(trimmed);
    for comp in candidate.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(ServerError::bad_request(format!(
                "Path {trimmed:?} must not contain `..`"
            )));
        }
    }
    let rel_raw: PathBuf = if candidate.is_absolute() {
        let stripped = candidate
            .strip_prefix(canon_root)
            .or_else(|_| candidate.strip_prefix(root))
            .map_err(|_| {
                ServerError::bad_request(format!(
                    "Path {trimmed:?} must be inside the project folder {}",
                    canon_root.display()
                ))
            })?;
        stripped.to_path_buf()
    } else {
        candidate.to_path_buf()
    };

    let mut clean_rel = PathBuf::new();
    for comp in rel_raw.components() {
        match comp {
            Component::Normal(part) => clean_rel.push(part),
            Component::CurDir => {}
            _ => {
                return Err(ServerError::bad_request(format!(
                    "Invalid path {trimmed:?}"
                )));
            }
        }
    }
    if clean_rel.as_os_str().is_empty() {
        return Err(ServerError::bad_request("path must point to a file"));
    }
    if let Some(reason) = is_forbidden_project_path(&clean_rel, for_write) {
        return Err(ServerError::bad_request(format!("{reason}: {trimmed:?}")));
    }

    let target = canon_root.join(&clean_rel);

    // Ensure no existing ancestor or target escapes `canon_root` via symlinks.
    let mut probe = target.parent();
    while let Some(dir) = probe {
        if dir.exists() {
            let canon_dir = std::fs::canonicalize(dir).map_err(|error| {
                ServerError::internal(format!("Cannot resolve {}: {error}", dir.display()))
            })?;
            if !canon_dir.starts_with(canon_root) {
                return Err(ServerError::bad_request(format!(
                    "Path {trimmed:?} escapes the project folder"
                )));
            }
            break;
        }
        probe = dir.parent();
    }
    if target.exists() {
        let canon_target = std::fs::canonicalize(&target).map_err(|error| {
            ServerError::internal(format!("Cannot resolve {}: {error}", target.display()))
        })?;
        if !canon_target.starts_with(canon_root) {
            return Err(ServerError::bad_request(format!(
                "Path {trimmed:?} escapes the project folder"
            )));
        }
        if canon_target.is_dir() {
            return Err(ServerError::bad_request(format!(
                "{} is a directory",
                target.display()
            )));
        }
    }

    Ok((target, slash_path(&clean_rel)))
}

fn parse_encoding(raw: Option<&str>) -> Result<&'static str, ServerError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok("utf8"),
        Some(enc) if enc.eq_ignore_ascii_case("utf8") => Ok("utf8"),
        Some(enc) if enc.eq_ignore_ascii_case("base64") => Ok("base64"),
        Some(other) => Err(ServerError::bad_request(format!(
            "Unknown encoding `{other}`: use utf8 or base64"
        ))),
    }
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<String, ServerError> {
    let parent = path.parent().ok_or_else(|| {
        ServerError::bad_request(format!("{} has no parent directory", path.display()))
    })?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let tmp = parent.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if let Err(error) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(ServerError::internal(format!(
            "Cannot write {}: {error}",
            path.display()
        )));
    }
    Ok(auth::sha256_hex(bytes))
}

#[derive(Debug, Deserialize)]
struct FileReadInput {
    path: String,
    encoding: Option<String>,
}

async fn file_read(ctx: &Ctx, input: FileReadInput) -> Result<Value, ServerError> {
    let encoding = parse_encoding(input.encoding.as_deref())?;
    let root = ctx.state.project_root(&ctx.project)?;
    let canon_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let (target, rel) = resolve_project_file_path(&root, &canon_root, &input.path, false)?;

    let meta = tokio::fs::metadata(&target).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            ServerError::not_found(format!("No file at {rel}"))
        } else {
            ServerError::internal(format!("Cannot stat {rel}: {error}"))
        }
    })?;
    if !meta.is_file() {
        return Err(ServerError::bad_request(format!("{rel} is not a file")));
    }
    if meta.len() > MAX_FILE_BYTES as u64 {
        return Err(ServerError::bad_request(format!(
            "{rel} exceeds the {} MB limit",
            MAX_FILE_BYTES / (1024 * 1024)
        )));
    }

    let bytes = tokio::fs::read(&target).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            ServerError::not_found(format!("No file at {rel}"))
        } else {
            ServerError::internal(format!("Cannot read {rel}: {error}"))
        }
    })?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(ServerError::bad_request(format!(
            "{rel} exceeds the {} MB limit",
            MAX_FILE_BYTES / (1024 * 1024)
        )));
    }

    let byte_len = bytes.len();
    let revision = auth::sha256_hex(&bytes);
    let content = match encoding {
        "utf8" => String::from_utf8(bytes).map_err(|_| {
            ServerError::bad_request(format!(
                "{rel} is not valid UTF-8; pass encoding:\"base64\""
            ))
        })?,
        "base64" => BASE64_STANDARD.encode(&bytes),
        _ => unreachable!(),
    };

    Ok(json!({
        "path": rel,
        "content": content,
        "encoding": encoding,
        "bytes": byte_len,
        "revision": revision,
    }))
}

#[derive(Debug, Deserialize)]
struct FileWriteInput {
    path: String,
    content: String,
    encoding: Option<String>,
}

async fn file_write(ctx: &Ctx, input: FileWriteInput) -> Result<Value, ServerError> {
    let encoding = parse_encoding(input.encoding.as_deref())?;
    let bytes = match encoding {
        "utf8" => input.content.into_bytes(),
        "base64" => {
            let cleaned: String = input.content.split_whitespace().collect();
            BASE64_STANDARD.decode(cleaned).map_err(|error| {
                ServerError::bad_request(format!("Invalid base64 content: {error}"))
            })?
        }
        _ => unreachable!(),
    };
    if bytes.len() > MAX_FILE_BYTES {
        return Err(ServerError::bad_request(format!(
            "Content exceeds the {} MB limit",
            MAX_FILE_BYTES / (1024 * 1024)
        )));
    }

    let root = ctx.state.project_root(&ctx.project)?;
    let canon_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let (target, rel) = resolve_project_file_path(&root, &canon_root, &input.path, true)?;

    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|error| {
            ServerError::internal(format!("Cannot create {}: {error}", parent.display()))
        })?;
        let canon_parent = std::fs::canonicalize(parent).map_err(|error| {
            ServerError::internal(format!("Cannot resolve {}: {error}", parent.display()))
        })?;
        if !canon_parent.starts_with(&canon_root) {
            return Err(ServerError::bad_request(format!(
                "Path {:?} escapes the project folder",
                input.path
            )));
        }
    }

    let byte_len = bytes.len();
    ctx.state.guard.mark_self_write(&target, &bytes);
    let target_for_write = target.clone();
    let revision =
        tokio::task::spawn_blocking(move || write_bytes_atomic(&target_for_write, &bytes))
            .await
            .map_err(|error| ServerError::internal(format!("Write task failed: {error}")))??;

    let canon_target = std::fs::canonicalize(&target).unwrap_or(target);
    ctx.state.worker.invalidate(canon_target.clone()).await;
    if is_html(&canon_target) {
        artboard_written(&ctx.state, &canon_target, revision.clone()).await;
    }

    Ok(json!({
        "path": rel,
        "bytes": byte_len,
        "revision": revision,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_sizes() {
        let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png.extend_from_slice(&3u32.to_be_bytes());
        png.extend_from_slice(&2u32.to_be_bytes());
        assert_eq!(image_size(&png), Some((3, 2)));
        let gif = b"GIF89a\x0a\x00\x05\x00";
        assert_eq!(image_size(gif), Some((10, 5)));
        let svg = br#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 480"></svg>"#;
        assert_eq!(image_size(svg), Some((640, 480)));
        let svg = br#"<svg width="120px" height="30" xmlns="http://www.w3.org/2000/svg"/>"#;
        assert_eq!(image_size(svg), Some((120, 30)));
        // JPEG: SOI, APP0 (len 4), SOF0 with 7x9.
        let jpeg = [
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00,
            0x09, 0x00, 0x07, 0x03,
        ];
        assert_eq!(image_size(&jpeg), Some((7, 9)));
        assert_eq!(image_size(b"nope"), None);
    }

    #[test]
    fn titles_and_meta_viewports() {
        let html = "<html><HEAD><Title>  Hello &amp;\n world </title><meta name=\"canvas-viewport\" content=\"390x844\"></head></html>";
        assert_eq!(html_title(html).as_deref(), Some("Hello & world"));
        assert_eq!(meta_viewport(html), Some([390, 844]));
        assert_eq!(html_title("<p>no title</p>"), None);
        assert_eq!(
            meta_viewport("<meta name=viewport content=width=device-width>"),
            None
        );
    }

    #[test]
    fn hosts_and_names() {
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("[::1]"));
        assert!(!is_loopback_host("0.0.0.0"));
        assert!(!is_loopback_host("::"));
        assert!(!is_loopback_host("evil.example"));
        assert_eq!(host_name("127.0.0.1:4318"), "127.0.0.1");
        assert_eq!(host_name("[::1]:4318"), "::1");
        assert_eq!(host_name("localhost"), "localhost");
        assert!(is_safe_file_name("ab12-hero.png"));
        assert!(!is_safe_file_name("../board.json"));
        assert!(!is_safe_file_name(".hidden"));
        assert!(!is_safe_file_name("a/b.png"));
        assert_eq!(screen_name([390, 844]), "phone");
        assert_eq!(screen_name([1000, 500]), "1000x500");
        let name = media_name("../My Hero!.svg").unwrap();
        assert!(name.ends_with("-My-Hero-.svg"), "{name}");
        assert!(media_name("run.sh").is_err());
    }

    #[test]
    fn presets_resolve_in_nested_fields() {
        let mut body =
            json!({ "viewport": "phone", "items": [{ "sizes": ["tablet", [100, 200]] }] });
        normalize_presets(&mut body).unwrap();
        assert_eq!(body["viewport"], json!([390, 844]));
        assert_eq!(body["items"][0]["sizes"], json!([[820, 1180], [100, 200]]));
        assert!(normalize_presets(&mut json!({ "viewport": "watch" })).is_err());
    }
}
