//! The infinite-canvas scene painter.
//!
//! [`draw_canvas_scene`] paints one whole frame onto any `&skia_safe::Canvas` (the Metal GPU
//! surface, a raster surface for tests and screenshots, a PDF page) from a borrowed
//! [`SceneState`]. It never touches disk, Blitz or the network: artboards arrive already
//! compiled to `SkPicture`s (plus optional cached raster images for zoomed-out blits), so a
//! frame is pure, allocation-light and cheap enough for 120fps.
//!
//! Layers, bottom to top: background + adaptive dot grid, areas, filled backdrop shapes,
//! wires, artboards (shadow, frame, picture, agent glow, title headers), image cards, notes
//! and ideas, shapes, ink, then [`crate::overlays`] (selection, edit-mode DOM boxes, inline
//! text editor, agent cursors) and finally the screen-space [`crate::hud`].

use std::collections::HashMap;
use std::f32::consts::PI;

use canvas_html::InlineTextEditor;
use canvas_model::geometry::{
    WirePath, WireSegment, arrow, arrow_to_point, clamp_zoom, intersects, wire,
};
use canvas_model::mentions::{ANYONE, TAG_PATTERN, is_answered, same};
use canvas_model::presence::agent_color;
use canvas_model::store::AREA_TAB;
use canvas_model::types::{
    AgentMessage, AgentPresence, AgentStatus, Board, Camera, Card, CardKind, Claim, ElementHit,
    Figure, InkColor, InkStyle, Point, Rect,
};
use skia_safe::canvas::{PointMode, SrcRectConstraint};
use skia_safe::paint::{Cap, Join, Style};
use skia_safe::{
    BlurStyle, Canvas, ClipOp, Color4f, FilterMode, Font, Image, MaskFilter, Matrix, MipmapMode,
    Paint, Path, PathBuilder, PathEffect, Picture, RRect, SamplingOptions, TileMode,
};

use crate::hud::{self, HudHitTarget};
use crate::note_text::{
    NOTE_PAD, NOTE_TEXT_SIZE, NOTE_TITLE_GAP, NOTE_TITLE_SIZE, NoteEdit, NoteTextLayout,
};
use crate::overlays;
use crate::theme::{Theme, ink_skia_color, make_mono_font, make_ui_font, try_parse_hex_color};

/// Skia's rectangle, to keep it apart from the model's `f64` [`Rect`].
pub(crate) type SkRect = skia_safe::Rect;
/// Skia's point, to keep it apart from the model's `f64` [`Point`].
pub(crate) type SkPoint = skia_safe::Point;

/// World-space spacing of the finest regular dot-grid level at 100% zoom.
pub const GRID_STEP: f64 = 24.0;
/// Gap between a card edge and the wires/arrows that touch it.
pub const WIRE_GAP: f64 = 6.0;

// ---------------------------------------------------------------------------
// Public scene types
// ---------------------------------------------------------------------------

/// The board tool the human has armed; the floating toolbar highlights it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActiveTool {
    #[default]
    Select,
    Hand,
    Area,
    Note,
    Idea,
    Text,
    Connect,
    Pen,
    Marker,
    Eraser,
    Shape,
}

impl ActiveTool {
    /// Every tool, in toolbar order.
    pub const ALL: [ActiveTool; 11] = [
        Self::Select,
        Self::Hand,
        Self::Area,
        Self::Note,
        Self::Idea,
        Self::Text,
        Self::Connect,
        Self::Pen,
        Self::Marker,
        Self::Eraser,
        Self::Shape,
    ];

    /// Human-readable name (tooltips, accessibility).
    pub fn label(self) -> &'static str {
        match self {
            Self::Select => "Select",
            Self::Hand => "Hand",
            Self::Area => "Area",
            Self::Note => "Note",
            Self::Idea => "Idea",
            Self::Text => "Text",
            Self::Connect => "Connect",
            Self::Pen => "Pen",
            Self::Marker => "Marker",
            Self::Eraser => "Eraser",
            Self::Shape => "Shape",
        }
    }

    /// Single-key shortcut shown on the toolbar button.
    pub fn shortcut(self) -> char {
        match self {
            Self::Select => 'V',
            Self::Hand => 'H',
            Self::Area => 'A',
            Self::Note => 'N',
            Self::Idea => 'I',
            Self::Text => 'T',
            Self::Connect => 'C',
            Self::Pen => 'P',
            Self::Marker => 'M',
            Self::Eraser => 'E',
            Self::Shape => 'S',
        }
    }

    /// The tool bound to a (case-insensitive) shortcut key.
    pub fn from_shortcut(key: char) -> Option<Self> {
        let key = key.to_ascii_uppercase();
        Self::ALL.into_iter().find(|tool| tool.shortcut() == key)
    }

    /// HUD hit-target id of this tool's toolbar button (`tool:select`, `tool:pen`, ...).
    pub fn hit_id(self) -> &'static str {
        match self {
            Self::Select => "tool:select",
            Self::Hand => "tool:hand",
            Self::Area => "tool:area",
            Self::Note => "tool:note",
            Self::Idea => "tool:idea",
            Self::Text => "tool:text",
            Self::Connect => "tool:connect",
            Self::Pen => "tool:pen",
            Self::Marker => "tool:marker",
            Self::Eraser => "tool:eraser",
            Self::Shape => "tool:shape",
        }
    }

    /// The tool whose toolbar button has hit-target id `id`.
    pub fn from_hit_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.hit_id() == id)
    }
}

/// What the menu under the board's name shows: where the open board is saved, and the other
/// boards this machine has opened.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardsMenu {
    /// The open board's folder, written the way a person would (`~/Documents/deck`).
    pub folder: String,
    /// Where agents reach this window (`http://127.0.0.1:4318`).
    pub server: String,
    /// The other boards, the most recently opened first.
    pub others: Vec<BoardsMenuRow>,
    /// How many more boards there are than `others` lists.
    pub more: usize,
}

/// One of the other boards in a [`BoardsMenu`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardsMenuRow {
    pub name: String,
    pub folder: String,
    /// `58 artboards · opened 2 hours ago`.
    pub detail: String,
}

/// Everything one frame needs, borrowed from the app. Building it is free; drawing it is pure.
pub struct SceneState<'a> {
    pub board: &'a Board,
    pub camera: Camera,
    /// Logical (CSS px) window size; apply any device-pixel ratio to the canvas beforehand.
    pub viewport: (f32, f32),
    pub theme: &'a Theme,
    pub tool: ActiveTool,
    pub selected_cards: &'a [String],
    pub hovered_card: Option<&'a str>,
    /// The artboard open in Artboard Edit mode, if any.
    pub active_artboard_id: Option<&'a str>,
    pub hovered_element: Option<&'a ElementHit>,
    pub selected_element: Option<&'a ElementHit>,
    pub inline_editor: Option<&'a InlineTextEditor>,
    /// The note or sticky being typed into, drawn with its caret and selection.
    pub note_edit: Option<NoteEdit<'a>>,
    /// World-space drag-selection box.
    pub marquee: Option<Rect>,
    /// A connection being dragged: source card id and the world point under the pointer.
    pub draft_wire: Option<(String, Point)>,
    /// The freehand stroke being drawn, in world coordinates.
    pub draft_ink: Option<&'a [Point]>,
    /// The shape being dragged out: its figure and the world points the drag began and is at.
    pub draft_shape: Option<(Figure, Point, Point)>,
    /// The colour the active drawing tool draws with, and the figure the Shape tool makes;
    /// shown in the tool options and used for the strokes and shapes in progress.
    pub ink_color: InkColor,
    pub shape_figure: Figure,
    pub agents: &'a [AgentPresence],
    pub claims: &'a [Claim],
    pub broadcasts: &'a [AgentMessage],
    /// Compiled artboard display lists keyed by `card.id`, recorded at the artboard's CSS
    /// viewport size (`card.viewport_or_default()`).
    pub artboard_pictures: &'a HashMap<String, Picture>,
    /// Optional cached raster snapshots of artboards keyed by `card.id`, blitted instead of the
    /// picture whenever they are at least as sharp as the artboard appears on screen.
    pub artboard_images: &'a HashMap<String, Image>,
    /// Sharper images of the on-screen part of artboards zoomed in past their largest
    /// texture, drawn over the blit. `Some` (even when empty) says the caller paints sharp
    /// images in the background, so an artboard that has any image is never replayed as
    /// vectors on this thread; with `None` a settled camera replays the ones drawn larger
    /// than their image.
    pub artboard_details: Option<&'a HashMap<String, crate::textures::ArtboardDetail>>,
    /// Decoded images for `CardKind::Image` cards keyed by `card.id`.
    pub card_images: &'a HashMap<String, Image>,
    pub project_name: &'a str,
    pub fps: f32,
    pub status_toast: Option<&'a str>,
    /// True while the user is actively panning, zooming, or flinging the camera. Prefer blitting
    /// cached mipmapped GPU artboard textures (1 quad per slide) and skipping huge off-screen outer
    /// card blurs; once the camera settles, the full vector `SkPicture` is drawn at full sharpness.
    pub fast_camera: bool,
    /// True while the PDF export compression popover anchored below the `PDF` button is open.
    pub pdf_menu_open: bool,
    /// When `pdf_menu_open` and a subset of artboards is selected (or one is being edited),
    /// exports only the selected artboard(s) instead of the entire deck.
    pub pdf_selected_only: bool,
    /// The board menu under the project pill, while it is open.
    pub boards_menu: Option<&'a BoardsMenu>,
}

impl<'a> SceneState<'a> {
    /// The card open in Artboard Edit mode.
    pub fn active_artboard(&self) -> Option<&'a Card> {
        let id = self.active_artboard_id?;
        self.board.card(id)
    }

    /// Whether `id` is among the selected cards.
    pub fn is_selected(&self, id: &str) -> bool {
        self.selected_cards.iter().any(|s| s == id)
    }

    /// Number of `CardKind::Artboard` cards on the board.
    pub fn artboard_count(&self) -> usize {
        self.board
            .cards
            .iter()
            .filter(|c| c.kind == CardKind::Artboard)
            .count()
    }

    /// The camera actually used for drawing: zoom clamped to `MIN_ZOOM..=MAX_ZOOM` and
    /// non-finite offsets replaced by 0.
    pub fn effective_camera(&self) -> Camera {
        sanitize_camera(self.camera)
    }

    /// The claim on `target_id`, if an agent holds one.
    pub fn claim_on(&self, target_id: &str) -> Option<&'a Claim> {
        self.claims.iter().find(|c| c.target_id == target_id)
    }

    /// Badge color of an agent: its live presence color, else its deterministic palette color.
    pub fn agent_color_of(&self, name: &str) -> Color4f {
        self.agents
            .iter()
            .find(|a| same(&a.name, name))
            .and_then(|a| try_parse_hex_color(&a.color))
            .or_else(|| try_parse_hex_color(&agent_color(name)))
            .map_or_else(|| c4(self.theme.accent), c4)
    }
}

/// Paints a whole frame: background, dot grid, every visible card in z-order, world overlays
/// and the HUD. Returns the HUD hit targets for this exact frame (toolbar buttons, zoom, PDF,
/// theme toggle, minimap, avatars, inspector actions) so the app can hit-test clicks.
pub fn draw_canvas_scene(canvas: &Canvas, state: &SceneState<'_>) -> Vec<HudHitTarget> {
    let theme = state.theme;
    let cam = state.effective_camera();
    let z = cam.z as f32;

    canvas.save();
    canvas.clear(c4(theme.canvas_bg));
    draw_dot_grid(canvas, theme, cam, state.viewport);

    canvas.save();
    canvas.translate((cam.x as f32, cam.y as f32));
    canvas.scale((z, z));

    let frame = Frame {
        canvas,
        state,
        theme,
        cam,
        z,
        px: 1.0 / z,
        view: visible_world_rect(cam, state.viewport),
        dark: is_dark(theme),
        by_id: state
            .board
            .cards
            .iter()
            .map(|c| (c.id.as_str(), c))
            .collect(),
    };
    frame.draw_world();

    overlays::draw_world_overlays(canvas, state);
    canvas.restore();

    let targets = hud::draw_hud(canvas, state);
    canvas.restore();
    targets
}

/// The world rectangle currently on screen.
pub fn visible_world_rect(camera: Camera, viewport: (f32, f32)) -> Rect {
    let cam = sanitize_camera(camera);
    Rect::new(
        -cam.x / cam.z,
        -cam.y / cam.z,
        f64::from(viewport.0.max(0.0)) / cam.z,
        f64::from(viewport.1.max(0.0)) / cam.z,
    )
}

/// World point to screen point.
pub fn world_to_screen(camera: Camera, p: Point) -> Point {
    let cam = sanitize_camera(camera);
    Point::new(p.x * cam.z + cam.x, p.y * cam.z + cam.y)
}

/// World rectangle to screen rectangle.
pub fn world_to_screen_rect(camera: Camera, r: Rect) -> Rect {
    let cam = sanitize_camera(camera);
    Rect::new(
        r.x * cam.z + cam.x,
        r.y * cam.z + cam.y,
        r.w * cam.z,
        r.h * cam.z,
    )
}

