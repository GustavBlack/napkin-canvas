//! World-anchored overlays painted above the board content: card hover/selection boxes with
//! resize handles and the connect port, the marquee, Artboard Edit mode DOM boxes (hover,
//! selection, 8 handles, spacing guides, badges), the live inline text editor and the named
//! multi-agent cursors.
//!
//! Everything is anchored to world coordinates but stroked in screen space, so outlines stay a
//! crisp 1.5px and badges stay legible at every zoom from 4% to 800%.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use canvas_html::InlineTextEditor;
use canvas_model::types::{AgentStatus, Camera, Card, CardKind, ElementHit, Point, Rect};
use skia_safe::paint::{Cap, Join};
use skia_safe::{Canvas, ClipOp, Color4f, Font, PathBuilder, PathEffect, RRect};

use crate::scene::{
    SceneState, SkRect, Weight, c4, centered_baseline, css_color, draw_pill, ellipsize, fill,
    screen_space, sk_rect, status_label, stroke, text_width, ui_font, with_alpha, world_to_screen,
    world_to_screen_rect, wrap_tracked,
};
use crate::theme::{Theme, make_element_font};

/// Side of a square resize handle, in screen px.
pub const HANDLE_SIZE: f32 = 8.0;
/// How far the connect port dot sits outside a card's right edge, in screen px.
pub const PORT_OFFSET: f32 = 14.0;
/// Radius of the connect port dot, in screen px.
pub const PORT_RADIUS: f32 = 5.0;
/// Caret blink half-period.
pub const CARET_BLINK_MS: u128 = 530;

/// One of the eight resize handles around a box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Handle {
    NorthWest,
    North,
    NorthEast,
    East,
    SouthEast,
    South,
    SouthWest,
    West,
}

impl Handle {
    /// All eight, clockwise from the top-left corner.
    pub const ALL: [Handle; 8] = [
        Self::NorthWest,
        Self::North,
        Self::NorthEast,
        Self::East,
        Self::SouthEast,
        Self::South,
        Self::SouthWest,
        Self::West,
    ];
    /// The four corners, clockwise from the top-left.
    pub const CORNERS: [Handle; 4] = [
        Self::NorthWest,
        Self::NorthEast,
        Self::SouthEast,
        Self::SouthWest,
    ];

    /// Where on a box this handle sits, as fractions of its width and height.
    pub fn anchor(self) -> (f64, f64) {
        match self {
            Self::NorthWest => (0.0, 0.0),
            Self::North => (0.5, 0.0),
            Self::NorthEast => (1.0, 0.0),
            Self::East => (1.0, 0.5),
            Self::SouthEast => (1.0, 1.0),
            Self::South => (0.5, 1.0),
            Self::SouthWest => (0.0, 1.0),
            Self::West => (0.0, 0.5),
        }
    }
}

/// Screen-space square of a handle centred on `anchor` of `screen_rect`.
pub fn handle_rect(screen_rect: Rect, handle: Handle) -> Rect {
    let (fx, fy) = handle.anchor();
    let s = f64::from(HANDLE_SIZE);
    Rect::new(
        screen_rect.x + screen_rect.w * fx - s / 2.0,
        screen_rect.y + screen_rect.h * fy - s / 2.0,
        s,
        s,
    )
}

/// Screen rects of a card's four corner resize handles (NW, NE, SE, SW) for hit-testing.
pub fn card_resize_handles(card_rect: Rect, camera: Camera) -> [(Handle, Rect); 4] {
    let sr = world_to_screen_rect(camera, card_rect);
    Handle::CORNERS.map(|h| (h, handle_rect(sr, h)))
}

/// Screen centre of the connect port dot beside a card's right edge.
pub fn card_connect_port(card_rect: Rect, camera: Camera) -> Point {
    let sr = world_to_screen_rect(camera, card_rect);
    Point::new(sr.right() + f64::from(PORT_OFFSET), sr.y + sr.h / 2.0)
}

/// An element box in artboard CSS px mapped onto its artboard card in world coordinates:
/// `(card.x + rect.x * sx, card.y + rect.y * sy)` with `sx = card.w / viewport_w`.
pub fn element_world_rect(card: &Card, element_rect: Rect) -> Rect {
    let (sx, sy) = artboard_scale(card);
    Rect::new(
        card.x + element_rect.x * sx,
        card.y + element_rect.y * sy,
        element_rect.w * sx,
        element_rect.h * sy,
    )
}

/// World units per artboard CSS px, horizontally and vertically.
pub fn artboard_scale(card: &Card) -> (f64, f64) {
    let [vw, vh] = card.viewport_or_default();
    (card.w / f64::from(vw.max(1)), card.h / f64::from(vh.max(1)))
}

/// Screen-space handles around an element's screen rect, clockwise from the top-left.
pub fn element_resize_handles(screen_rect: Rect) -> [(Handle, Rect); 8] {
    Handle::ALL.map(|h| (h, handle_rect(screen_rect, h)))
}

/// Compact element name: tag, `#id`, then up to two classes (`h1.h2.title`).
pub fn element_label(hit: &ElementHit) -> String {
    let mut s = hit.tag.clone();
    if let Some(id) = hit.id_attr.as_deref().filter(|i| !i.is_empty()) {
        s.push('#');
        s.push_str(id);
    }
    for class in hit.classes.iter().take(2) {
        s.push('.');
        s.push_str(class);
    }
    s
}

