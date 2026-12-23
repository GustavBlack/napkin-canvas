//! MCP tool catalog: names, crisp agent-facing descriptions, strict JSON Schemas, and the
//! tool → `canvas-server` operation mapping. Also a small JSON Schema checker so agents get a
//! precise, self-correctable message (`items[0].w is required`) before anything hits HTTP.

use serde_json::{Map, Value, json};
use std::sync::LazyLock;

/// Every MCP tool name and the `POST /api/<op>` operation it calls, in catalog order.
pub const TOOL_OPS: &[(&str, &str)] = &[
    // Board & spatial
    ("board_get", "board.get"),
    ("card_add", "card.add"),
    ("card_update", "card.update"),
    ("card_delete", "card.delete"),
    ("connect", "connect"),
    ("disconnect", "disconnect"),
    ("board_restore", "board.restore"),
    ("show", "show"),
    ("draw", "draw"),
    // HTML artboards & visual feedback
    ("artboard_list", "artboard.list"),
    ("artboard_open", "artboard.open"),
    ("artboard_create", "artboard.create"),
    ("artboard_duplicate", "artboard.duplicate"),
    ("artboard_inspect", "artboard.inspect"),
    ("artboard_tree", "artboard.tree"),
    ("artboard_patch", "artboard.patch"),
    ("artboard_shot", "artboard.shot"),
    ("export_pdf", "export.pdf"),
    // Fonts
    ("fonts_list", "fonts.list"),
    ("font_install", "font.install"),
    // Projects & workspace files
    ("projects_list", "projects.list"),
    ("project_create", "projects.create"),
    ("file_read", "file.read"),
    ("file_write", "file.write"),
    // Real-time multi-agent local collaboration
    ("selection_get", "selection.get"),
    ("agents_list", "agents.list"),
    ("agent_join", "agent.join"),
    ("agent_cursor", "agent.cursor"),
    ("agent_claim", "agent.claim"),
    ("agent_release", "agent.release"),
    ("agent_broadcast", "agent.broadcast"),
    ("mentions", "mentions"),
    ("mention_reply", "mention.reply"),
    ("mention_done", "mention.done"),
    ("mention_wait", "mention.wait"),
    ("events_wait", "events.wait"),
];

/// Tools that long-poll the server; they get `notifications/progress` keepalives.
pub const WAIT_TOOLS: &[&str] = &["mention_wait", "events_wait"];

/// Default and maximum seconds one `mention_wait` / `events_wait` call may block.
pub const DEFAULT_WAIT_SECONDS: u64 = 50;
pub const MAX_WAIT_SECONDS: u64 = 240;

/// Map an MCP tool name to its `canvas-server` operation.
pub fn tool_to_op(tool_name: &str) -> Option<&'static str> {
    TOOL_OPS
        .iter()
        .find(|(name, _)| *name == tool_name)
        .map(|(_, op)| *op)
}

/// The full `tools/list` catalog.
pub fn tool_definitions() -> Vec<Value> {
    DEFINITIONS.clone()
}

/// The `inputSchema` of one tool.
pub fn input_schema(tool_name: &str) -> Option<&'static Value> {
    DEFINITIONS
        .iter()
        .find(|tool| tool["name"] == tool_name)
        .map(|tool| &tool["inputSchema"])
}

static DEFINITIONS: LazyLock<Vec<Value>> =
    LazyLock::new(|| TOOL_OPS.iter().map(|(name, _)| definition(name)).collect());

// ---------------------------------------------------------------------------------------------
// Project / agent names and viewport presets
// ---------------------------------------------------------------------------------------------

