use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 2D point in world or screen space.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// Axis-aligned rectangle in world or artboard space.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> f64 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }

    pub fn center(&self) -> Point {
        Point::new(self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.x <= self.right() && p.y >= self.y && p.y <= self.bottom()
    }
}

/// Infinite canvas camera transform: screen = world * z + (x, y).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Camera {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            x: 64.0,
            y: 64.0,
            z: 0.45,
        }
    }
}

/// Card types supported by the pure HTML/SVG/Asset spatial canvas (no video/live-browser baggage).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CardKind {
    /// Live source-backed HTML/CSS/SVG artboard (slide, screen, brandbook page).
    Artboard,
    /// Static raster or SVG image asset card (PNG, WebP, JPG, SVG).
    Image,
    /// Plain note card (supports `@agent` / `@Name` mentions).
    Note,
    /// Sticky idea card (supports `@agent` / `@Name` mentions).
    Idea,
    /// Geometric whiteboard figure (`rect`, `ellipse`, `triangle`, `diamond`, `star`, `line`, `arrow`).
    Shape,
    /// Freehand pen/marker ink stroke.
    Ink,
    /// Bare text on the board, with no card behind it. The card is as tall as its lines, so
    /// its height sets the type size: resizing the card scales the text.
    Text,
    /// Named spatial grouping container that auto-grows to hold placed cards.
    Area,
}

impl CardKind {
    pub fn is_floating(self) -> bool {
        matches!(self, Self::Ink | Self::Shape | Self::Text | Self::Area)
    }

    /// Kinds drawn in the card's `color`, which can therefore be recoloured.
    pub fn has_ink_color(self) -> bool {
        matches!(self, Self::Ink | Self::Shape | Self::Text)
    }

    pub fn is_tagged(self) -> bool {
        matches!(self, Self::Note | Self::Idea)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InkColor {
    Ink,
    Red,
    Blue,
    Green,
    Yellow,
}

impl Default for InkColor {
    fn default() -> Self {
        Self::Ink
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InkStyle {
    Pen,
    Marker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Figure {
    Rect,
    Ellipse,
    Triangle,
    Diamond,
    Star,
    Line,
    Arrow,
}

/// UTF-8 byte range inside a source HTML/CSS file for lossless surgical writeback.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ByteSpan {
    pub start: usize,
    pub end: usize,
}

impl ByteSpan {
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    pub const fn len(&self) -> usize {
        self.end.saturating_sub(self.start)
    }

    pub const fn is_empty(&self) -> bool {
        self.start >= self.end
    }
}

/// Pin linking a note/mention directly to a DOM element inside an HTML artboard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElementPin {
    pub artboard_id: String,
    pub file: String,
    pub selector: String,
    pub tag: String,
    pub line: usize,
    pub byte_span: ByteSpan,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_span: Option<ByteSpan>,
    /// Element bounding box in artboard viewport pixels.
    pub rect: Rect,
}

/// A single item on the infinite canvas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Card {
    pub id: String,
    pub kind: CardKind,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Short reference code on the card face (`1A`, `1B`, `2A`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// Group UUID for sheets placed together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Source HTML path on disk (absolute or workspace-relative) for `CardKind::Artboard`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html_path: Option<String>,
    /// Artboard design viewport `[width, height]` in CSS px (default `[1920, 1080]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<[u32; 2]>,
    /// Optional slide / presentation sequence order (1-based).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<u32>,
    /// Image asset path or URL for `CardKind::Image`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Content SHA-256 revision for artboard cache invalidation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Agents that have already answered a `@Name` tag in this note/idea.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answered: Vec<String>,
    /// Agent that claimed an `@agent` wildcard tag so two agents never duplicate work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picked: Option<String>,
    /// Optional pin targeting a specific DOM element inside an artboard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<ElementPin>,
    /// Freehand ink polyline `[x0, y0, x1, y1, ...]` relative to `(x, y)` or line/arrow endpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ink: Option<InkStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<InkColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub figure: Option<Figure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<bool>,
    /// Last agent name that created or edited this card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<String>,
}

impl Card {
    pub fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, self.w, self.h)
    }

    pub fn viewport_or_default(&self) -> [u32; 2] {
        self.viewport.unwrap_or([1920, 1080])
    }
}

/// Partial update patch for an existing card.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CardUpdate {
    pub id: String,
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
    #[serde(default)]
    pub w: Option<f64>,
    #[serde(default)]
    pub h: Option<f64>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub html_path: Option<String>,
    #[serde(default)]
    pub viewport: Option<[u32; 2]>,
    #[serde(default)]
    pub order: Option<u32>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub pin: Option<ElementPin>,
    #[serde(default)]
    pub color: Option<InkColor>,
    #[serde(default)]
    pub fill: Option<bool>,
    #[serde(default)]
    pub points: Option<Vec<f64>>,
}

/// Directed arrow / wire connecting two cards.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Edge {
    pub id: String,
    pub from: String,
    pub to: String,
}

