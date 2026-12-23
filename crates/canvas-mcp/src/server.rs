//! Stdio JSON-RPC 2.0 MCP server: newline-delimited messages on stdin/stdout, concurrent
//! `tools/call` handling, cancellation, and `notifications/progress` keepalives for long-polls.

use crate::McpError;
use crate::client::{CanvasClient, canvas_token_from_env};
use crate::tools::{
    WAIT_TOOLS, agent_from_client_name, is_valid_agent, is_valid_project, normalize_viewports,
    sanitize_agent, tool_definitions, tool_to_op, validate_arguments,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;
use tokio::task::{AbortHandle, JoinHandle, JoinSet};

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;

/// Newest MCP revision this server speaks; also the answer to an unknown requested version.
pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
pub const SERVER_NAME: &str = "napkin-canvas";
/// How often a waiting `mention_wait` / `events_wait` emits `notifications/progress`.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
/// How long in-flight calls may finish after stdin closes.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Stdout (or any sink) shared by the request loop, concurrent tool calls and keepalive timers.
/// Every message is written and flushed as one line under the lock, so lines never interleave.
pub type SharedWriter<W> = Arc<Mutex<W>>;

/// Serialize one JSON-RPC message as a single line and flush it.
pub async fn write_message<W>(writer: &SharedWriter<W>, message: &Value) -> Result<(), McpError>
where
    W: AsyncWrite + Unpin,
{
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    let mut out = writer.lock().await;
    out.write_all(&line).await?;
    out.flush().await?;
    Ok(())
}

/// A JSON-RPC error response.
pub fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// A JSON-RPC success response.
pub fn success_response(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// Wrap a `canvas-server` response as an MCP `CallToolResult`. Every `pngBase64` string anywhere
/// in the value is removed from the JSON text block and appended as an MCP image content item.
pub fn format_tool_result(value: Value) -> Value {
    let mut value = value;
    let mut images = Vec::new();
    extract_images(&mut value, &mut images);
    let text = serde_json::to_string(&value).unwrap_or_else(|_| "null".to_string());
    let mut content = vec![json!({ "type": "text", "text": text })];
    content.extend(
        images
            .into_iter()
            .map(|(data, mime)| json!({ "type": "image", "data": data, "mimeType": mime })),
    );
    json!({ "content": content, "isError": false })
}

/// An MCP tool execution error the model can read and correct.
pub fn tool_error(message: impl Into<String>) -> Value {
    json!({ "content": [{ "type": "text", "text": message.into() }], "isError": true })
}

fn extract_images(value: &mut Value, images: &mut Vec<(String, String)>) {
    match value {
        Value::Object(map) => {
            if matches!(map.get("pngBase64"), Some(Value::String(_)))
                && let Some(Value::String(raw)) = map.remove("pngBase64")
            {
                // Accept a bare base64 string or a `data:image/png;base64,...` URL.
                let (data, mime) = match raw.strip_prefix("data:").and_then(|r| r.split_once(',')) {
                    Some((meta, data)) => {
                        let mime = meta.split(';').next().filter(|m| !m.is_empty());
                        (data.to_string(), mime.unwrap_or("image/png").to_string())
                    }
                    None => (raw, "image/png".to_string()),
                };
                if !data.is_empty() {
                    images.push((data, mime));
                }
            }
            for child in map.values_mut() {
                extract_images(child, images);
            }
        }
        Value::Array(items) => {
            for item in items {
                extract_images(item, images);
            }
        }
        _ => {}
    }
}

#[derive(Debug, Default)]
struct Session {
    /// Friendly name derived from `initialize` → `clientInfo.name`.
    client_agent: Option<String>,
    /// Last `agent` an agent passed explicitly (sticky for the session).
    agent: Option<String>,
    /// Last `project` an agent passed explicitly (sticky for the session).
    project: Option<String>,
}

/// One MCP session bridging a stdio client to `canvas-server`.
#[derive(Debug)]
pub struct McpServer {
    client: CanvasClient,
    default_agent: Option<String>,
    default_project: String,
    keepalive: Duration,
    session: StdMutex<Session>,
}

impl McpServer {
    pub fn new(base_url: String, default_agent: Option<String>) -> Self {
        Self::with_token(base_url, default_agent, None)
    }

    pub fn with_token(
        base_url: String,
        default_agent: Option<String>,
        token: Option<String>,
    ) -> Self {
        Self {
            client: CanvasClient::with_token(base_url, token),
            default_agent: default_agent.as_deref().and_then(sanitize_agent),
            default_project: "default".to_string(),
            keepalive: KEEPALIVE_INTERVAL,
            session: StdMutex::new(Session::default()),
        }
    }

    /// Project used when a call names none (ignored when invalid).
    pub fn with_default_project(mut self, project: impl Into<String>) -> Self {
        let project = project.into();
        if is_valid_project(project.trim()) {
            self.default_project = project.trim().to_string();
        }
        self
    }

    /// Override the progress keepalive period (tests use milliseconds).
    pub fn with_keepalive(mut self, interval: Duration) -> Self {
        self.keepalive = interval;
        self
    }

    pub fn client(&self) -> &CanvasClient {
        &self.client
    }

    /// Handle one message with a throwaway writer (progress notifications are discarded).
    pub async fn handle(&self, request: Value) -> Option<Value> {
        let sink = Arc::new(Mutex::new(tokio::io::sink()));
        handle_request(self, &sink, request).await
    }

    fn session(&self) -> MutexGuard<'_, Session> {
        self.session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn initialize(&self, params: &Value) -> Value {
        let version = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .filter(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(v))
            .unwrap_or(LATEST_PROTOCOL_VERSION);
        if let Some(name) = params.pointer("/clientInfo/name").and_then(Value::as_str) {
            self.session().client_agent = agent_from_client_name(name);
        }
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": {
                "name": SERVER_NAME,
                "title": "Napkin Canvas: live HTML canvas",
                "version": env!("CARGO_PKG_VERSION")
            },
            "instructions": self.instructions()
        })
    }

    /// The `initialize` instructions: open-ended file-first workflow plus the multi-agent protocol.
    pub fn instructions(&self) -> String {
        let base = self.client.base_url();
        let project = &self.default_project;
        [
            format!(
                "napkin-canvas is a native infinite canvas for any visual HTML/CSS/SVG/image artifact (UI screens, slides, landing pages, posters, diagrams, brand sheets, print/PDFs) that one person and several local agents (Claude Code, Codex, OpenCode, Cursor or any other MCP client) work on at the same time. These tools drive the canvas server already running at {base}. Every tool takes project (default {project}; sticky once you pass it) and agent: your display name, unique among the agents on this board (e.g. Fable, Codex-2). Pass agent on every call: it labels your live cursor, your badge on what you touch and your claims, and it is how the person tags you (@Name)."
            ),
            "OPEN & FILE-FIRST. Files on disk are the source of truth, and napkin-canvas is an additive live canvas, not a walled garden: feel free to use any of your own tools alongside it (file editors, shell, Python/Node, image generators, web search, browsers, SVG tools, etc.). Create and edit plain .html, .css, .svg or image files directly—the canvas watches them and repaints artboards in under 2 ms, with no MCP call. Use MCP to place or scaffold artboards (artboard_open, artboard_create, artboard_duplicate, or show for a sheet of several), inspect structure (artboard_tree for a compact hierarchy; artboard_inspect for selectors, boxes, computed styles and file:line), see rendered PNGs (artboard_shot), make surgical byte-span edits (artboard_patch), manage fonts (fonts_list, font_install to cache Google Fonts locally with Latin & Cyrillic subsets), export vector PDFs (export_pdf, with compression: original | lossless | share), and coordinate. When napkin-canvas is hosted remotely (NAPKIN_URL + NAPKIN_TOKEN), file_read, file_write (UTF-8 or base64 for images, fonts and SVGs), artboard_create and artboard_patch let you read and write project files directly without SSH, and projects_list / project_create manage multiple boards on the same server. Optional starter recipes live in recipes/.".to_string(),
            "RENDERER & CRAFT. Artboards render natively (Blitz + Skia) at a fixed viewport (slide 1920x1080 by default; any preset or [w, h] works). No JavaScript or WebGL runs and remote URLs are blocked at render time—reference local CSS, images, SVGs and cached fonts by relative path (shared .css files reload every artboard that uses them). Modern CSS & SVG work natively with Skia: flex, grid, custom properties, linear/radial/conic gradients, backdrop-filter (glassmorphism), background-clip: text, mix-blend-mode, CSS filter (blur, drop-shadow, hue-rotate, contrast, saturate), clip-path, mask-image, text-shadow, 2D transforms, @font-face, and inline SVG including feGaussianBlur and feTurbulence grain. Aim for deliberate typography, clear hierarchy and contrast, generous breathing room, and shared CSS tokens across multi-artboard sets (note: blurred/filtered layers rasterize selectively in PDF export while text and paths stay vector). After visual changes, call artboard_shot and check the PNG plus overflows and netFailures (surfaced in both artboard_shot and artboard_inspect) before finishing. Cards carry short codes (1A, 1B, 2A) that the person uses in chat (\"make 1B darker\"); board_get resolves codes, areas (named spaces such as Intro) and arrows.".to_string(),
            "WORKING TOGETHER. 1) agent_join once with a note on what you will do; agents_list shows who else is here and what they hold. 2) selection_get shows what the person has selected right now (card, artboard, element with file:line): \"this\", \"here\" and \"that heading\" usually mean the selection. 3) agent_claim the artboard, card or area before you edit it; if another agent holds it, pick other work or agent_broadcast to coordinate. Claims are advisory leases that expire; agent_release as soon as you finish. 4) agent_broadcast one-line status updates (\"1A hero done, taking 1B\"); others see them in events_wait. 5) Never edit a file another agent has claimed; if artboard_patch reports a changed revision, re-inspect before retrying.".to_string(),
            "TAGS. The person writes @agent (any agent; the first to pick it up holds it, never two) or @YourName in notes, often pinned to an exact artboard element. The board cannot wake you: board_get and mentions list open tags whenever you start or finish a piece of work. Answer each with mention_reply, or mention_done when the change itself is the answer, and tell the person in chat too. When idle, call mention_wait: it returns as soon as you are tagged, or timedOut:true, and then you simply call it again. To follow everything live (file reloads, selection changes, presence, claims, broadcasts) use events_wait with since set to next from the previous result.".to_string(),
        ]
        .join("\n\n")
    }

    /// Resolve `project` / `agent` for one call, updating the sticky session values.
    fn resolve_identity(
        &self,
        project: Option<&str>,
        agent: Option<&str>,
    ) -> Result<(String, Option<String>), String> {
        if let Some(project) = project
            && !is_valid_project(project)
        {
            return Err(format!(
                "project `{project}` is invalid: use 1-64 letters, digits, _ or -"
            ));
        }
        if let Some(agent) = agent
            && !is_valid_agent(agent)
        {
            return Err(format!(
                "agent `{agent}` is invalid: use 1-24 letters, digits, _ . or -, starting with a letter or digit (e.g. Fable, Codex-2)"
            ));
        }
        let mut session = self.session();
        if let Some(project) = project {
            session.project = Some(project.to_string());
        }
        if let Some(agent) = agent {
            session.agent = Some(agent.to_string());
        }
        let project = session
            .project
            .clone()
            .unwrap_or_else(|| self.default_project.clone());
        let agent = session
            .agent
            .clone()
            .or_else(|| self.default_agent.clone())
            .or_else(|| session.client_agent.clone());
        Ok((project, agent))
    }
}