/// `project`: 1-64 of `A-Z a-z 0-9 _ -`.
pub fn is_valid_project(project: &str) -> bool {
    (1..=64).contains(&project.len())
        && project
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `agent`: 1-24 chars, starts alphanumeric, then `A-Z a-z 0-9 _ . -`. Safe in an HTTP header
/// and in an `@Name` tag.
pub fn is_valid_agent(agent: &str) -> bool {
    let bytes = agent.as_bytes();
    (1..=24).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Coerce a configured agent name (`Cursor-2`, `Claude Code`) into a valid one (`Cursor-2`,
/// `Claude-Code`). Returns `None` when nothing usable is left.
pub fn sanitize_agent(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if is_valid_agent(trimmed) {
        return Some(trimmed.to_string());
    }
    let cleaned: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let name: String = cleaned
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
        .chars()
        .take(24)
        .collect();
    let name = name.trim_end_matches('-').to_string();
    is_valid_agent(&name).then_some(name)
}

/// Derive a friendly agent name from an MCP `clientInfo.name` (`claude-code` → `Claude`,
/// `codex-mcp-client` → `Codex`, `cursor-vscode` → `Cursor`).
pub fn agent_from_client_name(raw: &str) -> Option<String> {
    let first = raw
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find(|part| !part.is_empty())?;
    let mut name: String = first.chars().take(24).collect();
    if let Some(head) = name.get_mut(0..1) {
        head.make_ascii_uppercase();
    }
    is_valid_agent(&name).then_some(name)
}

/// Screen presets (mirrors `canvas_model::preset_viewport`).
pub fn preset_viewport(name: &str) -> Option<[u32; 2]> {
    match name.to_ascii_lowercase().as_str() {
        "slide" | "16:9" | "fhd" | "1080p" => Some([1920, 1080]),
        "hd" | "720p" => Some([1280, 720]),
        "desktop" => Some([1440, 900]),
        "tablet" => Some([820, 1180]),
        "phone" => Some([390, 844]),
        "a4" => Some([1240, 1754]),
        "square" => Some([1080, 1080]),
        _ => None,
    }
}

const PRESETS: &[&str] = &["slide", "hd", "desktop", "tablet", "phone", "a4", "square"];

/// Resolve preset names in every `viewport` and `sizes` field to `[w, h]`, so the server only
/// ever sees numeric viewports.
pub fn normalize_viewports(value: &mut Value) -> Result<(), String> {
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                match (key.as_str(), &mut *child) {
                    ("viewport", Value::String(name)) => *child = resolve_preset(name)?,
                    ("sizes", Value::Array(items)) => {
                        for item in items.iter_mut() {
                            if let Value::String(name) = item {
                                *item = resolve_preset(name)?;
                            }
                        }
                    }
                    _ => normalize_viewports(child)?,
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                normalize_viewports(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn resolve_preset(name: &str) -> Result<Value, String> {
    preset_viewport(name)
        .map(|[w, h]| json!([w, h]))
        .ok_or_else(|| {
            format!(
                "unknown viewport preset `{name}`; use one of {} or [w, h]",
                PRESETS.join(", ")
            )
        })
}

// ---------------------------------------------------------------------------------------------
// Schema building blocks
// ---------------------------------------------------------------------------------------------

fn string(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn id(description: &str) -> Value {
    json!({ "type": "string", "minLength": 1, "description": description })
}

fn text(max: u64, description: &str) -> Value {
    json!({ "type": "string", "minLength": 1, "maxLength": max, "description": description })
}

fn number(description: &str) -> Value {
    json!({ "type": "number", "description": description })
}

fn positive(description: &str) -> Value {
    json!({ "type": "number", "exclusiveMinimum": 0, "description": description })
}

fn integer(min: i64, max: i64, description: &str) -> Value {
    json!({ "type": "integer", "minimum": min, "maximum": max, "description": description })
}

fn boolean(description: &str) -> Value {
    json!({ "type": "boolean", "description": description })
}

fn one_of(values: &[&str], description: &str) -> Value {
    json!({ "type": "string", "enum": values, "description": description })
}

fn list(items: Value, min: u64, max: u64, description: &str) -> Value {
    json!({
        "type": "array",
        "items": items,
        "minItems": min,
        "maxItems": max,
        "description": description
    })
}

fn pair(description: &str) -> Value {
    json!({
        "type": "array",
        "items": { "type": "number" },
        "minItems": 2,
        "maxItems": 2,
        "description": description
    })
}

fn object(props: Vec<(&str, Value)>, required: &[&str]) -> Value {
    let properties: Map<String, Value> = props
        .into_iter()
        .map(|(key, schema)| (key.to_string(), schema))
        .collect();
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
}

fn viewport(description: &str) -> Value {
    json!({
        "description": description,
        "anyOf": [
            { "type": "string", "enum": PRESETS },
            {
                "type": "array",
                "items": { "type": "integer", "minimum": 160, "maximum": 8000 },
                "minItems": 2,
                "maxItems": 2
            }
        ]
    })
}

const VIEWPORT: &str = "Design viewport: a preset (slide 1920x1080, hd 1280x720, desktop 1440x900, tablet 820x1180, phone 390x844, a4 1240x1754, square 1080x1080) or [w, h] in CSS px. Default slide.";
const CARD_REF: &str = "The card: the code on its face such as 1B, its id, or for an artboard its file name such as 02-landing.html.";
const KINDS: &[&str] = &[
    "artboard", "image", "note", "idea", "shape", "ink", "text", "area",
];
const FIGURES: &[&str] = &[
    "rect", "ellipse", "triangle", "diamond", "star", "line", "arrow",
];
const COLORS: &[&str] = &["ink", "red", "blue", "green", "yellow"];
const STATUSES: &[&str] = &[
    "idle",
    "inspecting",
    "editing",
    "rendering",
    "waiting_for_tag",
];
const EVENT_TYPES: &[&str] = &[
    "board",
    "artboard_reloaded",
    "presence",
    "selection",
    "broadcast",
];

struct Spec {
    title: &'static str,
    description: &'static str,
    props: Vec<(&'static str, Value)>,
    required: &'static [&'static str],
    read_only: bool,
    destructive: bool,
    idempotent: bool,
}

fn spec(
    title: &'static str,
    description: &'static str,
    props: Vec<(&'static str, Value)>,
    required: &'static [&'static str],
) -> Spec {
    Spec {
        title,
        description,
        props,
        required,
        read_only: false,
        destructive: false,
        idempotent: false,
    }
}

impl Spec {
    fn read_only(mut self) -> Self {
        self.read_only = true;
        self.idempotent = true;
        self
    }

    fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }

    fn idempotent(mut self) -> Self {
        self.idempotent = true;
        self
    }
}

fn definition(name: &str) -> Value {
    let Spec {
        title,
        description,
        mut props,
        required,
        read_only,
        destructive,
        idempotent,
    } = describe(name);
    props.push((
        "project",
        json!({
            "type": "string",
            "pattern": "^[A-Za-z0-9_-]{1,64}$",
            "description": "Board project. Defaults to the project you last passed in this session, else NAPKIN_PROJECT, else default. Keep it the same for every step."
        }),
    ));
    props.push((
        "agent",
        json!({
            "type": "string",
            "pattern": "^[A-Za-z0-9][A-Za-z0-9_.-]{0,23}$",
            "description": "Your display name on the board, e.g. Fable, Codex or Cursor-2: your live cursor, badges and claims carry it and the person tags you with @Name. Pick one no other agent on this board uses and pass it on every call (it is remembered for this session once given)."
        }),
    ));
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": object(props, required),
        "annotations": {
            "title": title,
            "readOnlyHint": read_only,
            "destructiveHint": destructive,
            "idempotentHint": idempotent,
            "openWorldHint": false
        }
    })
}

fn describe(name: &str) -> Spec {
    match name {
        // ----------------------------------------------------------------- board & spatial
        "board_get" => spec(
            "Read the board",
            "Read the board: every card (id, code such as 1A, kind, title, x/y/w/h, and htmlPath, viewport and order for artboards), edges (arrows, each with its own edge id), areas (spaces the person marked out and named, each with its box and the ids of the cards in it) and your open mentions. The person names cards by the code on their face (\"make 1B darker\") and areas by name (\"in Intro\"): find them here.",
            vec![],
            &[],
        )
        .read_only(),
        "card_add" => spec(
            "Add a card",
            "Add one card. kind artboard puts an existing .html file on the board as a live, source-backed artboard (htmlPath; viewport; order = its place in the deck); artboard_open does the same with less ceremony. image shows a png/jpg/webp/svg (image: path or URL). note and idea hold text; write @agent or @Name in them to tag an agent. shape is a whiteboard figure in the x/y/w/h box (figure, color, fill:true for a tinted backdrop behind cards; a line or arrow runs between box corners given as points [0|1,0|1,0|1,0|1], default [0,0,1,1]). ink is a freehand stroke (points [x0,y0,x1,y1,...] relative to x/y, ink pen or marker). area is a named space (title) that grows to hold what is placed in it. Omit x/y to auto-place in free space; in:\"Intro\" (area name or id) places it inside that area; after:\"1B\" places it in the column right of that card with an arrow from it. Returns the card with its id and code.",
            vec![
                ("kind", one_of(KINDS, "Card kind.")),
                ("x", number("World x of the top-left corner. Omit to auto-place.")),
                ("y", number("World y of the top-left corner. Omit to auto-place.")),
                ("w", positive("Width in world px.")),
                ("h", positive("Height in world px.")),
                ("title", string("Title shown on the card header; the name of an area.")),
                ("text", string("Note or idea text. @agent or @Name tags an agent.")),
                ("htmlPath", id("artboard: .html file, absolute or relative to the project folder.")),
                ("viewport", viewport(VIEWPORT)),
                ("order", integer(1, 10_000, "artboard: 1-based position in the deck (PDF and presentation order).")),
                ("image", id("image: file path (absolute or project-relative) or http(s) URL.")),
                ("points", list(json!({ "type": "number" }), 2, 40_000, "ink: [x0,y0,x1,y1,...] relative to x/y. shape line/arrow: box corners [0|1,0|1,0|1,0|1].")),
                ("ink", one_of(&["pen", "marker"], "ink: stroke style.")),
                ("color", one_of(COLORS, "ink/shape color.")),
                ("figure", one_of(FIGURES, "shape: figure.")),
                ("fill", boolean("shape: tinted fill, as a backdrop behind cards.")),
                ("in", id("Area name or id to place the card inside.")),
                ("after", id("Card id or code: place to its right with an arrow from it.")),
            ],
            &["kind"],
        ),
        "card_update" => spec(
            "Update a card",
            "Patch a card by id or code; only the fields you pass change. Move or resize it (x, y, w, h), retitle it, rewrite a note, point an artboard at another htmlPath, change its viewport (the page re-lays out at the new size) or its order in the deck, recolor a shape. To change what an artboard shows, edit its .html/.css on disk instead: it repaints live.",
            vec![
                ("id", id(CARD_REF)),
                ("x", number("World x of the top-left corner.")),
                ("y", number("World y of the top-left corner.")),
                ("w", positive("Width in world px.")),
                ("h", positive("Height in world px.")),
                ("title", string("Card title or area name.")),
                ("text", string("Note or idea text.")),
                ("htmlPath", id("artboard: .html file, absolute or relative to the project folder.")),
                ("viewport", viewport(VIEWPORT)),
                ("order", integer(1, 10_000, "artboard: 1-based position in the deck.")),
                ("image", id("image: file path or http(s) URL.")),
                ("color", one_of(COLORS, "ink/shape color.")),
                ("fill", boolean("shape: tinted fill.")),
                ("points", list(json!({ "type": "number" }), 2, 40_000, "ink/shape points, as in card_add.")),
            ],
            &["id"],
        ),
        "card_delete" => spec(
            "Delete cards",
            "Delete cards and the arrows attached to them: one id (or code), several ids, or, with all:true, every card of one kind. Pass id or ids; kind alone deletes nothing unless all is true. Files on disk are never touched. Removing an artboard card excludes its file from workspace auto-resync until you explicitly put it back with artboard_open, card_add, or board_restore. Keep the returned cards and edges if you may want board_restore.",
            vec![
                ("id", id(CARD_REF)),
                ("ids", list(id(CARD_REF), 1, 500, "Several card ids or codes.")),
                ("kind", one_of(KINDS, "Only delete cards of this kind. With no id/ids it means every card of this kind, and then all must be true.")),
                ("all", boolean("Required to delete every card of a kind (kind given, no id/ids).")),
            ],
            &[],
        )
        .destructive(),
        "connect" => spec(
            "Connect two cards",
            "Draw an arrow from one card to another, each named by id or code (1B). Use arrows to show flow: slide order, a user journey between screens, a variant that follows from a design, a note that is about a card. Idempotent. Returns the edge.",
            vec![
                ("from", id("Source card id or code.")),
                ("to", id("Target card id or code.")),
            ],
            &["from", "to"],
        )
        .idempotent(),
        "disconnect" => spec(
            "Remove an arrow",
            "Remove an arrow by its edge id (not a card id); board_get lists edges.",
            vec![("id", id("Edge id from board_get."))],
            &["id"],
        )
        .destructive()
        .idempotent(),
        "board_restore" => spec(
            "Restore cards",
            "Undo a delete: put saved cards and edges back with their original ids, passing the exact objects card_delete returned. Cards already on the board are skipped unless replace:true, which puts the saved version back in place. unlink lists edge ids to remove first. Returns what was restored.",
            vec![
                ("cards", list(json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "minLength": 1 },
                        "kind": { "type": "string", "enum": KINDS }
                    },
                    "required": ["id", "kind"],
                    "additionalProperties": true
                }), 1, 1000, "Full card objects saved before card_delete.")),
                ("edges", list(object(vec![
                    ("id", id("Edge id.")),
                    ("from", id("Source card id.")),
                    ("to", id("Target card id.")),
                ], &["id", "from", "to"]), 1, 5000, "Edges saved before card_delete or disconnect.")),
                ("replace", boolean("Overwrite cards that are already on the board.")),
                ("unlink", list(id("Edge id."), 1, 5000, "Edge ids to remove before restoring.")),
            ],
            &[],
        ),
        "show" => spec(
            "Show files on the board",
            "Put files on the board for the person to look at, side by side on one sheet under an optional title and text: 1-12 items, each an .html artboard or an image (png, jpg, gif, webp, avif, svg) given as a file path (absolute or project-relative), an http(s) url, or base64 data plus filename. An html item becomes a live artboard at its viewport (preset or [w,h], default slide 1920x1080); sizes:[\"phone\",\"tablet\",\"desktop\"] shows one page once per size, captioned, for responsive review. Every card gets a short code (1A, 1B, 2A: sheet number, then letter), returned as code; the person names codes in chat. sequence:true chains the items with arrows (slides in order); after:\"1B\" places the sheet right of that card with an arrow from it (variants of what follows); in:\"Intro\" puts it in that area. Show a file once: later edits to it on disk repaint live.",
            vec![
                ("items", list(object(vec![
                    ("path", id("File path, absolute or relative to the project folder.")),
                    ("url", id("http(s) URL of an image.")),
                    ("data", id("Base64 file content; needs filename.")),
                    ("filename", id("File name for data, e.g. hero.svg.")),
                    ("label", string("Caption under the card.")),
                    ("viewport", viewport(VIEWPORT)),
                    ("sizes", list(viewport("Preset or [w, h]."), 2, 6, "html: show the page once per size, side by side.")),
                ], &[]), 1, 12, "What to show; each item needs exactly one of path, url or data.")),
                ("title", string("Sheet title (caption note above the items).")),
                ("text", string("Sheet description.")),
                ("sequence", boolean("Chain the items left to right with arrows.")),
                ("after", id("Card id or code: place the sheet to its right with an arrow from it.")),
                ("in", id("Area name or id to place the sheet in; the area grows to fit.")),
                ("x", number("World x for the sheet. Omit to auto-place.")),
                ("y", number("World y for the sheet. Omit to auto-place.")),
            ],
            &["items"],
        ),
        "draw" => spec(
            "Sketch on the board",
            "Sketch on the board in one call, as on a whiteboard: shapes with a label inside (shape rect/ellipse/triangle/diamond/star, x/y/w/h, color, fill:true for a tinted backdrop), notes (note text, optional title) and arrows (arrow:[from, to], each a ref you gave an item in this call or a card id/code already on the board). Item x/y are relative to each other; the drawing lands in free space, at x/y, inside an existing area (in:\"Intro\") or wrapped in a new area named section:\"Act 1\" that the person and you can then refer to by name. Use it for a deck outline, a site map or a user flow around the artboards. Returns the area and the cards drawn.",
            vec![
                ("items", json!({
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 100,
                    "description": "Shapes, notes and arrows.",
                    "items": {
                        "anyOf": [
                            object(vec![
                                ("shape", one_of(&["rect", "ellipse", "triangle", "diamond", "star"], "Figure.")),
                                ("label", text(200, "Text inside the shape.")),
                                ("x", number("x relative to the other items.")),
                                ("y", number("y relative to the other items.")),
                                ("w", positive("Width.")),
                                ("h", positive("Height.")),
                                ("color", one_of(COLORS, "Color.")),
                                ("fill", boolean("Tinted fill.")),
                                ("ref", id("Name for arrows in this call.")),
                            ], &["shape", "x", "y", "w", "h"]),
                            object(vec![
                                ("note", string("Note text.")),
                                ("title", string("Note title.")),
                                ("x", number("x relative to the other items.")),
                                ("y", number("y relative to the other items.")),
                                ("w", positive("Width.")),
                                ("h", positive("Height.")),
                                ("ref", id("Name for arrows in this call.")),
                            ], &["note", "x", "y"]),
                            object(vec![
                                ("arrow", list(id("ref, card id or code."), 2, 2, "[from, to].")),
                            ], &["arrow"]),
                        ]
                    }
                })),
                ("section", text(60, "Wrap the drawing in a new area with this name.")),
                ("in", id("Existing area name or id to draw in.")),
                ("x", number("World x for the drawing. Omit to auto-place.")),
                ("y", number("World y for the drawing. Omit to auto-place.")),
            ],
            &["items"],
        ),
        // ------------------------------------------------------- html artboards & feedback
        "artboard_list" => spec(
            "List artboards",
            "List the HTML artboards of this project: every .html/.htm file the canvas watches, whether it is onBoard or excluded (previously removed from the board and skipped by auto-resync), and for those on the board their card id, code, viewport, deck order and current revision. Put an off-board or excluded file back on the board with artboard_open.",
            vec![],
            &[],
        )
        .read_only(),
        "artboard_open" => spec(
            "Open an HTML artboard",
            "Put one .html file on the board as a live artboard, or return its card if it is already there. path is absolute or relative to the project folder and must exist: write the file first with your own file tools. viewport is a preset (slide 1920x1080, hd 1280x720, desktop 1440x900, tablet 820x1180, phone 390x844, a4 1240x1754, square 1080x1080) or [w,h]. order is its place in the deck (PDF export and presentation order). Place it with x/y, in (an area) or after (a card code or id); otherwise it lands in free space. Returns the card with its id and code.",
            vec![
                ("path", id(".html file, absolute or relative to the project folder.")),
                ("title", string("Card title (default: the page <title> or file name).")),
                ("viewport", viewport(VIEWPORT)),
                ("order", integer(1, 10_000, "1-based position in the deck.")),
                ("in", id("Area name or id to place it in.")),
                ("after", id("Card id or code: place to its right with an arrow from it.")),
                ("x", number("World x. Omit to auto-place.")),
                ("y", number("World y. Omit to auto-place.")),
            ],
            &["path"],
        ),
        "artboard_create" => spec(
            "Create an HTML artboard",
            "Create a real .html file on disk in the workspace/project and add it to the board as a live artboard card. Pass html for a full HTML document, or omit html to generate a clean starter wrapping body and stylesheets. Omit path to auto-name the file. Returns the created file path and card with its id and code.",
            vec![
                ("path", id("Relative .html path in the project folder, e.g. \"05-pricing.html\"; auto-named if omitted.")),
                ("title", string("Document <title> and card title.")),
                ("viewport", viewport(VIEWPORT)),
                ("html", string("Full HTML document to write; when omitted, generates a clean starter wrapping body.")),
                ("body", string("Inner HTML placed inside <body> when html is omitted.")),
                ("stylesheets", list(id("Relative CSS path."), 0, 32, "Relative CSS paths emitted as <link rel=\"stylesheet\" href=\"...\"> when html is omitted.")),
                ("in", id("Area name or id to place the card inside.")),
                ("after", id("Card id or code to place after, with an arrow from it.")),
                ("overwrite", boolean("Overwrite an existing file at path; default false.")),
            ],
            &[],
        ),
        "artboard_duplicate" => spec(
            "Duplicate an HTML artboard",
            "Copy an existing artboard's .html file to a new .html file on disk (preserving layout and stylesheets) and add the copy to the board as a live artboard card. Omit path to auto-name the file; after defaults to the source card. Returns the new file path and card with its id and code.",
            vec![
                ("cardId", id(CARD_REF)),
                ("path", id("Relative .html path for the copy; auto-named if omitted.")),
                ("title", string("Title for the duplicated document and card.")),
                ("after", id("Card id or code to place after; defaults to the source card.")),
                ("in", id("Area name or id to place the card inside.")),
            ],
            &["cardId"],
        ),
        "artboard_inspect" => spec(
            "Inspect artboard elements",
            "Look inside an artboard as the renderer laid it out: elements with tag, selector, box (x/y/w/h in artboard CSS px), text, key computed styles, editableText, and the source file with its 1-based line. selector (CSS-like: #hero, .title, h1, section > p) narrows the list; x/y (artboard px) hit-tests what sits at that point, e.g. where the person pointed. Also surfaces overflows (elements extending past the viewport or clipped by overflow ancestors), netFailures (missing local images/CSS/fonts or blocked remote URLs), and the file's revision for artboard_patch.",
            vec![
                ("cardId", id(CARD_REF)),
                ("selector", id("CSS-like selector to match.")),
                ("x", number("Hit-test x in artboard CSS px (with y).")),
                ("y", number("Hit-test y in artboard CSS px (with x).")),
                ("limit", integer(1, 500, "Max elements returned. Default 40 for a whole artboard, 200 with a selector or a point; the answer says when it was cut (truncated, total, hint).")),
                ("styles", boolean("Include each element's computed styles. Default true with a selector or a point, false for a whole artboard, where they would be more than half of the answer.")),
            ],
            &["cardId"],
        )
        .read_only(),
        "artboard_tree" => spec(
            "Read artboard DOM tree",
            "Return a compact indented DOM hierarchy (tree string) for an artboard with tag, #id, .class, [WxH @x,y], L<line>, short text snippet, and [OVERFLOW ...] markers, plus an overflows count and the file's revision.",
            vec![
                ("cardId", id(CARD_REF)),
                ("maxDepth", integer(1, 32, "Maximum DOM depth to include.")),
            ],
            &["cardId"],
        )
        .read_only(),
        "artboard_patch" => spec(
            "Patch an artboard element",
            "Surgically edit one element of an artboard's source file: writes a minimal byte-span diff (untouched markup and formatting stay byte-identical; the artboard repaints live). Target it with selector from artboard_inspect or selection_get. text replaces its text; style sets inline CSS properties ({\"color\":\"#111\",\"font-size\":\"64px\"}, null removes one); nudge:[dx,dy] moves and resize:[w,h] sizes it in CSS px; visible:false hides it; delete:true removes the element. Pass revision (from artboard_inspect) to refuse the patch if the file changed since, e.g. another agent edited it. For anything bigger than a tweak, edit the file directly. Returns the result and the file's new revision.",
            vec![
                ("cardId", id(CARD_REF)),
                ("selector", id("Element selector from artboard_inspect or selection_get.")),
                ("text", string("New text content.")),
                ("style", json!({
                    "type": "object",
                    "additionalProperties": { "type": ["string", "null"] },
                    "description": "Inline CSS properties to set; null removes one."
                })),
                ("nudge", pair("Move by [dx, dy] CSS px.")),
                ("resize", pair("Set size to [w, h] CSS px.")),
                ("visible", boolean("false hides the element, true shows it again.")),
                ("delete", boolean("true removes the element from the source.")),
                ("revision", id("Expected file revision; refuse if the file changed since.")),
            ],
            &["cardId", "selector"],
        )
        .destructive(),
        "artboard_shot" => spec(
            "Screenshot an artboard",
            "See an artboard: renders it natively (about 10 ms, no browser) and returns a PNG as image content, plus its size, revision, overflows (elements extending past the viewport or clipped by overflow ancestors), and netFailures (missing local images/CSS/fonts or blocked remote URLs) so you can catch visual bugs automatically. Look after every visual change before you say you are done. selector crops to one element; scale 0.1-4 (default 1; 0.5 for a quick look at a full slide, 2 for crisp detail of a small crop). Nothing is added to the board.",
            vec![
                ("cardId", id(CARD_REF)),
                ("selector", id("Crop to this element.")),
                ("scale", json!({ "type": "number", "minimum": 0.1, "maximum": 4, "description": "Pixel scale; default 1." })),
            ],
            &["cardId"],
        )
        .read_only(),
        "export_pdf" => spec(
            "Export a PDF",
            "Export one or more artboards as a multi-page vector PDF with real, selectable text and clickable http(s)/mailto/tel links: pass cardIds in page order, or omit them for every artboard in deck order. out is the file to write (default: an export folder in the project). Returns path, pages, bytes, compression, renderMs, and cardIds.",
            vec![
                ("cardIds", list(id(CARD_REF), 1, 1000, "Artboards in page order.")),
                ("out", id("Output .pdf path, absolute or project-relative.")),
                (
                    "compression",
                    one_of(
                        &["original", "lossless", "share"],
                        "PDF compression mode (default: original). original: current full-quality export with no extra lossy encoding or downsampling. lossless: preserves image bytes and resolution, deduplicates equivalent resources and compacts streams/objects (pixel-identical on macOS Quartz). share: opt-in photographic compression (Lanczos3 to fit 2880×1620, optimized baseline JPEG q86 4:2:0; skips upscaling, QR codes, line art, small assets, masks, and transparency; keeps smaller originals).",
                    ),
                ),
            ],
            &[],
        ),
        // --------------------------------------------------------------------------- fonts
        "fonts_list" => spec(
            "List available fonts",
            "List installed system fonts and locally cached Google Fonts (.canvas-data/fonts/) with their available weights, styles (normal/italic), and CSS paths.",
            vec![
                ("query", string("Case-insensitive substring filter on font family name.")),
                ("source", one_of(&["all", "system", "cached"], "Font source to list; default all.")),
                ("limit", integer(1, 2000, "Max families returned; default 60, the board's cached families first. The answer says when it was cut (truncated, total, hint).")),
            ],
            &[],
        )
        .read_only(),
        "font_install" => spec(
            "Install a Google Font locally",
            "Download a Google Font family (including Latin and Cyrillic subsets) and cache its CSS and font files locally in .canvas-data/fonts/ so artboards render it deterministically offline and in PDFs. Returns cssRelPath, ready-to-paste linkTag, weights, italic, and cached.",
            vec![
                ("family", id("Google Font family name, e.g. \"Manrope\", \"Instrument Serif\", \"Inter\".")),
                ("weights", list(integer(100, 900, "CSS font weight (100-900)."), 1, 18, "Font weights to install (100-900); default [400, 500, 600, 700].")),
                ("italic", boolean("Also install italic styles for the requested weights; default false.")),
            ],
            &["family"],
        )
        .idempotent(),
        // -------------------------------------------------------- projects & workspace files
        "projects_list" => spec(
            "List projects",
            "List all projects (boards) available on the canvas server along with each board's card and artboard counts. Switch between boards by passing project on subsequent calls, or create a new board with project_create.",
            vec![],
            &[],
        )
        .read_only(),
        "project_create" => spec(
            "Create a project",
            "Create a new empty project (board) on the canvas server. Use 1-64 ASCII letters, digits, _ or - for name, then pass that name as project on subsequent calls to work on it.",
            vec![(
                "name",
                json!({
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 64,
                    "pattern": "^[A-Za-z0-9_-]{1,64}$",
                    "description": "Project name: 1-64 ASCII letters, digits, _ or -."
                }),
            )],
            &["name"],
        ),
        "file_read" => spec(
            "Read a project file",
            "Read a file inside the project workspace (.html, .css, .svg, .json, or binary assets such as images and fonts when encoding is \"base64\"). Useful when napkin-canvas is hosted remotely and you do not have direct local disk access.",
            vec![
                ("path", id("File path relative to the project root, e.g. \"tokens.css\" or \"assets/logo.svg\".")),
                ("encoding", one_of(&["utf8", "base64"], "Content encoding: utf8 (default) for text files or base64 for binary assets.")),
            ],
            &["path"],
        )
        .read_only(),
        "file_write" => spec(
            "Write a project file",
            "Write a file inside the project workspace (creating parent directories as needed via an atomic write) and trigger artboard reload and cache invalidation for dependent .css, images or fonts. Use encoding \"utf8\" (default) for text files or \"base64\" for binary assets.",
            vec![
                ("path", id("File path relative to the project root, e.g. \"tokens.css\" or \"assets/hero.png\".")),
                ("content", string("File contents: UTF-8 text when encoding is utf8, or base64-encoded bytes when encoding is base64.")),
                ("encoding", one_of(&["utf8", "base64"], "Content encoding: utf8 (default) for text files or base64 for binary assets.")),
            ],
            &["path", "content"],
        )
        .idempotent(),
        // --------------------------------------------------- real-time multi-agent collaboration
        "selection_get" => spec(
            "Get the person's selection",
            "What the person has selected on the canvas right now: card ids, the active artboard and, in artboard edit mode, the selected element (selector, tag, file, line, box). When they say \"this\", \"here\" or \"make that bigger\", start here. shot:true also returns a PNG of the selected element or artboard as image content.",
            vec![("shot", boolean("Include a PNG of the selection."))],
            &[],
        )
        .read_only(),
        "agents_list" => spec(
            "List agents and claims",
            "Who is working on this board right now: every connected agent with name, color, status (idle, inspecting, editing, rendering, waiting_for_tag), cursor, the card or element it is on and its note, plus every active claim (target, holder, note, expiry). Check it before you start so two agents never take the same artboard.",
            vec![],
            &[],
        )
        .read_only(),
        "agent_join" => spec(
            "Join the board",
            "Announce yourself: your named, colored cursor and avatar appear for the person and the other agents. Call it once when you start, with the agent name you will pass on every call and a note saying what you are about to do. Returns your presence plus the other agents and claims.",
            vec![
                ("status", one_of(STATUSES, "Your activity.")),
                ("note", text(200, "What you are working on.")),
            ],
            &[],
        )
        .idempotent(),
        "agent_cursor" => spec(
            "Move your cursor",
            "Show where you are working: move your cursor to cardId (plus selector for an element inside an artboard) or to world x/y, and set status and a short note. Tools that touch a card already move your cursor there; call this for longer work in one place.",
            vec![
                ("cardId", id(CARD_REF)),
                ("selector", id("Element inside the artboard.")),
                ("x", number("World x.")),
                ("y", number("World y.")),
                ("status", one_of(STATUSES, "Your activity.")),
                ("note", text(200, "What you are doing.")),
            ],
            &[],
        )
        .idempotent(),
        "agent_claim" => spec(
            "Claim a card",
            "Take an advisory lock on a card, artboard or area (targetId: id, code or area name) before editing it, so parallel agents never overwrite each other: the person sees a lock chip with your name and agents_list shows it. Fails with the current holder if someone else has it: pick other work, or agent_broadcast to coordinate. Leases expire after ttlSeconds (default 300); claim again to renew, agent_release when done.",
            vec![
                ("targetId", id("What you are claiming: a card by code such as 1B, id or artboard file name; or an area by name.")),
                ("note", text(200, "What you are doing with it.")),
                ("ttlSeconds", integer(10, 3600, "Lease length in seconds; default 300.")),
            ],
            &["targetId"],
        )
        .idempotent(),
        "agent_release" => spec(
            "Release a claim",
            "Release your claim on targetId, or all your claims when it is omitted. Do it as soon as you finish so others can pick the work up.",
            vec![("targetId", id("The card (code, id or artboard file name) or area name to release."))],
            &[],
        )
        .idempotent(),
        "agent_broadcast" => spec(
            "Message the other agents",
            "Post a short message to every agent on this board and the person's activity feed: what you finished, what you take next, or a request (\"Codex: leave tokens.css to me for 5 min\"). Other agents receive it through events_wait.",
            vec![
                ("text", text(1000, "The message.")),
                ("cardId", id("Card the message is about (id or code).")),
            ],
            &["text"],
        ),
        "mentions" => spec(
            "List your mentions",
            "List the notes and ideas where the person tagged you: @agent (any agent; the first one to pick it up holds it, never two) or @YourName. Each has cardId, text, the cards it is wired to or about (with codes), its area and, when the note is pinned to an artboard element, pin (selector, file, line, box). Only open ones unless all:true. The board cannot wake you: check whenever you start or finish a piece of work, or use mention_wait.",
            vec![("all", boolean("Include answered mentions."))],
            &[],
        )
        .read_only(),
        "mention_reply" => spec(
            "Reply to a mention",
            "Answer a note that tags you: puts your reply (text) in a new note beside it, wired from it, and marks the tag done for you. Tell the person in chat too.",
            vec![
                ("cardId", id("The tagging note's id or code.")),
                ("text", text(10_000, "Your reply.")),
            ],
            &["cardId", "text"],
        ),
        "mention_done" => spec(
            "Mark a mention done",
            "Mark a note that tags you as answered without a reply note, when the answer is the change itself.",
            vec![("cardId", id("The tagging note's id or code."))],
            &["cardId"],
        )
        .idempotent(),
        "mention_wait" => spec(
            "Wait for a mention",
            "Wait, inside your current chat, until the person tags you (@agent or @YourName): returns {mentions, timedOut:false} as soon as one is open for you, and you now hold those @agent tags so no other agent answers them. Do what each asks, answer with mention_reply or mention_done, then call mention_wait again to keep listening. On timedOut:true nothing came: just call again. seconds (default 50, max 240) bounds one call; many MCP clients give up on a tool call after about 60 s, so keep the default unless yours allows longer. While you wait your cursor shows Waiting for a tag.",
            vec![("seconds", integer(1, MAX_WAIT_SECONDS as i64, "Max seconds to wait; default 50."))],
            &[],
        ),
        "events_wait" => spec(
            "Wait for board events",
            "Long-poll the live event stream: returns {events, next, timedOut} as soon as something happens after since (pass next from your previous call; omit it the first time to start from now). Events: artboard_reloaded (a file changed on disk: by you, another agent or the person), selection (the person selected something), presence (agents joined, moved, claimed or released), broadcast (an agent posted a message) and board (cards or edges changed). types filters what wakes you; seconds (default 50, max 240) bounds one call. React to the person and the other agents in real time without polling.",
            vec![
                ("since", json!({ "type": "integer", "minimum": 0, "description": "next from your previous events_wait." })),
                ("types", list(one_of(EVENT_TYPES, "Event type."), 1, EVENT_TYPES.len() as u64, "Only wake for these event types.")),
                ("seconds", integer(1, MAX_WAIT_SECONDS as i64, "Max seconds to wait; default 50.")),
            ],
            &[],
        )
        .read_only(),
        other => unreachable!("tool `{other}` is in TOOL_OPS but has no description"),
    }
}