/// Short lowercase word for an agent's activity (`editing`, `waiting`, ...).
pub fn status_label(status: AgentStatus) -> &'static str {
    match status {
        AgentStatus::Idle => "idle",
        AgentStatus::Inspecting => "inspecting",
        AgentStatus::Editing => "editing",
        AgentStatus::Rendering => "rendering",
        AgentStatus::WaitingForTag => "waiting",
    }
}

/// The name shown over an artboard: its title, else its HTML file stem, else `Untitled`.
pub fn artboard_title(card: &Card) -> String {
    if let Some(title) = card
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        return title.to_string();
    }
    card.html_path
        .as_deref()
        .or(card.image.as_deref())
        .and_then(|p| std::path::Path::new(p).file_stem())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Untitled".to_string())
}

// ---------------------------------------------------------------------------
// Frame painter
// ---------------------------------------------------------------------------

struct Frame<'s, 'a> {
    canvas: &'s Canvas,
    state: &'s SceneState<'a>,
    theme: &'a Theme,
    cam: Camera,
    z: f32,
    /// One screen pixel in world units.
    px: f32,
    view: Rect,
    dark: bool,
    by_id: HashMap<&'a str, &'a Card>,
}

impl<'a> Frame<'_, 'a> {
    fn draw_world(&self) {
        let cards = &self.state.board.cards;
        let visible: Vec<&'a Card> = cards.iter().filter(|c| self.is_visible(c)).collect();

        for card in visible.iter().filter(|c| c.kind == CardKind::Area) {
            self.draw_area(card);
        }
        for card in visible
            .iter()
            .filter(|c| c.kind == CardKind::Shape && c.fill == Some(true))
        {
            self.draw_shape(card);
        }
        self.draw_edges();
        let artboards: Vec<&&Card> = visible
            .iter()
            .filter(|c| c.kind == CardKind::Artboard)
            .collect();
        for card in &artboards {
            self.draw_artboard(card);
        }
        if !artboards.is_empty() {
            screen_space(self.canvas, self.cam, |canvas| {
                for card in &artboards {
                    self.draw_artboard_header(canvas, card);
                }
            });
        }
        for card in visible.iter().filter(|c| c.kind == CardKind::Image) {
            self.draw_image_card(card);
        }
        for card in visible.iter().filter(|c| c.kind.is_tagged()) {
            self.draw_note(card);
        }
        for card in visible
            .iter()
            .filter(|c| c.kind == CardKind::Shape && c.fill != Some(true))
        {
            self.draw_shape(card);
        }
        for card in visible.iter().filter(|c| c.kind == CardKind::Text) {
            self.draw_text_card(card);
        }
        for card in visible.iter().filter(|c| c.kind == CardKind::Ink) {
            self.draw_ink_card(card);
        }
        self.draw_draft_shape();
        self.draw_draft_ink();
    }

    /// Frustum culling: is the card (plus room for its header, tab, caption and shadow)
    /// anywhere on screen?
    fn is_visible(&self, card: &Card) -> bool {
        if !(card.x.is_finite() && card.y.is_finite() && card.w.is_finite() && card.h.is_finite()) {
            return false;
        }
        let pad = 48.0 / self.cam.z;
        let lift = match card.kind {
            CardKind::Area => AREA_TAB * (0.8 / self.cam.z).max(1.0),
            _ => 0.0,
        };
        let grown = Rect::new(
            card.x - pad,
            card.y - pad - lift,
            card.w.max(0.0) + pad * 2.0,
            card.h.max(0.0) + pad * 2.0 + lift + 24.0,
        );
        intersects(grown, self.view)
    }

    /// Whether text of `size` world units would be at least `min_px` tall on screen.
    fn legible(&self, size: f32, min_px: f32) -> bool {
        size * self.z >= min_px
    }

    /// A soft drop shadow under `rr`: `blur_px` is the blur sigma in device pixels and `dy_px`
    /// the downward offset in screen pixels, so the shadow looks the same at every zoom.
    ///
    /// The blur is not recomputed per frame. A blurred rounded rectangle is the same along each
    /// edge and in each corner whatever its size, so one small pre-blurred mask per
    /// (sigma, corner radius) is stretched as a nine-patch. Asking Skia to blur the full-size
    /// shape instead costs a fresh blur for every card on every frame of a zoom.
    fn soft_shadow(&self, rr: &RRect, blur_px: f32, dy_px: f32, alpha: f32) {
        let alpha = if self.dark {
            (alpha * 2.4).min(0.6)
        } else {
            alpha
        };
        let mut shifted = *rr;
        shifted.offset((0.0, dy_px * self.px));
        let paint = fill(Color4f::new(0.0, 0.0, 0.0, alpha));
        if !draw_shadow_patch(self.canvas, &shifted, blur_px, &paint) {
            let mut p = paint;
            p.set_mask_filter(MaskFilter::blur(BlurStyle::Normal, blur_px, false));
            self.canvas.draw_rrect(shifted, &p);
        }
    }

    // -- areas --------------------------------------------------------------

    fn draw_area(&self, card: &Card) {
        let canvas = self.canvas;
        let theme = self.theme;
        let r = sk_rect(card.rect());
        let px = self.px;
        let rr = RRect::new_rect_xy(r, 14.0, 14.0);
        canvas.draw_rrect(rr, &fill(c4(theme.area_bg)));
        let mut border = stroke(c4(theme.area_border), 1.25 * px);
        border.set_path_effect(PathEffect::dash(&[6.0 * px, 5.0 * px], 0.0));
        canvas.draw_rrect(rr, &border);

        // Folder tab above the top-left corner carrying the area name. It lives in the
        // `AREA_TAB` strip at 100%, and grows when zoomed out so the name stays ~11px.
        let name = card
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or("Area");
        let k = (0.8 / self.z).clamp(1.0, 6.0);
        let font = ui_font(14.0 * k, Weight::Bold);
        let pad = 14.0 * k;
        let max_w = (r.width() - pad * 2.0).max(0.0);
        let label = ellipsize(&font, name, max_w);
        let tab_w =
            (text_width(&font, &label) + pad * 2.0).clamp((56.0 * k).min(r.width()), r.width());
        if tab_w <= 0.0 {
            return;
        }
        let tab_h = 30.0 * k;
        let tab = SkRect::from_xywh(r.left(), r.top() - tab_h, tab_w, tab_h + 1.0);
        let radius = SkPoint::new(9.0 * k, 9.0 * k);
        let radii = [
            radius,
            radius,
            SkPoint::new(0.0, 0.0),
            SkPoint::new(0.0, 0.0),
        ];
        let tab_rr = RRect::new_rect_radii(tab, &radii);
        canvas.draw_rrect(tab_rr, &fill(with_alpha(c4(theme.area_border), 0.22)));
        canvas.draw_rrect(tab_rr, &fill(with_alpha(c4(theme.area_bg), 0.9)));
        if self.legible(14.0 * k, 4.5) && !label.is_empty() {
            let base = centered_baseline(&font, tab.center_y());
            canvas.draw_str(
                &label,
                (tab.left() + pad, base),
                &font,
                &fill(c4(theme.text)),
            );
        }
    }

    // -- wires ----------------------------------------------------------------

    fn draw_edges(&self) {
        let board = self.state.board;
        let edges = &board.edges;
        let mut lanes = vec![(0.0_f64, 1_usize); edges.len()];
        let mut fans: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, edge) in edges.iter().enumerate() {
            fans.entry(edge.from.as_str()).or_default().push(i);
        }
        let target_y = |i: &usize| {
            self.by_id
                .get(edges[*i].to.as_str())
                .map_or(0.0, |c| c.y + c.h / 2.0)
        };
        for fan in fans.values_mut() {
            fan.sort_by(|a, b| target_y(a).total_cmp(&target_y(b)));
            let n = fan.len();
            for (k, &i) in fan.iter().enumerate() {
                lanes[i] = (k as f64 - (n as f64 - 1.0) / 2.0, n);
            }
        }

        let hovered = self.state.hovered_card;
        for (i, edge) in edges.iter().enumerate() {
            let (Some(from), Some(to)) = (
                self.by_id.get(edge.from.as_str()),
                self.by_id.get(edge.to.as_str()),
            ) else {
                continue;
            };
            let span = union_rect(from.rect(), to.rect());
            if !intersects(span, self.view) {
                continue;
            }
            let (lane, count) = lanes[i];
            let Some(path) = wire(from.rect(), to.rect(), lane, count, WIRE_GAP)
                .or_else(|| arrow(from.rect(), to.rect(), WIRE_GAP))
            else {
                continue;
            };
            let hot = self.state.is_selected(&edge.from)
                || self.state.is_selected(&edge.to)
                || hovered == Some(edge.from.as_str())
                || hovered == Some(edge.to.as_str());
            let color = if hot {
                c4(self.theme.selection)
            } else {
                c4(self.theme.wire)
            };
            let width = if hot { 2.0 } else { 1.5 } * self.px;
            self.draw_wire_path(&path, color, width, false);
        }

        if let Some((from_id, at)) = &self.state.draft_wire
            && let Some(from) = self.by_id.get(from_id.as_str())
        {
            let accent = c4(self.theme.accent);
            if let Some(path) = arrow_to_point(from.rect(), *at, WIRE_GAP) {
                self.draw_wire_path(&path, accent, 2.0 * self.px, true);
            }
            self.canvas
                .draw_circle(sk_point(*at), 4.0 * self.px, &fill(with_alpha(accent, 0.9)));
        }
    }

    fn draw_wire_path(&self, path: &WirePath, color: Color4f, width: f32, dashed: bool) {
        let mut line = stroke(color, width);
        line.set_stroke_cap(Cap::Round);
        line.set_stroke_join(Join::Round);
        if dashed {
            line.set_path_effect(PathEffect::dash(&[6.0 * self.px, 4.0 * self.px], 0.0));
        }
        self.canvas.draw_path(&wire_to_path(path), &line);
        let [a, b, c] = path.arrow_head;
        let mut head = PathBuilder::new();
        head.move_to(sk_point(a))
            .line_to(sk_point(b))
            .line_to(sk_point(c));
        let mut head_paint = stroke(color, width);
        head_paint.set_stroke_cap(Cap::Round);
        head_paint.set_stroke_join(Join::Round);
        self.canvas.draw_path(&head.detach(), &head_paint);
    }

    // -- artboards --------------------------------------------------------------

    fn draw_artboard(&self, card: &Card) {
        let canvas = self.canvas;
        let r = sk_rect(card.rect());
        if r.is_empty() {
            return;
        }
        let px = self.px;
        let rr = RRect::new_rect_xy(r, 2.0 * px, 2.0 * px);
        let screen_w = card.w as f32 * self.z;
        if screen_w > 20.0 {
            let skip_big_blur = self.state.fast_camera && screen_w > self.state.viewport.0 * 1.05;
            if !skip_big_blur {
                self.soft_shadow(&rr, 12.0, 4.0, 0.10);
            }
            self.soft_shadow(&rr, 1.5, 0.5, 0.10);
        }
        canvas.draw_rrect(rr, &fill(Color4f::new(1.0, 1.0, 1.0, 1.0)));

        self.draw_artboard_content(card, r, &rr);

        canvas.draw_rrect(rr, &stroke(with_alpha(c4(self.theme.border), 0.7), px));

        // Glow ring while an agent is actively working on this artboard.
        if let Some(agent) = self.state.agents.iter().find(|a| {
            a.card_id.as_deref() == Some(card.id.as_str()) && a.status != AgentStatus::Idle
        }) {
            let color = self.state.agent_color_of(&agent.name);
            let mut glow = stroke(with_alpha(color, 0.55), 6.0 * px);
            glow.set_mask_filter(MaskFilter::blur(BlurStyle::Normal, 5.0 * px, true));
            let mut ring = rr;
            ring.outset((2.0 * px, 2.0 * px));
            canvas.draw_rrect(ring, &glow);
            canvas.draw_rrect(ring, &stroke(color, 2.0 * px));
        }
    }

    /// Fills the artboard's rounded rectangle `rr` (bounds `r`) with its content.
    ///
    /// The blit is drawn as the rounded rectangle itself, textured, not as an image under a
    /// rounded clip. A clip compiles a different GPU program for every combination of
    /// corners in view, so zooming until a card's edges came on screen stalled each time a
    /// new combination first appeared. One textured shape is one program.
    fn draw_artboard_content(&self, card: &Card, r: SkRect, rr: &RRect) {
        let canvas = self.canvas;
        let picture = self.state.artboard_pictures.get(&card.id);
        let image = self.state.artboard_images.get(&card.id);
        let inline_here = self
            .state
            .inline_editor
            .is_some_and(|e| e.artboard_id == card.id);
        // How many device pixels wide the artboard is right now (includes any HiDPI scale).
        let device_w = card.w as f32 * canvas.local_to_device_as_3x3().scale_x().abs();
        let blit = match (picture, image) {
            (None, Some(_)) => true,
            (Some(_), Some(img)) => {
                ((self.state.fast_camera || self.state.artboard_details.is_some()) && !inline_here)
                    || img.width() as f32 >= device_w * crate::textures::SHARP_ENOUGH
            }
            _ => false,
        };
        if blit && let Some(img) = image {
            if let Some(paint) = image_paint(img, r, TileMode::Clamp, MipmapMode::Linear) {
                canvas.draw_rrect(rr, &paint);
            }
            let detail = self
                .state
                .artboard_details
                .and_then(|details| details.get(&card.id));
            if let Some(detail) = detail {
                // The detail covers `source` of the artboard, in its CSS pixels. Outside
                // that it is transparent, so the texture under it shows.
                let [vw, vh] = card.viewport_or_default();
                let sx = r.width() / vw.max(1) as f32;
                let sy = r.height() / vh.max(1) as f32;
                let dst = SkRect::from_xywh(
                    r.left + detail.source.left * sx,
                    r.top + detail.source.top * sy,
                    detail.source.width() * sx,
                    detail.source.height() * sy,
                );
                if let Some(paint) =
                    image_paint(&detail.image, dst, TileMode::Decal, MipmapMode::None)
                {
                    canvas.draw_rrect(rr, &paint);
                }
            }
            return;
        }
        // Live vector content can draw outside the page, so it is clipped to it.
        canvas.save();
        canvas.clip_rrect(rr, ClipOp::Intersect, true);
        self.draw_artboard_vectors(card, r, picture);
        canvas.restore();
    }

    fn draw_artboard_vectors(&self, card: &Card, r: SkRect, picture: Option<&Picture>) {
        let canvas = self.canvas;
        if let Some(picture) = picture {
            let [vw, vh] = card.viewport_or_default();
            let sx = card.w as f32 / vw.max(1) as f32;
            let sy = card.h as f32 / vh.max(1) as f32;
            let m = Matrix::scale_translate((sx, sy), (card.x as f32, card.y as f32));
            canvas.draw_picture(picture, Some(&m), None);
            return;
        }
        // Not rendered yet: neutral page with the file name.
        canvas.draw_rect(r, &fill(c4(self.theme.surface)));
        let size = (r.height() * 0.04).clamp(8.0, 64.0);
        if self.legible(size, 5.0) {
            let font = ui_font(size, Weight::Medium);
            let title = ellipsize(&font, &artboard_title(card), r.width() * 0.8);
            let w = text_width(&font, &title);
            canvas.draw_str(
                &title,
                (r.center_x() - w / 2.0, r.center_y()),
                &font,
                &fill(c4(self.theme.text_muted)),
            );
            let small = ui_font(size * 0.6, Weight::Regular);
            let hint = "Rendering…";
            let hw = text_width(&small, hint);
            canvas.draw_str(
                hint,
                (r.center_x() - hw / 2.0, r.center_y() + size * 1.2),
                &small,
                &fill(with_alpha(c4(self.theme.text_muted), 0.7)),
            );
        }
    }

    /// Figma-style name row above an artboard: title, code pill, live agent dots and claim lock.
    /// Drawn in screen space so it stays 11.5px at every zoom.
    fn draw_artboard_header(&self, canvas: &Canvas, card: &Card) {
        let sr = sk_rect(world_to_screen_rect(self.cam, card.rect()));
        if sr.width() < 56.0 || sr.bottom() < -24.0 || sr.top() > self.state.viewport.1 + 24.0 {
            return;
        }
        let theme = self.theme;
        let font = ui_font(11.5, Weight::Medium);
        let mono = mono_font(10.0);
        let row = SkRect::from_xywh(sr.left(), sr.top() - 24.0, sr.width(), 20.0);
        let cy = row.center_y();
        let editing = self.state.active_artboard_id == Some(card.id.as_str());
        let selected = self.state.is_selected(&card.id);
        let hovered = self.state.hovered_card == Some(card.id.as_str());
        let title_color = if editing || selected {
            c4(theme.selection)
        } else if hovered {
            c4(theme.text)
        } else {
            c4(theme.text_muted)
        };

        // Right side: claim lock chip, then the agents working on it.
        let mut right = row.right();
        if let Some(claim) = self.state.claim_on(&card.id) {
            let color = self.state.agent_color_of(&claim.agent);
            let label_font = ui_font(10.5, Weight::Medium);
            let label = ellipsize(&label_font, &claim.agent, 96.0);
            let w = text_width(&label_font, &label) + 28.0;
            if right - w > row.left() + 40.0 {
                let chip = SkRect::from_xywh(right - w, cy - 9.0, w, 18.0);
                draw_pill(
                    canvas,
                    chip,
                    with_alpha(color, 0.14),
                    Some(with_alpha(color, 0.55)),
                );
                draw_lock_icon(canvas, chip.left() + 10.0, cy, color);
                canvas.draw_str(
                    &label,
                    (chip.left() + 18.0, centered_baseline(&label_font, cy)),
                    &label_font,
                    &fill(color),
                );
                right = chip.left() - 6.0;
            }
        }
        for agent in self
            .state
            .agents
            .iter()
            .filter(|a| {
                a.card_id.as_deref() == Some(card.id.as_str()) && a.status != AgentStatus::Idle
            })
            .take(4)
        {
            if right - 18.0 < row.left() + 40.0 {
                break;
            }
            let color = self.state.agent_color_of(&agent.name);
            draw_avatar(
                canvas,
                (right - 8.0, cy),
                8.0,
                color,
                &initials(&agent.name),
                theme,
            );
            right -= 20.0;
        }

        // Left side: title then a subtle code pill.
        let code = card.code.as_deref().filter(|c| !c.is_empty());
        let code_w = code.map_or(0.0, |c| text_width(&mono, c) + 10.0);
        let avail = (right - row.left() - code_w - 8.0).max(0.0);
        let title = ellipsize(&font, &artboard_title(card), avail);
        let tw = text_width(&font, &title);
        canvas.draw_str(
            &title,
            (row.left(), centered_baseline(&font, cy)),
            &font,
            &fill(title_color),
        );
        if let Some(code) = code
            && row.left() + tw + 6.0 + code_w <= right
        {
            let pill = SkRect::from_xywh(row.left() + tw + 6.0, cy - 8.0, code_w, 16.0);
            draw_pill(canvas, pill, with_alpha(c4(theme.text_muted), 0.12), None);
            canvas.draw_str(
                code,
                (pill.left() + 5.0, centered_baseline(&mono, cy)),
                &mono,
                &fill(c4(theme.text_muted)),
            );
        }
    }

    // -- image cards ------------------------------------------------------------

    fn draw_image_card(&self, card: &Card) {
        let canvas = self.canvas;
        let theme = self.theme;
        let r = sk_rect(card.rect());
        if r.is_empty() {
            return;
        }
        let rr = RRect::new_rect_xy(r, 8.0, 8.0);
        if card.w as f32 * self.z > 20.0 {
            self.soft_shadow(&rr, 10.0, 3.0, 0.09);
        }
        canvas.draw_rrect(rr, &fill(c4(theme.surface)));
        canvas.save();
        canvas.clip_rrect(rr, ClipOp::Intersect, true);
        if let Some(img) = self.state.card_images.get(&card.id) {
            let (iw, ih) = (img.width() as f32, img.height() as f32);
            if iw > 0.0 && ih > 0.0 {
                // Cover-fit: crop the image to the card's aspect ratio.
                let card_aspect = r.width() / r.height().max(0.001);
                let img_aspect = iw / ih;
                let src = if img_aspect > card_aspect {
                    let sw = ih * card_aspect;
                    SkRect::from_xywh((iw - sw) / 2.0, 0.0, sw, ih)
                } else {
                    let sh = iw / card_aspect;
                    SkRect::from_xywh(0.0, (ih - sh) / 2.0, iw, sh)
                };
                let sampling = SamplingOptions::new(FilterMode::Linear, MipmapMode::Linear);
                canvas.draw_image_rect_with_sampling_options(
                    img,
                    Some((&src, SrcRectConstraint::Fast)),
                    r,
                    sampling,
                    &Paint::default(),
                );
            }
        } else {
            self.draw_image_placeholder(r);
        }
        canvas.restore();
        canvas.draw_rrect(rr, &stroke(with_alpha(c4(theme.border), 0.8), self.px));

        if let Some(code) = card.code.as_deref().filter(|c| !c.is_empty())
            && self.legible(11.0, 5.0)
        {
            let mono = mono_font(11.0);
            let w = text_width(&mono, code) + 12.0;
            let pill = SkRect::from_xywh(r.left() + 8.0, r.top() + 8.0, w, 18.0);
            draw_pill(canvas, pill, Color4f::new(0.0, 0.0, 0.0, 0.55), None);
            canvas.draw_str(
                code,
                (pill.left() + 6.0, centered_baseline(&mono, pill.center_y())),
                &mono,
                &fill(Color4f::new(1.0, 1.0, 1.0, 1.0)),
            );
        }
        if self.legible(13.0, 5.0) {
            let font = ui_font(13.0, Weight::Medium);
            let caption = ellipsize(&font, &artboard_title(card), r.width());
            canvas.draw_str(
                &caption,
                (r.left(), r.bottom() + 18.0),
                &font,
                &fill(c4(theme.text_muted)),
            );
        }
    }

    fn draw_image_placeholder(&self, r: SkRect) {
        let canvas = self.canvas;
        let muted = c4(self.theme.text_muted);
        canvas.draw_rect(r, &fill(with_alpha(muted, 0.08)));
        // A tiny "mountain + sun" glyph in the middle.
        let s = (r.width().min(r.height()) * 0.25).max(1.0);
        let (cx, cy) = (r.center_x(), r.center_y());
        let mut b = PathBuilder::new();
        b.move_to((cx - s, cy + s * 0.6))
            .line_to((cx - s * 0.3, cy - s * 0.2))
            .line_to((cx + s * 0.15, cy + s * 0.3))
            .line_to((cx + s * 0.45, cy))
            .line_to((cx + s, cy + s * 0.6))
            .close();
        canvas.draw_path(&b.detach(), &fill(with_alpha(muted, 0.35)));
        canvas.draw_circle(
            (cx + s * 0.45, cy - s * 0.45),
            s * 0.18,
            &fill(with_alpha(muted, 0.35)),
        );
    }

    // -- notes & ideas ------------------------------------------------------------

    fn draw_note(&self, card: &Card) {
        let canvas = self.canvas;
        let theme = self.theme;
        let r = sk_rect(card.rect());
        if r.is_empty() {
            return;
        }
        let idea = card.kind == CardKind::Idea;
        let (bg, border) = if idea {
            (c4(theme.idea_bg), c4(theme.idea_border))
        } else {
            (c4(theme.note_bg), c4(theme.note_border))
        };
        let radius = if idea { 4.0 } else { 10.0 };
        let rr = RRect::new_rect_xy(r, radius, radius);
        if card.w as f32 * self.z > 24.0 {
            self.soft_shadow(&rr, 8.0, 2.0, if idea { 0.10 } else { 0.07 });
        }
        canvas.draw_rrect(rr, &fill(bg));
        canvas.draw_rrect(rr, &stroke(border, self.px));
        if idea {
            // Folded corner.
            let f = (r.width().min(r.height()) * 0.12).clamp(6.0, 22.0);
            let mut b = PathBuilder::new();
            b.move_to((r.right() - f, r.bottom()))
                .line_to((r.right(), r.bottom() - f))
                .line_to((r.right() - f, r.bottom() - f))
                .close();
            canvas.draw_path(&b.detach(), &fill(with_alpha(border, 0.55)));
        }

        let pad = NOTE_PAD;
        let inner_w = (r.width() - pad * 2.0).max(1.0);
        let edit = self.state.note_edit.filter(|edit| edit.card_id == card.id);
        if !self.legible(NOTE_TEXT_SIZE, 4.0) {
            // Level of detail: grey bars instead of unreadable glyphs.
            let bar = fill(with_alpha(c4(theme.text_muted), 0.22));
            let mut y = r.top() + pad;
            let mut k = 0;
            while y + 10.0 < r.bottom() - pad && k < 6 {
                let w = if k == 0 {
                    inner_w * 0.6
                } else {
                    inner_w * [0.95, 0.8, 0.9, 0.7, 0.85][k % 5]
                };
                canvas.draw_rrect(
                    RRect::new_rect_xy(SkRect::from_xywh(r.left() + pad, y, w, 9.0), 3.0, 3.0),
                    &bar,
                );
                y += if k == 0 { 22.0 } else { 18.0 };
                k += 1;
            }
        } else {
            canvas.save();
            canvas.clip_rect(r, ClipOp::Intersect, true);
            let mut y = r.top() + pad;
            if let Some(title) = card.title.as_deref().filter(|t| !t.trim().is_empty()) {
                let font = ui_font(NOTE_TITLE_SIZE, Weight::Bold);
                y = self.draw_rich_text(
                    card,
                    title,
                    &font,
                    r.left() + pad,
                    y,
                    inner_w,
                    r.bottom(),
                    c4(theme.text),
                );
                y += NOTE_TITLE_GAP;
            }
            let color = if idea {
                c4(theme.text)
            } else {
                with_alpha(c4(theme.text), 0.86)
            };
            if let Some(edit) = edit {
                self.draw_note_edit(card, edit, color);
            } else if let Some(text) = card.text.as_deref().filter(|t| !t.trim().is_empty()) {
                let font = ui_font(NOTE_TEXT_SIZE, Weight::Regular);
                self.draw_rich_text(
                    card,
                    text,
                    &font,
                    r.left() + pad,
                    y,
                    inner_w,
                    r.bottom() - pad * 0.5,
                    color,
                );
            }
            canvas.restore();

            // Footer: who last touched it, and its code.
            if r.height() > 70.0 && self.legible(11.0, 6.0) {
                let small = ui_font(11.0, Weight::Medium);
                let base = r.bottom() - 9.0;
                if let Some(by) = card.updated_by.as_deref().filter(|b| !b.is_empty()) {
                    let color = self.state.agent_color_of(by);
                    canvas.draw_circle((r.left() + pad + 3.0, base - 4.0), 3.0, &fill(color));
                    let label = ellipsize(&small, by, inner_w * 0.6);
                    canvas.draw_str(
                        &label,
                        (r.left() + pad + 10.0, base),
                        &small,
                        &fill(c4(theme.text_muted)),
                    );
                }
                if let Some(code) = card.code.as_deref().filter(|c| !c.is_empty()) {
                    let mono = mono_font(10.5);
                    let w = text_width(&mono, code);
                    canvas.draw_str(
                        code,
                        (r.right() - pad - w, base),
                        &mono,
                        &fill(c4(theme.text_muted)),
                    );
                }
            }
        }

        if card.pin.is_some() {
            let c = (r.right() - 12.0, r.top() + 12.0);
            canvas.draw_circle(c, 6.0, &fill(with_alpha(c4(theme.accent), 0.22)));
            canvas.draw_circle(c, 4.0, &fill(c4(theme.accent)));
            canvas.draw_circle(c, 1.5, &fill(Color4f::new(1.0, 1.0, 1.0, 1.0)));
        }
    }

    /// Bare text on the board, in the card's colour.
    fn draw_text_card(&self, card: &Card) {
        let color = ink_color(card.color, self.theme);
        if let Some(edit) = self.state.note_edit.filter(|edit| edit.card_id == card.id) {
            self.draw_note_edit(card, edit, color);
            return;
        }
        let Some(text) = card.text.as_deref().filter(|t| !t.is_empty()) else {
            return;
        };
        let layout = NoteTextLayout::new(card, text);
        if !self.legible(layout.font.size(), 3.0) {
            // Too small to read: a bar where each line is.
            let bar = fill(with_alpha(color, 0.3));
            for (i, &(start, end)) in layout.lines.iter().enumerate() {
                let top = layout.top + (i as f32 + 0.3) * layout.line_h;
                let w = layout.x_at(i, end) - layout.x_at(i, start);
                self.canvas.draw_rect(
                    SkRect::from_xywh(layout.left, top, w, layout.line_h * 0.4),
                    &bar,
                );
            }
            return;
        }
        let (_, m) = layout.font.metrics();
        let paint = fill(color);
        for (i, &(start, end)) in layout.lines.iter().enumerate() {
            let top = layout.top + i as f32 * layout.line_h;
            let baseline = top - m.ascent + (layout.line_h - (m.descent - m.ascent)) / 2.0;
            self.canvas.draw_str(
                &text[start..end],
                (layout.left, baseline),
                &layout.font,
                &paint,
            );
        }
    }

    /// The body of the note being typed into: plain wrapped lines, the selection behind them,
    /// the input method's composition underlined, and the caret.
    fn draw_note_edit(&self, card: &Card, edit: NoteEdit<'_>, color: Color4f) {
        let canvas = self.canvas;
        let layout = NoteTextLayout::new(card, edit.text);
        let accent = c4(self.theme.accent);
        let (_, m) = layout.font.metrics();
        let line_top = |i: usize| layout.top + i as f32 * layout.line_h;
        let baseline =
            |i: usize| line_top(i) - m.ascent + (layout.line_h - (m.descent - m.ascent)) / 2.0;
        // The part of `range` on each line, as (line, x from, x to).
        let spans = |range: (usize, usize)| {
            let (from, to) = (range.0.min(range.1), range.0.max(range.1));
            let layout = &layout;
            layout
                .lines
                .iter()
                .enumerate()
                .filter(move |&(_, &(start, end))| from < end.max(start + 1) && to > start)
                .map(move |(i, &(start, end))| {
                    (
                        i,
                        layout.x_at(i, from.max(start)),
                        layout.x_at(i, to.min(end)),
                    )
                })
        };
        if let Some(selection) = edit.selection {
            let paint = fill(with_alpha(accent, 0.28));
            for (i, x0, x1) in spans(selection) {
                // An empty selected line still shows a sliver, so a selected line break is seen.
                let rect = SkRect::new(x0, line_top(i), x1.max(x0 + 4.0), line_top(i + 1));
                canvas.draw_rect(rect, &paint);
            }
        }
        let paint = fill(color);
        for (i, &(start, end)) in layout.lines.iter().enumerate() {
            canvas.draw_str(
                &edit.text[start..end],
                (layout.left, baseline(i)),
                &layout.font,
                &paint,
            );
        }
        if let Some(composing) = edit.composing {
            let underline = stroke(color, 1.0);
            for (i, x0, x1) in spans(composing) {
                let y = baseline(i) + m.descent * 0.5;
                canvas.draw_line((x0, y), (x1, y), &underline);
            }
        }
        if overlays::caret_visible() {
            let (x, top, height) = layout.caret_box(edit.caret.min(edit.text.len()));
            let w = (1.5 * self.px).max(1.5);
            canvas.draw_rect(
                SkRect::from_xywh(x - w / 2.0, top + height * 0.08, w, height * 0.84),
                &fill(accent),
            );
        }
    }

    /// Wrapped text with `@Name` tags drawn as colored pills; returns the y below the last line.
    #[allow(clippy::too_many_arguments)]
    fn draw_rich_text(
        &self,
        card: &Card,
        text: &str,
        font: &Font,
        x: f32,
        top: f32,
        max_w: f32,
        bottom: f32,
        color: Color4f,
    ) -> f32 {
        let canvas = self.canvas;
        let (_, m) = font.metrics();
        let line_h = font.size() * 1.38;
        let lines = layout_rich(text, font, max_w);
        let mut y = top;
        let text_paint = fill(color);
        for line in &lines {
            if y > bottom {
                break;
            }
            let base = y - m.ascent + (line_h - (m.descent - m.ascent)) / 2.0;
            for run in line {
                match &run.tag {
                    Some(name) => {
                        let answered = is_answered(card, name);
                        let tag_color = self.tag_color(card, name);
                        let pill = SkRect::from_xywh(
                            x + run.x - 3.0,
                            base + m.ascent - 1.5,
                            run.width + 6.0,
                            m.descent - m.ascent + 3.0,
                        );
                        let bg = with_alpha(tag_color, if answered { 0.07 } else { 0.16 });
                        canvas.draw_rrect(RRect::new_rect_xy(pill, 4.0, 4.0), &fill(bg));
                        let fg = if answered {
                            c4(self.theme.text_muted)
                        } else {
                            tag_color
                        };
                        canvas.draw_str(&run.text, (x + run.x, base), font, &fill(fg));
                        if answered {
                            let mid = base + m.ascent * 0.35;
                            canvas.draw_line(
                                (x + run.x, mid),
                                (x + run.x + run.width, mid),
                                &stroke(with_alpha(fg, 0.7), 1.0),
                            );
                        }
                    }
                    None => {
                        canvas.draw_str(&run.text, (x + run.x, base), font, &text_paint);
                    }
                }
            }
            y += line_h;
        }
        y
    }

    fn tag_color(&self, card: &Card, name: &str) -> Color4f {
        let who = if same(name, ANYONE) {
            card.picked.as_deref()
        } else {
            Some(name)
        };
        match who {
            Some(agent) => self.state.agent_color_of(agent),
            None => c4(self.theme.accent),
        }
    }

    // -- shapes ---------------------------------------------------------------------

    fn draw_shape(&self, card: &Card) {
        let canvas = self.canvas;
        let r = sk_rect(card.rect());
        let color = ink_color(card.color, self.theme);
        let width = 2.0_f32.max(1.25 * self.px);
        let figure = card.figure.unwrap_or(Figure::Rect);
        match figure {
            Figure::Line | Figure::Arrow => {
                let (a, b) = line_endpoints(card);
                let mut p = stroke(color, width);
                p.set_stroke_cap(Cap::Round);
                p.set_stroke_join(Join::Round);
                canvas.draw_line(a, b, &p);
                if figure == Figure::Arrow {
                    let ang = (b.y - a.y).atan2(b.x - a.x);
                    let len = (width * 5.0).max(12.0);
                    let wing = |turn: f32| {
                        SkPoint::new(
                            b.x - len * (ang + turn).cos(),
                            b.y - len * (ang + turn).sin(),
                        )
                    };
                    let mut head = PathBuilder::new();
                    head.move_to(wing(0.45)).line_to(b).line_to(wing(-0.45));
                    canvas.draw_path(&head.detach(), &p);
                }
            }
            _ => {
                let inset = r.with_inset((width / 2.0, width / 2.0));
                let path = shape_path(figure, inset);
                if card.fill == Some(true) {
                    canvas.draw_path(&path, &fill(with_alpha(color, 0.16)));
                }
                let mut p = stroke(color, width);
                p.set_stroke_join(Join::Round);
                canvas.draw_path(&path, &p);
            }
        }

        let label = card
            .text
            .as_deref()
            .or(card.title.as_deref())
            .map(str::trim)
            .filter(|t| !t.is_empty());
        if let Some(label) = label
            && self.legible(14.0, 4.5)
        {
            let font = ui_font(14.0, Weight::Medium);
            let max_w = (r.width() - 16.0).max(24.0);
            let lines = wrap_plain(label, &font, max_w);
            let line_h = 14.0 * 1.3;
            let total = line_h * lines.len() as f32;
            let (_, m) = font.metrics();
            let mut y = r.center_y() - total / 2.0;
            let paint = fill(c4(self.theme.text));
            for (start, end) in lines.iter().take(8) {
                let s = label[*start..*end].trim_end();
                let w = text_width(&font, s);
                let base = y - m.ascent + (line_h - (m.descent - m.ascent)) / 2.0;
                canvas.draw_str(s, (r.center_x() - w / 2.0, base), &font, &paint);
                y += line_h;
            }
        }
    }

    // -- ink --------------------------------------------------------------------------

    fn draw_ink_card(&self, card: &Card) {
        let Some(points) = card.points.as_deref() else {
            return;
        };
        let (ox, oy) = (card.x as f32, card.y as f32);
        let (pairs, _) = points.as_chunks::<2>();
        let pts: Vec<SkPoint> = pairs
            .iter()
            .map(|[x, y]| SkPoint::new(ox + *x as f32, oy + *y as f32))
            .collect();
        let style = card.ink.unwrap_or(InkStyle::Pen);
        self.stroke_ink(&pts, style, ink_color(card.color, self.theme));
    }

    /// The shape being dragged out, drawn as it will land.
    fn draw_draft_shape(&self) {
        let Some((figure, start, end)) = self.state.draft_shape else {
            return;
        };
        let (x, y) = (start.x.min(end.x), start.y.min(end.y));
        let rect = Rect::new(x, y, (start.x - end.x).abs(), (start.y - end.y).abs());
        let mut card = Card::new(CardKind::Shape, rect);
        card.figure = Some(figure);
        card.color = Some(self.state.ink_color);
        if matches!(figure, Figure::Line | Figure::Arrow) {
            card.points = Some(vec![start.x - x, start.y - y, end.x - x, end.y - y]);
        }
        self.draw_shape(&card);
    }

    fn draw_draft_ink(&self) {
        let Some(points) = self.state.draft_ink else {
            return;
        };
        let pts: Vec<SkPoint> = points.iter().map(|p| sk_point(*p)).collect();
        let style = if self.state.tool == ActiveTool::Marker {
            InkStyle::Marker
        } else {
            InkStyle::Pen
        };
        self.stroke_ink(
            &pts,
            style,
            ink_color(Some(self.state.ink_color), self.theme),
        );
    }

    fn stroke_ink(&self, pts: &[SkPoint], style: InkStyle, color: Color4f) {
        let (width, color) = match style {
            InkStyle::Pen => (2.5, color),
            InkStyle::Marker => (14.0, with_alpha(color, 0.38)),
        };
        match pts {
            [] => {}
            [only] => {
                self.canvas.draw_circle(*only, width / 2.0, &fill(color));
            }
            _ => {
                let mut p = stroke(color, width);
                p.set_stroke_cap(Cap::Round);
                p.set_stroke_join(Join::Round);
                self.canvas.draw_path(&smooth_path(pts), &p);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Dot grid
// ---------------------------------------------------------------------------

/// Two blended grid levels in screen space: a coarse level always visible and a fine level
/// (4× denser) that fades in as its spacing grows from 12 to 30 screen px. The step changes
/// by powers of four, so dots never pop when zooming across `MIN_ZOOM..=MAX_ZOOM`.
fn draw_dot_grid(canvas: &Canvas, theme: &Theme, cam: Camera, viewport: (f32, f32)) {
    let (vw, vh) = viewport;
    if !(vw > 0.0 && vh > 0.0) {
        return;
    }
    let z = cam.z;
    let mut step = GRID_STEP;
    while step * z < 12.0 {
        step *= 4.0;
    }
    while step * z >= 48.0 && step > 1.0 {
        step /= 4.0;
    }
    let spacing = (step * z) as f32;
    let fine_alpha = smoothstep(12.0, 30.0, spacing);
    let base = c4(theme.grid_dot);
    draw_dot_level(canvas, cam, viewport, step * 4.0, None, 1.6, base);
    if fine_alpha > 0.01 {
        draw_dot_level(
            canvas,
            cam,
            viewport,
            step,
            Some(4),
            1.2,
            with_alpha(base, fine_alpha * 0.85),
        );
    }
}

fn draw_dot_level(
    canvas: &Canvas,
    cam: Camera,
    (vw, vh): (f32, f32),
    step: f64,
    skip_every: Option<i64>,
    diameter: f32,
    color: Color4f,
) {
    let z = cam.z;
    let left = -cam.x / z;
    let top = -cam.y / z;
    let i0 = (left / step).floor() as i64;
    let i1 = ((left + f64::from(vw) / z) / step).ceil() as i64;
    let j0 = (top / step).floor() as i64;
    let j1 = ((top + f64::from(vh) / z) / step).ceil() as i64;
    let count = (i1 - i0 + 1).saturating_mul(j1 - j0 + 1);
    if count <= 0 || count > 250_000 {
        return;
    }
    thread_local! {
        static DOT_PTS: std::cell::RefCell<Vec<SkPoint>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    DOT_PTS.with(|cell| {
        let mut pts = cell.borrow_mut();
        pts.clear();
        pts.reserve(count as usize);
        for j in j0..=j1 {
            let sy = (j as f64 * step * z + cam.y) as f32;
            for i in i0..=i1 {
                if let Some(n) = skip_every
                    && i.rem_euclid(n) == 0
                    && j.rem_euclid(n) == 0
                {
                    continue;
                }
                pts.push(SkPoint::new((i as f64 * step * z + cam.x) as f32, sy));
            }
        }
        let mut p = stroke(color, diameter);
        p.set_stroke_cap(Cap::Round);
        canvas.draw_points(PointMode::Points, &pts, &p);
    });
}

// ---------------------------------------------------------------------------
// Geometry helpers
// ---------------------------------------------------------------------------

pub(crate) fn sanitize_camera(c: Camera) -> Camera {
    Camera {
        x: if c.x.is_finite() { c.x } else { 0.0 },
        y: if c.y.is_finite() { c.y } else { 0.0 },
        z: clamp_zoom(c.z),
    }
}

/// One pre-blurred rounded-rectangle shadow mask, drawn stretched as a nine-patch.
struct ShadowPatch {
    /// Alpha-only mask: a rounded rectangle blurred once at this patch's sigma.
    mask: Image,
    /// How far the blur reaches outside the shape, in device pixels.
    pad: f32,
    /// Side of each fixed corner block: the blur reach outside plus the corner radius and
    /// the blur reach inside, past which an edge no longer depends on its corner.
    corner: i32,
}

/// Masks kept before the cache is cleared. Artboards use two; notes and image cards add one
/// per whole device pixel of corner radius, which only changes while zooming.
const MAX_SHADOW_PATCHES: usize = 64;

thread_local! {
    static SHADOW_PATCHES: std::cell::RefCell<HashMap<(u32, u32), Option<ShadowPatch>>> =
        std::cell::RefCell::new(HashMap::new());
}

/// Blurs one minimal rounded rectangle for [`draw_shadow_patch`]. `sigma` and `radius` are in
/// device pixels.
fn build_shadow_patch(sigma: f32, radius: f32) -> Option<ShadowPatch> {
    let pad = (sigma * 3.0).ceil().max(1.0);
    let corner = (pad * 2.0 + radius.ceil()) as i32;
    // Two stretchable pixels between the corner blocks.
    let side = corner * 2 + 2;
    let info = skia_safe::ImageInfo::new_a8((side, side));
    let mut surface = skia_safe::surfaces::raster(&info, None, None)?;
    let canvas = surface.canvas();
    canvas.clear(skia_safe::Color::TRANSPARENT);
    let shape = RRect::new_rect_xy(
        SkRect::from_ltrb(pad, pad, side as f32 - pad, side as f32 - pad),
        radius,
        radius,
    );
    let mut paint = fill(Color4f::new(0.0, 0.0, 0.0, 1.0));
    paint.set_mask_filter(MaskFilter::blur(BlurStyle::Normal, sigma, false));
    canvas.draw_rrect(shape, &paint);
    Some(ShadowPatch {
        mask: surface.image_snapshot(),
        pad,
        corner,
    })
}

/// A paint that fills a shape with `image` stretched over `dst`.
fn image_paint(image: &Image, dst: SkRect, tile: TileMode, mips: MipmapMode) -> Option<Paint> {
    let (w, h) = (image.width().max(1) as f32, image.height().max(1) as f32);
    let to_dst = Matrix::scale_translate((dst.width() / w, dst.height() / h), (dst.left, dst.top));
    let mut paint = Paint::default();
    paint.set_anti_alias(true);
    paint.set_shader(image.to_shader(
        (tile, tile),
        SamplingOptions::new(FilterMode::Linear, mips),
        &to_dst,
    )?);
    Some(paint)
}

/// Draws an artboard's two kinds of blit once, with `texture` (a GPU image with mipmaps), so
/// the GPU programs they need are compiled before the first real frame.
///
/// The GPU compiles a program the first time it is used, and on a machine that has never run
/// this build that takes tens of milliseconds. Left alone, that lands on the first frame to
/// show a sharp texture, in the middle of the user's first zoom. Call it on the window's own
/// canvas and flush before the scene clears over it.
pub fn warm_up_artboard_blits(canvas: &Canvas, texture: &Image) {
    let dst = SkRect::from_wh(24.0, 24.0);
    let rr = RRect::new_rect_xy(dst, 2.0, 2.0);
    let blits = [
        (dst, TileMode::Clamp, MipmapMode::Linear),
        (
            dst.with_inset((6.0, 6.0)),
            TileMode::Decal,
            MipmapMode::None,
        ),
    ];
    for (dst, tile, mips) in blits {
        if let Some(paint) = image_paint(texture, dst, tile, mips) {
            canvas.draw_rrect(rr, &paint);
        }
    }
}

/// Draws `rr` blurred by `sigma` device pixels from a cached nine-patch mask, tinted by
/// `paint`. Returns `false` without drawing when the canvas is rotated or skewed, or the mask
/// could not be built; the caller then blurs the shape directly.
///
/// A shape smaller on screen than two corner blocks gets its corners squeezed, which softens
/// the shadow slightly. That only happens to cards a few dozen pixels wide.
fn draw_shadow_patch(canvas: &Canvas, rr: &RRect, sigma: f32, paint: &Paint) -> bool {
    let m = canvas.local_to_device_as_3x3();
    let (sx, sy) = (m.scale_x(), m.scale_y());
    if m.has_perspective()
        || m.skew_x().abs() > 1e-6
        || m.skew_y().abs() > 1e-6
        || !(sx.is_finite() && sy.is_finite() && sx > 0.0 && sy > 0.0)
        || !(sigma.is_finite() && sigma > 0.0)
    {
        return false;
    }
    let radius = (rr.simple_radii().x * sx).round().max(0.0);
    if !(radius.is_finite() && radius <= 1024.0) {
        return false;
    }
    let key = ((sigma * 16.0).round() as u32, radius as u32);
    SHADOW_PATCHES.with(|cell| {
        let mut patches = cell.borrow_mut();
        if patches.len() >= MAX_SHADOW_PATCHES && !patches.contains_key(&key) {
            patches.clear();
        }
        let Some(patch) = patches
            .entry(key)
            .or_insert_with(|| build_shadow_patch(sigma, radius))
        else {
            return false;
        };
        let device = m.map_rect(rr.rect()).0;
        let dst = device.with_outset((patch.pad, patch.pad));
        let side = patch.mask.width();
        let center = skia_safe::IRect::from_ltrb(
            patch.corner,
            patch.corner,
            side - patch.corner,
            side - patch.corner,
        );
        canvas.save();
        canvas.reset_matrix();
        canvas.draw_image_nine(&patch.mask, center, dst, FilterMode::Linear, Some(paint));
        canvas.restore();
        true
    })
}

/// Runs `f` with the canvas mapped back to screen (logical px) space, undoing the camera
/// transform that [`draw_canvas_scene`] applied (any outer HiDPI scale is kept).
pub(crate) fn screen_space<R>(canvas: &Canvas, cam: Camera, f: impl FnOnce(&Canvas) -> R) -> R {
    canvas.save();
    let z = cam.z as f32;
    canvas.scale((1.0 / z, 1.0 / z));
    canvas.translate((-cam.x as f32, -cam.y as f32));
    let out = f(canvas);
    canvas.restore();
    out
}

pub(crate) fn sk_rect(r: Rect) -> SkRect {
    SkRect::from_xywh(r.x as f32, r.y as f32, r.w as f32, r.h as f32)
}

pub(crate) fn sk_point(p: Point) -> SkPoint {
    SkPoint::new(p.x as f32, p.y as f32)
}

fn union_rect(a: Rect, b: Rect) -> Rect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    Rect::new(
        x,
        y,
        a.right().max(b.right()) - x,
        a.bottom().max(b.bottom()) - y,
    )
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn wire_to_path(p: &WirePath) -> Path {
    let mut b = PathBuilder::new();
    b.move_to(sk_point(p.start));
    for segment in &p.segments {
        match *segment {
            WireSegment::LineTo(to) => {
                b.line_to(sk_point(to));
            }
            WireSegment::QuadTo { ctrl, to } => {
                b.quad_to(sk_point(ctrl), sk_point(to));
            }
        }
    }
    b.detach()
}

/// Smooth freehand path through `pts`: quadratic curves between successive midpoints.
fn smooth_path(pts: &[SkPoint]) -> Path {
    let mut b = PathBuilder::new();
    b.move_to(pts[0]);
    if pts.len() == 2 {
        b.line_to(pts[1]);
        return b.detach();
    }
    for i in 1..pts.len() - 1 {
        let (p, q) = (pts[i], pts[i + 1]);
        b.quad_to(p, SkPoint::new((p.x + q.x) / 2.0, (p.y + q.y) / 2.0));
    }
    b.line_to(pts[pts.len() - 1]);
    b.detach()
}

fn line_endpoints(card: &Card) -> (SkPoint, SkPoint) {
    let (x, y) = (card.x as f32, card.y as f32);
    if let Some(p) = card.points.as_deref()
        && p.len() >= 4
    {
        let n = p.len() - p.len() % 2;
        return (
            SkPoint::new(x + p[0] as f32, y + p[1] as f32),
            SkPoint::new(x + p[n - 2] as f32, y + p[n - 1] as f32),
        );
    }
    (
        SkPoint::new(x, y),
        SkPoint::new(x + card.w as f32, y + card.h as f32),
    )
}

pub(crate) fn shape_path(figure: Figure, r: SkRect) -> Path {
    let (l, t, rt, b) = (r.left(), r.top(), r.right(), r.bottom());
    let (cx, cy) = (r.center_x(), r.center_y());
    let mut pb = PathBuilder::new();
    match figure {
        Figure::Ellipse => {
            pb.add_oval(r, None, None);
        }
        Figure::Triangle => {
            pb.move_to((cx, t)).line_to((rt, b)).line_to((l, b)).close();
        }
        Figure::Diamond => {
            pb.move_to((cx, t))
                .line_to((rt, cy))
                .line_to((cx, b))
                .line_to((l, cy))
                .close();
        }
        Figure::Star => {
            let (rx, ry) = (r.width() / 2.0, r.height() / 2.0);
            for k in 0..10 {
                let ang = -PI / 2.0 + k as f32 * PI / 5.0;
                let k_r = if k % 2 == 0 { 1.0 } else { 0.42 };
                let p = (
                    cx + ang.cos() * rx * k_r,
                    cy + ang.sin() * ry * k_r + ry * 0.06,
                );
                if k == 0 {
                    pb.move_to(p);
                } else {
                    pb.line_to(p);
                }
            }
            pb.close();
        }
        Figure::Rect | Figure::Line | Figure::Arrow => {
            let rad = (r.width().min(r.height()) * 0.08).min(10.0);
            pb.add_rrect(RRect::new_rect_xy(r, rad, rad), None, None);
        }
    }
    pb.detach()
}

// ---------------------------------------------------------------------------
// Colors & paints
// ---------------------------------------------------------------------------

/// Any theme color (`skia_safe::Color` or `Color4f`) as `Color4f`.
pub(crate) fn c4(color: impl Into<Color4f>) -> Color4f {
    color.into()
}

/// `color` with its alpha multiplied by `alpha`.
pub(crate) fn with_alpha(color: Color4f, alpha: f32) -> Color4f {
    Color4f::new(color.r, color.g, color.b, (color.a * alpha).clamp(0.0, 1.0))
}

pub(crate) fn is_dark(theme: &Theme) -> bool {
    theme.is_dark()
}

pub(crate) fn fill(color: Color4f) -> Paint {
    let mut p = Paint::new(color, None);
    p.set_anti_alias(true);
    p.set_style(Style::Fill);
    p
}

pub(crate) fn stroke(color: Color4f, width: f32) -> Paint {
    let mut p = Paint::new(color, None);
    p.set_anti_alias(true);
    p.set_style(Style::Stroke);
    p.set_stroke_width(width);
    p
}

/// Skia color for a model ink color on this theme (`Ink` follows the theme).
pub(crate) fn ink_color(color: Option<InkColor>, theme: &Theme) -> Color4f {
    c4(ink_skia_color(color.unwrap_or_default(), is_dark(theme)))
}

/// Parses `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb(...)`, `rgba(...)`, `transparent`,
/// `white` and `black`.
pub(crate) fn css_color(s: &str) -> Option<Color4f> {
    let s = s.trim();
    if s.starts_with('#') {
        return try_parse_hex_color(s).map(c4);
    }
    let lower = s.to_ascii_lowercase();
    match lower.as_str() {
        "transparent" => return Some(Color4f::new(0.0, 0.0, 0.0, 0.0)),
        "white" => return Some(Color4f::new(1.0, 1.0, 1.0, 1.0)),
        "black" => return Some(Color4f::new(0.0, 0.0, 0.0, 1.0)),
        _ => {}
    }
    let inner = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<f32> = inner
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .map(|p| {
            p.strip_suffix('%').map_or_else(
                || p.parse::<f32>().ok(),
                |v| v.parse::<f32>().ok().map(|v| v / 100.0 * 255.0),
            )
        })
        .collect::<Option<_>>()?;
    let (r, g, b) = (*parts.first()?, *parts.get(1)?, *parts.get(2)?);
    let a = parts
        .get(3)
        .copied()
        .map_or(1.0, |a| if a > 1.0 { a / 255.0 } else { a });
    Some(Color4f::new(
        (r / 255.0).clamp(0.0, 1.0),
        (g / 255.0).clamp(0.0, 1.0),
        (b / 255.0).clamp(0.0, 1.0),
        a.clamp(0.0, 1.0),
    ))
}

// ---------------------------------------------------------------------------
// Fonts & text
// ---------------------------------------------------------------------------

/// Chrome text weight. The theme's font set has regular and bold faces; `Medium` is the
/// regular face (kept separate so call sites say what they mean).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Weight {
    Regular,
    Medium,
    Bold,
}

/// UI sans-serif font (Latin + Cyrillic) at `size` px.
pub(crate) fn ui_font(size: f32, weight: Weight) -> Font {
    make_ui_font(size, weight == Weight::Bold)
}

/// Monospace font at `size` px.
pub(crate) fn mono_font(size: f32) -> Font {
    make_mono_font(size)
}

pub(crate) fn text_width(font: &Font, s: &str) -> f32 {
    if s.is_empty() {
        0.0
    } else {
        font.measure_str(s, None).0
    }
}

/// Baseline that vertically centers a line of `font` on `cy`.
pub(crate) fn centered_baseline(font: &Font, cy: f32) -> f32 {
    let (_, m) = font.metrics();
    cy - (m.ascent + m.descent) / 2.0
}

/// `s`, cut with `…` to fit `max_w`.
pub(crate) fn ellipsize(font: &Font, s: &str, max_w: f32) -> String {
    if text_width(font, s) <= max_w {
        return s.to_string();
    }
    let ell = "…";
    let ew = text_width(font, ell);
    if max_w <= ew {
        return String::new();
    }
    let cuts: Vec<usize> = s.char_indices().map(|(i, _)| i).skip(1).collect();
    let (mut lo, mut hi) = (0usize, cuts.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if text_width(font, &s[..cuts[mid - 1]]) + ew <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        return ell.to_string();
    }
    format!("{}{ell}", s[..cuts[lo - 1]].trim_end())
}

/// Greedy word wrap: byte ranges of each line of `text` within `max_w` (hard breaks on `\n`,
/// character breaks for words wider than a line). Lines exclude the `\n` separators and
/// otherwise cover the text without gaps; trailing spaces stay on the line they end.
pub(crate) fn wrap_plain(text: &str, font: &Font, max_w: f32) -> Vec<(usize, usize)> {
    wrap_tracked(text, font, max_w, 0.0)
}

/// [`wrap_plain`] for text set with `tracking` px added after every character (CSS
/// `letter-spacing`).
pub(crate) fn wrap_tracked(
    text: &str,
    font: &Font,
    max_w: f32,
    tracking: f32,
) -> Vec<(usize, usize)> {
    let mut lines = Vec::new();
    let mut para_start = 0;
    let mut buf = [0u8; 4];
    for para in text.split('\n') {
        let para_end = para_start + para.len();
        let mut line_start = para_start;
        // Byte offset just after the last whitespace on the current line.
        let mut break_at: Option<usize> = None;
        // Running advance widths (sum of per-character advances; linear in the text length).
        let mut line_w = 0.0_f32;
        let mut word_w = 0.0_f32;
        for (off, ch) in para.char_indices() {
            let at = para_start + off;
            let next = at + ch.len_utf8();
            let cw = text_width(font, ch.encode_utf8(&mut buf)) + tracking;
            if ch.is_whitespace() {
                line_w += cw;
                word_w = 0.0;
                break_at = Some(next);
                continue;
            }
            if line_w + cw > max_w {
                match break_at {
                    Some(b) if b > line_start => {
                        lines.push((line_start, b));
                        line_start = b;
                        line_w = word_w;
                    }
                    _ if at > line_start => {
                        lines.push((line_start, at));
                        line_start = at;
                        line_w = 0.0;
                        word_w = 0.0;
                    }
                    // A single glyph wider than the line stays on a line of its own.
                    _ => {}
                }
                break_at = None;
            }
            line_w += cw;
            word_w += cw;
        }
        lines.push((line_start, para_end));
        para_start = para_end + 1;
    }
    lines
}

/// One positioned piece of a laid-out rich-text line.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Run {
    pub text: String,
    pub x: f32,
    pub width: f32,
    /// The agent name when this run is an `@Name` tag.
    pub tag: Option<String>,
}

/// Word-wrapped lines of `text` where every `@Name` tag is its own run.
pub(crate) fn layout_rich(text: &str, font: &Font, max_w: f32) -> Vec<Vec<Run>> {
    let space = text_width(font, " ");
    let mut lines = Vec::new();
    for para in text.split('\n') {
        let mut line: Vec<Run> = Vec::new();
        let mut x = 0.0_f32;
        for word in para.split(' ').filter(|w| !w.is_empty()) {
            let pieces = split_tags(word);
            let widths: Vec<f32> = pieces.iter().map(|(s, _)| text_width(font, s)).collect();
            let w: f32 = widths.iter().sum();
            if !line.is_empty() && x + space + w > max_w {
                lines.push(std::mem::take(&mut line));
                x = 0.0;
            } else if !line.is_empty() {
                x += space;
            }
            if w > max_w && pieces.len() == 1 {
                // A single word wider than the line: break it by characters.
                for (start, end) in wrap_plain(word, font, max_w) {
                    let chunk = &word[start..end];
                    let cw = text_width(font, chunk);
                    if !line.is_empty() {
                        lines.push(std::mem::take(&mut line));
                    }
                    line.push(Run {
                        text: chunk.to_string(),
                        x: 0.0,
                        width: cw,
                        tag: None,
                    });
                    x = cw;
                }
                continue;
            }
            for ((s, tag), pw) in pieces.into_iter().zip(widths) {
                line.push(Run {
                    text: s,
                    x,
                    width: pw,
                    tag,
                });
                x += pw;
            }
        }
        lines.push(line);
    }
    lines
}

/// Splits a word around its `@Name` tags.
fn split_tags(word: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let mut at = 0;
    for caps in TAG_PATTERN.captures_iter(word) {
        let whole = caps.get(0).expect("match");
        if whole.start() > at {
            out.push((word[at..whole.start()].to_string(), None));
        }
        out.push((whole.as_str().to_string(), Some(caps[1].to_string())));
        at = whole.end();
    }
    if at < word.len() || out.is_empty() {
        out.push((word[at..].to_string(), None));
    }
    out
}

/// One or two uppercase initials (`Claude Code` → `CC`, `opus` → `O`).
pub(crate) fn initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || c == '-' || c == '_' || c == '.')
        .filter(|w| !w.is_empty())
        .collect();
    let mut out: String = words
        .iter()
        .take(2)
        .filter_map(|w| w.chars().next())
        .flat_map(char::to_uppercase)
        .collect();
    if out.is_empty() {
        out.push('?');
    }
    out
}