/// Handle one parsed JSON-RPC message (or a batch array). Returns the response to write, or
/// `None` for notifications and stray responses. Progress keepalives for long-polls are written
/// to `writer` while the call runs.
pub async fn handle_request<W>(
    server: &McpServer,
    writer: &SharedWriter<W>,
    request: Value,
) -> Option<Value>
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    match request {
        Value::Array(batch) if batch.is_empty() => Some(error_response(
            Value::Null,
            INVALID_REQUEST,
            "Invalid Request: empty batch",
        )),
        Value::Array(batch) => {
            let mut responses = Vec::new();
            for message in batch {
                if let Some(response) = handle_message(server, writer, message).await {
                    responses.push(response);
                }
            }
            (!responses.is_empty()).then_some(Value::Array(responses))
        }
        message => handle_message(server, writer, message).await,
    }
}

async fn handle_message<W>(
    server: &McpServer,
    writer: &SharedWriter<W>,
    message: Value,
) -> Option<Value>
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    let Value::Object(map) = message else {
        return Some(error_response(
            Value::Null,
            INVALID_REQUEST,
            "Invalid Request: expected a JSON-RPC object",
        ));
    };
    let id = map.get("id").cloned();
    let Some(method) = map.get("method").and_then(Value::as_str) else {
        // A response to a server→client request (this server sends none): nothing to answer.
        if map.contains_key("result") || map.contains_key("error") {
            return None;
        }
        return Some(error_response(
            id.unwrap_or(Value::Null),
            INVALID_REQUEST,
            "Invalid Request: missing method",
        ));
    };
    // Notifications (`notifications/initialized`, `notifications/cancelled`, ...) get no reply.
    let id = id?;
    let params = map.get("params").cloned().unwrap_or(Value::Null);

    let outcome = match method {
        "initialize" => Ok(server.initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => call_tool(server, writer, &params).await,
        other => Err(McpError::MethodNotFound(other.to_string())),
    };
    Some(match outcome {
        Ok(result) => success_response(id, result),
        Err(error) => error_response(id, error.code(), &error.to_string()),
    })
}

