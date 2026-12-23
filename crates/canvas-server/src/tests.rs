//! HTTP + SSE + multi-agent integration tests. Every test boots its own server on an ephemeral
//! port (`127.0.0.1:0`) over a fresh temporary workspace and talks to it with a minimal
//! HTTP/1.1 client, exactly as `canvas-mcp` and the CLI do.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use base64::prelude::{BASE64_STANDARD, Engine as _};
use canvas_html::content_revision;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::{CanvasServerHandle, ServerConfig, bind_server};

// ---------------------------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "canvas-server-test-{}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed),
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(std::fs::canonicalize(&dir).unwrap())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const TOKENS: &str = "body { margin: 0; font-family: Helvetica, Arial, sans-serif; }\n\
h1 { margin: 0; height: 100px; font-size: 64px; }\n\
p { margin: 0; height: 40px; font-size: 24px; }\n";

fn page(title: &str, heading: &str, sub: &str) -> String {
    format!(
        "<!doctype html>\n<html>\n<head>\n  <meta charset=\"utf-8\">\n  <title>{title}</title>\n  \
         <link rel=\"stylesheet\" href=\"./tokens.css\">\n</head>\n<body>\n  \
         <h1 id=\"title\">{heading}</h1>\n  <p class=\"sub\">{sub}</p>\n</body>\n</html>\n"
    )
}

/// 1x1 transparent PNG.
const PIXEL_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

struct Harness {
    server: Option<CanvasServerHandle>,
    port: u16,
    workspace: PathBuf,
    root: PathBuf,
    _dir: TempDir,
}

impl Harness {
    async fn start() -> Self {
        let dir = TempDir::new();
        let workspace = dir.0.join("deck");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("tokens.css"), TOKENS).unwrap();
        std::fs::write(
            workspace.join("01-cover.html"),
            page("Cover", "Cover", "First slide"),
        )
        .unwrap();
        std::fs::write(
            workspace.join("02-next.html"),
            page("Next", "Next steps", "Second slide"),
        )
        .unwrap();
        let config = ServerConfig {
            host: "127.0.0.1".into(),
            port: 0,
            data_dir: dir.0.join("data"),
            workspace_dir: Some(workspace.clone()),
            default_project: "deck".into(),
            ..ServerConfig::default()
        };
        let server = bind_server(config).await.expect("server binds");
        assert_ne!(server.addr.port(), 0);
        Self {
            port: server.addr.port(),
            server: Some(server),
            root: dir.0.clone(),
            workspace,
            _dir: dir,
        }
    }

    fn state(&self) -> std::sync::Arc<crate::AppState> {
        self.server.as_ref().unwrap().state()
    }

    async fn call(&self, op: &str, agent: Option<&str>, body: Value) -> (u16, Value) {
        self.call_in("deck", op, agent, body).await
    }

    async fn call_in(
        &self,
        project: &str,
        op: &str,
        agent: Option<&str>,
        body: Value,
    ) -> (u16, Value) {
        let body = body.to_string();
        let agent = agent
            .map(|a| format!("X-Canvas-Agent: {a}\r\n"))
            .unwrap_or_default();
        let request = format!(
            "POST /api/{op}?project={project} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n{agent}Connection: close\r\n\r\n{body}",
            self.port,
            body.len()
        );
        let reply = self.raw(&request).await;
        let value = serde_json::from_slice(&reply.body).unwrap_or_else(|_| {
            panic!(
                "{op}: non-JSON reply {}: {}",
                reply.status,
                String::from_utf8_lossy(&reply.body)
            )
        });
        (reply.status, value)
    }

    /// `call` that must succeed.
    async fn ok(&self, op: &str, agent: Option<&str>, body: Value) -> Value {
        let (status, value) = self.call(op, agent, body).await;
        assert_eq!(status, 200, "{op} failed: {value}");
        value
    }

    async fn get(&self, path: &str) -> Reply {
        self.raw(&format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            self.port
        ))
        .await
    }

    async fn raw(&self, request: &str) -> Reply {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        tokio::time::timeout(Duration::from_secs(300), stream.read_to_end(&mut bytes))
            .await
            .expect("reply within 300 s")
            .unwrap();
        Reply::parse(&bytes)
    }

    async fn sse(&self, project: &str, extra_headers: &str) -> SseClient {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        let request = format!(
            "GET /api/events?project={project} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAccept: text/event-stream\r\n{extra_headers}\r\n",
            self.port
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        SseClient {
            stream,
            seen: String::new(),
        }
    }

    async fn board(&self) -> Value {
        self.ok("board.get", None, json!({})).await
    }

    async fn card_by_code(&self, code: &str) -> Value {
        let board = self.board().await;
        board["cards"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["code"] == code)
            .unwrap_or_else(|| panic!("no card {code} in {board}"))
            .clone()
    }
}

struct Reply {
    status: u16,
    headers: String,
    body: Vec<u8>,
}

impl Reply {
    fn parse(bytes: &[u8]) -> Self {
        let split = bytes
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("header terminator");
        let head = String::from_utf8_lossy(&bytes[..split]).to_string();
        let status = head
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .expect("status code");
        let raw = &bytes[split + 4..];
        let body = if head
            .to_ascii_lowercase()
            .contains("transfer-encoding: chunked")
        {
            dechunk(raw)
        } else {
            raw.to_vec()
        };
        Self {
            status,
            headers: head.to_ascii_lowercase(),
            body,
        }
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(line_end) = raw.windows(2).position(|w| w == b"\r\n") {
        let size = usize::from_str_radix(String::from_utf8_lossy(&raw[..line_end]).trim(), 16)
            .unwrap_or(0);
        if size == 0 {
            break;
        }
        let start = line_end + 2;
        out.extend_from_slice(&raw[start..start + size]);
        raw = &raw[start + size + 2..];
    }
    out
}

struct SseClient {
    stream: TcpStream,
    seen: String,
}

impl SseClient {
    /// Reads until `needle` shows up (in anything received since the last successful wait).
    async fn wait_for(&mut self, needle: &str, within: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            if let Some(at) = self.seen.find(needle) {
                self.seen.drain(..at + needle.len());
                return true;
            }
            let mut buf = [0u8; 16 * 1024];
            match tokio::time::timeout_at(deadline, self.stream.read(&mut buf)).await {
                Ok(Ok(0)) | Err(_) => return false,
                Ok(Ok(n)) => self.seen.push_str(&String::from_utf8_lossy(&buf[..n])),
                Ok(Err(_)) => return false,
            }
        }
    }

    /// Whether the server closed the stream within `within`.
    async fn closed_within(&mut self, within: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + within;
        let mut buf = [0u8; 16 * 1024];
        loop {
            match tokio::time::timeout_at(deadline, self.stream.read(&mut buf)).await {
                Ok(Ok(0)) | Ok(Err(_)) => return true,
                Ok(Ok(_)) => continue,
                Err(_) => return false,
            }
        }
    }
}

fn png_size(png: &[u8]) -> (u32, u32) {
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"), "not a PNG");
    (
        u32::from_be_bytes(png[16..20].try_into().unwrap()),
        u32::from_be_bytes(png[20..24].try_into().unwrap()),
    )
}