/// Complete board state persisted atomically to `board.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Board {
    #[serde(default)]
    pub cards: Vec<Card>,
    #[serde(default)]
    pub edges: Vec<Edge>,
    /// `htmlPath` values of artboard cards explicitly removed from the board.
    /// [`Board::sync_artboards`] skips these paths so removed cards do not reappear on
    /// workspace rescan or server restart; explicitly opening, adding, repointing, or
    /// restoring an artboard clears its exclusion.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        rename = "excludedArtboards"
    )]
    pub excluded_artboards: Vec<String>,
}

/// Computed summary of a named spatial `Area` and the cards whose centers sit inside it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AreaInfo {
    pub id: String,
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub cards: Vec<String>,
}

/// Referenced target card for a `@agent` mention.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MentionTarget {
    pub id: String,
    pub kind: CardKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// Open or answered `@agent` / `@Name` mention extracted from board notes/ideas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mention {
    pub card_id: String,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub text: String,
    pub done: bool,
    #[serde(default)]
    pub about: Vec<MentionTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picked_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<ElementPin>,
}

/// Live activity status for a connected local agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Idle,
    Inspecting,
    Editing,
    Rendering,
    WaitingForTag,
}

impl Default for AgentStatus {
    fn default() -> Self {
        Self::Idle
    }
}

/// Real-time local presence state for one connected agent (visible on the canvas & to peer agents).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPresence {
    pub name: String,
    /// Deterministic hex color (`#3b82f6`, etc.) assigned per agent name.
    pub color: String,
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Point>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub last_seen_ms: u64,
}

/// Advisory soft-claim lease held by an agent on an artboard/card/area so parallel agents don't stomp each other.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Claim {
    pub target_id: String,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub expires_at_ms: u64,
}

/// Real-time snapshot of what the human currently has selected in the native Metal canvas.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HumanSelection {
    #[serde(default)]
    pub card_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_artboard_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<ElementPin>,
    pub updated_at_ms: u64,
}

/// Short agent-to-agent broadcast message on the shared workspace feed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMessage {
    pub id: String,
    pub agent: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_id: Option<String>,
    pub timestamp_ms: u64,
}

/// Real-time collaboration event streamed over SSE (`/api/events`) and to the native UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BoardEvent {
    Board {
        project: String,
        board: Board,
        areas: Vec<AreaInfo>,
    },
    ArtboardReloaded {
        project: String,
        card_id: String,
        html_path: String,
        revision: String,
    },
    Presence {
        project: String,
        agents: Vec<AgentPresence>,
        claims: Vec<Claim>,
    },
    Selection {
        project: String,
        selection: HumanSelection,
    },
    Broadcast {
        project: String,
        message: AgentMessage,
    },
    Ping {
        timestamp_ms: u64,
    },
}

/// Common screen presets plus 16:9 presentation slides.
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

/// Visual/editing summary of a DOM element inside an artboard, returned by `inspect` and `hit_test`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElementHit {
    pub node_id: usize,
    pub tag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_attr: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub classes: Vec<String>,
    pub selector: String,
    /// Bounding box in artboard CSS pixels.
    pub rect: Rect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Opening-to-closing byte span in source HTML.
    pub byte_span: ByteSpan,
    /// Opening tag's `>` position or inner text byte span for surgical text patching.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_span: Option<ByteSpan>,
    /// Existing `style="..."` attribute span (value range inside quotes) if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_attr_span: Option<ByteSpan>,
    /// Byte offset right before the opening tag's closing `>` or `/>` for inserting `style="..."`.
    pub open_tag_insert_pos: usize,
    /// 1-based line number in source HTML.
    pub line: usize,
    /// Computed style summary for inspector HUD & agents.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub styles: BTreeMap<String, String>,
    pub editable_text: bool,
}

// ---------------------------------------------------------------------------
// Board operation inputs / outputs and the crate error type.
// ---------------------------------------------------------------------------