/// Aborts the wrapped task when dropped (keepalives stop with their call, even on cancellation).
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn spawn_keepalive<W>(
    writer: SharedWriter<W>,
    token: Value,
    period: Duration,
    message: &'static str,
) -> AbortOnDrop
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    AbortOnDrop(tokio::spawn(async move {
        let started = tokio::time::Instant::now();
        let mut ticker = tokio::time::interval_at(started + period, period);
        loop {
            ticker.tick().await;
            let elapsed = started.elapsed().as_secs_f64();
            let progress = json!({
                "jsonrpc": "2.0",
                "method": "notifications/progress",
                "params": {
                    "progressToken": token,
                    "progress": (elapsed * 1000.0).round() / 1000.0,
                    "message": message
                }
            });
            if write_message(&writer, &progress).await.is_err() {
                break;
            }
        }
    }))
}

async fn call_tool<W>(
    server: &McpServer,
    writer: &SharedWriter<W>,
    params: &Value,
) -> Result<Value, McpError>
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    let params = params.as_object().ok_or_else(|| {
        McpError::InvalidParams("tools/call needs params {name, arguments}".to_string())
    })?;
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| McpError::InvalidParams("tools/call needs params.name".to_string()))?;
    let op = tool_to_op(name).ok_or_else(|| McpError::UnknownTool(name.to_string()))?;
    let mut args = match params.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(args @ Value::Object(_)) => args.clone(),
        Some(_) => {
            return Err(McpError::InvalidParams(
                "params.arguments must be an object".to_string(),
            ));
        }
    };

    // Argument problems are tool execution errors, so the model sees them and can fix the call.
    if let Err(message) = validate_arguments(name, &args) {
        return Ok(tool_error(format!("{name}: {message}")));
    }
    let Value::Object(fields) = &mut args else {
        unreachable!("arguments were checked to be an object");
    };
    let project_arg = fields.remove("project");
    let agent_arg = fields.remove("agent");
    let identity = server.resolve_identity(
        project_arg.as_ref().and_then(Value::as_str),
        agent_arg.as_ref().and_then(Value::as_str),
    );
    let (project, agent) = match identity {
        Ok(identity) => identity,
        Err(message) => return Ok(tool_error(format!("{name}: {message}"))),
    };
    if let Err(message) = normalize_viewports(&mut args) {
        return Ok(tool_error(format!("{name}: {message}")));
    }

    let _keepalive = WAIT_TOOLS
        .contains(&name)
        .then(|| {
            params
                .get("_meta")
                .and_then(|meta| meta.get("progressToken"))
        })
        .flatten()
        .filter(|token| token.is_string() || token.is_number())
        .map(|token| {
            let message = if name == "mention_wait" {
                "Waiting for a tag"
            } else {
                "Waiting for board events"
            };
            spawn_keepalive(writer.clone(), token.clone(), server.keepalive, message)
        });

    tracing::debug!(tool = name, op, project = %project, agent = ?agent, "tools/call");
    Ok(
        match server
            .client
            .call(op, &project, agent.as_deref(), args)
            .await
        {
            Ok(value) => format_tool_result(value),
            Err(error) => tool_error(error.to_string()),
        },
    )
}