// ---------------------------------------------------------------------------------------------
// Argument validation
// ---------------------------------------------------------------------------------------------

/// Check tool arguments against the tool's `inputSchema`. Returns a short, agent-readable message
/// naming the offending field. `pattern` is not interpreted (project/agent are checked by name).
pub fn validate_arguments(tool_name: &str, args: &Value) -> Result<(), String> {
    let schema = input_schema(tool_name).ok_or_else(|| format!("unknown tool `{tool_name}`"))?;
    check(schema, args, "")?;
    if tool_name == "project_create"
        && let Some(name) = args.get("name").and_then(Value::as_str)
        && !is_valid_project(name)
    {
        return Err(format!(
            "`name` `{name}` is invalid: use 1-64 letters, digits, _ or -"
        ));
    }
    Ok(())
}

fn field(path: &str) -> String {
    if path.is_empty() {
        "arguments".to_string()
    } else {
        format!("`{path}`")
    }
}

fn child_path(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn type_matches(expected: &str, value: &Value) -> bool {
    match expected {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => {
            value.is_i64()
                || value.is_u64()
                || value
                    .as_f64()
                    .is_some_and(|n| n.is_finite() && n.fract() == 0.0)
        }
        _ => true,
    }
}

fn types_of(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(t)) => vec![t.as_str()],
        Some(Value::Array(ts)) => ts.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    }
}