fn decode_png(value: &Value) -> Vec<u8> {
    BASE64_STANDARD
        .decode(value.as_str().expect("pngBase64 string"))
        .expect("valid base64")
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn health_errors_and_local_only_guard() {
    let h = Harness::start().await;
    let health = h.get("/health").await;
    assert_eq!(health.status, 200);
    assert_eq!(
        health.json(),
        json!({
            "ok": true,
            "service": "napkin-canvas",
            "version": env!("CARGO_PKG_VERSION"),
            "authRequired": false
        })
    );

    let (status, body) = h.call("video.ingest", None, json!({})).await;
    assert_eq!(status, 404);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("Unknown operation")
    );

    let bad_json = h
        .raw(&format!(
            "POST /api/board.get HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 8\r\nConnection: close\r\n\r\nnot json",
            h.port
        ))
        .await;
    assert_eq!(bad_json.status, 400);
    assert!(
        bad_json.json()["error"]
            .as_str()
            .unwrap()
            .contains("Invalid JSON")
    );

    let (status, body) = h.call_in("..%2Fetc", "board.get", None, json!({})).await;
    assert_eq!(status, 400, "{body}");

    let (status, body) = h.call("card.update", None, json!({ "x": 1 })).await;
    assert_eq!(status, 400);
    assert!(
        body["error"].as_str().unwrap().contains("Invalid input"),
        "{body}"
    );
    let (status, _) = h
        .call("card.update", None, json!({ "id": "9Z", "x": 1 }))
        .await;
    assert_eq!(status, 404);
    let (status, body) = h.call("agent.join", None, json!({})).await;
    assert_eq!(status, 400);
    assert!(body["error"].as_str().unwrap().contains("which agent"));
    let (status, _) = h
        .call(
            "card.add",
            None,
            json!({ "kind": "note", "viewport": "watch" }),
        )
        .await;
    assert_eq!(status, 400);

    // A web page on another origin cannot drive the canvas (CSRF)...
    let cross = h
        .raw(&format!(
            "POST /api/board.get HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: http://evil.example\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
            h.port
        ))
        .await;
    assert_eq!(cross.status, 403);
    // ...nor reach it through a rebound DNS name.
    let rebound = h
        .raw("GET /health HTTP/1.1\r\nHost: evil.example:4318\r\nConnection: close\r\n\r\n")
        .await;
    assert_eq!(rebound.status, 403);
    // Same-origin and Origin-less callers are fine.
    let same = h
        .raw(&format!(
            "GET /health HTTP/1.1\r\nHost: localhost:{0}\r\nOrigin: http://localhost:{0}\r\nConnection: close\r\n\r\n",
            h.port
        ))
        .await;
    assert_eq!(same.status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_a_whole_kind_has_to_be_asked_for() {
    let h = Harness::start().await;
    for text in ["one", "two", "three"] {
        h.ok("card.add", None, json!({ "kind": "note", "text": text }))
            .await;
    }
    let cards = |board: &Value| board["cards"].as_array().unwrap().len();
    let before = cards(&h.ok("board.get", None, json!({})).await);

    // No card named: neither an empty list nor a bare kind may take the whole kind with it.
    for body in [
        json!({ "kind": "note" }),
        json!({ "ids": [], "kind": "note" }),
        json!({ "ids": [], "kind": "artboard" }),
    ] {
        let (status, error) = h.call("card.delete", None, body.clone()).await;
        assert_eq!(status, 400, "{body}: {error}");
        assert!(error["error"].as_str().unwrap().contains("all"), "{error}");
    }
    let board = h.ok("board.get", None, json!({})).await;
    assert_eq!(cards(&board), before);
    let disk: Value = serde_json::from_str(
        &std::fs::read_to_string(h.root.join("data/projects/deck/board.json")).unwrap(),
    )
    .unwrap();
    assert!(
        disk.get("excludedArtboards")
            .is_none_or(|list| list == &json!([])),
        "no artboard was excluded: {disk}"
    );

    // Asked for in so many words, it works, and the board it replaced is kept as a snapshot.
    let deleted = h
        .ok("card.delete", None, json!({ "kind": "note", "all": true }))
        .await;
    assert_eq!(deleted["ids"].as_array().unwrap().len(), 3);
    assert_eq!(cards(&h.ok("board.get", None, json!({})).await), before - 3);
    let snapshots: Vec<_> = std::fs::read_dir(h.root.join("data/projects/deck/backups"))
        .unwrap()
        .collect();
    assert_eq!(snapshots.len(), 1);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_board_the_system_will_not_let_us_read_says_which_file_and_why() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::start().await;
    h.ok("card.add", None, json!({ "kind": "note", "text": "kept" }))
        .await;
    let file = h.root.join("data/projects/deck/board.json");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_to_string(&file).is_ok() {
        return; // running as root: nothing is unreadable
    }
    let (status, error) = h.call("board.get", None, json!({})).await;
    let (update_status, update_error) = h
        .call("card.add", None, json!({ "kind": "note", "text": "lost?" }))
        .await;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();

    assert_eq!(status, 500, "{error}");
    assert_eq!(error["code"], "permission_denied");
    assert!(error["path"].as_str().unwrap().ends_with("board.json"));
    assert!(error["error"].as_str().unwrap().contains("board.json"));
    assert!(
        error["hint"]
            .as_str()
            .unwrap()
            .contains("Privacy & Security")
    );
    assert_eq!(update_status, 500);
    assert_eq!(update_error["code"], "permission_denied");

    // Once access is back the board is as it was.
    let board = h.ok("board.get", None, json!({})).await;
    assert!(
        board["cards"]
            .as_array()
            .unwrap()
            .iter()
            .any(|card| card["text"] == "kept")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn board_cards_edges_restore_and_draw() {
    let h = Harness::start().await;
    let board = h.board().await;
    for key in [
        "cards",
        "edges",
        "areas",
        "mentions",
        "agents",
        "claims",
        "selection",
    ] {
        assert!(board.get(key).is_some(), "board.get lacks {key}: {board}");
    }

    let note = h
        .ok(
            "card.add",
            Some("Fable"),
            json!({ "kind": "note", "text": "Plan the deck" }),
        )
        .await;
    let note_id = note["id"].as_str().unwrap().to_string();
    assert_eq!(note["updatedBy"], "Fable");
    let idea = h
        .ok(
            "card.add",
            Some("Fable"),
            json!({ "kind": "idea", "text": "Darker cover?", "after": note_id }),
        )
        .await;
    let idea_id = idea["id"].as_str().unwrap().to_string();
    assert!(
        idea["x"].as_f64().unwrap() > note["x"].as_f64().unwrap(),
        "after places right"
    );

    let board = h.board().await;
    let edge = board["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["from"] == note_id.as_str() && e["to"] == idea_id.as_str())
        .expect("after wires an arrow")
        .clone();
    // connect is idempotent.
    let again = h
        .ok("connect", None, json!({ "from": note_id, "to": idea_id }))
        .await;
    assert_eq!(again["id"], edge["id"]);
    let (status, _) = h
        .call("connect", None, json!({ "from": note_id, "to": note_id }))
        .await;
    assert_eq!(status, 400, "self loop refused");

    let updated = h
        .ok(
            "card.update",
            Some("Fable"),
            json!({ "id": note_id, "title": "Deck plan", "x": 900 }),
        )
        .await;
    assert_eq!(updated["title"], "Deck plan");
    assert_eq!(updated["x"], 900.0);

    // Delete returns what board.restore needs.
    let deleted = h.ok("card.delete", None, json!({ "id": idea_id })).await;
    assert_eq!(deleted["ids"], json!([idea_id]));
    assert_eq!(deleted["cards"].as_array().unwrap().len(), 1);
    assert_eq!(deleted["edges"].as_array().unwrap().len(), 1);
    let (status, _) = h.call("card.delete", None, json!({})).await;
    assert_eq!(status, 400);
    let (status, _) = h.call("card.delete", None, json!({ "id": "nope" })).await;
    assert_eq!(status, 404);
    let restored = h
        .ok(
            "board.restore",
            None,
            json!({ "cards": deleted["cards"], "edges": deleted["edges"] }),
        )
        .await;
    assert_eq!(restored["cards"].as_array().unwrap().len(), 1);
    assert_eq!(restored["edges"].as_array().unwrap().len(), 1);
    let gone = h.ok("disconnect", None, json!({ "id": edge["id"] })).await;
    assert_eq!(gone["removed"], true);
    let gone = h.ok("disconnect", None, json!({ "id": edge["id"] })).await;
    assert_eq!(gone["removed"], false);

    let drawn = h
        .ok(
            "draw",
            Some("Codex"),
            json!({
                "section": "Flow",
                "items": [
                    { "shape": "rect", "label": "Start", "x": 0, "y": 0, "w": 160, "h": 80, "ref": "a" },
                    { "shape": "diamond", "label": "Choice", "x": 260, "y": 0, "w": 160, "h": 80, "ref": "b" },
                    { "note": "Context", "x": 0, "y": 140 },
                    { "arrow": ["a", "b"] }
                ]
            }),
        )
        .await;
    assert_eq!(drawn["cards"][0]["kind"], "area");
    assert_eq!(drawn["cards"].as_array().unwrap().len(), 4);
    assert_eq!(drawn["edges"].as_array().unwrap().len(), 1);
    let board = h.board().await;
    let area = board["areas"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "Flow")
        .expect("section area");
    assert_eq!(area["cards"].as_array().unwrap().len(), 3);

    // Agents that call operations show up live, on the card they touched.
    let agents = h.ok("agents.list", None, json!({})).await;
    let names: Vec<&str> = agents["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"Fable") && names.contains(&"Codex"),
        "{agents}"
    );
    let fable = agents["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "Fable")
        .unwrap();
    assert_eq!(fable["status"], "editing");
    assert!(
        fable["cursor"].is_object() && fable["cardId"].is_string(),
        "{fable}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn show_sheets_codes_and_media() {
    let h = Harness::start().await;
    // The workspace mirrored as sheet 1.
    let cover = h.card_by_code("1A").await;
    assert_eq!(cover["kind"], "artboard");
    assert_eq!(cover["title"], "Cover");
    assert_eq!(h.card_by_code("1B").await["title"], "Next");

    let shown = h
        .ok(
            "show",
            Some("Fable"),
            json!({
                "title": "Responsive check",
                "text": "Cover on two screens and the logo",
                "items": [
                    { "path": "01-cover.html", "sizes": ["phone", "tablet"], "label": "Cover" },
                    { "data": PIXEL_PNG, "filename": "logo.png", "label": "Logo" }
                ]
            }),
        )
        .await;
    let cards = shown["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 4, "caption note + 3 cards: {shown}");
    assert_eq!(cards[0]["kind"], "note");
    assert_eq!(cards[0]["title"], "Responsive check");
    let codes: Vec<&str> = cards[1..]
        .iter()
        .map(|c| c["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["2A", "2B", "2C"]);
    assert_eq!(cards[1]["title"], "Cover · phone");
    assert_eq!(cards[1]["viewport"], json!([390, 844]));
    assert_eq!(cards[2]["title"], "Cover · tablet");
    assert_eq!(cards[3]["kind"], "image");
    let group = cards[0]["group"].as_str().unwrap();
    assert!(cards.iter().all(|c| c["group"] == group), "one sheet group");
    // Different screen sizes share one scale: the tablet card is taller than the phone card.
    assert!(cards[2]["h"].as_f64().unwrap() > cards[1]["h"].as_f64().unwrap());

    // The uploaded image is stored and served from the project's media folder.
    let image = PathBuf::from(cards[3]["image"].as_str().unwrap());
    assert!(
        image.starts_with(h.root.join("data/projects/deck/media")),
        "{image:?}"
    );
    let file = image.file_name().unwrap().to_str().unwrap();
    let served = h.get(&format!("/media/deck/{file}")).await;
    assert_eq!(served.status, 200);
    assert!(served.headers.contains("content-type: image/png"));
    assert!(served.headers.contains("content-security-policy"));
    assert_eq!(served.body, BASE64_STANDARD.decode(PIXEL_PNG).unwrap());
    for evil in ["..%2Fboard.json", "%2E%2E%2F%2E%2E%2Fboard.json", ".hidden"] {
        let status = h.get(&format!("/media/deck/{evil}")).await.status;
        assert!(status == 400 || status == 404, "{evil} gave {status}");
    }
    assert_eq!(h.get("/media/deck/missing.png").await.status, 404);

    // A sequence after a card: chained arrows plus one from the source.
    let seq = h
        .ok(
            "show",
            None,
            json!({
                "sequence": true,
                "after": "1A",
                "items": [ { "path": "01-cover.html" }, { "path": h.workspace.join("02-next.html").to_str().unwrap() } ]
            }),
        )
        .await;
    let seq_cards = seq["cards"].as_array().unwrap();
    assert_eq!(seq_cards.len(), 2);
    assert_eq!(seq_cards[0]["code"], "3A");
    let ids: Vec<&str> = seq_cards
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    let board = h.board().await;
    let edges = board["edges"].as_array().unwrap();
    assert!(
        edges
            .iter()
            .any(|e| e["from"] == ids[0] && e["to"] == ids[1])
    );
    assert!(
        edges
            .iter()
            .any(|e| e["from"] == cover["id"] && e["to"] == ids[0])
    );

    // Validation: one source per item, existing files only, no half sheets.
    let (status, body) = h
        .call(
            "show",
            None,
            json!({ "items": [ { "path": "01-cover.html", "url": "https://x.dev/a.png" } ] }),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    let (status, _) = h
        .call(
            "show",
            None,
            json!({ "items": [ { "path": "missing.html" } ] }),
        )
        .await;
    assert_eq!(status, 404);
    let media_before = std::fs::read_dir(h.root.join("data/projects/deck/media"))
        .unwrap()
        .count();
    let (status, _) = h
        .call(
            "show",
            None,
            json!({ "items": [ { "data": PIXEL_PNG, "filename": "a.png" }, { "path": "missing.html" } ] }),
        )
        .await;
    assert_eq!(status, 404);
    let media_after = std::fs::read_dir(h.root.join("data/projects/deck/media"))
        .unwrap()
        .count();
    assert_eq!(
        media_before, media_after,
        "a failed show leaves no files behind"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn artboards_inspect_patch_shot_and_pdf() {
    let h = Harness::start().await;
    let cover_path = h.workspace.join("01-cover.html");
    let cover = h.card_by_code("1A").await;
    assert_eq!(cover["htmlPath"], cover_path.to_str().unwrap());
    let original = std::fs::read_to_string(&cover_path).unwrap();
    assert_eq!(cover["revision"], content_revision(&original));

    let listed = h.ok("artboard.list", None, json!({})).await;
    let artboards = listed["artboards"].as_array().unwrap();
    assert_eq!(artboards.len(), 2);
    assert!(
        artboards
            .iter()
            .all(|a| a["onBoard"] == true && a["code"].is_string())
    );
    assert_eq!(artboards[0]["relPath"], "01-cover.html");

    // Inspect by selector.
    let inspected = h
        .ok(
            "artboard.inspect",
            Some("Fable"),
            json!({ "cardId": "1A", "selector": "h1" }),
        )
        .await;
    assert_eq!(inspected["cardId"], cover["id"]);
    assert_eq!(inspected["revision"], content_revision(&original));
    assert_eq!(inspected["file"], cover_path.to_str().unwrap());
    let h1 = &inspected["elements"][0];
    assert_eq!(h1["tag"], "h1");
    assert_eq!(h1["text"], "Cover");
    assert_eq!(h1["line"], 9);
    assert_eq!(h1["rect"]["h"], 100.0);
    // Everything, limited.
    let all = h
        .ok(
            "artboard.inspect",
            None,
            json!({ "cardId": cover["id"], "limit": 2 }),
        )
        .await;
    assert_eq!(all["elements"].as_array().unwrap().len(), 2);
    assert!(
        all["total"].as_u64().unwrap() >= 4 && all["truncated"] == true,
        "{all}"
    );
    // A cut answer says how to get the rest; a whole one says nothing.
    let hint = all["hint"].as_str().unwrap();
    assert!(
        hint.contains("first 2 of") && hint.contains("selector"),
        "{hint}"
    );
    assert!(inspected["hint"].is_null() && inspected["truncated"] == false);
    // Computed styles come with a narrowed question, and with a whole artboard only when
    // asked for: they are most of an element.
    assert_eq!(h1["styles"]["display"], "block", "{h1}");
    assert!(all["elements"][0]["styles"].is_null() && hint.contains("styles: true"));
    let styled = h
        .ok(
            "artboard.inspect",
            None,
            json!({ "cardId": "1A", "limit": 2, "styles": true }),
        )
        .await;
    assert!(styled["elements"][0]["styles"].is_object(), "{styled}");
    let bare = h
        .ok(
            "artboard.inspect",
            None,
            json!({ "cardId": "1A", "selector": "h1", "styles": false }),
        )
        .await;
    assert!(bare["elements"][0]["styles"].is_null() && bare["hint"].is_string());
    // The file name works wherever the code does, and a wrong name lists the right ones.
    let by_file = h
        .ok(
            "artboard.inspect",
            None,
            json!({ "cardId": "01-cover.html", "selector": "h1" }),
        )
        .await;
    assert_eq!(by_file["cardId"], cover["id"]);
    let shot = h
        .ok("artboard.shot", None, json!({ "cardId": "01-cover.html" }))
        .await;
    assert_eq!(shot["cardId"], cover["id"]);
    let (status, body) = h
        .call("artboard.shot", None, json!({ "cardId": "07-nope.html" }))
        .await;
    assert_eq!(status, 404);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("1A (01-cover.html)"),
        "{body}"
    );
    // Hit-test a point inside the paragraph (y 100..140).
    let hit = h
        .ok(
            "artboard.inspect",
            None,
            json!({ "cardId": "1A", "x": 50, "y": 120 }),
        )
        .await;
    assert_eq!(hit["hit"]["tag"], "p", "{hit}");
    let (status, _) = h
        .call("artboard.inspect", None, json!({ "cardId": "1A", "x": 5 }))
        .await;
    assert_eq!(status, 400);
    let (status, _) = h
        .call("artboard.inspect", None, json!({ "cardId": "9Q" }))
        .await;
    assert_eq!(status, 404);

    // Surgical patch: only the h1 line changes, the revision moves on.
    let revision = inspected["revision"].as_str().unwrap().to_string();
    let patched = h
        .ok(
            "artboard.patch",
            Some("Fable"),
            json!({ "cardId": "1A", "selector": "h1", "style": { "color": "#ff0000" }, "revision": revision }),
        )
        .await;
    assert_eq!(patched["changed"], true);
    assert_eq!(patched["previousRevision"], revision.as_str());
    let after = std::fs::read_to_string(&cover_path).unwrap();
    assert_eq!(patched["revision"], content_revision(&after));
    assert_eq!(patched["line"], 9);
    assert_eq!(patched["element"]["tag"], "h1");
    let changed: Vec<(&str, &str)> = original
        .lines()
        .zip(after.lines())
        .filter(|(a, b)| a != b)
        .collect();
    assert_eq!(changed.len(), 1, "one-line diff: {changed:?}");
    assert!(
        changed[0].1.contains("color") && changed[0].1.contains("#ff0000"),
        "{changed:?}"
    );

    // A stale revision is refused with 409 and the current revision.
    let (status, conflict) = h
        .call(
            "artboard.patch",
            Some("Codex"),
            json!({ "cardId": "1A", "selector": "h1", "text": "Nope", "revision": revision }),
        )
        .await;
    assert_eq!(status, 409, "{conflict}");
    assert_eq!(conflict["revision"], content_revision(&after));
    assert!(
        conflict["error"]
            .as_str()
            .unwrap()
            .contains("changed since")
    );
    assert_eq!(
        std::fs::read_to_string(&cover_path).unwrap(),
        after,
        "refused patch wrote nothing"
    );

    // `styles` alias plus text, without a revision.
    let patched = h
        .ok(
            "artboard.patch",
            Some("Fable"),
            json!({ "cardId": "1A", "selector": "#title", "text": "Обложка", "styles": { "letter-spacing": "-1px" } }),
        )
        .await;
    assert_eq!(patched["changed"], true);
    let latest = std::fs::read_to_string(&cover_path).unwrap();
    assert!(
        latest.contains(">Обложка</h1>") && latest.contains("letter-spacing"),
        "{latest}"
    );
    let (status, _) = h
        .call(
            "artboard.patch",
            None,
            json!({ "cardId": "1A", "selector": "h1" }),
        )
        .await;
    assert_eq!(status, 400, "nothing to change");
    let (status, _) = h
        .call(
            "artboard.patch",
            None,
            json!({ "cardId": "1A", "selector": "#nope", "text": "x" }),
        )
        .await;
    assert_eq!(status, 404);

    // The board follows (card revision) and waiters got artboard_reloaded for each write.
    assert_eq!(
        h.card_by_code("1A").await["revision"],
        content_revision(&latest)
    );
    let reloads = h
        .ok(
            "events.wait",
            None,
            json!({ "since": 0, "types": ["artboard_reloaded"], "seconds": 1 }),
        )
        .await;
    let events = reloads["events"].as_array().unwrap();
    assert_eq!(events.len(), 2, "{reloads}");
    assert!(events.iter().all(|e| e["card_id"] == cover["id"]));
    assert_eq!(events[1]["revision"], content_revision(&latest));
    // Our own writes are not echoed back by the watcher.
    let echo = h
        .ok(
            "events.wait",
            None,
            json!({ "since": reloads["next"], "types": ["artboard_reloaded"], "seconds": 1 }),
        )
        .await;
    assert_eq!(
        echo["timedOut"], true,
        "watcher echoed a self-write: {echo}"
    );
    // Inspect sees the patched text (the hot document was refreshed).
    let fresh = h
        .ok(
            "artboard.inspect",
            None,
            json!({ "cardId": "1A", "selector": "h1" }),
        )
        .await;
    assert_eq!(fresh["elements"][0]["text"], "Обложка");

    // Screenshots.
    let shot = h
        .ok(
            "artboard.shot",
            Some("Fable"),
            json!({ "cardId": "1A", "scale": 0.5 }),
        )
        .await;
    assert_eq!(
        (shot["width"].as_u64(), shot["height"].as_u64()),
        (Some(960), Some(540))
    );
    assert_eq!(png_size(&decode_png(&shot["pngBase64"])), (960, 540));
    assert_eq!(shot["revision"], content_revision(&latest));
    let crop = h
        .ok(
            "artboard.shot",
            None,
            json!({ "cardId": "1A", "selector": "h1", "scale": 2 }),
        )
        .await;
    assert_eq!(
        crop["crop"],
        json!({ "x": 0.0, "y": 0.0, "w": 1920.0, "h": 100.0 })
    );
    assert_eq!(png_size(&decode_png(&crop["pngBase64"])), (3840, 200));
    let (status, _) = h
        .call("artboard.shot", None, json!({ "cardId": "1A", "scale": 9 }))
        .await;
    assert_eq!(status, 400);
    let (status, _) = h
        .call(
            "artboard.shot",
            None,
            json!({ "cardId": "1A", "selector": "#nope" }),
        )
        .await;
    assert_eq!(status, 404);

    // PDF: every artboard in deck order, or the cards asked for.
    let pdf = h.ok("export.pdf", None, json!({})).await;
    assert_eq!(pdf["pages"], 2);
    let pdf_path = PathBuf::from(pdf["path"].as_str().unwrap());
    assert!(std::fs::read(&pdf_path).unwrap().starts_with(b"%PDF"));
    assert_eq!(pdf["cardIds"][0], cover["id"]);
    let chosen = h
        .ok(
            "export.pdf",
            None,
            json!({ "cardIds": ["1B", "1A", "1B"], "out": "exports/pick.pdf" }),
        )
        .await;
    assert_eq!(chosen["pages"], 3);
    assert!(h.workspace.join("exports/pick.pdf").is_file());
    let (status, _) = h.call("export.pdf", None, json!({ "out": "x.txt" })).await;
    assert_eq!(status, 400);

    // artboard.open: a file outside the workspace, then the same file again.
    let outside = h.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("tokens.css"), TOKENS).unwrap();
    std::fs::write(
        outside.join("promo.html"),
        "<!doctype html><html><head><meta name=\"canvas-viewport\" content=\"390x844\"><title>Promo</title></head><body><h1>Hi</h1></body></html>",
    )
    .unwrap();
    let opened = h
        .ok(
            "artboard.open",
            Some("Codex"),
            json!({ "path": outside.join("promo.html").to_str().unwrap(), "after": "1B" }),
        )
        .await;
    assert_eq!(opened["existing"], false);
    assert_eq!(opened["title"], "Promo");
    assert_eq!(opened["viewport"], json!([390, 844]));
    assert!(opened["code"].is_string());
    let again = h
        .ok(
            "artboard.open",
            None,
            json!({ "path": outside.join("promo.html").to_str().unwrap() }),
        )
        .await;
    assert_eq!(again["existing"], true);
    assert_eq!(again["id"], opened["id"]);
    let (status, _) = h
        .call("artboard.open", None, json!({ "path": "tokens.css" }))
        .await;
    assert_eq!(status, 400, "not html");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_edits_reload_live() {
    let h = Harness::start().await;
    let next = h.card_by_code("1B").await;
    let warm = h
        .ok(
            "artboard.inspect",
            None,
            json!({ "cardId": "1B", "selector": "h1" }),
        )
        .await;
    assert_eq!(warm["elements"][0]["text"], "Next steps");

    let waiter = {
        let port = h.port;
        tokio::spawn(async move {
            let probe = Harness::client(port);
            probe
                .call(
                    "events.wait",
                    None,
                    json!({ "types": ["artboard_reloaded"], "seconds": 10 }),
                )
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(150)).await;
    let edited = page("Next", "Edited elsewhere", "Second slide");
    std::fs::write(h.workspace.join("02-next.html"), &edited).unwrap();
    let started = Instant::now();
    let (status, out) = waiter.await.unwrap();
    assert_eq!(status, 200);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(out["timedOut"], false, "{out}");
    assert_eq!(out["events"][0]["card_id"], next["id"]);
    assert_eq!(out["events"][0]["revision"], content_revision(&edited));
    assert_eq!(
        h.card_by_code("1B").await["revision"],
        content_revision(&edited)
    );
    let fresh = h
        .ok(
            "artboard.inspect",
            None,
            json!({ "cardId": "1B", "selector": "h1" }),
        )
        .await;
    assert_eq!(fresh["elements"][0]["text"], "Edited elsewhere");

    // A shared stylesheet change reloads every artboard using it.
    let waiter = {
        let port = h.port;
        tokio::spawn(async move {
            Harness::client(port)
                .call(
                    "events.wait",
                    None,
                    json!({ "types": ["artboard_reloaded"], "seconds": 10 }),
                )
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(150)).await;
    std::fs::write(
        h.workspace.join("tokens.css"),
        TOKENS.replace("height: 100px", "height: 150px"),
    )
    .unwrap();
    let (_, out) = waiter.await.unwrap();
    assert_eq!(out["timedOut"], false, "{out}");
    let resized = h
        .ok(
            "artboard.inspect",
            None,
            json!({ "cardId": "1A", "selector": "h1" }),
        )
        .await;
    assert_eq!(resized["elements"][0]["rect"]["h"], 150.0, "{resized}");

    // A new file joins the board as a new sheet.
    std::fs::write(h.workspace.join("03-new.html"), page("New", "New", "Third")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let board = h.board().await;
        let found = board["cards"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["title"] == "New" && c["kind"] == "artboard");
        if found {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "new artboard never appeared: {board}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removed_artboard_stays_excluded_across_rescan_and_restart() {
    let mut h = Harness::start().await;
    let next_path = std::fs::canonicalize(h.workspace.join("02-next.html")).unwrap();
    let next_str = next_path.to_string_lossy().into_owned();

    // Remove B (02-next.html) while keeping its file on disk.
    let deleted = h.ok("card.delete", Some("QA"), json!({ "id": "1B" })).await;
    let deleted_cards = deleted["cards"].clone();
    assert!(next_path.exists());

    let listed = h.ok("artboard.list", None, json!({})).await;
    let next_entry = listed["artboards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["relPath"] == "02-next.html")
        .unwrap();
    assert_eq!(next_entry["onBoard"], false);
    assert_eq!(next_entry["excluded"], true);

    let board = h.board().await;
    assert_eq!(board["excludedArtboards"], json!([next_str]));

    // Add C (03-new.html) on disk: watcher triggers resync; only C joins (as 2A), not B.
    std::fs::write(h.workspace.join("03-new.html"), page("New", "New", "Third")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let board = h.board().await;
        let cards = board["cards"].as_array().unwrap();
        if cards.iter().any(|c| c["title"] == "New") {
            let titles: Vec<&str> = cards.iter().filter_map(|c| c["title"].as_str()).collect();
            assert_eq!(
                titles,
                ["Cover", "New"],
                "excluded B must not reappear: {board}"
            );
            assert_eq!(cards[0]["order"], 1);
            assert_eq!(cards[1]["order"], 2);
            assert_eq!(cards[1]["code"], "2A");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "03-new.html never appeared: {board}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Restarting the server against the same workspace and data_dir keeps B excluded.
    if let Some(server) = h.server.take() {
        server.shutdown().await;
    }
    let restarted = bind_server(ServerConfig {
        host: "127.0.0.1".into(),
        port: 0,
        data_dir: h.root.join("data"),
        workspace_dir: Some(h.workspace.clone()),
        default_project: "deck".into(),
        ..ServerConfig::default()
    })
    .await
    .expect("server restarts");
    h.port = restarted.addr.port();
    h.server = Some(restarted);

    let board = h.board().await;
    let titles: Vec<&str> = board["cards"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["title"].as_str())
        .collect();
    assert_eq!(
        titles,
        ["Cover", "New"],
        "excluded B reappeared after restart: {board}"
    );

    // Explicitly opening B puts it back and clears the exclusion.
    let reopened = h
        .ok(
            "artboard.open",
            Some("QA"),
            json!({ "path": "02-next.html" }),
        )
        .await;
    assert_eq!(reopened["existing"], false);
    assert!(h.board().await.get("excludedArtboards").is_none());

    // Deleting B again and calling board.restore also clears the exclusion.
    let del2 = h
        .ok("card.delete", Some("QA"), json!({ "id": reopened["id"] }))
        .await;
    assert_eq!(del2["ids"].as_array().unwrap().len(), 1);
    assert_eq!(h.board().await["excludedArtboards"], json!([next_str]));
    h.ok(
        "board.restore",
        Some("QA"),
        json!({ "cards": deleted_cards, "edges": [] }),
    )
    .await;
    assert!(h.board().await.get("excludedArtboards").is_none());
}

#[test]
fn sync_workspace_order_is_confluent_and_preserves_manual_and_external_cards() {
    use canvas_model::{CardAddInput, CardKind, CardUpdate, Store};
    use canvas_watch::{DiscoveredArtboard, discover_artboards};

    let make_discovered = |root: &std::path::Path, names: &[&str]| -> Vec<DiscoveredArtboard> {
        for name in names {
            let p = root.join(name);
            if !p.exists() {
                let stem = name.trim_end_matches(".html");
                std::fs::write(&p, page(stem, stem, stem)).unwrap();
            }
        }
        discover_artboards(root).unwrap()
    };

    let board_orders = |store: &Store, project: &str| -> Vec<(String, Option<u32>)> {
        let mut pairs: Vec<(String, Option<u32>)> = store
            .get(project)
            .unwrap()
            .cards
            .into_iter()
            .filter(|c| c.kind == CardKind::Artboard)
            .map(|c| {
                let name = PathBuf::from(c.html_path.unwrap_or_default())
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                (name, c.order)
            })
            .collect();
        pairs.sort_by(|a, b| {
            a.1.unwrap_or(u32::MAX)
                .cmp(&b.1.unwrap_or(u32::MAX))
                .then_with(|| a.0.cmp(&b.0))
        });
        pairs
    };

    let initial = [
        "01.html", "02.html", "03.html", "04.html", "05.html", "06.html", "07.html", "07A.html",
        "07G.html", "10.html", "11.html",
    ];
    let expected: Vec<(String, Option<u32>)> = [
        "01.html", "02.html", "03.html", "04.html", "05.html", "06.html", "07.html", "07A.html",
        "08A.html", "08B.html", "09B.html", "09C.html", "10.html", "10G.html", "11.html",
    ]
    .iter()
    .enumerate()
    .map(|(i, n)| ((*n).to_owned(), Some(i as u32 + 1)))
    .collect();

    // 1. Exact QA scenario: all at once, reverse one-by-one, and scrambled one-by-one must match.
    for batches in [
        vec![vec![
            "08A.html", "08B.html", "09B.html", "09C.html", "10G.html",
        ]],
        vec![
            vec!["10G.html"],
            vec!["09C.html"],
            vec!["09B.html"],
            vec!["08B.html"],
            vec!["08A.html"],
        ],
        vec![
            vec!["09B.html", "10G.html"],
            vec!["08A.html"],
            vec!["09C.html", "08B.html"],
        ],
    ] {
        let dir = TempDir::new();
        let ws = dir.0.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let store = Store::new(dir.0.join("data"));
        let d0 = make_discovered(&ws, &initial);
        let cards = crate::server::sync_workspace(&store, "deck", &d0).unwrap();
        // Exclude 07G.html while keeping its file on disk.
        let id_07g = cards
            .iter()
            .find(|c| c.html_path.as_deref().unwrap().ends_with("07G.html"))
            .unwrap()
            .id
            .clone();
        store.delete_cards("deck", &[id_07g], None).unwrap();

        for batch in &batches {
            let d = make_discovered(&ws, batch);
            crate::server::sync_workspace(&store, "deck", &d).unwrap();
        }
        assert_eq!(
            board_orders(&store, "deck"),
            expected,
            "batches={batches:?}"
        );
    }

    // 2. Manual relative order (11 before 10) is preserved when inserting 08A and 10G.
    {
        let dir = TempDir::new();
        let ws = dir.0.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let store = Store::new(dir.0.join("data"));
        let cards = crate::server::sync_workspace(
            &store,
            "deck",
            &make_discovered(&ws, &["07A.html", "10.html", "11.html"]),
        )
        .unwrap();
        store
            .update_card(
                "deck",
                CardUpdate {
                    id: cards[1].id.clone(),
                    order: Some(3),
                    ..CardUpdate::default()
                },
                None,
            )
            .unwrap();
        store
            .update_card(
                "deck",
                CardUpdate {
                    id: cards[2].id.clone(),
                    order: Some(2),
                    ..CardUpdate::default()
                },
                None,
            )
            .unwrap();
        crate::server::sync_workspace(
            &store,
            "deck",
            &make_discovered(&ws, &["08A.html", "10G.html"]),
        )
        .unwrap();
        assert_eq!(
            board_orders(&store, "deck"),
            vec![
                ("07A.html".into(), Some(1)),
                ("08A.html".into(), Some(2)),
                ("11.html".into(), Some(3)),
                ("10.html".into(), Some(4)),
                ("10G.html".into(), Some(5)),
            ]
        );
    }

    // 3. Off-workspace card, duplicate-path multi-viewport card, and leading insertions stay unique and confluent.
    {
        let dir = TempDir::new();
        let ws = dir.0.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let outside = dir.0.join("outside.html");
        std::fs::write(&outside, page("Out", "Out", "Out")).unwrap();
        let store = Store::new(dir.0.join("data"));
        let mut ext = CardAddInput::new(CardKind::Artboard).at(40.0, 40.0).exact();
        ext.html_path = Some(outside.to_string_lossy().into_owned());
        ext.order = Some(1);
        store.add_card("deck", ext, None).unwrap();

        let d1 = make_discovered(&ws, &["01.html"]);
        let c1 = crate::server::sync_workspace(&store, "deck", &d1).unwrap();
        // Add a second card pointing to the same 01.html (e.g. mobile viewport) right after 01.html.
        let mut dup = CardAddInput::new(CardKind::Artboard)
            .at(40.0, 600.0)
            .exact();
        dup.html_path = c1[0].html_path.clone();
        dup.order = Some(3);
        store.add_card("deck", dup, None).unwrap();

        // Add 00b then 00a before 01, plus 01b after 01.
        crate::server::sync_workspace(&store, "deck", &make_discovered(&ws, &["00b.html"]))
            .unwrap();
        crate::server::sync_workspace(
            &store,
            "deck",
            &make_discovered(&ws, &["00a.html", "01b.html"]),
        )
        .unwrap();
        assert_eq!(
            board_orders(&store, "deck"),
            vec![
                ("outside.html".into(), Some(1)),
                ("00a.html".into(), Some(2)),
                ("00b.html".into(), Some(3)),
                ("01.html".into(), Some(4)),
                ("01.html".into(), Some(5)),
                ("01b.html".into(), Some(6)),
            ]
        );
    }

    // 4. No-op resync leaves an intentional manual gap untouched and does not rewrite board.json.
    {
        let dir = TempDir::new();
        let ws = dir.0.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let store = Store::new(dir.0.join("data"));
        let d = make_discovered(&ws, &["01.html", "03.html"]);
        let cards = crate::server::sync_workspace(&store, "deck", &d).unwrap();
        store
            .update_card(
                "deck",
                CardUpdate {
                    id: cards[1].id.clone(),
                    order: Some(5),
                    ..CardUpdate::default()
                },
                None,
            )
            .unwrap();
        let path = store.board_path("deck").unwrap();
        let before = std::fs::read_to_string(&path).unwrap();
        crate::server::sync_workspace(&store, "deck", &d).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        assert_eq!(
            board_orders(&store, "deck"),
            vec![("01.html".into(), Some(1)), ("03.html".into(), Some(5))]
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_discovered_insertions_keep_dense_unique_orders_and_list_matches_board() {
    let dir = TempDir::new();
    let ws = dir.0.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    for name in [
        "01.html", "02.html", "07A.html", "07G.html", "10.html", "11.html",
    ] {
        let stem = name.trim_end_matches(".html");
        std::fs::write(ws.join(name), page(stem, stem, stem)).unwrap();
    }
    let server = bind_server(ServerConfig {
        host: "127.0.0.1".into(),
        port: 0,
        data_dir: dir.0.join("data"),
        workspace_dir: Some(ws.clone()),
        default_project: "deck".into(),
        ..ServerConfig::default()
    })
    .await
    .unwrap();
    let h = Harness {
        root: dir.0.clone(),
        workspace: ws.clone(),
        port: server.addr.port(),
        server: Some(server),
        _dir: dir,
    };

    // Delete 07G while keeping its file.
    let board0 = h.board().await;
    let id_07g = board0["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["title"] == "07G")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    h.ok("card.delete", Some("QA"), json!({ "id": id_07g }))
        .await;

    // Create 08A, 08B, 09B, 09C, 10G on disk.
    let added = ["08A.html", "08B.html", "09B.html", "09C.html", "10G.html"];
    for name in added {
        let stem = name.trim_end_matches(".html");
        std::fs::write(ws.join(name), page(stem, stem, stem)).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(6);
    let expected = [
        ("01", 1),
        ("02", 2),
        ("07A", 3),
        ("08A", 4),
        ("08B", 5),
        ("09B", 6),
        ("09C", 7),
        ("10", 8),
        ("10G", 9),
        ("11", 10),
    ];
    let (id_08a, id_10) = loop {
        let board = h.board().await;
        let cards = board["cards"].as_array().unwrap();
        if cards.len() == expected.len() {
            let mut got: Vec<(&str, i64)> = cards
                .iter()
                .map(|c| (c["title"].as_str().unwrap(), c["order"].as_i64().unwrap()))
                .collect();
            got.sort_by_key(|&(_, o)| o);
            assert_eq!(got, expected, "unexpected orders: {board}");
            let id_08a = cards.iter().find(|c| c["title"] == "08A").unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned();
            let id_10 = cards.iter().find(|c| c["title"] == "10").unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned();
            break (id_08a, id_10);
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for auto-discovery: {board}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    // x/y-only moves do not alter order.
    h.ok(
        "card.update",
        Some("QA"),
        json!({ "id": id_08a, "x": 1200.0, "y": 40.0 }),
    )
    .await;
    h.ok(
        "card.update",
        Some("QA"),
        json!({ "id": id_10, "x": 1600.0, "y": 40.0 }),
    )
    .await;
    let board_after = h.board().await;
    let mut got_after: Vec<(&str, i64)> = board_after["cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["title"].as_str().unwrap(), c["order"].as_i64().unwrap()))
        .collect();
    got_after.sort_by_key(|&(_, o)| o);
    assert_eq!(got_after, expected);

    // An on-board card with order=None (via artboard.create) reports null in artboard.list rather
    // than a colliding disk index, even after the watcher indexes it into `discovered`.
    let created = h
        .ok(
            "artboard.create",
            Some("QA"),
            json!({ "path": "00-draft.html", "title": "Draft" }),
        )
        .await;
    assert!(created.get("order").is_none() || created["order"].is_null());
    let draft_deadline = Instant::now() + Duration::from_secs(6);
    let draft_entry = loop {
        let listed = h.ok("artboard.list", None, json!({})).await;
        if let Some(entry) = listed["artboards"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["relPath"] == "00-draft.html")
            .cloned()
        {
            break entry;
        }
        assert!(
            Instant::now() < draft_deadline,
            "timed out waiting for 00-draft.html in discovered artboard.list: {listed}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(draft_entry["onBoard"], true);
    assert!(
        draft_entry["order"].is_null(),
        "artboard.list should match board.get: {draft_entry}"
    );
}

impl Harness {
    /// A client-only handle onto a running server (for spawned tasks).
    fn client(port: u16) -> Client {
        Client { port }
    }
}

struct Client {
    port: u16,
}

impl Client {
    async fn call(&self, op: &str, agent: Option<&str>, body: Value) -> (u16, Value) {
        let body = body.to_string();
        let agent = agent
            .map(|a| format!("X-Canvas-Agent: {a}\r\n"))
            .unwrap_or_default();
        let request = format!(
            "POST /api/{op}?project=deck HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n{agent}Connection: close\r\n\r\n{body}",
            self.port,
            body.len()
        );
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).await.unwrap();
        let reply = Reply::parse(&bytes);
        (reply.status, reply.json())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_agent_claims_broadcasts_and_cursors() {
    let h = Harness::start().await;
    let cover = h.card_by_code("1A").await;

    let joined = h
        .ok(
            "agent.join",
            Some("Fable"),
            json!({ "note": "Polishing the cover", "status": "editing" }),
        )
        .await;
    assert_eq!(joined["agent"]["name"], "Fable");
    assert_eq!(joined["agent"]["status"], "editing");
    assert_eq!(joined["agent"]["note"], "Polishing the cover");
    assert!(joined["agent"]["color"].as_str().unwrap().starts_with('#'));
    let codex = h.ok("agent.join", Some("Codex"), json!({})).await;
    assert_eq!(
        codex["agents"].as_array().unwrap().len(),
        1,
        "sees Fable: {codex}"
    );

    let claim = h
        .ok(
            "agent.claim",
            Some("Fable"),
            json!({ "targetId": "1A", "note": "hero", "ttlSeconds": 60 }),
        )
        .await;
    assert_eq!(claim["claim"]["targetId"], cover["id"]);
    assert_eq!(claim["claim"]["agent"], "Fable");

    let (status, held) = h
        .call(
            "agent.claim",
            Some("Codex"),
            json!({ "targetId": cover["id"] }),
        )
        .await;
    assert_eq!(status, 409, "{held}");
    assert_eq!(held["holder"]["agent"], "Fable");
    assert_eq!(held["holder"]["note"], "hero");
    assert!(
        held["error"].as_str().unwrap().contains("claimed by Fable"),
        "{held}"
    );
    // The holder renews; other targets (even plain files) are free.
    h.ok("agent.claim", Some("Fable"), json!({ "targetId": "1A" }))
        .await;
    let file = h
        .ok(
            "agent.claim",
            Some("Codex"),
            json!({ "targetId": "tokens.css" }),
        )
        .await;
    assert_eq!(file["claim"]["targetId"], "tokens.css");
    let listed = h.ok("agents.list", None, json!({})).await;
    assert_eq!(listed["claims"].as_array().unwrap().len(), 2);

    // Patching a card someone else holds works (claims are advisory) but warns.
    let patched = h
        .ok(
            "artboard.patch",
            Some("Codex"),
            json!({ "cardId": "1A", "selector": "p", "text": "Hi" }),
        )
        .await;
    assert!(
        patched["warning"]
            .as_str()
            .unwrap()
            .contains("claimed by Fable")
    );

    let released = h
        .ok("agent.release", Some("Fable"), json!({ "targetId": "1A" }))
        .await;
    assert_eq!(released["released"], 1);
    h.ok("agent.claim", Some("Codex"), json!({ "targetId": "1A" }))
        .await;
    let released = h.ok("agent.release", Some("Codex"), json!({})).await;
    assert_eq!(released["released"], 2);
    assert!(released["claims"].as_array().unwrap().is_empty());

    // events.wait wakes the instant another agent broadcasts.
    let waiter = {
        let port = h.port;
        tokio::spawn(async move {
            let started = Instant::now();
            let out = Harness::client(port)
                .call(
                    "events.wait",
                    Some("Codex"),
                    json!({ "types": ["broadcast"], "seconds": 20 }),
                )
                .await;
            (out, started.elapsed())
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    let sent = h
        .ok(
            "agent.broadcast",
            Some("Fable"),
            json!({ "text": "1A done, taking 1B", "cardId": "1B" }),
        )
        .await;
    assert_eq!(sent["message"]["agent"], "Fable");
    let ((status, out), waited) = waiter.await.unwrap();
    assert_eq!(status, 200);
    assert!(waited < Duration::from_secs(3), "woke after {waited:?}");
    assert_eq!(out["timedOut"], false);
    assert_eq!(out["events"][0]["type"], "broadcast");
    assert_eq!(out["events"][0]["message"]["text"], "1A done, taking 1B");
    let next = out["next"].as_u64().unwrap();
    // Nothing new after `next`: times out with the same cursor.
    let quiet = h
        .ok(
            "events.wait",
            None,
            json!({ "since": next, "types": ["broadcast"], "seconds": 1 }),
        )
        .await;
    assert_eq!(quiet["timedOut"], true);
    assert!(quiet["next"].as_u64().unwrap() >= next);
    let (status, _) = h
        .call("events.wait", None, json!({ "types": ["gossip"] }))
        .await;
    assert_eq!(status, 400);

    // agent.cursor on an element puts the cursor over that element on the card.
    let moved = h
        .ok(
            "agent.cursor",
            Some("Codex"),
            json!({ "cardId": "1A", "selector": "h1", "status": "inspecting", "note": "Checking title" }),
        )
        .await;
    let agent = &moved["agent"];
    assert_eq!(agent["cardId"], cover["id"]);
    assert_eq!(agent["elementSelector"], "h1");
    assert_eq!(agent["status"], "inspecting");
    let cursor_y = agent["cursor"]["y"].as_f64().unwrap();
    let (card_y, card_h) = (cover["y"].as_f64().unwrap(), cover["h"].as_f64().unwrap());
    assert!(
        cursor_y > card_y && cursor_y < card_y + card_h * 0.1,
        "cursor near the top: {agent}"
    );
    let world = h
        .ok("agent.cursor", Some("Codex"), json!({ "x": 10, "y": 20 }))
        .await;
    assert_eq!(world["agent"]["cursor"], json!({ "x": 10.0, "y": 20.0 }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mention_wait_hands_each_tag_to_one_agent() {
    let h = Harness::start().await;
    h.ok("agent.join", Some("Fable"), json!({})).await;
    h.ok("agent.join", Some("Codex"), json!({})).await;

    let waiter = {
        let port = h.port;
        tokio::spawn(async move {
            let started = Instant::now();
            let out = Harness::client(port)
                .call("mention.wait", Some("Fable"), json!({ "seconds": 20 }))
                .await;
            (out, started.elapsed())
        })
    };
    // While waiting, the agent shows as waiting for a tag.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let agents = h.ok("agents.list", None, json!({})).await;
        let waiting = agents["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["name"] == "Fable" && a["status"] == "waiting_for_tag");
        if waiting {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Fable never showed waiting_for_tag: {agents}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The person writes a note tagging any agent.
    let started = Instant::now();
    let note = h
        .ok(
            "card.add",
            None,
            json!({ "kind": "note", "text": "@agent please tighten 1A", "after": "1A" }),
        )
        .await;
    let ((status, out), _) = waiter.await.unwrap();
    assert_eq!(status, 200);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "woke after {:?}",
        started.elapsed()
    );
    assert_eq!(out["timedOut"], false, "{out}");
    let mention = &out["mentions"][0];
    assert_eq!(mention["cardId"], note["id"]);
    assert_eq!(mention["agent"], "agent");
    assert_eq!(mention["pickedBy"], "Fable");
    assert_eq!(mention["about"][0]["code"], "1A", "{mention}");

    // Fable holds it: Codex's wait times out, Codex's list stays empty.
    let (status, other) = h
        .call("mention.wait", Some("Codex"), json!({ "seconds": 1 }))
        .await;
    assert_eq!(status, 200);
    assert_eq!(other["timedOut"], true);
    assert_eq!(other["mentions"], json!([]));
    let codex = h.ok("mentions", Some("Codex"), json!({})).await;
    assert_eq!(codex["mentions"], json!([]));
    let (status, refused) = h
        .call(
            "mention.done",
            Some("Codex"),
            json!({ "cardId": note["id"] }),
        )
        .await;
    assert_eq!(status, 400, "{refused}");

    // Fable answers; the tag is done for good.
    let reply = h
        .ok(
            "mention.reply",
            Some("Fable"),
            json!({ "cardId": note["id"], "text": "Tightened the hero copy" }),
        )
        .await;
    assert_eq!(reply["kind"], "note");
    assert_eq!(reply["text"], "Tightened the hero copy");
    let open = h.ok("mentions", Some("Fable"), json!({})).await;
    assert_eq!(open["mentions"], json!([]));
    let all = h
        .ok("mentions", Some("Fable"), json!({ "all": true }))
        .await;
    assert_eq!(all["mentions"][0]["done"], true);

    // A named tag goes only to that agent, and an open one returns at once.
    let named = h
        .ok(
            "card.add",
            None,
            json!({ "kind": "idea", "text": "@Codex try a darker cover" }),
        )
        .await;
    let started = Instant::now();
    let codex = h
        .ok("mention.wait", Some("Codex"), json!({ "seconds": 10 }))
        .await;
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(codex["mentions"][0]["cardId"], named["id"]);
    let fable = h
        .ok("mention.wait", Some("Fable"), json!({ "seconds": 0 }))
        .await;
    assert_eq!(fable["timedOut"], true);
    let done = h
        .ok(
            "mention.done",
            Some("Codex"),
            json!({ "cardId": named["id"] }),
        )
        .await;
    assert_eq!(done["answered"], json!(["Codex"]));
    let (status, _) = h.call("mention.wait", None, json!({ "seconds": 1 })).await;
    assert_eq!(status, 400, "needs an agent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sse_streams_snapshot_live_events_and_replay() {
    let h = Harness::start().await;
    let mut sse = h.sse("deck", "").await;
    assert!(
        sse.wait_for("text/event-stream", Duration::from_secs(5))
            .await
    );
    for kind in ["event: board", "event: presence", "event: selection"] {
        assert!(
            sse.wait_for(kind, Duration::from_secs(5)).await,
            "missing snapshot {kind}"
        );
    }

    h.ok("agent.join", Some("Fable"), json!({ "note": "here" }))
        .await;
    assert!(
        sse.wait_for("event: presence", Duration::from_secs(5))
            .await
    );
    assert!(
        sse.wait_for("\"name\":\"Fable\"", Duration::from_secs(5))
            .await
    );

    h.ok(
        "agent.broadcast",
        Some("Fable"),
        json!({ "text": "hello swarm" }),
    )
    .await;
    assert!(
        sse.wait_for("event: broadcast", Duration::from_secs(5))
            .await
    );
    assert!(sse.wait_for("hello swarm", Duration::from_secs(5)).await);

    let cover = h.card_by_code("1A").await;
    // The native app reports the person's selection.
    h.ok(
        "selection.set",
        None,
        json!({ "cardIds": [cover["id"]], "activeArtboardId": cover["id"] }),
    )
    .await;
    assert!(
        sse.wait_for("event: selection", Duration::from_secs(5))
            .await
    );
    assert!(
        sse.wait_for(cover["id"].as_str().unwrap(), Duration::from_secs(5))
            .await
    );

    h.ok("card.add", None, json!({ "kind": "note", "text": "live" }))
        .await;
    assert!(sse.wait_for("event: board", Duration::from_secs(5)).await);
    assert!(sse.wait_for("\"live\"", Duration::from_secs(5)).await);

    // The embedded app can subscribe directly, without HTTP.
    let mut direct = h.state().subscribe("deck");
    h.ok(
        "agent.broadcast",
        Some("Codex"),
        json!({ "text": "direct" }),
    )
    .await;
    let (seq, event) = tokio::time::timeout(Duration::from_secs(5), direct.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(seq > 0);
    assert!(matches!(
        event,
        canvas_model::BoardEvent::Presence { .. } | canvas_model::BoardEvent::Broadcast { .. }
    ));

    // Reconnecting with Last-Event-ID replays what was missed (the broadcasts are kept).
    let mut replay = h.sse("deck", "Last-Event-ID: 1\r\n").await;
    assert!(replay.wait_for("hello swarm", Duration::from_secs(5)).await);
    assert!(replay.wait_for("direct", Duration::from_secs(5)).await);

    // Another project's stream is separate.
    let mut other = h.sse("other", "").await;
    assert!(other.wait_for("event: board", Duration::from_secs(5)).await);
    h.ok(
        "agent.broadcast",
        Some("Fable"),
        json!({ "text": "deck only" }),
    )
    .await;
    assert!(
        !other
            .wait_for("deck only", Duration::from_millis(500))
            .await
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn selection_get_returns_shots() {
    let h = Harness::start().await;
    let cover = h.card_by_code("1A").await;

    let empty = h
        .ok("selection.get", Some("Fable"), json!({ "shot": true }))
        .await;
    assert_eq!(empty["shot"], Value::Null);
    assert!(empty["shotError"].is_string());

    h.ok(
        "selection.set",
        None,
        json!({ "cardIds": [cover["id"]], "activeArtboardId": cover["id"] }),
    )
    .await;
    let whole = h
        .ok("selection.get", Some("Fable"), json!({ "shot": true }))
        .await;
    assert_eq!(whole["selection"]["cardIds"], json!([cover["id"]]));
    assert_eq!(whole["cards"][0]["id"], cover["id"]);
    assert_eq!(whole["shot"]["cardId"], cover["id"]);
    assert_eq!(
        png_size(&decode_png(&whole["shot"]["pngBase64"])),
        (960, 540)
    );

    // In artboard edit mode the person selected the heading.
    let el = h
        .ok(
            "artboard.inspect",
            None,
            json!({ "cardId": "1A", "selector": "h1" }),
        )
        .await;
    let h1 = &el["elements"][0];
    h.ok(
        "selection.set",
        None,
        json!({
            "cardIds": [cover["id"]],
            "activeArtboardId": cover["id"],
            "element": {
                "artboardId": cover["id"],
                "file": cover["htmlPath"],
                "selector": h1["selector"],
                "tag": "h1",
                "line": h1["line"],
                "byteSpan": h1["byteSpan"],
                "rect": h1["rect"]
            }
        }),
    )
    .await;
    let element = h.ok("selection.get", None, json!({ "shot": true })).await;
    assert_eq!(element["element"]["tag"], "h1");
    assert_eq!(element["shot"]["crop"]["h"], 100.0);
    assert_eq!(
        png_size(&decode_png(&element["shot"]["pngBase64"])),
        (1920, 100)
    );
    let plain = h.ok("selection.get", None, json!({})).await;
    assert!(plain.get("shot").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_ends_streams_and_long_polls() {
    let mut h = Harness::start().await;
    let mut sse = h.sse("deck", "").await;
    assert!(sse.wait_for("event: board", Duration::from_secs(5)).await);
    let waiter = {
        let port = h.port;
        tokio::spawn(async move {
            Harness::client(port)
                .call("events.wait", None, json!({ "seconds": 120 }))
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = Instant::now();
    h.server.take().unwrap().shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "shutdown took {:?}",
        started.elapsed()
    );
    let (status, out) = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("long-poll ended")
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(out["timedOut"], true);
    assert!(
        sse.closed_within(Duration::from_secs(5)).await,
        "SSE stream closed"
    );
    assert!(
        TcpStream::connect(("127.0.0.1", h.port)).await.is_err(),
        "listener closed"
    );
}

#[test]
fn server_error_bodies_and_statuses() {
    use crate::ServerError;
    let held = ServerError::from(canvas_model::ModelError::ClaimHeld {
        target_id: "c1".into(),
        agent: "Fable".into(),
        expires_at_ms: 5,
    });
    assert_eq!(held.status().as_u16(), 409);
    assert_eq!(held.body()["holder"]["agent"], "Fable");
    assert!(
        held.body()["error"]
            .as_str()
            .unwrap()
            .contains("claimed by Fable")
    );
    assert_eq!(
        ServerError::from(canvas_model::ModelError::CardNotFound {
            name: "1Z".into(),
            known: "Cards here: 1A.".into(),
        })
        .status()
        .as_u16(),
        404
    );
    assert_eq!(
        ServerError::from(canvas_html::PatchError::ElementNotFound("h9".into()))
            .status()
            .as_u16(),
        404
    );
    assert_eq!(
        ServerError::bad_request("x").body(),
        json!({ "error": "x" })
    );
    assert_eq!(
        ServerError::unauthorized("need token").status().as_u16(),
        401
    );
    assert_eq!(
        ServerError::unauthorized("need token").body(),
        json!({ "error": "need token", "authRequired": true })
    );
    assert_eq!(crate::OPERATIONS.len(), 37);
    for op in [
        "artboard.create",
        "artboard.duplicate",
        "artboard.tree",
        "fonts.list",
        "font.install",
        "projects.list",
        "projects.create",
        "file.read",
        "file.write",
    ] {
        assert!(crate::OPERATIONS.contains(&op), "missing op {op}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn doc_worker_sharding_and_cached_docs_sum() {
    let dir = TempDir::new();
    let worker = crate::DocWorker::spawn().expect("worker spawns");
    assert!(
        worker.shard_count() >= 2 && worker.shard_count() <= 4,
        "unexpected shard count {}",
        worker.shard_count()
    );

    let mut paths = Vec::new();
    for i in 0..8 {
        let path = dir.0.join(format!("slide-{i:02}.html"));
        std::fs::write(
            &path,
            page(&format!("Slide {i}"), &format!("Heading {i}"), "Body"),
        )
        .unwrap();
        // Deterministic routing for the same path.
        let s1 = worker.shard_index(&path);
        let s2 = worker.shard_index(&path);
        assert_eq!(s1, s2);
        assert!(s1 < worker.shard_count());
        paths.push(path);
    }

    // Warm across shards and inspect all 8 slides.
    let warm_items: Vec<(PathBuf, [u32; 2])> =
        paths.iter().cloned().map(|p| (p, [800, 600])).collect();
    worker.warm(warm_items).await;
    for path in &paths {
        let out = worker
            .inspect(path.clone(), [800, 600], Some("h1".into()), None, None)
            .await
            .unwrap();
        assert_eq!(out.elements.len(), 1);
    }
    assert_eq!(worker.cached_docs().await.unwrap(), paths.len());

    // Invalidate one file -> drops by 1; invalidate_all -> drops to 0.
    worker.invalidate(paths[0].clone()).await;
    assert_eq!(worker.cached_docs().await.unwrap(), paths.len() - 1);
    worker.invalidate_all().await;
    assert_eq!(worker.cached_docs().await.unwrap(), 0);
    worker.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shot_cache_hit_and_invalidation_on_css_and_patch() {
    let h = Harness::start().await;

    // First shot is a cache miss; second identical shot is a cache hit.
    let first = h
        .ok(
            "artboard.shot",
            Some("Fable"),
            json!({ "cardId": "1A", "scale": 0.5 }),
        )
        .await;
    assert_eq!(first["cached"], false);
    let second = h
        .ok(
            "artboard.shot",
            Some("Fable"),
            json!({ "cardId": "1A", "scale": 0.5 }),
        )
        .await;
    assert_eq!(second["cached"], true);
    assert_eq!(second["pngBase64"], first["pngBase64"]);
    assert_eq!(second["revision"], first["revision"]);

    // Patching invalidates the shot cache so the next shot re-renders (`cached: false`).
    h.ok(
        "artboard.patch",
        Some("Fable"),
        json!({ "cardId": "1A", "selector": "h1", "text": "Patched Cover" }),
    )
    .await;
    let after_patch = h
        .ok(
            "artboard.shot",
            Some("Fable"),
            json!({ "cardId": "1A", "scale": 0.5 }),
        )
        .await;
    assert_eq!(after_patch["cached"], false);
    let after_patch_hit = h
        .ok(
            "artboard.shot",
            Some("Fable"),
            json!({ "cardId": "1A", "scale": 0.5 }),
        )
        .await;
    assert_eq!(after_patch_hit["cached"], true);

    // Changing linked tokens.css invalidates dependent docs AND their cached shots.
    let css_path = h.workspace.join("tokens.css");
    std::fs::write(&css_path, TOKENS.replace("height: 100px", "height: 180px")).unwrap();
    h.state().worker.invalidate(css_path).await;
    let after_css = h
        .ok(
            "artboard.shot",
            Some("Fable"),
            json!({ "cardId": "1A", "scale": 0.5 }),
        )
        .await;
    assert_eq!(after_css["cached"], false);
    assert_ne!(after_css["pngBase64"], after_patch["pngBase64"]);
    let after_css_hit = h
        .ok(
            "artboard.shot",
            Some("Fable"),
            json!({ "cardId": "1A", "scale": 0.5 }),
        )
        .await;
    assert_eq!(after_css_hit["cached"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inspect_shot_and_tree_report_overflows_and_net_failures() {
    let h = Harness::start().await;
    let html = r#"<!doctype html>
<html>
<head>
  <meta charset="utf-8">
  <meta name="canvas-viewport" content="800x600">
  <title>Diagnostics</title>
  <style>
    body { margin: 0; width: 800px; height: 600px; }
    .spill { position: absolute; left: 700px; top: 520px; width: 250px; height: 150px; background: #2563eb; color: #fff; }
  </style>
</head>
<body>
  <div class="spill">Overflowing banner</div>
  <img class="missing" src="./does-not-exist.png" width="120" height="80">
</body>
</html>
"#;
    let created = h
        .ok(
            "artboard.create",
            Some("Fable"),
            json!({ "path": "diag.html", "html": html }),
        )
        .await;
    let card_id = created["id"].as_str().unwrap();

    // artboard.inspect surfaces both overflows and netFailures.
    let inspected = h
        .ok(
            "artboard.inspect",
            Some("Fable"),
            json!({ "cardId": card_id }),
        )
        .await;
    let overflows = inspected["overflows"].as_array().unwrap();
    assert!(
        !overflows.is_empty(),
        "expected overflow issue: {inspected}"
    );
    assert_eq!(overflows[0]["kind"], "viewport");
    let net_failures = inspected["netFailures"].as_array().unwrap();
    assert!(
        !net_failures.is_empty(),
        "expected net failure: {inspected}"
    );
    assert!(
        net_failures.iter().any(|f| {
            f["url"]
                .as_str()
                .unwrap_or("")
                .contains("does-not-exist.png")
                || f["reason"]
                    .as_str()
                    .unwrap_or("")
                    .contains("does-not-exist.png")
        }),
        "missing image should be reported: {net_failures:?}"
    );

    // artboard.shot surfaces overflows & netFailures too (both cold and cached).
    let shot = h
        .ok(
            "artboard.shot",
            Some("Fable"),
            json!({ "cardId": card_id, "scale": 0.5 }),
        )
        .await;
    assert_eq!(shot["cached"], false);
    assert_eq!(shot["overflows"].as_array().unwrap().len(), overflows.len());
    assert_eq!(
        shot["netFailures"].as_array().unwrap().len(),
        net_failures.len()
    );
    let cached_shot = h
        .ok(
            "artboard.shot",
            Some("Fable"),
            json!({ "cardId": card_id, "scale": 0.5 }),
        )
        .await;
    assert_eq!(cached_shot["cached"], true);
    assert_eq!(cached_shot["overflows"], shot["overflows"]);
    assert_eq!(cached_shot["netFailures"], shot["netFailures"]);

    // artboard.tree returns indented hierarchy with [OVERFLOW ...] and counts.
    let tree_out = h
        .ok("artboard.tree", Some("Fable"), json!({ "cardId": card_id }))
        .await;
    let tree = tree_out["tree"].as_str().unwrap();
    assert!(
        tree.starts_with("body ["),
        "tree should start with body:\n{tree}"
    );
    assert!(
        tree.contains("  div.spill") && tree.contains("[OVERFLOW right,bottom]"),
        "tree should indent and annotate overflow:\n{tree}"
    );
    assert_eq!(
        tree_out["overflows"].as_u64().unwrap() as usize,
        overflows.len()
    );
    assert_eq!(
        tree_out["netFailures"].as_u64().unwrap() as usize,
        net_failures.len()
    );

    // maxDepth limits nesting.
    let shallow = h
        .ok(
            "artboard.tree",
            None,
            json!({ "cardId": card_id, "maxDepth": 0 }),
        )
        .await;
    assert_eq!(shallow["tree"].as_str().unwrap().lines().count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn artboard_create_and_duplicate_lifecycle() {
    let h = Harness::start().await;

    // Create with starter template, stylesheets, preset viewport, and nested subdir.
    let created = h
        .ok(
            "artboard.create",
            Some("Fable"),
            json!({
                "path": "slides/03-pricing.html",
                "title": "Pricing & Plans",
                "viewport": "hd",
                "stylesheets": ["../tokens.css"],
                "body": "<h1 id=\"hero\">Plans</h1>",
                "after": "1B"
            }),
        )
        .await;
    let created_path = h.workspace.join("slides/03-pricing.html");
    assert!(created_path.is_file());
    assert_eq!(created["relPath"], "slides/03-pricing.html");
    assert_eq!(created["title"], "Pricing & Plans");
    assert_eq!(created["viewport"], json!([1280, 720]));
    assert!(created["id"].is_string() && created["code"].is_string());
    let disk_html = std::fs::read_to_string(&created_path).unwrap();
    assert!(disk_html.contains("<meta name=\"canvas-viewport\" content=\"1280x720\">"));
    assert!(disk_html.contains("<title>Pricing &amp; Plans</title>"));
    assert!(disk_html.contains("<link rel=\"stylesheet\" href=\"../tokens.css\">"));
    assert!(disk_html.contains("<h1 id=\"hero\">Plans</h1>"));

    // Conflict when file already exists without overwrite:true.
    let (status, conflict) = h
        .call(
            "artboard.create",
            Some("Fable"),
            json!({ "path": "slides/03-pricing.html", "title": "Again" }),
        )
        .await;
    assert_eq!(status, 409, "{conflict}");

    // overwrite:true succeeds and replaces file content.
    let overwritten = h
        .ok(
            "artboard.create",
            Some("Fable"),
            json!({
                "path": "slides/03-pricing.html",
                "title": "Pricing v2",
                "viewport": [1440, 900],
                "body": "<h1>v2</h1>",
                "overwrite": true
            }),
        )
        .await;
    assert_eq!(overwritten["id"], created["id"]);
    assert_eq!(overwritten["viewport"], json!([1440, 900]));
    assert!(
        std::fs::read_to_string(&created_path)
            .unwrap()
            .contains("<h1>v2</h1>")
    );

    // Auto-naming when path is omitted.
    let auto1 = h
        .ok("artboard.create", None, json!({ "title": "Auto One" }))
        .await;
    let auto2 = h
        .ok("artboard.create", None, json!({ "title": "Auto Two" }))
        .await;
    assert_eq!(auto1["relPath"], "artboard-01.html");
    assert_eq!(auto2["relPath"], "artboard-02.html");

    // Path traversal, outside absolute paths, and non-HTML extensions are rejected with 400.
    for bad_path in [
        "../escape.html",
        "slides/../../escape.html",
        "/tmp/outside.html",
        "notes.txt",
        "style.css",
    ] {
        let (status, body) = h
            .call("artboard.create", None, json!({ "path": bad_path }))
            .await;
        assert_eq!(status, 400, "expected 400 for {bad_path}, got {body}");
    }

    // artboard.duplicate copies the file, updates <title>, auto-names in same dir, and wires arrow.
    let dup1 = h
        .ok(
            "artboard.duplicate",
            Some("Codex"),
            json!({ "cardId": created["id"], "title": "Pricing Copy & Alt" }),
        )
        .await;
    assert_eq!(dup1["relPath"], "slides/03-pricing-copy.html");
    assert_eq!(dup1["viewport"], json!([1440, 900]));
    assert_eq!(dup1["title"], "Pricing Copy & Alt");
    let dup1_html =
        std::fs::read_to_string(h.workspace.join("slides/03-pricing-copy.html")).unwrap();
    assert!(dup1_html.contains("<title>Pricing Copy &amp; Alt</title>"));
    assert!(dup1_html.contains("<h1>v2</h1>"));
    let board = h.board().await;
    assert!(
        board["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["from"] == created["id"] && e["to"] == dup1["id"]),
        "duplicate should wire an arrow from source card"
    );

    // Second auto-named duplicate picks -copy-2.html.
    let dup2 = h
        .ok(
            "artboard.duplicate",
            Some("Codex"),
            json!({ "cardId": created["id"] }),
        )
        .await;
    assert_eq!(dup2["relPath"], "slides/03-pricing-copy-2.html");

    // Duplicate to an existing path returns 409 Conflict.
    let (status, body) = h
        .call(
            "artboard.duplicate",
            None,
            json!({ "cardId": created["id"], "path": "slides/03-pricing-copy.html" }),
        )
        .await;
    assert_eq!(status, 409, "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fonts_list_system_cached_and_source_filtering() {
    let h = Harness::start().await;

    // Seed a cached font manifest in <data_dir>/fonts.
    let fonts_dir = crate::fonts::fonts_dir(&h.state().config.data_dir);
    std::fs::create_dir_all(&fonts_dir).unwrap();
    std::fs::write(
        fonts_dir.join("manrope.css"),
        "@font-face { font-family: 'Manrope'; }\n",
    )
    .unwrap();
    std::fs::write(
        fonts_dir.join("manrope.json"),
        json!({
            "family": "Manrope",
            "slug": "manrope",
            "weights": [400, 600, 700],
            "italic": false,
            "styles": ["normal"],
            "cssFile": "manrope.css",
            "files": ["manrope-0.ttf"]
        })
        .to_string(),
    )
    .unwrap();

    // Default source ("all") returns system + cached fonts and fontsDir.
    let all = h.ok("fonts.list", Some("Fable"), json!({})).await;
    let total = all["total"].as_u64().unwrap() as usize;
    assert!(total >= 1);
    // No limit asked for: at most 60 families, and the board's cached ones lead.
    let listed = all["fonts"].as_array().unwrap();
    assert_eq!(listed.len(), total.min(60));
    assert_eq!(all["truncated"], total > 60);
    assert_eq!(all["hint"].is_string(), total > 60, "{all}");
    assert_eq!(listed[0]["source"], "cached", "{all}");
    let two = h.ok("fonts.list", None, json!({ "limit": 2 })).await;
    assert_eq!(two["fonts"].as_array().unwrap().len(), total.min(2));
    assert_eq!(two["total"].as_u64().unwrap() as usize, total);
    let every = h.ok("fonts.list", None, json!({ "limit": 2000 })).await;
    assert_eq!(every["fonts"].as_array().unwrap().len(), total);
    assert_eq!(every["truncated"], false);
    assert_eq!(all["fontsDir"], fonts_dir.to_string_lossy().as_ref());

    // source: "system" only returns system fonts.
    let system = h
        .ok("fonts.list", None, json!({ "source": "system" }))
        .await;
    let sys_fonts = system["fonts"].as_array().unwrap();
    assert!(!sys_fonts.is_empty());
    assert!(sys_fonts.iter().all(|f| f["source"] == "system"));

    // source: "cached" + query returns our cached Manrope entry with cssPath.
    let cached = h
        .ok(
            "fonts.list",
            None,
            json!({ "source": "cached", "query": "manr" }),
        )
        .await;
    let cached_fonts = cached["fonts"].as_array().unwrap();
    assert_eq!(cached_fonts.len(), 1, "{cached}");
    assert_eq!(cached_fonts[0]["family"], "Manrope");
    assert_eq!(cached_fonts[0]["source"], "cached");
    assert_eq!(cached_fonts[0]["weights"], json!([400, 600, 700]));
    assert!(
        cached_fonts[0]["cssPath"]
            .as_str()
            .unwrap()
            .ends_with("manrope.css")
    );

    // Invalid source returns 400.
    let (status, body) = h
        .call("fonts.list", None, json!({ "source": "remote" }))
        .await;
    assert_eq!(status, 400, "{body}");

    // When data_dir is inside workspace (ServerConfig::for_workspace), cssRelPath is included.
    let ws_dir = TempDir::new();
    let ws_server = bind_server(ServerConfig::for_workspace(&ws_dir.0).with_port(0))
        .await
        .unwrap();
    let ws_fonts_dir = crate::fonts::fonts_dir(&ws_server.state().config.data_dir);
    std::fs::create_dir_all(&ws_fonts_dir).unwrap();
    std::fs::write(ws_fonts_dir.join("inter.css"), "").unwrap();
    std::fs::write(
        ws_fonts_dir.join("inter.json"),
        json!({
            "family": "Inter",
            "slug": "inter",
            "weights": [400, 700],
            "italic": true,
            "styles": ["normal", "italic"],
            "cssFile": "inter.css",
            "files": []
        })
        .to_string(),
    )
    .unwrap();
    let ws_port = ws_server.addr.port();
    let payload = r#"{"source":"cached"}"#;
    let req = format!(
        "POST /api/fonts.list?project=default HTTP/1.1\r\nHost: 127.0.0.1:{ws_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", ws_port)).await.unwrap();
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).await.unwrap();
    let reply = Reply::parse(&bytes);
    assert_eq!(reply.status, 200);
    let body = reply.json();
    assert_eq!(body["fonts"][0]["family"], "Inter");
    assert_eq!(
        body["fonts"][0]["cssRelPath"],
        ".canvas-data/fonts/inter.css"
    );
    ws_server.shutdown().await;
}

impl Harness {
    async fn start_with(customize: impl FnOnce(&mut ServerConfig)) -> Self {
        let dir = TempDir::new();
        let workspace = dir.0.join("deck");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("tokens.css"), TOKENS).unwrap();
        std::fs::write(
            workspace.join("01-cover.html"),
            page("Cover", "Cover", "First slide"),
        )
        .unwrap();
        std::fs::write(
            workspace.join("02-next.html"),
            page("Next", "Next steps", "Second slide"),
        )
        .unwrap();
        let mut config = ServerConfig {
            host: "127.0.0.1".into(),
            port: 0,
            data_dir: dir.0.join("data"),
            workspace_dir: Some(workspace.clone()),
            default_project: "deck".into(),
            ..ServerConfig::default()
        };
        customize(&mut config);
        let server = bind_server(config).await.expect("server binds");
        Self {
            port: server.addr.port(),
            server: Some(server),
            root: dir.0.clone(),
            workspace,
            _dir: dir,
        }
    }

    fn extract_header_value<'a>(reply: &'a Reply, name_lower: &str) -> Option<&'a str> {
        let prefix = format!("{name_lower}:");
        reply
            .headers
            .lines()
            .find_map(|line| line.strip_prefix(&prefix).map(str::trim))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn non_loopback_bind_requires_auth_or_explicit_opt_in() {
    let dir = TempDir::new();
    let base = ServerConfig {
        host: "0.0.0.0".into(),
        port: 0,
        data_dir: dir.0.join("data"),
        ..ServerConfig::default()
    };

    // Refused without token or opt-in (including whitespace-only token).
    let err = crate::CanvasServer::new(base.clone())
        .err()
        .expect("must fail");
    assert_eq!(err.status().as_u16(), 400);
    assert!(
        err.to_string()
            .contains("Refusing to bind to non-loopback host `0.0.0.0` without authentication"),
        "{err}"
    );
    let err_ws = crate::CanvasServer::new(ServerConfig {
        token: Some("   ".into()),
        ..base.clone()
    })
    .err()
    .expect("whitespace token must be treated as None");
    assert_eq!(err_ws.status().as_u16(), 400);

    // Accepted with token (and Debug redacts token).
    let with_tok = base.clone().with_token("super-secret-value");
    let debug_str = format!("{with_tok:?}");
    assert!(
        !debug_str.contains("super-secret-value"),
        "token leaked in Debug: {debug_str}"
    );
    assert!(debug_str.contains("<redacted>"), "{debug_str}");
    let srv_tok = crate::CanvasServer::new(with_tok).expect("non-loopback with token succeeds");
    drop(srv_tok);

    // Accepted with explicit allow_insecure_no_auth opt-in.
    let srv_insecure = crate::CanvasServer::new(ServerConfig {
        allow_insecure_no_auth: true,
        ..base
    })
    .expect("non-loopback with allow_insecure_no_auth succeeds");
    drop(srv_insecure);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn token_auth_headers_and_session_cookie_lifecycle() {
    let h = Harness::start_with(|cfg| {
        cfg.token = Some("canvas-secret-123".into());
        cfg.public_url = Some("https://canvas.example.ts.net".into());
    })
    .await;

    // Public endpoints work without credentials.
    let health = h.get("/health").await;
    assert_eq!(health.status, 200);
    assert_eq!(health.json()["authRequired"], true);
    assert_eq!(health.json()["publicUrl"], "https://canvas.example.ts.net");

    let me = h.get("/api/auth/me").await;
    assert_eq!(me.status, 200);
    assert_eq!(me.json()["ok"], true);
    assert_eq!(me.json()["authRequired"], true);
    assert_eq!(me.json()["authenticated"], false);
    assert_eq!(me.json()["defaultProject"], "deck");
    assert_eq!(me.json()["publicUrl"], "https://canvas.example.ts.net");

    // Protected endpoints reject unauthenticated callers with 401 + authRequired: true.
    let (status, body) = h.call("board.get", None, json!({})).await;
    assert_eq!(status, 401);
    assert_eq!(body["authRequired"], true);

    let render_unauth = h.get("/render/deck/1A").await;
    assert_eq!(render_unauth.status, 401);
    assert_eq!(render_unauth.json()["authRequired"], true);

    let sse_unauth = h.get("/api/events?project=deck").await;
    assert_eq!(sse_unauth.status, 401);
    assert_eq!(sse_unauth.json()["authRequired"], true);

    // Wrong token is rejected with 401.
    let wrong_bearer = h
        .raw(&format!(
            "POST /api/board.get?project=deck HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer wrong\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
            h.port
        ))
        .await;
    assert_eq!(wrong_bearer.status, 401);

    // Valid Authorization: Bearer works.
    let ok_bearer = h
        .raw(&format!(
            "POST /api/board.get?project=deck HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer canvas-secret-123\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
            h.port
        ))
        .await;
    assert_eq!(ok_bearer.status, 200);
    assert_eq!(ok_bearer.json()["project"], "deck");

    // Valid X-Canvas-Token works.
    let ok_header = h
        .raw(&format!(
            "POST /api/board.get?project=deck HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Canvas-Token: canvas-secret-123\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
            h.port
        ))
        .await;
    assert_eq!(ok_header.status, 200);

    // Login with wrong token returns 401.
    let bad_login_body = r#"{"token":"nope"}"#;
    let bad_login = h
        .raw(&format!(
            "POST /api/auth/login HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{bad_login_body}",
            h.port,
            bad_login_body.len()
        ))
        .await;
    assert_eq!(bad_login.status, 401);
    assert_eq!(bad_login.json()["authRequired"], true);

    // Login with right token on direct plain-HTTP loopback omits Secure so local browsers/curl work;
    // proxied HTTPS requests (X-Forwarded-Proto: https) still receive Secure.
    let good_login_body = r#"{"token":"canvas-secret-123"}"#;
    let good_login = h
        .raw(&format!(
            "POST /api/auth/login HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{good_login_body}",
            h.port,
            good_login_body.len()
        ))
        .await;
    assert_eq!(good_login.status, 200);
    assert_eq!(good_login.json()["authenticated"], true);
    let set_cookie = Harness::extract_header_value(&good_login, "set-cookie")
        .expect("Set-Cookie header present");
    assert!(set_cookie.contains("httponly"), "{set_cookie}");
    assert!(set_cookie.contains("samesite=lax"), "{set_cookie}");
    assert!(!set_cookie.contains("secure"), "{set_cookie}");

    let https_login = h
        .raw(&format!(
            "POST /api/auth/login HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Forwarded-Proto: https\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{good_login_body}",
            h.port,
            good_login_body.len()
        ))
        .await;
    assert_eq!(https_login.status, 200);
    let https_cookie = Harness::extract_header_value(&https_login, "set-cookie")
        .expect("Set-Cookie header present");
    assert!(https_cookie.contains("secure"), "{https_cookie}");
    let cookie_pair = set_cookie.split(';').next().unwrap().trim();
    assert!(cookie_pair.starts_with("canvas_session="), "{cookie_pair}");

    // Subsequent requests with the session cookie succeed.
    let me_authed = h
        .raw(&format!(
            "GET /api/auth/me HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nCookie: {cookie_pair}\r\nConnection: close\r\n\r\n",
            h.port
        ))
        .await;
    assert_eq!(me_authed.status, 200);
    assert_eq!(me_authed.json()["authenticated"], true);

    let board_cookie = h
        .raw(&format!(
            "POST /api/board.get?project=deck HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nCookie: {cookie_pair}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
            h.port
        ))
        .await;
    assert_eq!(board_cookie.status, 200);

    // Logout clears the session cookie with Max-Age=0.
    let logout = h
        .raw(&format!(
            "POST /api/auth/logout HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nCookie: {cookie_pair}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            h.port
        ))
        .await;
    assert_eq!(logout.status, 200);
    assert_eq!(logout.json()["authenticated"], false);
    let clear_cookie =
        Harness::extract_header_value(&logout, "set-cookie").expect("clear Set-Cookie header");
    assert!(clear_cookie.contains("max-age=0"), "{clear_cookie}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cors_allowed_origins_and_forwarded_host_checks() {
    let h = Harness::start_with(|cfg| {
        cfg.allowed_origins = vec!["https://studio.example.com/".into()];
        cfg.public_url = Some("https://canvas.tailnet.ts.net".into());
    })
    .await;

    // Disallowed cross-origin request is rejected with 403.
    let denied = h
        .raw(&format!(
            "POST /api/board.get HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: https://evil.example\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
            h.port
        ))
        .await;
    assert_eq!(denied.status, 403);

    // OPTIONS preflight for allowed origin returns 204 with CORS headers.
    let preflight = h
        .raw(&format!(
            "OPTIONS /api/board.get HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: https://studio.example.com\r\nConnection: close\r\n\r\n",
            h.port
        ))
        .await;
    assert_eq!(preflight.status, 204);
    assert_eq!(
        Harness::extract_header_value(&preflight, "access-control-allow-origin"),
        Some("https://studio.example.com")
    );
    assert_eq!(
        Harness::extract_header_value(&preflight, "access-control-allow-credentials"),
        Some("true")
    );
    assert!(
        preflight
            .headers
            .contains("access-control-allow-headers: content-type, authorization, x-canvas-token, x-canvas-agent"),
        "{}",
        preflight.headers
    );
    assert!(
        preflight
            .headers
            .contains("access-control-allow-methods: get, post, options"),
        "{}",
        preflight.headers
    );

    // Actual cross-origin POST for allowed origin succeeds and attaches ACAO + Vary: Origin.
    let allowed = h
        .raw(&format!(
            "POST /api/board.get HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: https://studio.example.com\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
            h.port
        ))
        .await;
    assert_eq!(allowed.status, 200);
    assert_eq!(
        Harness::extract_header_value(&allowed, "access-control-allow-origin"),
        Some("https://studio.example.com")
    );
    assert!(
        allowed.headers.contains("vary: origin"),
        "{}",
        allowed.headers
    );

    // Reverse proxy X-Forwarded-Host same-origin check passes.
    let forwarded = h
        .raw(&format!(
            "POST /api/board.get HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Forwarded-Host: proxy.internal:8443, edge.internal\r\nOrigin: https://proxy.internal:8443\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
            h.port
        ))
        .await;
    assert_eq!(forwarded.status, 200);

    // Loopback server behind Tailscale Serve / Caddy accepts Host matching public_url.
    let proxied_host = h
        .raw("GET /health HTTP/1.1\r\nHost: canvas.tailnet.ts.net\r\nOrigin: https://canvas.tailnet.ts.net\r\nConnection: close\r\n\r\n")
        .await;
    assert_eq!(proxied_host.status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn render_png_endpoint_etag_and_export_pdf_download() {
    let h = Harness::start().await;
    let cover = h.card_by_code("1A").await;
    let card_id = cover["id"].as_str().unwrap();
    let rev = cover["revision"].as_str().unwrap();

    // Without ?rev=, returns image/png with private, no-cache and ETag.
    let r1 = h.get(&format!("/render/deck/{card_id}?scale=0.5")).await;
    assert_eq!(r1.status, 200);
    assert!(
        r1.headers.contains("content-type: image/png"),
        "{}",
        r1.headers
    );
    assert!(
        r1.headers.contains("cache-control: private, no-cache"),
        "{}",
        r1.headers
    );
    assert_eq!(png_size(&r1.body), (960, 540));
    let etag = Harness::extract_header_value(&r1, "etag").expect("ETag header");

    // Matching ?rev= sets immutable Cache-Control.
    let r2 = h
        .get(&format!("/render/deck/{card_id}?rev={rev}&scale=0.5"))
        .await;
    assert_eq!(r2.status, 200);
    assert!(
        r2.headers
            .contains("cache-control: private, max-age=31536000, immutable"),
        "{}",
        r2.headers
    );

    // Matching If-None-Match returns 304 Not Modified with empty body.
    let r304 = h
        .raw(&format!(
            "GET /render/deck/{card_id}?rev={rev}&scale=0.5 HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nIf-None-Match: {etag}\r\nConnection: close\r\n\r\n",
            h.port
        ))
        .await;
    assert_eq!(r304.status, 304);
    assert!(r304.body.is_empty());

    // Direct PDF download returns %PDF- bytes and attachment header.
    let pdf = h.get("/export/deck/deck.pdf").await;
    assert_eq!(pdf.status, 200);
    assert!(
        pdf.headers.contains("content-type: application/pdf"),
        "{}",
        pdf.headers
    );
    assert!(
        pdf.headers
            .contains("content-disposition: attachment; filename=\"deck.pdf\""),
        "{}",
        pdf.headers
    );
    assert!(pdf.body.starts_with(b"%PDF-"), "expected PDF header");
    assert!(
        pdf.headers.contains("x-canvas-pdf-compression: original"),
        "{}",
        pdf.headers
    );
    assert!(
        pdf.headers.contains("x-canvas-pdf-pages: 2"),
        "{}",
        pdf.headers
    );

    // Selectable compression and single-artboard cardIds on GET /export and POST /api/export.pdf.
    let single_lossless = h
        .get("/export/deck/one.pdf?compression=lossless&cardIds=1A")
        .await;
    assert_eq!(single_lossless.status, 200);
    assert!(
        single_lossless
            .headers
            .contains("x-canvas-pdf-compression: lossless")
    );
    assert!(single_lossless.headers.contains("x-canvas-pdf-pages: 1"));
    assert!(single_lossless.headers.contains(&format!(
        "x-canvas-pdf-bytes: {}",
        single_lossless.body.len()
    )));

    let api_lossless = h
        .ok(
            "export.pdf",
            None,
            json!({ "compression": "lossless", "out": "exports/lossless.pdf" }),
        )
        .await;
    assert_eq!(api_lossless["compression"], "lossless");
    assert_eq!(api_lossless["pages"], 2);
    assert!(api_lossless["bytes"].as_u64().unwrap() > 0);
    assert!(
        api_lossless["bytes"].as_u64().unwrap() <= pdf.body.len() as u64,
        "lossless ({}) must not exceed original ({})",
        api_lossless["bytes"],
        pdf.body.len()
    );

    let api_share = h
        .ok(
            "export.pdf",
            None,
            json!({ "compression": "share", "cardIds": ["1A"], "out": "exports/share.pdf" }),
        )
        .await;
    assert_eq!(api_share["compression"], "share");
    assert_eq!(api_share["pages"], 1);

    // Invalid compression mode is rejected on both GET and POST.
    assert_eq!(
        h.get("/export/deck/deck.pdf?compression=bogus")
            .await
            .status,
        400
    );
    let (bad_status, _) = h
        .call("export.pdf", None, json!({ "compression": "bogus" }))
        .await;
    assert_eq!(bad_status, 400);

    // Unsafe or non-PDF filenames are rejected.
    assert_eq!(h.get("/export/deck/deck.txt").await.status, 400);
    assert_eq!(h.get("/export/deck/..%2Fescape.pdf").await.status, 400);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn projects_list_and_create_ops() {
    let h = Harness::start().await;

    let initial = h.ok("projects.list", Some("Fable"), json!({})).await;
    let projects = initial["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0]["name"], "deck");
    assert_eq!(projects[0]["isDefault"], true);
    assert_eq!(projects[0]["cardCount"], 2);
    assert_eq!(projects[0]["artboardCount"], 2);

    // Create a new project.
    let created = h
        .ok("projects.create", Some("Fable"), json!({ "name": "alpha" }))
        .await;
    assert_eq!(
        created,
        json!({ "ok": true, "name": "alpha", "created": true })
    );

    // Re-creating returns created: false.
    let again = h
        .ok("projects.create", Some("Fable"), json!({ "name": "alpha" }))
        .await;
    assert_eq!(
        again,
        json!({ "ok": true, "name": "alpha", "created": false })
    );

    // Invalid project name rejected.
    let (status, _) = h
        .call("projects.create", None, json!({ "name": "../escape" }))
        .await;
    assert_eq!(status, 400);

    // projects.list returns sorted deduplicated list.
    let listed = h.ok("projects.list", None, json!({})).await;
    let names: Vec<&str> = listed["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["alpha", "deck"]);
    assert_eq!(listed["projects"][0]["isDefault"], false);
    assert_eq!(listed["projects"][0]["cardCount"], 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_read_write_security_and_shot_cache_invalidation() {
    let h = Harness::start().await;

    // UTF-8 read of existing workspace file.
    let read_css = h
        .ok("file.read", Some("Fable"), json!({ "path": "tokens.css" }))
        .await;
    assert_eq!(read_css["path"], "tokens.css");
    assert_eq!(read_css["encoding"], "utf8");
    assert_eq!(read_css["content"], TOKENS);
    assert_eq!(read_css["bytes"], TOKENS.len());
    assert_eq!(read_css["revision"], content_revision(TOKENS));

    // UTF-8 write creates nested directories and reads back identically.
    let written_txt = h
        .ok(
            "file.write",
            Some("Fable"),
            json!({ "path": "styles/extra.css", "content": "body { background: #111; }\n" }),
        )
        .await;
    assert_eq!(written_txt["path"], "styles/extra.css");
    let read_back = h
        .ok("file.read", None, json!({ "path": "styles/extra.css" }))
        .await;
    assert_eq!(read_back["content"], "body { background: #111; }\n");
    assert_eq!(read_back["revision"], written_txt["revision"]);

    // Base64 PNG roundtrip.
    let wrote_png = h
        .ok(
            "file.write",
            Some("Fable"),
            json!({ "path": "assets/pixel.png", "content": PIXEL_PNG, "encoding": "base64" }),
        )
        .await;
    let expected_png_bytes = BASE64_STANDARD.decode(PIXEL_PNG).unwrap();
    assert_eq!(wrote_png["bytes"], expected_png_bytes.len());
    let read_png = h
        .ok(
            "file.read",
            None,
            json!({ "path": "assets/pixel.png", "encoding": "base64" }),
        )
        .await;
    assert_eq!(read_png["encoding"], "base64");
    assert_eq!(read_png["content"], PIXEL_PNG);
    assert_eq!(read_png["revision"], wrote_png["revision"]);

    // Path traversal and .canvas-data writes are rejected.
    for bad in [
        "../outside.txt",
        "assets/../../outside.txt",
        "/tmp/outside.txt",
        ".canvas-data/evil.txt",
        ".canvas-data/projects/deck/board.json",
    ] {
        let (status, body) = h
            .call("file.write", None, json!({ "path": bad, "content": "x" }))
            .await;
        assert_eq!(status, 400, "file.write should reject {bad}, got {body}");
    }
    for bad_read in [
        "../outside.txt",
        "/etc/hosts",
        ".canvas-data/projects/deck/board.json",
    ] {
        let (status, body) = h.call("file.read", None, json!({ "path": bad_read })).await;
        assert_eq!(
            status, 400,
            "file.read should reject {bad_read}, got {body}"
        );
    }

    // Writing tokens.css via file.write invalidates the shot cache for dependent artboards.
    let shot1 = h
        .ok(
            "artboard.shot",
            Some("Fable"),
            json!({ "cardId": "1A", "scale": 0.5 }),
        )
        .await;
    assert_eq!(shot1["cached"], false);
    let shot2 = h
        .ok(
            "artboard.shot",
            Some("Fable"),
            json!({ "cardId": "1A", "scale": 0.5 }),
        )
        .await;
    assert_eq!(shot2["cached"], true);

    h.ok(
        "file.write",
        Some("Fable"),
        json!({
            "path": "tokens.css",
            "content": TOKENS.replace("height: 100px", "height: 180px")
        }),
    )
    .await;

    let shot3 = h
        .ok(
            "artboard.shot",
            Some("Fable"),
            json!({ "cardId": "1A", "scale": 0.5 }),
        )
        .await;
    assert_eq!(
        shot3["cached"], false,
        "tokens.css write must invalidate cached shot"
    );
    assert_ne!(shot3["pngBase64"], shot1["pngBase64"]);
}