// ---------------------------------------------------------------------------
// Small shared widgets
// ---------------------------------------------------------------------------

/// Fully rounded pill.
pub(crate) fn draw_pill(canvas: &Canvas, rect: SkRect, bg: Color4f, border: Option<Color4f>) {
    let r = rect.height() / 2.0;
    let rr = RRect::new_rect_xy(rect, r, r);
    canvas.draw_rrect(rr, &fill(bg));
    if let Some(border) = border {
        canvas.draw_rrect(rr, &stroke(border, 1.0));
    }
}

/// Filled circle with white initials (agent avatar).
pub(crate) fn draw_avatar(
    canvas: &Canvas,
    center: (f32, f32),
    radius: f32,
    color: Color4f,
    label: &str,
    theme: &Theme,
) {
    canvas.draw_circle(center, radius + 1.5, &fill(c4(theme.hud_bg)));
    canvas.draw_circle(center, radius, &fill(color));
    let font = ui_font((radius * 0.95).max(6.0), Weight::Bold);
    let w = text_width(&font, label);
    canvas.draw_str(
        label,
        (center.0 - w / 2.0, centered_baseline(&font, center.1)),
        &font,
        &fill(Color4f::new(1.0, 1.0, 1.0, 1.0)),
    );
}

/// 10px padlock glyph centered on `(cx, cy)`.
pub(crate) fn draw_lock_icon(canvas: &Canvas, cx: f32, cy: f32, color: Color4f) {
    let body = SkRect::from_xywh(cx - 4.0, cy - 1.0, 8.0, 6.0);
    canvas.draw_rrect(RRect::new_rect_xy(body, 1.5, 1.5), &fill(color));
    let mut shackle = stroke(color, 1.4);
    shackle.set_stroke_cap(Cap::Round);
    let mut b = PathBuilder::new();
    b.move_to((cx - 2.5, cy - 1.0))
        .line_to((cx - 2.5, cy - 3.0))
        .arc_to(
            SkRect::from_xywh(cx - 2.5, cy - 5.5, 5.0, 5.0),
            180.0,
            180.0,
            false,
        )
        .line_to((cx + 2.5, cy - 1.0));
    canvas.draw_path(&b.detach(), &shackle);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use canvas_model::types::{ByteSpan, Edge, ElementPin};
    use skia_safe::{Color, PictureRecorder, surfaces};
    use std::collections::BTreeMap;

    pub(crate) fn themes() -> [Theme; 2] {
        [Theme::LIGHT, Theme::DARK]
    }

    pub(crate) fn card(kind: CardKind, id: &str, x: f64, y: f64, w: f64, h: f64) -> Card {
        let mut c = Card::new(kind, Rect::new(x, y, w, h));
        c.id = id.to_string();
        c
    }

    /// A 1920×1080 artboard picture: solid red with a blue header band.
    pub(crate) fn red_picture() -> Picture {
        let mut rec = PictureRecorder::new();
        let canvas = rec.begin_recording(SkRect::from_wh(1920.0, 1080.0), false);
        canvas.draw_rect(
            SkRect::from_wh(1920.0, 1080.0),
            &fill(Color4f::new(1.0, 0.0, 0.0, 1.0)),
        );
        canvas.draw_rect(
            SkRect::from_wh(1920.0, 120.0),
            &fill(Color4f::new(0.0, 0.0, 1.0, 1.0)),
        );
        rec.finish_recording_as_picture(None).expect("picture")
    }

    /// The nine-patch shadow has to look like the full-size blur it replaces, at every zoom.
    #[test]
    fn shadow_nine_patch_matches_a_direct_blur() {
        // (canvas scale, blur sigma in device px, corner radius in local units)
        let cases = [
            (1.0, 12.0, 2.0),
            (0.5, 12.0, 2.0),
            (2.0, 1.5, 2.0),
            (0.8, 8.0, 10.0),
            (1.5, 10.0, 8.0),
        ];
        for (scale, sigma, radius) in cases {
            let rr =
                RRect::new_rect_xy(SkRect::from_xywh(60.0, 50.0, 700.0, 420.0), radius, radius);
            let paint = fill(Color4f::new(0.0, 0.0, 0.0, 0.6));
            let render = |patch: bool| -> Vec<u8> {
                let (w, h) = (900, 620);
                let mut surface = surfaces::raster_n32_premul((w, h)).expect("surface");
                let canvas = surface.canvas();
                canvas.clear(Color::WHITE);
                canvas.translate((13.0, 7.0));
                canvas.scale((scale, scale));
                if patch {
                    assert!(draw_shadow_patch(canvas, &rr, sigma, &paint));
                } else {
                    let mut p = paint.clone();
                    p.set_mask_filter(MaskFilter::blur(BlurStyle::Normal, sigma, false));
                    canvas.draw_rrect(rr, &p);
                }
                let info = skia_safe::ImageInfo::new_n32_premul((w, h), None);
                let mut px = vec![0u8; (w * h * 4) as usize];
                assert!(surface.read_pixels(&info, &mut px, (w * 4) as usize, (0, 0)));
                px
            };
            let (direct, patched) = (render(false), render(true));
            assert!(
                direct.iter().any(|&b| b < 200),
                "the reference shadow drew nothing"
            );
            let worst = direct
                .iter()
                .zip(&patched)
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            assert!(
                worst <= 3,
                "scale {scale} sigma {sigma} radius {radius}: worst channel difference {worst}/255"
            );
        }
    }

    pub(crate) fn solid_image(w: i32, h: i32, color: Color) -> Image {
        let mut surface = surfaces::raster_n32_premul((w, h)).expect("surface");
        surface.canvas().clear(color);
        surface.image_snapshot()
    }

    /// Every card kind, edges, Cyrillic text, tags, a pin, a claim and live agents.
    pub(crate) fn rich_board() -> Board {
        let mut area = card(CardKind::Area, "area", -40.0, -40.0, 2200.0, 900.0);
        area.title = Some("Раздел · Section".into());

        let mut ab = card(CardKind::Artboard, "ab1", 0.0, 0.0, 960.0, 540.0);
        ab.title = Some("02 · Как работать с агентами".into());
        ab.code = Some("1A".into());
        ab.html_path = Some("examples/demo-deck/01-cover.html".into());
        ab.viewport = Some([1920, 1080]);

        let mut ab2 = card(CardKind::Artboard, "ab2", 1100.0, 0.0, 960.0, 540.0);
        ab2.title = Some("Обзор".into());
        ab2.code = Some("1B".into());
        ab2.html_path = Some("examples/demo-deck/02-overview.html".into());

        let mut img = card(CardKind::Image, "img", 0.0, 640.0, 320.0, 200.0);
        img.image = Some("assets/hero.png".into());
        img.code = Some("2A".into());
        let mut img_missing = card(CardKind::Image, "img2", 360.0, 640.0, 200.0, 200.0);
        img_missing.image = Some("assets/missing.webp".into());

        let mut note = card(CardKind::Note, "note", 1100.0, 640.0, 280.0, 180.0);
        note.title = Some("Что здесь поправить?".into());
        note.text = Some(
            "@Opus сделай заголовок крупнее, а @agent проверь контраст.\nSecond line with a verylongwordthatmustbreakacrossseverallinesbecauseitistoowide"
                .into(),
        );
        note.answered = vec!["Opus".into()];
        note.updated_by = Some("Codex".into());
        note.code = Some("3A".into());
        note.pin = Some(ElementPin {
            artboard_id: "ab1".into(),
            file: "01-cover.html".into(),
            selector: "h1.title".into(),
            tag: "h1".into(),
            line: 42,
            byte_span: ByteSpan::new(10, 40),
            text_span: None,
            rect: Rect::new(120.0, 200.0, 840.0, 120.0),
        });
        let mut idea = card(CardKind::Idea, "idea", 1420.0, 640.0, 220.0, 160.0);
        idea.text = Some("Идея: тёмная тема для обложки @Codex".into());
        idea.picked = Some("Codex".into());

        let mut shapes = Vec::new();
        for (i, figure) in [
            Figure::Rect,
            Figure::Ellipse,
            Figure::Triangle,
            Figure::Diamond,
            Figure::Star,
            Figure::Line,
            Figure::Arrow,
        ]
        .into_iter()
        .enumerate()
        {
            let mut s = card(
                CardKind::Shape,
                &format!("shape{i}"),
                2200.0 + i as f64 * 140.0,
                0.0,
                120.0,
                90.0,
            );
            s.figure = Some(figure);
            s.color = Some(
                [
                    InkColor::Red,
                    InkColor::Blue,
                    InkColor::Green,
                    InkColor::Yellow,
                    InkColor::Ink,
                ][i % 5],
            );
            s.text = Some(format!("Фигура {i}"));
            shapes.push(s);
        }
        let mut backdrop = card(CardKind::Shape, "backdrop", -20.0, 600.0, 700.0, 280.0);
        backdrop.figure = Some(Figure::Rect);
        backdrop.fill = Some(true);
        backdrop.color = Some(InkColor::Blue);

        let mut pen = card(CardKind::Ink, "ink-pen", 700.0, 640.0, 200.0, 120.0);
        pen.points = Some(vec![
            0.0, 0.0, 40.0, 30.0, 90.0, 10.0, 140.0, 80.0, 200.0, 60.0,
        ]);
        pen.ink = Some(InkStyle::Pen);
        let mut marker = card(CardKind::Ink, "ink-marker", 700.0, 780.0, 200.0, 60.0);
        marker.points = Some(vec![0.0, 0.0, 200.0, 20.0]);
        marker.ink = Some(InkStyle::Marker);
        marker.color = Some(InkColor::Yellow);
        let mut dot = card(CardKind::Ink, "ink-dot", 920.0, 780.0, 1.0, 1.0);
        dot.points = Some(vec![0.0, 0.0]);

        let mut cards = vec![
            area,
            ab,
            ab2,
            img,
            img_missing,
            note,
            idea,
            backdrop,
            pen,
            marker,
            dot,
        ];
        cards.extend(shapes);
        Board {
            cards,
            edges: vec![
                Edge {
                    id: "e1".into(),
                    from: "ab1".into(),
                    to: "ab2".into(),
                },
                Edge {
                    id: "e2".into(),
                    from: "ab1".into(),
                    to: "note".into(),
                },
                Edge {
                    id: "e3".into(),
                    from: "note".into(),
                    to: "idea".into(),
                },
                Edge {
                    id: "e4".into(),
                    from: "img".into(),
                    to: "missing-card".into(),
                },
            ],
            ..Board::default()
        }
    }

    pub(crate) fn agents() -> Vec<AgentPresence> {
        vec![
            AgentPresence {
                name: "Opus".into(),
                color: "#8b5cf6".into(),
                status: AgentStatus::Editing,
                cursor: Some(Point::new(400.0, 300.0)),
                card_id: Some("ab1".into()),
                element_selector: Some("h1.title".into()),
                note: None,
                last_seen_ms: 1,
            },
            AgentPresence {
                name: "Codex".into(),
                color: "#10b981".into(),
                status: AgentStatus::WaitingForTag,
                cursor: Some(Point::new(1300.0, 700.0)),
                card_id: None,
                element_selector: None,
                note: Some("ждёт тег".into()),
                last_seen_ms: 2,
            },
            AgentPresence {
                name: "claude code".into(),
                color: "not-a-color".into(),
                status: AgentStatus::Idle,
                cursor: None,
                card_id: None,
                element_selector: None,
                note: None,
                last_seen_ms: 3,
            },
        ]
    }

    pub(crate) fn element() -> ElementHit {
        let mut styles = BTreeMap::new();
        styles.insert("font-size".into(), "64px".into());
        styles.insert("color".into(), "rgb(17, 24, 39)".into());
        styles.insert("background-color".into(), "#fef3c7".into());
        styles.insert("padding".into(), "12px 24px".into());
        ElementHit {
            node_id: 7,
            tag: "h1".into(),
            id_attr: None,
            classes: vec!["h2".into(), "title".into()],
            selector: "h1.h2.title".into(),
            rect: Rect::new(120.0, 200.0, 840.0, 120.0),
            text: Some("Как работать с агентами".into()),
            byte_span: ByteSpan::new(100, 160),
            text_span: Some(ByteSpan::new(120, 150)),
            style_attr_span: None,
            open_tag_insert_pos: 118,
            line: 42,
            styles,
            editable_text: true,
        }
    }

    pub(crate) struct Fixture {
        pub board: Board,
        pub agents: Vec<AgentPresence>,
        pub claims: Vec<Claim>,
        pub broadcasts: Vec<AgentMessage>,
        pub pictures: HashMap<String, Picture>,
        pub images: HashMap<String, Image>,
        pub card_images: HashMap<String, Image>,
        pub selected: Vec<String>,
        pub element: ElementHit,
        pub hover: ElementHit,
        pub editor: InlineTextEditor,
        pub ink: Vec<Point>,
    }

    impl Fixture {
        pub(crate) fn new() -> Self {
            let mut pictures = HashMap::new();
            pictures.insert("ab1".to_string(), red_picture());
            let mut images = HashMap::new();
            images.insert("ab2".to_string(), solid_image(192, 108, Color::GREEN));
            let mut card_images = HashMap::new();
            card_images.insert("img".to_string(), solid_image(64, 32, Color::MAGENTA));
            let mut hover = element();
            hover.tag = "p".into();
            hover.classes = vec!["lead".into()];
            hover.rect = Rect::new(120.0, 360.0, 700.0, 60.0);
            let mut editor = InlineTextEditor::new(
                "ab1",
                "examples/demo-deck/01-cover.html",
                "h1.h2.title",
                ByteSpan::new(120, 150),
                "Как работать с агентами",
                Rect::new(120.0, 200.0, 840.0, 120.0),
            );
            editor.move_word_left(true);
            Self {
                board: rich_board(),
                agents: agents(),
                claims: vec![Claim {
                    target_id: "ab1".into(),
                    agent: "Opus".into(),
                    note: Some("hero copy".into()),
                    expires_at_ms: u64::MAX,
                }],
                broadcasts: vec![
                    AgentMessage {
                        id: "m1".into(),
                        agent: "Codex".into(),
                        text: "старое".into(),
                        card_id: None,
                        timestamp_ms: 1,
                    },
                    AgentMessage {
                        id: "m2".into(),
                        agent: "Opus".into(),
                        text: "Обновил заголовок на 1A".into(),
                        card_id: Some("ab1".into()),
                        timestamp_ms: 5,
                    },
                ],
                pictures,
                images,
                card_images,
                selected: vec!["ab1".into(), "note".into()],
                element: element(),
                hover,
                editor,
                ink: vec![
                    Point::new(50.0, 900.0),
                    Point::new(80.0, 930.0),
                    Point::new(140.0, 910.0),
                ],
            }
        }

        pub(crate) fn state<'a>(
            &'a self,
            theme: &'a Theme,
            camera: Camera,
            viewport: (f32, f32),
        ) -> SceneState<'a> {
            SceneState {
                board: &self.board,
                camera,
                viewport,
                theme,
                tool: ActiveTool::Marker,
                selected_cards: &self.selected,
                hovered_card: Some("ab2"),
                active_artboard_id: Some("ab1"),
                hovered_element: Some(&self.hover),
                selected_element: Some(&self.element),
                inline_editor: Some(&self.editor),
                note_edit: None,
                marquee: Some(Rect::new(-20.0, -20.0, 400.0, 300.0)),
                draft_wire: Some(("ab2".into(), Point::new(2500.0, 700.0))),
                draft_ink: Some(&self.ink),
                draft_shape: None,
                ink_color: InkColor::Ink,
                shape_figure: Figure::Rect,
                agents: &self.agents,
                claims: &self.claims,
                broadcasts: &self.broadcasts,
                artboard_pictures: &self.pictures,
                artboard_images: &self.images,
                artboard_details: None,
                card_images: &self.card_images,
                project_name: "Демо · Проект",
                fps: 118.6,
                status_toast: None,
                fast_camera: false,
                pdf_menu_open: false,
                pdf_selected_only: false,
                boards_menu: None,
            }
        }
    }

    pub(crate) fn empty_state<'a>(
        board: &'a Board,
        theme: &'a Theme,
        maps: &'a (HashMap<String, Picture>, HashMap<String, Image>),
    ) -> SceneState<'a> {
        SceneState {
            board,
            camera: Camera::default(),
            viewport: (1280.0, 800.0),
            theme,
            tool: ActiveTool::default(),
            selected_cards: &[],
            hovered_card: None,
            active_artboard_id: None,
            hovered_element: None,
            selected_element: None,
            inline_editor: None,
            note_edit: None,
            marquee: None,
            draft_wire: None,
            draft_ink: None,
            draft_shape: None,
            ink_color: InkColor::Ink,
            shape_figure: Figure::Rect,
            agents: &[],
            claims: &[],
            broadcasts: &[],
            artboard_pictures: &maps.0,
            artboard_images: &maps.1,
            artboard_details: None,
            card_images: &maps.1,
            project_name: "",
            fps: 0.0,
            status_toast: None,
            fast_camera: false,
            pdf_menu_open: false,
            pdf_selected_only: false,
            boards_menu: None,
        }
    }

    fn render(state: &SceneState<'_>) -> (Vec<HudHitTarget>, skia_safe::Image) {
        let (w, h) = (
            state.viewport.0.max(1.0) as i32,
            state.viewport.1.max(1.0) as i32,
        );
        let mut surface = surfaces::raster_n32_premul((w, h)).expect("surface");
        let targets = draw_canvas_scene(surface.canvas(), state);
        (targets, surface.image_snapshot())
    }

    fn pixel(img: &skia_safe::Image, x: i32, y: i32) -> Color {
        img.peek_pixels().expect("raster pixels").get_color((x, y))
    }

    fn close(a: Color, b: Color) -> bool {
        let d = |x: u8, y: u8| (i32::from(x) - i32::from(y)).abs();
        d(a.r(), b.r()) < 24 && d(a.g(), b.g()) < 24 && d(a.b(), b.b()) < 24
    }

    #[test]
    fn empty_board_renders_background_in_both_themes() {
        let board = Board::default();
        let maps = (HashMap::new(), HashMap::new());
        for theme in themes() {
            let state = empty_state(&board, &theme, &maps);
            let (targets, img) = render(&state);
            assert!(
                !targets.is_empty(),
                "HUD targets come back even on an empty board"
            );
            // A spot clear of HUD chrome and grid dots shows the canvas background.
            let bg = c4(theme.canvas_bg).to_color();
            let mut hits = 0;
            for (x, y) in [(300, 300), (301, 301), (305, 307), (640, 420), (900, 333)] {
                if close(pixel(&img, x, y), bg) {
                    hits += 1;
                }
            }
            assert!(hits >= 3, "background mostly canvas_bg");
        }
    }

    #[test]
    fn degenerate_inputs_do_not_panic() {
        let mut board = rich_board();
        board
            .cards
            .push(card(CardKind::Note, "nan", f64::NAN, 0.0, 10.0, 10.0));
        board
            .cards
            .push(card(CardKind::Artboard, "zero", 0.0, 0.0, 0.0, 0.0));
        let mut neg = card(CardKind::Shape, "neg", 0.0, 0.0, -50.0, -10.0);
        neg.figure = Some(Figure::Star);
        board.cards.push(neg);
        let maps = (HashMap::new(), HashMap::new());
        let theme = Theme::DARK;
        for (camera, viewport) in [
            (
                Camera {
                    x: f64::NAN,
                    y: f64::INFINITY,
                    z: f64::NAN,
                },
                (800.0, 600.0),
            ),
            (
                Camera {
                    x: 0.0,
                    y: 0.0,
                    z: 0.0,
                },
                (0.0, 0.0),
            ),
            (
                Camera {
                    x: -1e7,
                    y: 1e7,
                    z: 1e9,
                },
                (1.0, 1.0),
            ),
            (
                Camera {
                    x: 10.0,
                    y: 10.0,
                    z: 0.04,
                },
                (3840.0, 2160.0),
            ),
        ] {
            let mut state = empty_state(&board, &theme, &maps);
            state.camera = camera;
            state.viewport = viewport;
            let mut surface = surfaces::raster_n32_premul((64, 64)).unwrap();
            draw_canvas_scene(surface.canvas(), &state);
        }
    }

    #[test]
    fn a_settled_artboard_is_blitted_with_its_detail_when_sharp_images_are_painted_elsewhere() {
        use crate::textures::{ArtboardDetails, DetailNeed, DetailRequest};

        let mut board = Board::default();
        let mut ab = card(CardKind::Artboard, "ab", 0.0, 0.0, 480.0, 270.0);
        ab.viewport = Some([1920, 1080]);
        board.cards.push(ab);
        let mut recorder = skia_safe::PictureRecorder::new();
        recorder
            .begin_recording(SkRect::from_wh(1920.0, 1080.0), false)
            .clear(Color::GREEN);
        let picture = recorder.finish_recording_as_picture(None).expect("picture");
        // The artboard fills a 960 px wide view; its only image is half that wide.
        let maps = (
            HashMap::from([("ab".to_string(), picture.clone())]),
            HashMap::from([("ab".to_string(), solid_image(480, 270, Color::RED))]),
        );
        let theme = Theme::for_mode(crate::ThemeMode::Dark);
        let mut state = empty_state(&board, &theme, &maps);
        state.camera = Camera {
            x: 0.0,
            y: 0.0,
            z: 2.0,
        };
        state.viewport = (960.0, 540.0);
        let (left, right) = ((240, 200), (720, 200));

        // Nobody paints sharper images: at rest the picture is replayed.
        let (_, img) = render(&state);
        assert!(close(pixel(&img, left.0, left.1), Color::GREEN));

        // Sharper images are painted in the background: the image it has is drawn meanwhile.
        let no_details = HashMap::new();
        state.artboard_details = Some(&no_details);
        let (_, img) = render(&state);
        assert!(close(pixel(&img, left.0, left.1), Color::RED));
        assert!(close(pixel(&img, right.0, right.1), Color::RED));

        // A detail image of the right half arrives and is drawn over exactly that half.
        let need = DetailNeed::Sharp {
            source: SkRect::from_ltrb(960.0, 0.0, 1920.0, 1080.0),
            scale: 1.0,
        };
        let mut details = ArtboardDetails::default();
        let jobs = details.frame(&[DetailRequest {
            id: "ab",
            picture: &picture,
            need,
        }]);
        // One image pixel per screen pixel, as a real detail is.
        assert!(details.finish(
            "ab",
            jobs[0].ticket,
            Some(solid_image(480, 540, Color::BLUE))
        ));
        state.artboard_details = Some(details.images());
        let (_, img) = render(&state);
        assert!(close(pixel(&img, left.0, left.1), Color::RED));
        assert!(close(pixel(&img, right.0, right.1), Color::BLUE));
        assert!(close(pixel(&img, 474, 200), Color::RED));
        assert!(close(pixel(&img, 486, 200), Color::BLUE));
    }

    #[test]
    fn rich_board_renders_every_kind_with_overlays_in_both_themes() {
        let fx = Fixture::new();
        for theme in themes() {
            for camera in [
                Camera {
                    x: 100.0,
                    y: 100.0,
                    z: 0.5,
                },
                Camera {
                    x: 40.0,
                    y: 60.0,
                    z: 0.04,
                },
                Camera {
                    x: -300.0,
                    y: -200.0,
                    z: 8.0,
                },
                Camera::default(),
            ] {
                let state = fx.state(&theme, camera, (1440.0, 900.0));
                let (targets, _) = render(&state);
                assert!(targets.iter().any(|t| t.id == "inspector:edit-text"));
                assert!(targets.iter().any(|t| t.id == "exit-edit"));
            }
        }
    }

    #[test]
    fn artboard_picture_is_scaled_into_card_bounds() {
        let fx = Fixture::new();
        let theme = Theme::LIGHT;
        let mut state = fx.state(
            &theme,
            Camera {
                x: 100.0,
                y: 100.0,
                z: 0.5,
            },
            (1440.0, 900.0),
        );
        // Plain board view: no edit-mode overlays over the artboard.
        state.active_artboard_id = None;
        state.hovered_element = None;
        state.selected_element = None;
        state.inline_editor = None;
        state.marquee = None;
        state.selected_cards = &[];
        state.agents = &[];
        state.claims = &[];
        let (_, img) = render(&state);
        // ab1 world (0,0,960,540) → screen (100,100)-(580,370).
        // Header band: top 120/1080 of the artboard → screen y 100..130.
        assert!(
            close(pixel(&img, 340, 115), Color::BLUE),
            "header band from the picture"
        );
        assert!(
            close(pixel(&img, 340, 250), Color::RED),
            "body from the picture"
        );
        assert!(
            close(pixel(&img, 575, 365), Color::RED),
            "picture reaches the card corner"
        );
        // Just outside the card on the left: not red.
        assert!(!close(pixel(&img, 90, 250), Color::RED));
    }

    #[test]
    fn zoomed_out_artboards_blit_cached_images_and_zoomed_in_use_pictures() {
        let fx = Fixture::new();
        let theme = Theme::LIGHT;
        let mut images = HashMap::new();
        images.insert("ab1".to_string(), solid_image(480, 270, Color::GREEN));
        let mut state = fx.state(
            &theme,
            Camera {
                x: 100.0,
                y: 100.0,
                z: 0.25,
            },
            (1440.0, 900.0),
        );
        state.artboard_images = &images;
        state.active_artboard_id = None;
        state.hovered_element = None;
        state.selected_element = None;
        state.inline_editor = None;
        state.marquee = None;
        state.agents = &[];
        // At z=0.25 ab1 is 240px wide: the 480px cached image is sharp enough.
        let (_, img) = render(&state);
        assert!(close(pixel(&img, 200, 180), Color::GREEN));
        // At z=1 it is 960px wide: the vector picture wins.
        state.camera = Camera {
            x: 100.0,
            y: 100.0,
            z: 1.0,
        };
        let (_, img) = render(&state);
        assert!(close(pixel(&img, 400, 500), Color::RED));
    }

    #[test]
    fn rich_text_layout_isolates_tags_and_wraps() {
        let font = ui_font(14.0, Weight::Regular);
        let lines = layout_rich("Привет @Opus, глянь (@agent)\nновая строка", &font, 1000.0);
        assert_eq!(lines.len(), 2);
        let tags: Vec<_> = lines[0].iter().filter_map(|r| r.tag.clone()).collect();
        assert_eq!(tags, vec!["Opus".to_string(), "agent".to_string()]);
        assert!(lines[0].iter().any(|r| r.text == ","));
        assert!(lines[0].iter().any(|r| r.text == "("));
        let narrow = layout_rich("один два три четыре пять шесть", &font, 60.0);
        assert!(narrow.len() >= 3);
        for line in &narrow {
            for run in line {
                assert!(run.x + run.width <= 60.0 + 0.5 || line.len() == 1);
            }
        }
    }

    #[test]
    fn plain_wrap_covers_text_and_respects_width() {
        let font = ui_font(16.0, Weight::Regular);
        let text = "Холст «Салфетка» — веб-приложение\nдля работы с агентами";
        let lines = wrap_plain(text, &font, 120.0);
        assert!(lines.len() >= 3);
        let mut prev_end = 0;
        for (i, (s, e)) in lines.iter().copied().enumerate() {
            assert!(s <= e);
            assert!(text.is_char_boundary(s) && text.is_char_boundary(e));
            if i > 0 {
                assert!(s == prev_end || (s == prev_end + 1 && &text[prev_end..s] == "\n"));
            }
            prev_end = e;
            let piece = text[s..e].trim_end();
            assert!(text_width(&font, piece) <= 120.5 || piece.chars().count() == 1);
        }
        assert_eq!(prev_end, text.len());
    }

    #[test]
    fn helpers_behave() {
        assert_eq!(initials("Claude Code"), "CC");
        assert_eq!(initials("opus"), "O");
        assert_eq!(initials(""), "?");
        let c = css_color("#3b82f6").unwrap();
        assert!((c.r - 59.0 / 255.0).abs() < 1e-6);
        assert!(css_color("rgb(17, 24, 39)").is_some());
        assert!((css_color("rgba(0 0 0 / 0.5)").unwrap().a - 0.5).abs() < 1e-6);
        assert!(css_color("#zzz").is_none());
        assert!(css_color("calc(1px)").is_none());
        let font = ui_font(12.0, Weight::Regular);
        let cut = ellipsize(&font, "Как работать с агентами", 80.0);
        assert!(cut.ends_with('…'));
        assert!(text_width(&font, &cut) <= 80.0);
        assert_eq!(ellipsize(&font, "ok", 200.0), "ok");
        assert_eq!(ActiveTool::from_shortcut('p'), Some(ActiveTool::Pen));
        assert_eq!(
            ActiveTool::from_hit_id("tool:shape"),
            Some(ActiveTool::Shape)
        );
        assert_eq!(status_label(AgentStatus::WaitingForTag), "waiting");
        let vis = visible_world_rect(
            Camera {
                x: 100.0,
                y: 50.0,
                z: 0.5,
            },
            (800.0, 600.0),
        );
        assert_eq!(vis, Rect::new(-200.0, -100.0, 1600.0, 1200.0));
    }

    #[test]
    fn cyrillic_capable_font_is_found() {
        let font = ui_font(14.0, Weight::Regular);
        assert!(text_width(&font, "Ж") > 0.0);
    }
}