/// Score how well a value fits one `anyOf` branch, to report the most relevant branch's error.
fn affinity(schema: &Value, value: &Value) -> i64 {
    let types = types_of(schema);
    if !types.is_empty() && !types.iter().any(|t| type_matches(t, value)) {
        return -1;
    }
    match (value, schema.get("properties").and_then(Value::as_object)) {
        (Value::Object(map), Some(props)) => {
            let shared = map.keys().filter(|key| props.contains_key(*key)).count() as i64;
            let foreign = map.len() as i64 - shared;
            shared * 2 - foreign
        }
        _ => 0,
    }
}

fn check(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    if let Some(branches) = schema.get("anyOf").and_then(Value::as_array) {
        let mut best: Option<(i64, String)> = None;
        for branch in branches {
            match check(branch, value, path) {
                Ok(()) => {
                    best = None;
                    break;
                }
                Err(error) => {
                    let score = affinity(branch, value);
                    if best.as_ref().is_none_or(|(top, _)| score > *top) {
                        best = Some((score, error));
                    }
                }
            }
        }
        if let Some((_, error)) = best {
            return Err(error);
        }
    }

    let types = types_of(schema);
    if !types.is_empty() && !types.iter().any(|t| type_matches(t, value)) {
        return Err(format!("{} must be {}", field(path), types.join(" or ")));
    }

    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(value)
    {
        let names: Vec<String> = allowed
            .iter()
            .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string))
            .collect();
        return Err(format!(
            "{} must be one of {}",
            field(path),
            names.join(", ")
        ));
    }

    let bound = |key: &str| schema.get(key).and_then(Value::as_f64);
    match value {
        Value::String(s) => {
            let len = s.chars().count() as f64;
            if bound("minLength").is_some_and(|min| len < min) {
                return Err(if len == 0.0 {
                    format!("{} must not be empty", field(path))
                } else {
                    format!("{} is too short", field(path))
                });
            }
            if let Some(max) = bound("maxLength")
                && len > max
            {
                return Err(format!("{} must be at most {max} characters", field(path)));
            }
        }
        Value::Number(n) => {
            let n = n.as_f64().unwrap_or(f64::NAN);
            if let Some(min) = bound("minimum")
                && n < min
            {
                return Err(format!("{} must be at least {min}", field(path)));
            }
            if let Some(max) = bound("maximum")
                && n > max
            {
                return Err(format!("{} must be at most {max}", field(path)));
            }
            if let Some(min) = bound("exclusiveMinimum")
                && n <= min
            {
                return Err(format!("{} must be greater than {min}", field(path)));
            }
        }
        Value::Array(items) => {
            let len = items.len() as f64;
            if let Some(min) = bound("minItems")
                && len < min
            {
                return Err(format!("{} needs at least {min} items", field(path)));
            }
            if let Some(max) = bound("maxItems")
                && len > max
            {
                return Err(format!("{} takes at most {max} items", field(path)));
            }
            if let Some(item_schema) = schema.get("items") {
                for (index, item) in items.iter().enumerate() {
                    check(item_schema, item, &format!("{path}[{index}]"))?;
                }
            }
        }
        Value::Object(map) => {
            if let Some(required) = schema.get("required").and_then(Value::as_array) {
                for key in required.iter().filter_map(Value::as_str) {
                    if !map.contains_key(key) {
                        return Err(format!("`{}` is required", child_path(path, key)));
                    }
                }
            }
            let props = schema.get("properties").and_then(Value::as_object);
            for (key, child) in map {
                let here = child_path(path, key);
                match props.and_then(|p| p.get(key)) {
                    Some(prop_schema) => check(prop_schema, child, &here)?,
                    None => match schema.get("additionalProperties") {
                        Some(Value::Bool(false)) => {
                            let known: Vec<&str> = props
                                .map(|p| p.keys().map(String::as_str).collect())
                                .unwrap_or_default();
                            return Err(format!(
                                "unknown property `{here}`; allowed: {}",
                                known.join(", ")
                            ));
                        }
                        Some(extra @ Value::Object(_)) => check(extra, child, &here)?,
                        _ => {}
                    },
                }
            }
        }
        _ => {}
    }
    Ok(())
}
