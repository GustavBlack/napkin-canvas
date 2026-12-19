//! Zero-bloat Rust stdio MCP server (JSON-RPC 2.0) bridging Claude Code / Codex / Cursor /
//! T3 Code to a running `canvas-server`: every canvas operation is a snake_case MCP tool with a
//! strict JSON Schema, PNG results become MCP image content, and long-polls send progress
//! keepalives so several local agents can collaborate on one board in real time.

pub mod client;
pub mod server;
pub mod tools;

pub use client::{
    AGENT_HEADER, CanvasClient, DEFAULT_CANVAS_URL, canvas_token_from_env, canvas_url_from_env,
    is_loopback_url,
};
pub use server::{
    INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST, LATEST_PROTOCOL_VERSION, METHOD_NOT_FOUND,
    McpServer, PARSE_ERROR, SharedWriter, format_tool_result, handle_request, run_stdio,
    run_stdio_with_token, serve, tool_error,
};
pub use tools::{tool_definitions, tool_to_op};

/// Everything that can go wrong between the MCP client, this bridge and `canvas-server`.
#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("Parse error: {0}")]
    Parse(String),
    #[error("Invalid Request: {0}")]
    InvalidRequest(String),
    #[error("Method not found: {0}")]
    MethodNotFound(String),
    #[error("Invalid params: {0}")]
    InvalidParams(String),
    #[error("Unknown tool: {0}")]
    UnknownTool(String),
    #[error(
        "cannot reach the canvas server at {base_url} ({reason}); start it with `napkin serve` or open the canvas app, or point NAPKIN_URL at it"
    )]
    Unreachable { base_url: String, reason: String },
    #[error("the canvas server did not answer `{op}` in time")]
    Timeout { op: String },
    /// Non-2xx from `canvas-server`; `message` is its `{"error": "..."}` text, verbatim.
    #[error("{message}")]
    Api { status: u16, message: String },
    #[error("HTTP error: {0}")]
    Http(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

impl McpError {
    /// JSON-RPC error code for this error when it is reported as a protocol error.
    pub fn code(&self) -> i64 {
        match self {
            Self::Parse(_) => PARSE_ERROR,
            Self::InvalidRequest(_) => INVALID_REQUEST,
            Self::MethodNotFound(_) => METHOD_NOT_FOUND,
            Self::InvalidParams(_) | Self::UnknownTool(_) => INVALID_PARAMS,
            _ => INTERNAL_ERROR,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    /// Operations `canvas-server` implements (ARCHITECTURE.md); `selection.set` is human-only.
    const SERVER_OPS: &[&str] = &[
        "board.get",
        "card.add",
        "card.update",
        "card.delete",
        "connect",
        "disconnect",
        "board.restore",
        "show",
        "draw",
        "mentions",
        "mention.reply",
        "mention.done",
        "mention.wait",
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
        "projects.list",
        "projects.create",
        "file.read",
        "file.write",
        "selection.get",
        "selection.set",
        "agent.join",
        "agent.cursor",
        "agent.claim",
        "agent.release",
        "agent.broadcast",
        "agents.list",
        "events.wait",
    ];

    fn server() -> McpServer {
        // Port 9 (discard) is never a canvas server; tests that reach HTTP use a mock instead.
        McpServer::new("http://127.0.0.1:9".to_string(), None)
    }

    fn call(id: i64, name: &str, arguments: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        })
    }

    fn error_code(response: &Value) -> i64 {
        response["error"]["code"].as_i64().expect("error response")
    }

    fn result_text(response: &Value) -> &str {
        response["result"]["content"][0]["text"]
            .as_str()
            .expect("text content")
    }

    // ------------------------------------------------------------------ handshake & catalog

    #[tokio::test]
    async fn initialize_handshake() {
        let server = server();
        let response = server
            .handle(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": "claude-code", "version": "2.0.0" }
                }
            }))
            .await
            .expect("initialize gets a response");
        assert_eq!(response["jsonrpc"], "2.0");
        assert_eq!(response["id"], 1);
        let result = &response["result"];
        assert_eq!(result["protocolVersion"], "2025-06-18");
        assert_eq!(result["serverInfo"]["name"], "napkin-canvas");
        assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
        assert!(result["capabilities"]["tools"].is_object());
        let instructions = result["instructions"].as_str().unwrap();
        for needle in [
            ".html",
            "2 ms",
            "agent_join",
            "agent_claim",
            "selection_get",
            "artboard_shot",
            "artboard_tree",
            "artboard_create",
            "artboard_duplicate",
            "fonts_list",
            "font_install",
            "NAPKIN_TOKEN",
            "file_read",
            "file_write",
            "projects_list",
            "project_create",
            "overflows",
            "netFailures",
            "recipes/",
            "backdrop-filter",
            "mix-blend-mode",
            "agent_broadcast",
            "mention_wait",
            "events_wait",
            "http://127.0.0.1:9",
        ] {
            assert!(
                instructions.contains(needle),
                "instructions mention {needle}"
            );
        }

        // Unknown protocol versions are answered with the latest supported one.
        let response = server
            .handle(json!({
                "jsonrpc": "2.0",
                "id": "init-2",
                "method": "initialize",
                "params": { "protocolVersion": "1999-01-01" }
            }))
            .await
            .unwrap();
        assert_eq!(response["id"], "init-2");
        assert_eq!(
            response["result"]["protocolVersion"],
            LATEST_PROTOCOL_VERSION
        );
    }

    #[tokio::test]
    async fn notifications_and_ping() {
        let server = server();
        let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(server.handle(initialized).await.is_none());
        let unknown = json!({ "jsonrpc": "2.0", "method": "notifications/whatever" });
        assert!(server.handle(unknown).await.is_none());
        let stray_response = json!({ "jsonrpc": "2.0", "id": 4, "result": {} });
        assert!(server.handle(stray_response).await.is_none());

        let pong = server
            .handle(json!({ "jsonrpc": "2.0", "id": 9, "method": "ping" }))
            .await
            .unwrap();
        assert_eq!(pong, json!({ "jsonrpc": "2.0", "id": 9, "result": {} }));
    }

    #[tokio::test]
    async fn tools_list_is_valid() {
        let response = server()
            .handle(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
            .await
            .unwrap();
        let tools = response["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 36);
        assert_eq!(tools.len(), tools::TOOL_OPS.len());

        let mut names = HashSet::new();
        for tool in tools {
            let name = tool["name"].as_str().expect("name");
            assert!(names.insert(name), "duplicate tool {name}");
            assert!(
                name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                "{name} is snake_case"
            );
            let description = tool["description"].as_str().expect("description");
            assert!(description.len() > 40, "{name} has a real description");

            let op = tool_to_op(name).unwrap_or_else(|| panic!("{name} maps to an op"));
            assert!(SERVER_OPS.contains(&op), "{name} -> {op} is a server op");
            let expected_name = match op {
                "projects.create" => "project_create".to_string(),
                _ => op.replace('.', "_"),
            };
            assert_eq!(expected_name, name, "{name} mirrors {op}");

            let schema = &tool["inputSchema"];
            assert_eq!(schema["type"], "object", "{name}");
            assert_eq!(schema["additionalProperties"], false, "{name} is strict");
            for combinator in ["anyOf", "oneOf", "allOf"] {
                assert!(
                    schema.get(combinator).is_none(),
                    "{name}: no top-level {combinator}"
                );
            }
            let props = schema["properties"].as_object().expect("properties");
            assert!(props.contains_key("project") && props.contains_key("agent"));
            for key in schema["required"].as_array().expect("required") {
                let key = key.as_str().unwrap();
                assert!(
                    props.contains_key(key),
                    "{name}: required `{key}` is a property"
                );
            }
            for (key, prop) in props {
                assert!(
                    prop.get("description").is_some_and(Value::is_string),
                    "{name}.{key} has a description"
                );
            }
            assert!(tool["annotations"]["readOnlyHint"].is_boolean());
            // An empty call is valid exactly when nothing is required.
            let required_none = schema["required"].as_array().unwrap().is_empty();
            assert_eq!(
                tools::validate_arguments(name, &json!({})).is_ok(),
                required_none,
                "{name}"
            );
        }
        for (name, op) in [
            ("artboard_list", "artboard.list"),
            ("artboard_create", "artboard.create"),
            ("artboard_duplicate", "artboard.duplicate"),
            ("artboard_tree", "artboard.tree"),
            ("artboard_shot", "artboard.shot"),
            ("export_pdf", "export.pdf"),
            ("fonts_list", "fonts.list"),
            ("font_install", "font.install"),
            ("projects_list", "projects.list"),
            ("project_create", "projects.create"),
            ("file_read", "file.read"),
            ("file_write", "file.write"),
            ("selection_get", "selection.get"),
            ("agent_claim", "agent.claim"),
            ("mention_wait", "mention.wait"),
            ("events_wait", "events.wait"),
            ("mentions", "mentions"),
        ] {
            assert_eq!(tool_to_op(name), Some(op));
        }
        let find_tool = |name: &str| {
            tools
                .iter()
                .find(|t| t["name"] == name)
                .unwrap_or_else(|| panic!("missing tool {name}"))
        };
        assert_eq!(
            find_tool("artboard_tree")["annotations"]["readOnlyHint"],
            true
        );
        assert_eq!(find_tool("fonts_list")["annotations"]["readOnlyHint"], true);
        assert_eq!(
            find_tool("artboard_create")["annotations"]["readOnlyHint"],
            false
        );
        assert_eq!(
            find_tool("artboard_duplicate")["annotations"]["readOnlyHint"],
            false
        );
        assert_eq!(
            find_tool("font_install")["annotations"]["readOnlyHint"],
            false
        );
        assert_eq!(
            find_tool("font_install")["annotations"]["idempotentHint"],
            true
        );
        assert_eq!(
            find_tool("projects_list")["annotations"]["readOnlyHint"],
            true
        );
        assert_eq!(
            find_tool("project_create")["annotations"]["readOnlyHint"],
            false
        );
        assert_eq!(find_tool("file_read")["annotations"]["readOnlyHint"], true);
        assert_eq!(
            find_tool("file_write")["annotations"]["readOnlyHint"],
            false
        );
        assert_eq!(
            find_tool("file_write")["annotations"]["idempotentHint"],
            true
        );
        for diag_tool in ["artboard_inspect", "artboard_shot"] {
            let desc = find_tool(diag_tool)["description"].as_str().unwrap();
            assert!(desc.contains("overflows"), "{diag_tool} mentions overflows");
            assert!(
                desc.contains("netFailures"),
                "{diag_tool} mentions netFailures"
            );
        }
        assert_eq!(tool_to_op("selection_set"), None);
        assert_eq!(tool_to_op("video_ingest"), None);
        assert_eq!(tool_to_op(""), None);
    }

    // ------------------------------------------------------------------ image extraction

    #[test]
    fn format_tool_result_extracts_png() {
        let result = format_tool_result(json!({
            "cardId": "1A",
            "width": 1920,
            "height": 1080,
            "revision": "abc123",
            "pngBase64": "iVBORw0KGgo="
        }));
        assert_eq!(result["isError"], false);
        let content = result["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "text");
        let text = content[0]["text"].as_str().unwrap();
        assert!(!text.contains("pngBase64") && !text.contains("iVBORw0KGgo="));
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(
            parsed,
            json!({ "cardId": "1A", "width": 1920, "height": 1080, "revision": "abc123" })
        );
        assert_eq!(
            content[1],
            json!({ "type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png" })
        );
    }

    #[test]
    fn format_tool_result_nested_and_plain() {
        // Nested (selection_get with shot:true) and data-URL images; empty strings are dropped.
        let result = format_tool_result(json!({
            "selection": { "cardIds": ["c1"], "shot": { "pngBase64": "AAAA" } },
            "extra": [{ "pngBase64": "data:image/png;base64,BBBB" }, { "pngBase64": "" }]
        }));
        let content = result["content"].as_array().unwrap();
        assert_eq!(content.len(), 3);
        assert!(!content[0]["text"].as_str().unwrap().contains("pngBase64"));
        let mut images: Vec<&str> = content[1..]
            .iter()
            .map(|c| c["data"].as_str().unwrap())
            .collect();
        images.sort_unstable();
        assert_eq!(images, ["AAAA", "BBBB"]);
        assert!(content[1..].iter().all(|c| c["mimeType"] == "image/png"));

        let plain = format_tool_result(json!({ "ok": true, "cards": [] }));
        assert_eq!(plain["content"].as_array().unwrap().len(), 1);
        let text: Value =
            serde_json::from_str(plain["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(text, json!({ "ok": true, "cards": [] }));
    }

    // ------------------------------------------------------------------ JSON-RPC errors

    #[tokio::test]
    async fn jsonrpc_error_codes() {
        let server = server();
        let response = server
            .handle(json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/list" }))
            .await
            .unwrap();
        assert_eq!(error_code(&response), METHOD_NOT_FOUND);
        assert_eq!(error_code(&response), -32601);
        assert_eq!(response["id"], 3);

        let response = server
            .handle(call(4, "video_ingest", json!({})))
            .await
            .unwrap();
        assert_eq!(error_code(&response), -32602);
        assert!(
            response["error"]["message"]
                .as_str()
                .unwrap()
                .contains("video_ingest")
        );

        let missing_name =
            json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {} });
        assert_eq!(
            error_code(&server.handle(missing_name).await.unwrap()),
            INVALID_PARAMS
        );

        let bad_args = json!({
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": { "name": "board_get", "arguments": [1, 2] }
        });
        assert_eq!(error_code(&server.handle(bad_args).await.unwrap()), -32602);

        let response = server.handle(json!("not an object")).await.unwrap();
        assert_eq!(error_code(&response), INVALID_REQUEST);
        assert_eq!(response["id"], Value::Null);

        let no_method = json!({ "jsonrpc": "2.0", "id": 7 });
        assert_eq!(error_code(&server.handle(no_method).await.unwrap()), -32600);

        assert_eq!(McpError::Parse("x".into()).code(), -32700);
        assert_eq!(McpError::UnknownTool("x".into()).code(), -32602);
        assert_eq!(
            McpError::Api {
                status: 409,
                message: "x".into()
            }
            .code(),
            INTERNAL_ERROR
        );
    }

    #[tokio::test]
    async fn batch_requests() {
        let server = server();
        let response = server
            .handle(json!([
                { "jsonrpc": "2.0", "id": 1, "method": "ping" },
                { "jsonrpc": "2.0", "method": "notifications/initialized" },
                { "jsonrpc": "2.0", "id": 2, "method": "nope" }
            ]))
            .await
            .unwrap();
        let responses = response.as_array().unwrap();
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["result"], json!({}));
        assert_eq!(error_code(&responses[1]), -32601);
        assert_eq!(error_code(&server.handle(json!([])).await.unwrap()), -32600);
    }

    // ------------------------------------------------------------------ argument validation

    #[tokio::test]
    async fn invalid_arguments_are_tool_errors() {
        let server = server();
        for (arguments, tool, needle) in [
            (json!({}), "card_add", "`kind` is required"),
            (
                json!({ "kind": "video" }),
                "card_add",
                "`kind` must be one of",
            ),
            (
                json!({ "kind": "note", "bogus": 1 }),
                "card_add",
                "unknown property `bogus`",
            ),
            (
                json!({ "cardId": "1A", "scale": 9 }),
                "artboard_shot",
                "`scale` must be at most 4",
            ),
            (
                json!({ "seconds": 500 }),
                "mention_wait",
                "`seconds` must be at most 240",
            ),
            (
                json!({ "agent": "has space" }),
                "board_get",
                "agent `has space` is invalid",
            ),
            (
                json!({ "project": "../etc" }),
                "board_get",
                "project `../etc` is invalid",
            ),
            (
                json!({ "items": [{ "shape": "rect", "x": 0, "y": 0, "w": 10 }] }),
                "draw",
                "`items[0].h` is required",
            ),
            (
                json!({ "items": [{ "path": "a.html", "viewport": "huge" }] }),
                "show",
                "items[0].viewport",
            ),
            (
                json!({ "cardId": "1A", "selector": "h1", "style": { "color": 5 } }),
                "artboard_patch",
                "`style.color` must be string or null",
            ),
            (json!({}), "artboard_tree", "`cardId` is required"),
            (
                json!({ "cardId": "1A", "maxDepth": 0 }),
                "artboard_tree",
                "`maxDepth` must be at least 1",
            ),
            (
                json!({ "cardId": "1A", "maxDepth": 33 }),
                "artboard_tree",
                "`maxDepth` must be at most 32",
            ),
            (
                json!({ "viewport": "huge" }),
                "artboard_create",
                "`viewport`",
            ),
            (
                json!({ "overwrite": "yes" }),
                "artboard_create",
                "`overwrite` must be boolean",
            ),
            (json!({}), "artboard_duplicate", "`cardId` is required"),
            (
                json!({ "source": "remote" }),
                "fonts_list",
                "`source` must be one of",
            ),
            (json!({}), "font_install", "`family` is required"),
            (
                json!({ "family": "Manrope", "weights": [50] }),
                "font_install",
                "`weights[0]` must be at least 100",
            ),
            (
                json!({ "family": "Manrope", "weights": [1000] }),
                "font_install",
                "`weights[0]` must be at most 900",
            ),
            (json!({}), "project_create", "`name` is required"),
            (
                json!({ "name": "" }),
                "project_create",
                "`name` must not be empty",
            ),
            (
                json!({ "name": "../etc" }),
                "project_create",
                "`name` `../etc` is invalid",
            ),
            (
                json!({ "name": "has space" }),
                "project_create",
                "`name` `has space` is invalid",
            ),
            (json!({}), "file_read", "`path` is required"),
            (
                json!({ "path": "a.css", "encoding": "ascii" }),
                "file_read",
                "`encoding` must be one of",
            ),
            (json!({}), "file_write", "`path` is required"),
            (
                json!({ "path": "a.css" }),
                "file_write",
                "`content` is required",
            ),
            (
                json!({ "path": "a.css", "content": "x", "encoding": "hex" }),
                "file_write",
                "`encoding` must be one of",
            ),
        ] {
            let response = server
                .handle(call(1, tool, arguments.clone()))
                .await
                .unwrap();
            assert_eq!(response["result"]["isError"], true, "{tool} {arguments}");
            let text = result_text(&response);
            assert!(text.contains(needle), "{tool} {arguments}: {text}");
        }
    }

    #[test]
    fn schema_checker_accepts_valid_calls() {
        for (tool, arguments) in [
            (
                "card_add",
                json!({ "kind": "artboard", "htmlPath": "deck/01.html", "viewport": "slide" }),
            ),
            (
                "card_add",
                json!({ "kind": "ink", "points": [0, 0, 10, 10], "ink": "pen", "color": "red" }),
            ),
            (
                "show",
                json!({ "items": [{ "path": "a.html", "sizes": ["phone", [1440, 900]] }], "sequence": true }),
            ),
            (
                "draw",
                json!({ "section": "Flow", "items": [
                    { "shape": "rect", "x": 0, "y": 0, "w": 100, "h": 50, "ref": "a" },
                    { "note": "hi", "x": 200, "y": 0, "ref": "b" },
                    { "arrow": ["a", "b"] }
                ]}),
            ),
            (
                "artboard_patch",
                json!({ "cardId": "1A", "selector": "#hero h1", "style": { "color": "#111", "margin": null }, "nudge": [4, -2.5] }),
            ),
            (
                "events_wait",
                json!({ "since": 42, "types": ["selection", "broadcast"], "seconds": 30 }),
            ),
            (
                "board_restore",
                json!({ "cards": [{ "id": "c1", "kind": "note", "x": 1, "text": "kept" }], "replace": true }),
            ),
            (
                "agent_claim",
                json!({ "targetId": "1B", "ttlSeconds": 600, "agent": "Codex-2", "project": "demo_deck" }),
            ),
            ("artboard_tree", json!({ "cardId": "1A", "maxDepth": 8 })),
            ("artboard_create", json!({})),
            (
                "artboard_create",
                json!({
                    "path": "05-pricing.html",
                    "title": "Pricing",
                    "viewport": "desktop",
                    "body": "<main><h1>Pricing</h1></main>",
                    "stylesheets": ["tokens.css"],
                    "in": "Main",
                    "after": "1A",
                    "overwrite": false
                }),
            ),
            (
                "artboard_create",
                json!({ "viewport": [1600, 900], "html": "<!doctype html><html><body>Hi</body></html>" }),
            ),
            (
                "artboard_duplicate",
                json!({ "cardId": "1A", "path": "06-pricing-v2.html", "title": "Pricing v2", "after": "1A", "in": "Main" }),
            ),
            ("fonts_list", json!({})),
            (
                "fonts_list",
                json!({ "query": "manrope", "source": "cached" }),
            ),
            (
                "font_install",
                json!({ "family": "Manrope", "weights": [400, 600, 700], "italic": true }),
            ),
            ("projects_list", json!({})),
            ("project_create", json!({ "name": "brand-deck_2" })),
            ("file_read", json!({ "path": "tokens.css" })),
            (
                "file_read",
                json!({ "path": "assets/logo.png", "encoding": "base64" }),
            ),
            (
                "file_write",
                json!({ "path": "tokens.css", "content": ":root { --bg: #fff; }" }),
            ),
            (
                "file_write",
                json!({ "path": "assets/dot.png", "content": "iVBORw0KGgo=", "encoding": "base64" }),
            ),
            ("file_write", json!({ "path": "empty.css", "content": "" })),
        ] {
            assert_eq!(
                tools::validate_arguments(tool, &arguments),
                Ok(()),
                "{tool} {arguments}"
            );
        }
    }

    #[test]
    fn viewport_presets_and_names() {
        let mut payload = json!({
            "viewport": "phone",
            "items": [{ "path": "a.html", "viewport": [800, 600], "sizes": ["tablet", "desktop"] }]
        });
        tools::normalize_viewports(&mut payload).unwrap();
        assert_eq!(payload["viewport"], json!([390, 844]));
        assert_eq!(payload["items"][0]["viewport"], json!([800, 600]));
        assert_eq!(
            payload["items"][0]["sizes"],
            json!([[820, 1180], [1440, 900]])
        );
        assert!(tools::normalize_viewports(&mut json!({ "viewport": "imax" })).is_err());

        assert!(tools::is_valid_agent("Codex-2"));
        assert!(!tools::is_valid_agent("-lead"));
        assert!(!tools::is_valid_agent("Фейбл"));
        assert!(!tools::is_valid_agent(&"a".repeat(25)));
        assert_eq!(
            tools::agent_from_client_name("claude-code").as_deref(),
            Some("Claude")
        );
        assert_eq!(
            tools::agent_from_client_name("codex-mcp-client").as_deref(),
            Some("Codex")
        );
        assert_eq!(
            tools::agent_from_client_name("cursor-vscode").as_deref(),
            Some("Cursor")
        );
        assert_eq!(
            tools::sanitize_agent("Cursor-2").as_deref(),
            Some("Cursor-2")
        );
        assert_eq!(
            tools::sanitize_agent(" Claude Code ").as_deref(),
            Some("Claude-Code")
        );
        assert_eq!(tools::sanitize_agent("!!!"), None);
        assert!(tools::is_valid_project("demo_deck-2"));
        assert!(!tools::is_valid_project("a/b"));
    }

    // ------------------------------------------------------------------ HTTP client

    #[test]
    fn client_endpoint_and_errors() {
        let client = CanvasClient::new("http://127.0.0.1:4318/".to_string());
        assert_eq!(client.base_url(), "http://127.0.0.1:4318");
        assert_eq!(
            client.endpoint("artboard.shot", "my deck&x"),
            "http://127.0.0.1:4318/api/artboard.shot?project=my%20deck%26x"
        );
        assert_eq!(
            CanvasClient::new(String::new()).base_url(),
            DEFAULT_CANVAS_URL
        );

        use client::error_message;
        let msg = |body: &str| error_message(409, Some("Conflict"), body.as_bytes());
        assert_eq!(
            msg(r#"{"error":"1A is claimed by Codex"}"#),
            "1A is claimed by Codex"
        );
        assert_eq!(
            msg(r#"{"error":{"message":"bad selector"}}"#),
            "bad selector"
        );
        assert_eq!(msg(r#"{"message":"nope"}"#), "nope");
        assert_eq!(msg("plain failure\n"), "plain failure");
        assert_eq!(msg(""), "HTTP 409 Conflict");
        assert_eq!(msg("<html>oops</html>"), "HTTP 409 Conflict");

        // Generic 401 errors get a helpful NAPKIN_TOKEN hint; specific server errors pass through.
        let unauth_empty = error_message(401, Some("Unauthorized"), b"");
        assert!(
            unauth_empty.contains("HTTP 401 Unauthorized"),
            "{unauth_empty}"
        );
        assert!(unauth_empty.contains("NAPKIN_TOKEN"), "{unauth_empty}");
        let unauth_json = error_message(401, Some("Unauthorized"), br#"{"error":"Unauthorized"}"#);
        assert!(unauth_json.contains("NAPKIN_TOKEN"), "{unauth_json}");
        assert_eq!(
            error_message(
                401,
                Some("Unauthorized"),
                br#"{"error":"token expired at 12:00"}"#
            ),
            "token expired at 12:00"
        );
    }

    #[tokio::test]
    async fn client_token_auth_debug_redaction_and_loopback() {
        // Loopback URL classification
        for loopback in [
            "http://localhost",
            "http://localhost:4318",
            "https://LOCALHOST:4318/api",
            "http://localhost./api",
            "http://127.0.0.1:4318",
            "http://127.42.0.1:9000/api",
            "https://[::1]:4318",
            "http://[::1]/api",
        ] {
            assert!(is_loopback_url(loopback), "expected loopback: {loopback}");
        }
        for remote in [
            "https://canvas.example.com",
            "https://canvas.example.com:8443/api",
            "http://localhost.example.com:4318",
            "http://127.0.0.1.example.com:4318",
            "http://10.0.0.5:4318",
            "http://[::2]:4318",
            "ftp://localhost:4318",
            "",
        ] {
            assert!(!is_loopback_url(remote), "expected remote: {remote}");
        }

        // Debug redacts the bearer token
        let secret = "cv_super_secret_token_98765";
        let client_with = CanvasClient::with_token(
            "https://canvas.example.com".to_string(),
            Some(format!("  {secret}  ")),
        );
        let debug_out = format!("{client_with:?}");
        assert!(
            !debug_out.contains(secret),
            "token leaked in Debug: {debug_out}"
        );
        assert!(
            debug_out.contains("[redacted]"),
            "Debug should redact token: {debug_out}"
        );

        // Authorization: Bearer header is sent when token is configured and omitted when empty/None
        let (url, mut requests) = mock_canvas(200, json!({ "projects": [] }), Duration::ZERO).await;
        let authed = CanvasClient::with_token(url.clone(), Some(format!(" {secret}\n")));
        authed
            .call("projects.list", "default", Some("Fable"), json!({}))
            .await
            .unwrap();
        let req = requests.recv().await.unwrap();
        assert_eq!(
            req.header("authorization"),
            Some(format!("Bearer {secret}").as_str())
        );
        assert_eq!(req.header("x-canvas-agent"), Some("Fable"));

        let blank_token = CanvasClient::with_token(url.clone(), Some("   ".to_string()));
        blank_token
            .call("projects.list", "default", None, json!({}))
            .await
            .unwrap();
        let req = requests.recv().await.unwrap();
        assert_eq!(req.header("authorization"), None);

        // McpServer::with_token threads the bearer token through MCP tools/call
        let mcp = McpServer::with_token(url, Some("Fable".to_string()), Some(secret.to_string()));
        let resp = mcp
            .handle(call(1, "projects_list", json!({})))
            .await
            .unwrap();
        assert_eq!(resp["result"]["isError"], false);
        let req = requests.recv().await.unwrap();
        assert_eq!(
            req.request_line,
            "POST /api/projects.list?project=default HTTP/1.1"
        );
        assert_eq!(
            req.header("authorization"),
            Some(format!("Bearer {secret}").as_str())
        );
    }

    struct Captured {
        request_line: String,
        headers: Vec<(String, String)>,
        body: Value,
    }

    impl Captured {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        }
    }

    /// Minimal HTTP/1.1 responder: records each request, waits `delay`, replies `status` + `body`.
    async fn mock_canvas(
        status: u16,
        body: Value,
        delay: Duration,
    ) -> (String, mpsc::UnboundedReceiver<Captured>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let tx = tx.clone();
                let body = body.to_string();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let head_end = loop {
                        let n = stream.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                    let mut lines = head.split("\r\n");
                    let request_line = lines.next().unwrap_or_default().to_string();
                    let headers: Vec<(String, String)> = lines
                        .filter_map(|line| line.split_once(':'))
                        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                        .collect();
                    let length: usize = headers
                        .iter()
                        .find(|(k, _)| k == "content-length")
                        .and_then(|(_, v)| v.parse().ok())
                        .unwrap_or(0);
                    while buf.len() < head_end + length {
                        let n = stream.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let end = (head_end + length).min(buf.len());
                    let request_body =
                        serde_json::from_slice(&buf[head_end..end]).unwrap_or(Value::Null);
                    let _ = tx.send(Captured {
                        request_line,
                        headers,
                        body: request_body,
                    });
                    tokio::time::sleep(delay).await;
                    let response = format!(
                        "HTTP/1.1 {status} Mock\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (format!("http://{address}"), rx)
    }

    #[tokio::test]
    async fn tools_call_round_trip_with_image() {
        let (url, mut requests) = mock_canvas(
            200,
            json!({ "cardId": "1A", "width": 1920, "height": 1080, "pngBase64": "iVBORw0KGgo=" }),
            Duration::ZERO,
        )
        .await;
        let server = McpServer::new(url, None);
        server
            .handle(json!({
                "jsonrpc": "2.0", "id": 0, "method": "initialize",
                "params": { "protocolVersion": "2025-06-18", "clientInfo": { "name": "codex-mcp-client" } }
            }))
            .await
            .unwrap();

        let response = server
            .handle(call(
                1,
                "artboard_shot",
                json!({ "cardId": "1A", "scale": 0.5, "project": "demo_deck", "agent": "Fable" }),
            ))
            .await
            .unwrap();
        let result = &response["result"];
        assert_eq!(result["isError"], false);
        assert_eq!(result["content"][1]["type"], "image");
        assert_eq!(result["content"][1]["data"], "iVBORw0KGgo=");
        assert!(!result_text(&response).contains("pngBase64"));

        let request = requests.recv().await.unwrap();
        assert_eq!(
            request.request_line,
            "POST /api/artboard.shot?project=demo_deck HTTP/1.1"
        );
        assert_eq!(request.header("x-canvas-agent"), Some("Fable"));
        assert_eq!(request.header("content-type"), Some("application/json"));
        assert_eq!(request.body, json!({ "cardId": "1A", "scale": 0.5 }));

        // project and agent are sticky; viewport presets are resolved before sending.
        server
            .handle(call(
                2,
                "artboard_open",
                json!({ "path": "deck/02.html", "viewport": "hd" }),
            ))
            .await
            .unwrap();
        let request = requests.recv().await.unwrap();
        assert_eq!(
            request.request_line,
            "POST /api/artboard.open?project=demo_deck HTTP/1.1"
        );
        assert_eq!(request.header("x-canvas-agent"), Some("Fable"));
        assert_eq!(
            request.body,
            json!({ "path": "deck/02.html", "viewport": [1280, 720] })
        );

        // artboard_create also normalizes viewport presets before forwarding.
        server
            .handle(call(
                20,
                "artboard_create",
                json!({ "path": "05-pricing.html", "viewport": "a4", "title": "Pricing" }),
            ))
            .await
            .unwrap();
        let request = requests.recv().await.unwrap();
        assert_eq!(
            request.request_line,
            "POST /api/artboard.create?project=demo_deck HTTP/1.1"
        );
        assert_eq!(request.header("x-canvas-agent"), Some("Fable"));
        assert_eq!(
            request.body,
            json!({ "path": "05-pricing.html", "viewport": [1240, 1754], "title": "Pricing" })
        );

        // Before any explicit agent, the clientInfo name is used.
        let fresh = McpServer::new(server.client().base_url().to_string(), None);
        fresh
            .handle(json!({
                "jsonrpc": "2.0", "id": 0, "method": "initialize",
                "params": { "clientInfo": { "name": "codex-mcp-client" } }
            }))
            .await
            .unwrap();
        fresh.handle(call(3, "board_get", json!({}))).await.unwrap();
        let request = requests.recv().await.unwrap();
        assert_eq!(
            request.request_line,
            "POST /api/board.get?project=default HTTP/1.1"
        );
        assert_eq!(request.header("x-canvas-agent"), Some("Codex"));
        assert_eq!(request.body, json!({}));
    }

    #[tokio::test]
    async fn server_errors_become_tool_errors() {
        let (url, _requests) = mock_canvas(
            409,
            json!({ "error": "1A is claimed by Codex until 12:04" }),
            Duration::ZERO,
        )
        .await;
        let server = McpServer::new(url, Some("Fable".to_string()));
        let response = server
            .handle(call(1, "agent_claim", json!({ "targetId": "1A" })))
            .await
            .unwrap();
        assert_eq!(response["result"]["isError"], true);
        assert_eq!(result_text(&response), "1A is claimed by Codex until 12:04");

        let client = CanvasClient::new(server.client().base_url().to_string());
        match client.call("agent.claim", "default", None, json!({})).await {
            Err(McpError::Api { status, message }) => {
                assert_eq!(status, 409);
                assert_eq!(message, "1A is claimed by Codex until 12:04");
            }
            other => panic!("expected Api error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn unreachable_server_is_a_clear_tool_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let server = McpServer::new(url.clone(), None);
        let response = server
            .handle(call(1, "board_get", json!({})))
            .await
            .unwrap();
        assert_eq!(response["result"]["isError"], true);
        let text = result_text(&response);
        assert!(text.contains("cannot reach the canvas server"), "{text}");
        assert!(text.contains(&url), "{text}");
    }

    // ------------------------------------------------------------------ stdio loop

    async fn read_lines(reader: impl tokio::io::AsyncRead + Unpin) -> Vec<Value> {
        let mut lines = BufReader::new(reader).lines();
        let mut out = Vec::new();
        while let Ok(Ok(Some(line))) =
            tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await
        {
            out.push(serde_json::from_str(&line).expect("every output line is one JSON message"));
        }
        out
    }

    #[tokio::test]
    async fn stdio_loop_parse_error_and_order() {
        let (mut client_out, server_in) = tokio::io::duplex(1 << 16);
        let (server_out, client_in) = tokio::io::duplex(1 << 16);
        let running = tokio::spawn(serve(Arc::new(server()), server_in, server_out));

        client_out
            .write_all(
                concat!(
                    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
                    "\n",
                    r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                    "\n\n",
                    "{not json\n",
                    r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
                    "\n",
                    r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"nope"}}"#,
                    "\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        drop(client_out);

        let messages = read_lines(client_in).await;
        running.await.unwrap().unwrap();
        assert_eq!(messages.len(), 4, "{messages:?}");
        assert_eq!(messages[0]["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(messages[1]["id"], Value::Null);
        assert_eq!(error_code(&messages[1]), PARSE_ERROR);
        assert_eq!(error_code(&messages[1]), -32700);
        assert_eq!(messages[2]["result"]["tools"].as_array().unwrap().len(), 36);
        assert_eq!(messages[3]["id"], 3);
        assert_eq!(error_code(&messages[3]), -32602);
    }

    #[tokio::test]
    async fn wait_tools_send_progress_keepalives() {
        let (url, _requests) = mock_canvas(
            200,
            json!({ "mentions": [], "timedOut": true }),
            Duration::from_millis(400),
        )
        .await;
        let server = McpServer::new(url, Some("Fable".to_string()))
            .with_keepalive(Duration::from_millis(60));
        let (mut client_out, server_in) = tokio::io::duplex(1 << 16);
        let (server_out, client_in) = tokio::io::duplex(1 << 16);
        let running = tokio::spawn(serve(Arc::new(server), server_in, server_out));

        let wait = json!({
            "jsonrpc": "2.0", "id": 11, "method": "tools/call",
            "params": { "name": "mention_wait", "arguments": { "seconds": 5 }, "_meta": { "progressToken": "tok-1" } }
        });
        client_out
            .write_all(
                format!(
                    "{wait}\n{}\n",
                    json!({ "jsonrpc": "2.0", "id": 12, "method": "ping" })
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        drop(client_out);

        let messages = read_lines(client_in).await;
        running.await.unwrap().unwrap();
        // The ping is answered while the wait is still in flight.
        let ping_at = messages
            .iter()
            .position(|m| m["id"] == 12)
            .expect("ping answered");
        let wait_at = messages
            .iter()
            .position(|m| m["id"] == 11)
            .expect("wait answered");
        assert!(ping_at < wait_at);

        let progress: Vec<&Value> = messages
            .iter()
            .filter(|m| m["method"] == "notifications/progress")
            .collect();
        assert!(progress.len() >= 2, "keepalives: {messages:?}");
        let mut last = -1.0;
        for note in &progress {
            assert_eq!(note["params"]["progressToken"], "tok-1");
            assert_eq!(note["params"]["message"], "Waiting for a tag");
            let value = note["params"]["progress"].as_f64().unwrap();
            assert!(value > last, "progress increases");
            last = value;
        }
        assert!(
            messages
                .iter()
                .skip(wait_at + 1)
                .all(|m| m["method"] != "notifications/progress"),
            "keepalives stop with the call"
        );
        assert_eq!(messages[wait_at]["result"]["isError"], false);
    }

    #[tokio::test]
    async fn cancelled_calls_get_no_response() {
        let (url, _requests) =
            mock_canvas(200, json!({ "events": [] }), Duration::from_secs(3)).await;
        let (mut client_out, server_in) = tokio::io::duplex(1 << 16);
        let (server_out, client_in) = tokio::io::duplex(1 << 16);
        let running = tokio::spawn(serve(
            Arc::new(McpServer::new(url, None)),
            server_in,
            server_out,
        ));

        let wait = call(21, "events_wait", json!({ "seconds": 5 }));
        client_out
            .write_all(format!("{wait}\n").as_bytes())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let cancel = json!({
            "jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": { "requestId": 21, "reason": "user stopped" }
        });
        let ping = json!({ "jsonrpc": "2.0", "id": 22, "method": "ping" });
        client_out
            .write_all(format!("{cancel}\n{ping}\n").as_bytes())
            .await
            .unwrap();
        drop(client_out);

        let started = std::time::Instant::now();
        let messages = read_lines(client_in).await;
        running.await.unwrap().unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "cancelled call did not linger"
        );
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0]["id"], 22);
    }

    #[test]
    fn run_stdio_future_is_send() {
        fn assert_send<T: Send>(_: &T) {}
        let future = run_stdio("http://127.0.0.1:9".to_string(), None);
        assert_send(&future);
        let future_with_token = run_stdio_with_token(
            "http://127.0.0.1:9".to_string(),
            None,
            Some("tok".to_string()),
        );
        assert_send(&future_with_token);
    }
}