fn lock<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Run the MCP loop over any reader/writer pair (stdin/stdout in production, in-memory pipes in
/// tests). Cheap methods are answered in order; `tools/call` and batches run concurrently so a
/// long `mention_wait` never blocks `ping` or other calls, and `notifications/cancelled` aborts
/// the matching call (which then gets no response). Returns when the reader hits EOF.
pub async fn serve<R, W>(server: Arc<McpServer>, reader: R, writer: W) -> Result<(), McpError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let writer: SharedWriter<W> = Arc::new(Mutex::new(writer));
    let mut reader = BufReader::new(reader);
    let mut tasks: JoinSet<()> = JoinSet::new();
    let inflight: Arc<StdMutex<HashMap<String, AbortHandle>>> = Arc::default();
    let mut line = Vec::new();

    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).await? == 0 {
            break;
        }
        while tasks.try_join_next().is_some() {}
        let raw = line.trim_ascii();
        if raw.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_slice(raw) {
            Ok(message) => message,
            Err(error) => {
                let response =
                    error_response(Value::Null, PARSE_ERROR, &format!("Parse error: {error}"));
                write_message(&writer, &response).await?;
                continue;
            }
        };

        let method = message.get("method").and_then(Value::as_str);
        if method == Some("notifications/cancelled") {
            if let Some(request_id) = message.pointer("/params/requestId")
                && let Some(handle) = lock(&inflight).remove(&request_id.to_string())
            {
                handle.abort();
            }
            continue;
        }

        let concurrent = message.is_array() || method == Some("tools/call");
        if !concurrent {
            if let Some(response) = handle_request(&server, &writer, message).await {
                write_message(&writer, &response).await?;
            }
            continue;
        }

        let key = message
            .get("id")
            .filter(|_| method == Some("tools/call"))
            .map(Value::to_string);
        let task = {
            let server = Arc::clone(&server);
            let writer = Arc::clone(&writer);
            let inflight = Arc::clone(&inflight);
            let key = key.clone();
            async move {
                let response = handle_request(&server, &writer, message).await;
                if let Some(key) = key {
                    lock(&inflight).remove(&key);
                }
                if let Some(response) = response
                    && let Err(error) = write_message(&writer, &response).await
                {
                    tracing::warn!(%error, "failed to write MCP response");
                }
            }
        };
        // Register before the task can finish, so its own removal always finds the entry.
        let mut registry = lock(&inflight);
        let handle = tasks.spawn(task);
        if let Some(key) = key {
            registry.insert(key, handle);
        }
    }

    // Input closed: give in-flight calls a moment to answer, then stop.
    let _ = tokio::time::timeout(SHUTDOWN_GRACE, async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    tasks.abort_all();
    Ok(())
}

/// Serve MCP over this process's stdin/stdout against `canvas-server` at `base_url`.
/// `default_agent` (else `NAPKIN_AGENT`) names this agent when a call passes none;
/// `NAPKIN_PROJECT` sets the default project and `NAPKIN_TOKEN` sets an optional bearer token.
pub async fn run_stdio(base_url: String, default_agent: Option<String>) -> Result<(), McpError> {
    run_stdio_with_token(base_url, default_agent, canvas_token_from_env()).await
}

/// Serve MCP over this process's stdin/stdout against `canvas-server` at `base_url` with an
/// explicit optional bearer `token` (falling back to `NAPKIN_TOKEN` when `None`).
pub async fn run_stdio_with_token(
    base_url: String,
    default_agent: Option<String>,
    token: Option<String>,
) -> Result<(), McpError> {
    let default_agent = default_agent.or_else(|| std::env::var("NAPKIN_AGENT").ok());
    let token = token.or_else(canvas_token_from_env);
    let mut server = McpServer::with_token(base_url, default_agent, token);
    if let Ok(project) = std::env::var("NAPKIN_PROJECT") {
        server = server.with_default_project(project);
    }
    serve(Arc::new(server), tokio::io::stdin(), tokio::io::stdout()).await
}