/// Every error a board operation can return. Messages are phrased for the agent or person who
/// asked, so the server can pass them through verbatim.
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("Invalid project name {0:?}: use only letters, digits, `_` and `-`")]
    InvalidName(String),
    #[error("No card with the code, id or file name {name} on this board. {known}")]
    CardNotFound { name: String, known: String },
    #[error("No area named {name} on this board. {known}")]
    AreaNotFound { name: String, known: String },
    #[error("No arrow with the id {0} on this board")]
    EdgeNotFound(String),
    #[error("Cannot connect a card to itself")]
    SelfLoop,
    #[error("{0}")]
    InvalidEdge(String),
    #[error("{0}")]
    InvalidInput(String),
    #[error("{0}")]
    Mention(String),
    #[error("{target_id} is claimed by {agent} until {expires_at_ms}")]
    ClaimHeld {
        target_id: String,
        agent: String,
        expires_at_ms: u64,
    },
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// An I/O error on a known file or folder, so the message can name it.
    #[error("I/O error at {}: {source}", path.display())]
    IoAt {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Invalid board JSON: {0}")]
    Json(#[from] serde_json::Error),
}

/// Input for `card.add`: the card's own fields plus where it should go.
///
/// Placement rules:
/// - `after`: the card lands to the right of that card (stacking under earlier answers) and is
///   wired from it.
/// - `in_area` (`"in"` on the wire): the card lands inside that area, which grows to fit.
/// - `x`/`y` with `exact` (or a floating kind): the card stays exactly where it was put.
/// - `x`/`y` alone: the card slides down from that point until it is clear.
/// - nothing: the card flows into the first free slot from the top-left of the board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CardAddInput {
    pub kind: CardKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<[u32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<ElementPin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ink: Option<InkStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<InkColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub figure: Option<Figure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<bool>,
    /// Keep `x`/`y` exactly as given instead of sliding clear of other cards.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exact: bool,
    /// Area (id or name) to place the card inside; the area grows to make room.
    #[serde(default, rename = "in", skip_serializing_if = "Option::is_none")]
    pub in_area: Option<String>,
    /// Card (id or code) this card answers or follows; it lands beside it, wired from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

impl CardAddInput {
    /// A bare input of the given kind; every other field unset.
    pub fn new(kind: CardKind) -> Self {
        Self {
            kind,
            x: None,
            y: None,
            w: None,
            h: None,
            title: None,
            text: None,
            code: None,
            group: None,
            html_path: None,
            viewport: None,
            order: None,
            image: None,
            revision: None,
            pin: None,
            points: None,
            ink: None,
            color: None,
            figure: None,
            fill: None,
            exact: false,
            in_area: None,
            after: None,
        }
    }

    pub fn at(mut self, x: f64, y: f64) -> Self {
        self.x = Some(x);
        self.y = Some(y);
        self
    }

    pub fn sized(mut self, w: f64, h: f64) -> Self {
        self.w = Some(w);
        self.h = Some(h);
        self
    }

    pub fn exact(mut self) -> Self {
        self.exact = true;
        self
    }

    pub fn titled(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }

    pub fn in_area(mut self, area: impl Into<String>) -> Self {
        self.in_area = Some(area.into());
        self
    }

    pub fn after(mut self, card: impl Into<String>) -> Self {
        self.after = Some(card.into());
        self
    }
}

/// One item of an agent sketch (`draw`): a labelled shape, a note, or an arrow between two
/// items (by `ref`) or existing cards (by id or code). Positions are relative to the sketch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DrawItem {
    Shape {
        shape: Figure,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        x: f64,
        y: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        w: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        h: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<InkColor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<bool>,
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
    },
    Note {
        note: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        x: f64,
        y: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        w: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        h: Option<f64>,
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
    },
    Arrow {
        arrow: [String; 2],
    },
}

/// Input for `draw`: a whole sketch placed in one call.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DrawInput {
    /// Wrap the sketch in a new area with this name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// Draw inside this existing area (id or name); it grows to fit.
    #[serde(default, rename = "in", skip_serializing_if = "Option::is_none")]
    pub in_area: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(default)]
    pub items: Vec<DrawItem>,
}

/// What a `draw` call put on the board: the cards (section area first, when made) and arrows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DrawResult {
    pub cards: Vec<Card>,
    pub edges: Vec<Edge>,
}

/// One `.html` artboard file found on disk, to be mirrored as a `CardKind::Artboard` card.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtboardEntry {
    pub html_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<[u32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<u32>,
}

impl ArtboardEntry {
    pub fn new(html_path: impl Into<String>) -> Self {
        Self {
            html_path: html_path.into(),
            ..Self::default()
        }
    }
}

impl Board {
    pub fn card(&self, id: &str) -> Option<&Card> {
        self.cards.iter().find(|card| card.id == id)
    }

    pub fn card_mut(&mut self, id: &str) -> Option<&mut Card> {
        self.cards.iter_mut().find(|card| card.id == id)
    }

    pub fn edge(&self, id: &str) -> Option<&Edge> {
        self.edges.iter().find(|edge| edge.id == id)
    }

    /// Whether `html_path` was explicitly removed from the board and should be skipped by
    /// workspace auto-sync.
    pub fn is_artboard_excluded(&self, html_path: &str) -> bool {
        self.excluded_artboards.iter().any(|path| path == html_path)
    }

    pub(crate) fn exclude_artboard(&mut self, html_path: &str) {
        if !self.is_artboard_excluded(html_path) {
            self.excluded_artboards.push(html_path.to_owned());
        }
    }

    pub(crate) fn include_artboard(&mut self, html_path: &str) {
        self.excluded_artboards.retain(|path| path != html_path);
    }
}

impl Card {
    /// A card of `kind` with a fresh UUID at the given rectangle; every optional field unset.
    pub fn new(kind: CardKind, rect: Rect) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            kind,
            x: rect.x,
            y: rect.y,
            w: rect.w,
            h: rect.h,
            title: None,
            text: None,
            code: None,
            group: None,
            html_path: None,
            viewport: None,
            order: None,
            image: None,
            revision: None,
            answered: Vec::new(),
            picked: None,
            pin: None,
            points: None,
            ink: None,
            color: None,
            figure: None,
            fill: None,
            updated_by: None,
        }
    }
}

impl Edge {
    /// A new edge with a fresh UUID.
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            from: from.into(),
            to: to.into(),
        }
    }
}