/// Draws every world-anchored overlay. Expects the camera transform that
/// [`crate::scene::draw_canvas_scene`] applies; draws in screen space internally.
pub fn draw_world_overlays(canvas: &Canvas, state: &SceneState<'_>) {
    let cam = state.effective_camera();
    screen_space(canvas, cam, |canvas| {
        let o = Overlays {
            canvas,
            state,
            theme: state.theme,
            cam,
            active: state.active_artboard(),
        };
        o.draw_edit_focus();
        o.draw_element_pins();
        o.draw_card_hover();
        o.draw_card_selection();
        o.draw_marquee();
        if let Some(card) = o.active {
            o.draw_edit_mode(card);
        }
        o.draw_agent_cursors();
    });
}

struct Overlays<'s, 'a> {
    canvas: &'s Canvas,
    state: &'s SceneState<'a>,
    theme: &'a Theme,
    cam: Camera,
    active: Option<&'a Card>,
}

impl<'a> Overlays<'_, 'a> {
    fn screen(&self, r: Rect) -> SkRect {
        sk_rect(world_to_screen_rect(self.cam, r))
    }

    fn on_screen(&self, r: SkRect, margin: f32) -> bool {
        let (vw, vh) = self.state.viewport;
        r.right() >= -margin
            && r.bottom() >= -margin
            && r.left() <= vw + margin
            && r.top() <= vh + margin
    }

    // -- board mode -----------------------------------------------------------------

    /// In Artboard Edit mode everything but the open artboard (and its title row) recedes.
    fn draw_edit_focus(&self) {
        let Some(card) = self.active else {
            return;
        };
        let sr = self.screen(card.rect());
        let (vw, vh) = self.state.viewport;
        let keep = SkRect::from_ltrb(
            sr.left() - 2.0,
            sr.top() - 28.0,
            sr.right() + 2.0,
            sr.bottom() + 2.0,
        );
        self.canvas.save();
        self.canvas.clip_rect(keep, ClipOp::Difference, true);
        self.canvas.draw_rect(
            SkRect::from_wh(vw.max(0.0), vh.max(0.0)),
            &fill(with_alpha(c4(self.theme.canvas_bg), 0.55)),
        );
        self.canvas.restore();
        self.canvas.draw_rect(
            sr.with_outset((0.5, 0.5)),
            &stroke(with_alpha(c4(self.theme.selection), 0.9), 1.5),
        );
    }

    /// Small markers on DOM elements that notes are pinned to; the pinned element and a
    /// dashed leader light up while its note is hovered or selected.
    fn draw_element_pins(&self) {
        let accent = c4(self.theme.accent);
        for note in self.state.board.cards.iter().filter(|c| c.kind.is_tagged()) {
            let Some(pin) = &note.pin else {
                continue;
            };
            let Some(board_card) = self.state.board.card(&pin.artboard_id) else {
                continue;
            };
            let ab = self.screen(board_card.rect());
            if ab.width() < 120.0 || !self.on_screen(ab, 16.0) {
                continue;
            }
            let er = self.screen(element_world_rect(board_card, pin.rect));
            let hot = self.state.is_selected(&note.id)
                || self.state.hovered_card == Some(note.id.as_str());
            let marker = (
                er.right().min(ab.right() - 8.0),
                er.top().max(ab.top() + 8.0),
            );
            if hot {
                self.canvas
                    .draw_rect(er, &stroke(with_alpha(accent, 0.9), 1.5));
                let nr = self.screen(note.rect());
                let mut leader = stroke(with_alpha(accent, 0.7), 1.25);
                leader.set_path_effect(PathEffect::dash(&[4.0, 4.0], 0.0));
                let target = (nr.left(), nr.top() + nr.height().min(24.0));
                self.canvas.draw_line(marker, target, &leader);
            }
            self.canvas
                .draw_circle(marker, 6.5, &fill(c4(self.theme.hud_bg)));
            self.canvas.draw_circle(marker, 5.0, &fill(accent));
            self.canvas
                .draw_circle(marker, 1.8, &fill(Color4f::new(1.0, 1.0, 1.0, 1.0)));
        }
    }

    fn draw_card_hover(&self) {
        let Some(id) = self.state.hovered_card else {
            return;
        };
        if self.state.is_selected(id) || self.state.active_artboard_id == Some(id) {
            return;
        }
        let Some(card) = self.state.board.card(id) else {
            return;
        };
        let sr = self.screen(card.rect());
        let radius = card_radius(card);
        self.canvas.draw_rrect(
            RRect::new_rect_xy(sr.with_outset((1.0, 1.0)), radius, radius),
            &stroke(c4(self.theme.hover), 1.5),
        );
    }

    fn draw_card_selection(&self) {
        let selection = c4(self.theme.selection);
        let cards: Vec<&Card> = self
            .state
            .selected_cards
            .iter()
            .filter(|id| self.state.active_artboard_id != Some(id.as_str()))
            .filter_map(|id| self.state.board.card(id))
            .collect();
        for card in &cards {
            let sr = self.screen(card.rect());
            if !self.on_screen(sr, 24.0) {
                continue;
            }
            let radius = card_radius(card);
            self.canvas.draw_rrect(
                RRect::new_rect_xy(sr.with_outset((1.0, 1.0)), radius, radius),
                &stroke(selection, 1.5),
            );
        }
        match cards.as_slice() {
            [] => {}
            [card] => {
                let rect = world_to_screen_rect(self.cam, card.rect());
                if rect.w >= 24.0 && rect.h >= 16.0 {
                    for (_, h) in card_resize_handles(card.rect(), self.cam) {
                        draw_handle(self.canvas, sk_rect(h), selection);
                    }
                }
                if !matches!(card.kind, CardKind::Ink | CardKind::Area) {
                    let p = card_connect_port(card.rect(), self.cam);
                    let c = (p.x as f32, p.y as f32);
                    self.canvas
                        .draw_circle(c, PORT_RADIUS + 1.5, &fill(c4(self.theme.hud_bg)));
                    self.canvas.draw_circle(c, PORT_RADIUS, &fill(selection));
                    self.canvas
                        .draw_circle(c, 1.8, &fill(Color4f::new(1.0, 1.0, 1.0, 1.0)));
                }
            }
            many => {
                // Group bounds around a multi-selection.
                let rects: Vec<Rect> = many.iter().map(|c| c.rect()).collect();
                if let Some(b) = canvas_model::geometry::bounds(&rects) {
                    let sr = self.screen(b).with_outset((6.0, 6.0));
                    let mut dashed = stroke(with_alpha(selection, 0.8), 1.0);
                    dashed.set_path_effect(PathEffect::dash(&[4.0, 3.0], 0.0));
                    self.canvas.draw_rect(sr, &dashed);
                }
            }
        }
    }

    fn draw_marquee(&self) {
        let Some(m) = self.state.marquee else {
            return;
        };
        // Normalise a box dragged up/left.
        let m = Rect::new(m.x.min(m.x + m.w), m.y.min(m.y + m.h), m.w.abs(), m.h.abs());
        let sr = self.screen(m);
        self.canvas
            .draw_rect(sr, &fill(c4(self.theme.selection_fill)));
        self.canvas
            .draw_rect(sr, &stroke(c4(self.theme.selection), 1.0));
    }

    // -- Artboard Edit mode ----------------------------------------------------------

    fn draw_edit_mode(&self, card: &'a Card) {
        let ab = self.screen(card.rect());
        let selected = self.state.selected_element;
        let hovered = self
            .state
            .hovered_element
            .filter(|h| selected.is_none_or(|s| s.node_id != h.node_id || s.rect != h.rect));
        let blue = c4(self.theme.selection);

        self.canvas.save();
        self.canvas
            .clip_rect(ab.with_outset((40.0, 40.0)), ClipOp::Intersect, true);

        if let Some(hit) = hovered {
            let er = self.screen(element_world_rect(card, hit.rect));
            self.canvas.draw_rect(er, &stroke(blue, 1.5));
            let label = format!(
                "{} · {}×{}",
                element_label(hit),
                hit.rect.w.round() as i64,
                hit.rect.h.round() as i64
            );
            self.draw_badge(&label, er, ab, blue, false);
        }

        if let Some(hit) = selected {
            let er = self.screen(element_world_rect(card, hit.rect));
            let editing = self
                .state
                .inline_editor
                .is_some_and(|e| e.artboard_id == card.id && e.selector == hit.selector);
            self.draw_agent_element_rings(card, hit, er);
            if !editing {
                if let Some(h) = hovered {
                    self.draw_measure(card, hit, h);
                } else {
                    self.draw_spacing_guides(card, hit, er, ab);
                }
            }
            let accent = c4(self.theme.accent);
            if !editing {
                self.canvas.draw_rect(er, &stroke(accent, 2.0));
                let sr = world_to_screen_rect(self.cam, element_world_rect(card, hit.rect));
                let show_tb = sr.w >= 56.0 && sr.h >= 40.0;
                let show_lr = sr.h >= 40.0;
                for (kind, h) in element_resize_handles(sr) {
                    let show = match kind {
                        Handle::North | Handle::South => show_tb,
                        Handle::East | Handle::West => show_lr,
                        _ => true,
                    };
                    if show {
                        draw_handle(self.canvas, sk_rect(h), accent);
                    }
                }
            }
            if !editing {
                let label = if hit.line > 0 {
                    format!("{} · L{}", element_label(hit), hit.line)
                } else {
                    element_label(hit)
                };
                self.draw_badge(&label, er, ab, accent, true);
            }
        }
        self.canvas.restore();

        if let Some(editor) = self.state.inline_editor
            && editor.artboard_id == card.id
        {
            self.draw_inline_editor(card, editor);
        }
    }

    /// Agent-colored rings when a live agent works on the selected element.
    fn draw_agent_element_rings(&self, card: &Card, hit: &ElementHit, er: SkRect) {
        for (k, agent) in self
            .state
            .agents
            .iter()
            .filter(|a| {
                a.card_id.as_deref() == Some(card.id.as_str())
                    && a.element_selector.as_deref() == Some(hit.selector.as_str())
            })
            .take(3)
            .enumerate()
        {
            let color = self.state.agent_color_of(&agent.name);
            let ring = er.with_outset((4.0 + k as f32 * 3.0, 4.0 + k as f32 * 3.0));
            let mut dashed = stroke(color, 1.5);
            dashed.set_path_effect(PathEffect::dash(&[5.0, 3.0], 0.0));
            self.canvas.draw_rect(ring, &dashed);
            let font = ui_font(10.0, Weight::Bold);
            let w = text_width(&font, &agent.name) + 10.0;
            let chip = SkRect::from_xywh(ring.right() - w, ring.top() - 16.0, w, 15.0);
            self.canvas
                .draw_rrect(RRect::new_rect_xy(chip, 3.0, 3.0), &fill(color));
            self.canvas.draw_str(
                &agent.name,
                (chip.left() + 5.0, centered_baseline(&font, chip.center_y())),
                &font,
                &fill(Color4f::new(1.0, 1.0, 1.0, 1.0)),
            );
        }
    }

    /// Small solid badge above (hover) or below (selection) an element, kept inside the view.
    fn draw_badge(&self, label: &str, er: SkRect, ab: SkRect, color: Color4f, below: bool) {
        let font = ui_font(10.5, Weight::Medium);
        let text = ellipsize(&font, label, 280.0);
        let w = text_width(&font, &text) + 12.0;
        let h = 18.0;
        let x = er
            .left()
            .max(ab.left())
            .min(self.state.viewport.0 - w - 4.0)
            .max(4.0);
        let mut y = if below {
            er.bottom() + 4.0
        } else {
            er.top() - h - 4.0
        };
        if !below && y < ab.top() {
            y = er.top() + 4.0;
        }
        if below && y + h > self.state.viewport.1 {
            y = er.bottom() - h - 4.0;
        }
        let r = SkRect::from_xywh(x, y, w, h);
        self.canvas
            .draw_rrect(RRect::new_rect_xy(r, 4.0, 4.0), &fill(color));
        self.canvas.draw_str(
            &text,
            (r.left() + 6.0, centered_baseline(&font, r.center_y())),
            &font,
            &fill(Color4f::new(1.0, 1.0, 1.0, 1.0)),
        );
    }

    /// Distances from the selected element to the artboard edges (Figma's Alt-measure).
    fn draw_spacing_guides(&self, card: &Card, hit: &ElementHit, er: SkRect, ab: SkRect) {
        let [vw, vh] = card.viewport_or_default();
        let r = hit.rect;
        let (cx, cy) = (er.center_x(), er.center_y());
        let guides = [
            ((ab.left(), cy), (er.left(), cy), r.x),
            (
                (er.right(), cy),
                (ab.right(), cy),
                f64::from(vw) - r.right(),
            ),
            ((cx, ab.top()), (cx, er.top()), r.y),
            (
                (cx, er.bottom()),
                (cx, ab.bottom()),
                f64::from(vh) - r.bottom(),
            ),
        ];
        for (a, b, css) in guides {
            self.draw_guide(a, b, css);
        }
    }

    /// Gaps between the selected element and the hovered one.
    fn draw_measure(&self, card: &Card, sel: &ElementHit, hov: &ElementHit) {
        let s = sel.rect;
        let h = hov.rect;
        let to_screen = |x: f64, y: f64| {
            let (sx, sy) = artboard_scale(card);
            let p = world_to_screen(self.cam, Point::new(card.x + x * sx, card.y + y * sy));
            (p.x as f32, p.y as f32)
        };
        // Horizontal gap, measured along the middle of the vertical overlap (or the selection).
        let mid_y = {
            let top = s.y.max(h.y);
            let bottom = s.bottom().min(h.bottom());
            if bottom > top {
                (top + bottom) / 2.0
            } else {
                s.y + s.h / 2.0
            }
        };
        if h.x >= s.right() {
            self.draw_guide(
                to_screen(s.right(), mid_y),
                to_screen(h.x, mid_y),
                h.x - s.right(),
            );
        } else if h.right() <= s.x {
            self.draw_guide(
                to_screen(h.right(), mid_y),
                to_screen(s.x, mid_y),
                s.x - h.right(),
            );
        }
        let mid_x = {
            let left = s.x.max(h.x);
            let right = s.right().min(h.right());
            if right > left {
                (left + right) / 2.0
            } else {
                s.x + s.w / 2.0
            }
        };
        if h.y >= s.bottom() {
            self.draw_guide(
                to_screen(mid_x, s.bottom()),
                to_screen(mid_x, h.y),
                h.y - s.bottom(),
            );
        } else if h.bottom() <= s.y {
            self.draw_guide(
                to_screen(mid_x, h.bottom()),
                to_screen(mid_x, s.y),
                s.y - h.bottom(),
            );
        }
        // Containment: show the insets of the selection inside the hovered box.
        if h.x <= s.x && h.y <= s.y && h.right() >= s.right() && h.bottom() >= s.bottom() {
            let cy = s.y + s.h / 2.0;
            let cx = s.x + s.w / 2.0;
            self.draw_guide(to_screen(h.x, cy), to_screen(s.x, cy), s.x - h.x);
            self.draw_guide(
                to_screen(s.right(), cy),
                to_screen(h.right(), cy),
                h.right() - s.right(),
            );
            self.draw_guide(to_screen(cx, h.y), to_screen(cx, s.y), s.y - h.y);
            self.draw_guide(
                to_screen(cx, s.bottom()),
                to_screen(cx, h.bottom()),
                h.bottom() - s.bottom(),
            );
        }
    }

    /// One red/magenta distance line with end ticks and a CSS-px label.
    fn draw_guide(&self, a: (f32, f32), b: (f32, f32), css: f64) {
        let len = (b.0 - a.0).hypot(b.1 - a.1);
        if css <= 0.5 || len < 6.0 {
            return;
        }
        let color = c4(self.theme.guide);
        let line = stroke(color, 1.0);
        self.canvas.draw_line(a, b, &line);
        let horizontal = (b.1 - a.1).abs() < (b.0 - a.0).abs();
        for p in [a, b] {
            if horizontal {
                self.canvas
                    .draw_line((p.0, p.1 - 4.0), (p.0, p.1 + 4.0), &line);
            } else {
                self.canvas
                    .draw_line((p.0 - 4.0, p.1), (p.0 + 4.0, p.1), &line);
            }
        }
        if len < 28.0 {
            return;
        }
        let font = ui_font(10.0, Weight::Bold);
        let label = format_css_px(css);
        let w = text_width(&font, &label) + 8.0;
        let mid = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
        let r = SkRect::from_xywh(mid.0 - w / 2.0, mid.1 - 8.0, w, 16.0);
        self.canvas
            .draw_rrect(RRect::new_rect_xy(r, 3.0, 3.0), &fill(color));
        self.canvas.draw_str(
            &label,
            (r.left() + 4.0, centered_baseline(&font, r.center_y())),
            &font,
            &fill(Color4f::new(1.0, 1.0, 1.0, 1.0)),
        );
    }

    // -- inline text editor ------------------------------------------------------------

    fn draw_inline_editor(&self, card: &Card, editor: &InlineTextEditor) {
        let canvas = self.canvas;
        let er = self.screen(element_world_rect(card, editor.rect));
        if !self.on_screen(er, 8.0) {
            return;
        }
        let accent = c4(self.theme.accent);
        let styles = self
            .state
            .selected_element
            .filter(|s| s.selector == editor.selector)
            .map(|s| &s.styles);

        // Screen px per artboard CSS px.
        let scale = if editor.rect.w > 0.0 {
            er.width() / editor.rect.w as f32
        } else {
            let (_, sy) = artboard_scale(card);
            (sy * self.cam.z) as f32
        };
        let (ink, backdrop) = inline_editor_colors(styles);
        let metrics =
            inline_editor_metrics(styles, editor.face.as_ref(), editor.rect.h as f32, scale);
        let size = metrics.font.size();
        let line_h = metrics.line_height;
        let text = editor.display_text();
        let caret_on = caret_visible();
        if size < 2.0 || !size.is_finite() {
            draw_editor_backdrop(canvas, backdrop, accent, er);
            if caret_on {
                canvas.draw_rect(
                    SkRect::from_xywh(er.left(), er.top(), 1.5, er.height().max(4.0)),
                    &fill(accent),
                );
            }
            return;
        }
        let font = &metrics.font;
        let (_, m) = font.metrics();
        let max_w = er.width().max(size);
        let lines = metrics.wrap(&text, max_w);
        let line_widths: Vec<f32> = lines
            .iter()
            .map(|&(s, e)| metrics.width(&text[s..e]))
            .collect();
        let text_h = line_h * lines.len() as f32;
        let text_w = line_widths.iter().copied().fold(0.0_f32, f32::max);
        let box_w = er.width().max(text_w);
        let grown = SkRect::from_xywh(er.left(), er.top(), box_w, er.height().max(text_h));
        draw_editor_backdrop(canvas, backdrop, accent, grown);
        let line_left = |i: usize| {
            let lw = line_widths.get(i).copied().unwrap_or(0.0);
            match metrics.align {
                InlineTextAlign::Left => er.left(),
                InlineTextAlign::Center => er.left() + (box_w - lw) * 0.5,
                InlineTextAlign::Right => er.left() + (box_w - lw),
            }
        };
        let baseline = |i: usize| {
            er.top() + i as f32 * line_h - m.ascent + (line_h - (m.descent - m.ascent)) / 2.0
        };
        let x_at = |i: usize, line: (usize, usize), off: usize| {
            let off = off.clamp(line.0, line.1);
            line_left(i) + metrics.width(&text[line.0..off])
        };

        // Selection highlight (buffer offsets shifted past any preedit).
        if let Some((s, e)) = editor.selected_range() {
            let shift = |o: usize| {
                if o > editor.cursor {
                    o + editor.preedit.as_deref().map_or(0, str::len)
                } else {
                    o
                }
            };
            let (s, e) = (shift(s), shift(e));
            let hl = fill(with_alpha(accent, 0.28));
            for (i, &line) in lines.iter().enumerate() {
                if e <= line.0 || s > line.1 || (s == line.1 && e > line.1) {
                    continue;
                }
                let x0 = x_at(i, line, s);
                let x1 = x_at(i, line, e).max(x0 + 2.0);
                let top = er.top() + i as f32 * line_h;
                canvas.draw_rect(SkRect::from_ltrb(x0, top, x1, top + line_h), &hl);
            }
        }

        let paint = fill(ink);
        for (i, &(s, e)) in lines.iter().enumerate() {
            let (left, base) = (line_left(i), baseline(i));
            if metrics.tracking == 0.0 {
                canvas.draw_str(&text[s..e], (left, base), font, &paint);
                continue;
            }
            // Letter-spaced text is set a character at a time, where `x_at` puts the caret.
            let mut buf = [0u8; 4];
            for (off, ch) in text[s..e].char_indices() {
                let x = left + metrics.width(&text[s..s + off]);
                canvas.draw_str(ch.encode_utf8(&mut buf), (x, base), font, &paint);
            }
        }

        // IME composition underline.
        if let Some((ps, pe)) = editor.preedit_range() {
            let ul = stroke(ink, (size * 0.06).clamp(1.0, 2.5));
            for (i, &line) in lines.iter().enumerate() {
                if pe <= line.0 || ps >= line.1 {
                    continue;
                }
                let y = baseline(i) + m.descent * 0.5;
                canvas.draw_line((x_at(i, line, ps), y), (x_at(i, line, pe), y), &ul);
            }
        }

        // Caret.
        if caret_on {
            let off = editor.display_cursor().min(text.len());
            let idx = caret_line(&lines, off);
            let line = lines[idx];
            let x = x_at(idx, line, off);
            let top = er.top() + idx as f32 * line_h + line_h * 0.08;
            let w = (size * 0.05).clamp(1.5, 2.5);
            canvas.draw_rect(
                SkRect::from_xywh(x - w / 2.0, top, w, line_h * 0.84),
                &fill(accent),
            );
        }
    }

    // -- agent cursors ---------------------------------------------------------------

    fn draw_agent_cursors(&self) {
        for agent in self.state.agents {
            let Some(p) = agent.cursor else {
                continue;
            };
            let sp = world_to_screen(self.cam, p);
            let (x, y) = (sp.x as f32, sp.y as f32);
            let (vw, vh) = self.state.viewport;
            if !(x.is_finite() && y.is_finite())
                || x < -40.0
                || y < -40.0
                || x > vw + 40.0
                || y > vh + 40.0
            {
                continue;
            }
            let color = self.state.agent_color_of(&agent.name);
            draw_pointer(self.canvas, x, y, color);
            let label = format!("{} · {}", agent.name, status_label(agent.status));
            let font = ui_font(11.0, Weight::Medium);
            let text = ellipsize(&font, &label, 220.0);
            let w = text_width(&font, &text) + 16.0;
            let r = SkRect::from_xywh(x + 12.0, y + 17.0, w, 20.0);
            let dim = agent.status == AgentStatus::Idle;
            draw_pill(
                self.canvas,
                r,
                with_alpha(color, if dim { 0.75 } else { 1.0 }),
                None,
            );
            self.canvas.draw_str(
                &text,
                (r.left() + 8.0, centered_baseline(&font, r.center_y())),
                &font,
                &fill(Color4f::new(1.0, 1.0, 1.0, 1.0)),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Screen corner radius matching how each card kind is drawn.
fn card_radius(card: &Card) -> f32 {
    match card.kind {
        CardKind::Note => 10.0,
        CardKind::Area => 14.0,
        CardKind::Image => 8.0,
        CardKind::Idea => 4.0,
        _ => 2.0,
    }
}

/// Horizontal alignment of text inside the inline editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineTextAlign {
    Left,
    Center,
    Right,
}

/// Resolved Skia font, line height, letter-spacing and alignment shared by
/// [`draw_world_overlays`] and pointer-to-caret hit-testing so clicks land on the exact
/// rendered glyph.
pub struct InlineEditorMetrics {
    pub font: Font,
    pub line_height: f32,
    pub align: InlineTextAlign,
    /// Px added after every character (CSS `letter-spacing`), at the font's scale.
    pub tracking: f32,
}

impl InlineEditorMetrics {
    /// Advance width of `s` as the element sets it.
    pub fn width(&self, s: &str) -> f32 {
        text_width(&self.font, s) + self.tracking * s.chars().count() as f32
    }

    /// Byte ranges of the lines `text` wraps into within `max_w`.
    pub fn wrap(&self, text: &str, max_w: f32) -> Vec<(usize, usize)> {
        wrap_tracked(text, &self.font, max_w, self.tracking)
    }
}

/// Computes inline-editor typography at `scale` (1.0 for CSS-px hit-testing, or screen px per
/// CSS px when drawing) from the element's computed CSS styles, and from `face`, the font file
/// its text is set in, when its first font family is not one the system has.
pub fn inline_editor_metrics(
    styles: Option<&BTreeMap<String, String>>,
    face: Option<&peniko::FontData>,
    fallback_rect_h: f32,
    scale: f32,
) -> InlineEditorMetrics {
    let css_size = styles
        .and_then(|s| s.get("font-size"))
        .and_then(|v| parse_css_px(v))
        .unwrap_or(if fallback_rect_h > 0.0 && fallback_rect_h <= 80.0 {
            fallback_rect_h * 0.62
        } else {
            24.0
        });
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let size = (css_size * scale).max(1.0);
    let css_line_h = styles
        .and_then(|s| s.get("line-height"))
        .and_then(|v| parse_css_line_height(v, css_size))
        .unwrap_or_else(|| {
            if fallback_rect_h > css_size * 0.9 && fallback_rect_h < css_size * 1.65 {
                fallback_rect_h
            } else {
                css_size * 1.2
            }
        });
    let line_height = (css_line_h * scale).max(size * 0.95);
    let family = styles
        .and_then(|s| s.get("font-family"))
        .map(String::as_str);
    let weight = styles
        .and_then(|s| s.get("font-weight"))
        .map(String::as_str);
    let italic = styles.and_then(|s| s.get("font-style")).is_some_and(|v| {
        let l = v.trim().to_ascii_lowercase();
        l.starts_with("italic") || l.starts_with("oblique")
    });
    let align = match styles
        .and_then(|s| s.get("text-align"))
        .map(|v| v.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("center" | "-webkit-center") => InlineTextAlign::Center,
        Some("right" | "end" | "-webkit-right") => InlineTextAlign::Right,
        _ => InlineTextAlign::Left,
    };
    // Computed `letter-spacing` is `normal` or a px length; tight display type is negative.
    let tracking = styles
        .and_then(|s| s.get("letter-spacing"))
        .and_then(|v| v.trim().strip_suffix("px")?.trim().parse::<f32>().ok())
        .filter(|px| px.is_finite())
        .map_or(0.0, |px| px.clamp(-0.5 * css_size, 2.0 * css_size) * scale);
    InlineEditorMetrics {
        font: make_element_font(family, weight, italic, size, face),
        line_height,
        align,
        tracking,
    }
}

fn parse_css_line_height(v: &str, font_size: f32) -> Option<f32> {
    let v = v.trim();
    if v.eq_ignore_ascii_case("normal") {
        return None;
    }
    if let Some(pct) = v.strip_suffix('%') {
        let n = pct.trim().parse::<f32>().ok()?;
        let px = font_size * n / 100.0;
        return (px.is_finite() && px > 0.0).then_some(px);
    }
    if v.ends_with("px") || v.ends_with("rem") || v.ends_with("em") {
        return parse_css_px(v);
    }
    let unitless = v.parse::<f32>().ok()?;
    let px = font_size * unitless;
    (px.is_finite() && px > 0.0).then_some(px)
}

fn inline_editor_colors(styles: Option<&BTreeMap<String, String>>) -> (Color4f, Color4f) {
    let ink = styles
        .and_then(|s| s.get("color"))
        .and_then(|v| css_color(v))
        .filter(|c| c.a > 0.05)
        .unwrap_or(Color4f::new(0.08, 0.09, 0.11, 1.0));
    let bg = styles
        .and_then(|s| s.get("background-color"))
        .and_then(|v| css_color(v))
        .filter(|c| c.a > 0.65)
        .map(|c| Color4f::new(c.r, c.g, c.b, 1.0))
        .unwrap_or_else(|| {
            let luma = 0.2126 * ink.r + 0.7152 * ink.g + 0.0722 * ink.b;
            if luma < 0.52 {
                Color4f::new(1.0, 1.0, 1.0, 1.0)
            } else {
                Color4f::new(0.08, 0.09, 0.11, 1.0)
            }
        });
    (ink, bg)
}

fn draw_editor_backdrop(canvas: &Canvas, backdrop: Color4f, accent: Color4f, r: SkRect) {
    let box_r = RRect::new_rect_xy(r.with_outset((3.0, 2.0)), 3.0, 3.0);
    canvas.draw_rrect(box_r, &fill(backdrop));
    canvas.draw_rrect(box_r, &stroke(with_alpha(accent, 0.9), 1.5));
}

/// White square with a colored outline.
fn draw_handle(canvas: &Canvas, r: SkRect, color: Color4f) {
    let rr = RRect::new_rect_xy(r, 1.5, 1.5);
    canvas.draw_rrect(rr, &fill(Color4f::new(1.0, 1.0, 1.0, 1.0)));
    canvas.draw_rrect(rr, &stroke(color, 1.5));
}

/// Figma-style pointer arrow with its tip at `(x, y)`.
fn draw_pointer(canvas: &Canvas, x: f32, y: f32, color: Color4f) {
    let mut b = PathBuilder::new();
    b.move_to((x, y))
        .line_to((x, y + 17.0))
        .line_to((x + 4.4, y + 12.8))
        .line_to((x + 7.4, y + 19.4))
        .line_to((x + 10.2, y + 18.2))
        .line_to((x + 7.3, y + 11.8))
        .line_to((x + 13.0, y + 11.8))
        .close();
    let path = b.detach();
    let mut shadow = fill(Color4f::new(0.0, 0.0, 0.0, 0.25));
    shadow.set_mask_filter(skia_safe::MaskFilter::blur(
        skia_safe::BlurStyle::Normal,
        1.5,
        false,
    ));
    canvas.save();
    canvas.translate((0.0, 1.0));
    canvas.draw_path(&path, &shadow);
    canvas.restore();
    canvas.draw_path(&path, &fill(color));
    let mut edge = stroke(Color4f::new(1.0, 1.0, 1.0, 1.0), 1.25);
    edge.set_stroke_join(Join::Round);
    edge.set_stroke_cap(Cap::Round);
    canvas.draw_path(&path, &edge);
}

/// Index of the line the caret at byte `off` belongs to (a soft-wrapped line end moves the
/// caret to the start of the next line).
fn caret_line(lines: &[(usize, usize)], off: usize) -> usize {
    let mut best = 0;
    for (i, &(s, e)) in lines.iter().enumerate() {
        if off >= s && off <= e {
            best = i;
            let soft_wrap_end = off == e && lines.get(i + 1).is_some_and(|n| n.0 == e);
            if !soft_wrap_end {
                return i;
            }
        }
    }
    best
}

static CARET_EPOCH: OnceLock<Instant> = OnceLock::new();
static CARET_RESET_MS: AtomicU64 = AtomicU64::new(0);

/// Keeps the inline text caret solidly visible for one full blink half-period after a keystroke,
/// caret move, or click.
pub fn reset_caret_blink() {
    let now = CARET_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64;
    CARET_RESET_MS.store(now, Ordering::Relaxed);
}

pub(crate) fn caret_visible() -> bool {
    let now = CARET_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let since = u128::from(now.saturating_sub(CARET_RESET_MS.load(Ordering::Relaxed)));
    (since / CARET_BLINK_MS).is_multiple_of(2)
}

/// `"64px"` / `"1.5rem"` / `"18"` → CSS px (rem/em at 16px).
fn parse_css_px(v: &str) -> Option<f32> {
    let v = v.trim();
    let (num, mul) = if let Some(n) = v.strip_suffix("px") {
        (n, 1.0)
    } else if let Some(n) = v.strip_suffix("rem") {
        (n, 16.0)
    } else if let Some(n) = v.strip_suffix("em") {
        (n, 16.0)
    } else {
        (v, 1.0)
    };
    let px = num.trim().parse::<f32>().ok()? * mul;
    (px.is_finite() && px > 0.0).then_some(px)
}

fn format_css_px(v: f64) -> String {
    if (v - v.round()).abs() < 0.05 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.1}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::draw_canvas_scene;
    use crate::scene::tests::{Fixture, card, element};
    use crate::theme::Theme;
    use skia_safe::surfaces;

    #[test]
    fn element_rects_map_from_css_px_to_world() {
        let mut ab = card(CardKind::Artboard, "ab", 100.0, 50.0, 960.0, 540.0);
        ab.viewport = Some([1920, 1080]);
        let r = element_world_rect(&ab, Rect::new(120.0, 200.0, 840.0, 120.0));
        assert_eq!(r, Rect::new(160.0, 150.0, 420.0, 60.0));
        let handles = element_resize_handles(Rect::new(0.0, 0.0, 100.0, 50.0));
        assert_eq!(handles.len(), 8);
        assert_eq!(handles[4].0, Handle::SouthEast);
        assert_eq!(handles[4].1, Rect::new(96.0, 46.0, 8.0, 8.0));
        let cam = Camera {
            x: 10.0,
            y: 20.0,
            z: 2.0,
        };
        let corners = card_resize_handles(Rect::new(0.0, 0.0, 50.0, 25.0), cam);
        assert_eq!(corners[0].1, Rect::new(6.0, 16.0, 8.0, 8.0));
        let port = card_connect_port(Rect::new(0.0, 0.0, 50.0, 25.0), cam);
        assert_eq!(port, Point::new(124.0, 45.0));
    }

    #[test]
    fn labels_and_units() {
        let hit = element();
        assert_eq!(element_label(&hit), "h1.h2.title");
        assert_eq!(parse_css_px("64px"), Some(64.0));
        assert_eq!(parse_css_px("1.5rem"), Some(24.0));
        assert_eq!(parse_css_px("auto"), None);
        assert_eq!(format_css_px(120.0), "120");
        assert_eq!(format_css_px(12.25), "12.2");
        let lines = [(0, 5), (5, 9), (10, 12)];
        assert_eq!(caret_line(&lines, 5), 1);
        assert_eq!(caret_line(&lines, 9), 1);
        assert_eq!(caret_line(&lines, 12), 2);
    }

    #[test]
    fn edit_mode_overlays_render_with_preedit_and_selection() {
        let mut fx = Fixture::new();
        fx.editor.set_preedit(Some("ко".into()));
        for theme in [Theme::LIGHT, Theme::DARK] {
            for z in [0.04, 0.3, 1.0, 8.0] {
                let state = fx.state(
                    &theme,
                    Camera {
                        x: 50.0,
                        y: 80.0,
                        z,
                    },
                    (1280.0, 800.0),
                );
                let mut surface = surfaces::raster_n32_premul((1280, 800)).unwrap();
                draw_canvas_scene(surface.canvas(), &state);
            }
        }
        // Selection only, hovered element contained in the selection's parent (measure path).
        let mut fx = Fixture::new();
        fx.hover.rect = Rect::new(80.0, 160.0, 1000.0, 400.0);
        fx.editor.select_all();
        let theme = Theme::LIGHT;
        let state = fx.state(
            &theme,
            Camera {
                x: 0.0,
                y: 0.0,
                z: 1.0,
            },
            (1280.0, 800.0),
        );
        let mut surface = surfaces::raster_n32_premul((1280, 800)).unwrap();
        draw_canvas_scene(surface.canvas(), &state);
    }
}
