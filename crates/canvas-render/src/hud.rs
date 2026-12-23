//! Screen-space HUD chrome: project pill and the board menu under it, live agent strip with PDF / theme / FPS, the floating
//! tool bar, zoom pill + minimap, the element inspector in Artboard Edit mode, and the
//! toast / latest-broadcast pill.
//!
//! [`hud_layout`] gives the fixed button rects for a viewport so the app can hit-test without
//! drawing; [`draw_hud`] draws everything and returns every hit target of that frame
//! (including dynamic ones: agent avatars, the exit-edit pill, inspector actions, the toast).
//! Later targets sit on top of earlier ones; [`hud_hit_test`] honours that.

use canvas_model::geometry::bounds;
use canvas_model::types::{
    AgentStatus, Board, Camera, CardKind, ElementHit, Figure, InkColor, Point, Rect,
};
use skia_safe::paint::{Cap, Join};
use skia_safe::{BlurStyle, Canvas, ClipOp, Color4f, MaskFilter, PathBuilder, PathEffect, RRect};

use crate::fallback_text;
use crate::overlays::element_label;
use crate::scene::{
    ActiveTool, BoardsMenu, SceneState, SkRect, Weight, c4, centered_baseline, css_color,
    draw_avatar, draw_pill, ellipsize, fill, initials, ink_color, is_dark, mono_font, shape_path,
    stroke, text_width, ui_font, visible_world_rect, with_alpha,
};
use crate::theme::Theme;

/// Gap between the HUD and the window edges.
pub const HUD_MARGIN: f32 = 16.0;

pub const HUD_EXPORT_PDF: &str = "export-pdf";
pub const HUD_PDF_MENU: &str = "pdf-menu";
pub const HUD_PDF_SCOPE_ALL: &str = "pdf-menu:scope-all";
pub const HUD_PDF_SCOPE_SELECTED: &str = "pdf-menu:scope-selected";
pub const HUD_PDF_MODE_ORIGINAL: &str = "pdf-menu:original";
pub const HUD_PDF_MODE_LOSSLESS: &str = "pdf-menu:lossless";
pub const HUD_PDF_MODE_SHARE: &str = "pdf-menu:share";
/// The project pill; clicking it opens the board menu.
pub const HUD_BOARDS: &str = "boards";
/// The board menu's background (swallows clicks that miss its buttons).
pub const HUD_BOARDS_MENU: &str = "boards-menu";
pub const HUD_BOARDS_REVEAL: &str = "boards-menu:reveal";
pub const HUD_BOARDS_COPY: &str = "boards-menu:copy";
/// The way back to the home screen, at the top of the board menu.
pub const HUD_BOARDS_HOME: &str = "boards-menu:home";
/// Prefix of another board's row in the board menu (`boards-menu:open:2`).
pub const HUD_BOARDS_OPEN_PREFIX: &str = "boards-menu:open:";
/// Most other boards the board menu lists.
pub const HUD_BOARDS_ROWS: usize = 6;
pub const HUD_THEME_TOGGLE: &str = "theme-toggle";
pub const HUD_ZOOM_OUT: &str = "zoom-out";
/// The zoom percentage label; clicking it resets to 100%.
pub const HUD_ZOOM_RESET: &str = "zoom-reset";
pub const HUD_ZOOM_IN: &str = "zoom-in";
pub const HUD_ZOOM_FIT: &str = "zoom-fit";
/// The whole minimap; map a click with [`minimap_projection`].
pub const HUD_MINIMAP: &str = "minimap";
/// The `Edit Artboard · Esc to exit` mode pill.
pub const HUD_EXIT_EDIT: &str = "exit-edit";
/// The inspector panel background (swallows clicks that miss its buttons).
pub const HUD_INSPECTOR: &str = "inspector";
pub const HUD_INSPECTOR_EDIT_TEXT: &str = "inspector:edit-text";
pub const HUD_INSPECTOR_FONT_SMALLER: &str = "inspector:font-smaller";
pub const HUD_INSPECTOR_FONT_LARGER: &str = "inspector:font-larger";
pub const HUD_INSPECTOR_HIDE: &str = "inspector:hide";
pub const HUD_INSPECTOR_COPY_LOCATION: &str = "inspector:copy-file-line";
pub const HUD_INSPECTOR_PIN_AGENT: &str = "inspector:pin-agent";
/// The toast / broadcast pill (click to dismiss).
pub const HUD_TOAST: &str = "toast";
/// The strip above the tool bar with the active drawing tool's choices.
pub const HUD_TOOL_OPTIONS: &str = "tool-options";
/// Prefix of a colour swatch in the tool options (`color:red`).
pub const HUD_COLOR_PREFIX: &str = "color:";
/// Prefix of a figure button in the Shape tool's options (`figure:ellipse`).
pub const HUD_FIGURE_PREFIX: &str = "figure:";

const INK_COLORS: [(InkColor, &str); 5] = [
    (InkColor::Ink, "ink"),
    (InkColor::Red, "red"),
    (InkColor::Blue, "blue"),
    (InkColor::Green, "green"),
    (InkColor::Yellow, "yellow"),
];
const FIGURES: [(Figure, &str); 7] = [
    (Figure::Rect, "rect"),
    (Figure::Ellipse, "ellipse"),
    (Figure::Triangle, "triangle"),
    (Figure::Diamond, "diamond"),
    (Figure::Star, "star"),
    (Figure::Line, "line"),
    (Figure::Arrow, "arrow"),
];

/// The colour a swatch's hit target id stands for.
pub fn hud_ink_color(id: &str) -> Option<InkColor> {
    let name = id.strip_prefix(HUD_COLOR_PREFIX)?;
    INK_COLORS.iter().find(|(_, n)| *n == name).map(|(c, _)| *c)
}

/// The figure a figure button's hit target id stands for.
pub fn hud_figure(id: &str) -> Option<Figure> {
    let name = id.strip_prefix(HUD_FIGURE_PREFIX)?;
    FIGURES.iter().find(|(_, n)| *n == name).map(|(f, _)| *f)
}
/// Prefix of agent avatar targets: `agent:<name>`.
pub const HUD_AGENT_PREFIX: &str = "agent:";

/// A clickable HUD region in screen (logical px) coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct HudHitTarget {
    pub id: String,
    pub rect: Rect,
}

impl HudHitTarget {
    pub(crate) fn new(id: impl Into<String>, r: SkRect) -> Self {
        Self {
            id: id.into(),
            rect: Rect::new(
                f64::from(r.left()),
                f64::from(r.top()),
                f64::from(r.width()),
                f64::from(r.height()),
            ),
        }
    }
}

/// The topmost target under a screen point (targets later in the list win).
pub fn hud_hit_test(targets: &[HudHitTarget], p: Point) -> Option<&HudHitTarget> {
    targets.iter().rev().find(|t| t.rect.contains(p))
}

/// Fixed HUD buttons for a viewport: the nine tool buttons, PDF export, theme toggle, zoom
/// out / reset / in / fit and (when the window is large enough) the minimap. None overlap.
pub fn hud_layout(viewport: (f32, f32)) -> Vec<HudHitTarget> {
    let l = Layout::new(viewport);
    let mut out: Vec<HudHitTarget> = l
        .tools
        .iter()
        .map(|(tool, r)| HudHitTarget::new(tool.hit_id(), *r))
        .collect();
    out.push(HudHitTarget::new(HUD_EXPORT_PDF, l.export_pdf));
    out.push(HudHitTarget::new(HUD_THEME_TOGGLE, l.theme_toggle));
    out.push(HudHitTarget::new(HUD_ZOOM_OUT, l.zoom_out));
    out.push(HudHitTarget::new(HUD_ZOOM_RESET, l.zoom_label));
    out.push(HudHitTarget::new(HUD_ZOOM_IN, l.zoom_in));
    out.push(HudHitTarget::new(HUD_ZOOM_FIT, l.zoom_fit));
    if let Some(m) = l.minimap {
        out.push(HudHitTarget::new(HUD_MINIMAP, m));
    }
    out
}

/// Maps between minimap pixels and world coordinates for the current frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MinimapProjection {
    /// World rectangle shown by the minimap.
    pub world: Rect,
    /// Screen rectangle it is drawn into.
    pub screen: Rect,
    /// Screen px per world unit.
    pub scale: f64,
}

impl MinimapProjection {
    pub fn to_world(&self, p: Point) -> Point {
        Point::new(
            self.world.x + (p.x - self.screen.x) / self.scale,
            self.world.y + (p.y - self.screen.y) / self.scale,
        )
    }

    pub fn to_screen(&self, p: Point) -> Point {
        Point::new(
            self.screen.x + (p.x - self.world.x) * self.scale,
            self.screen.y + (p.y - self.world.y) * self.scale,
        )
    }
}

/// The minimap's projection for this board, camera and viewport, or `None` when the window is
/// too small to show a minimap. Clicking the minimap at `p` should centre the camera on
/// `projection.to_world(p)`.
pub fn minimap_projection(
    board: &Board,
    camera: Camera,
    viewport: (f32, f32),
) -> Option<MinimapProjection> {
    let panel = Layout::new(viewport).minimap?;
    let inner = panel.with_inset((8.0, 8.0));
    let seen = visible_world_rect(camera, viewport);
    let mut rects: Vec<Rect> = board
        .cards
        .iter()
        .filter(|c| c.x.is_finite() && c.y.is_finite() && c.w.is_finite() && c.h.is_finite())
        .map(|c| c.rect())
        .collect();
    rects.push(seen);
    let b = bounds(&rects)?;
    let pad = b.w.max(b.h) * 0.04;
    let world = Rect::new(b.x - pad, b.y - pad, b.w + pad * 2.0, b.h + pad * 2.0);
    let (iw, ih) = (f64::from(inner.width()), f64::from(inner.height()));
    let scale = (iw / world.w.max(1e-9)).min(ih / world.h.max(1e-9));
    if !(scale.is_finite() && scale > 0.0) {
        return None;
    }
    // Centre the world inside the inner rect.
    let (dw, dh) = (world.w * scale, world.h * scale);
    let screen = Rect::new(
        f64::from(inner.left()) + (iw - dw) / 2.0,
        f64::from(inner.top()) + (ih - dh) / 2.0,
        dw,
        dh,
    );
    Some(MinimapProjection {
        world,
        screen,
        scale,
    })
}

/// Draws the HUD in screen space and returns this frame's hit targets.
pub fn draw_hud(canvas: &Canvas, state: &SceneState<'_>) -> Vec<HudHitTarget> {
    let hud = Hud {
        canvas,
        state,
        theme: state.theme,
        layout: Layout::new(state.viewport),
    };
    let mut targets = Vec::new();
    hud.draw_project_pill(&mut targets);
    hud.draw_top_right(&mut targets);
    hud.draw_toast(&mut targets);
    hud.draw_toolbar(&mut targets);
    hud.draw_tool_options(&mut targets);
    hud.draw_zoom_and_minimap(&mut targets);
    if let Some(hit) = state.selected_element {
        hud.draw_inspector(hit, &mut targets);
    }
    if state.pdf_menu_open {
        hud.draw_pdf_menu(&mut targets);
    }
    if let Some(menu) = state.boards_menu {
        hud.draw_boards_menu(menu, &mut targets);
    }
    targets
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

const BAR_H: f32 = 32.0;
const TOOL_BTN: f32 = 36.0;
const TOOL_GAP: f32 = 4.0;
const TOOL_PAD: f32 = 6.0;
const COLUMN_W: f32 = 208.0;
const MINIMAP_H: f32 = 136.0;
const ZOOM_H: f32 = 36.0;
const INSPECTOR_W: f32 = 264.0;

struct Layout {
    viewport: (f32, f32),
    toolbar: SkRect,
    tools: Vec<(ActiveTool, SkRect)>,
    fps: SkRect,
    theme_toggle: SkRect,
    export_pdf: SkRect,
    zoom_pill: SkRect,
    zoom_out: SkRect,
    zoom_label: SkRect,
    zoom_in: SkRect,
    zoom_fit: SkRect,
    minimap: Option<SkRect>,
    inspector: SkRect,
}

impl Layout {
    fn new(viewport: (f32, f32)) -> Self {
        let vw = finite_or(viewport.0, 0.0).max(0.0);
        let vh = finite_or(viewport.1, 0.0).max(0.0);
        let m = HUD_MARGIN;

        // Top-right strip, anchored to the right edge.
        let fps = SkRect::from_xywh(vw - m - 70.0, m, 70.0, BAR_H);
        let theme_toggle = SkRect::from_xywh(fps.left() - 8.0 - 76.0, m, 76.0, BAR_H);
        let export_pdf = SkRect::from_xywh(theme_toggle.left() - 8.0 - 62.0, m, 62.0, BAR_H);

        // Tool bar, bottom centre.
        let n = ActiveTool::ALL.len() as f32;
        let bar_w = n * TOOL_BTN + (n - 1.0) * TOOL_GAP + TOOL_PAD * 2.0;
        let bar_h = TOOL_BTN + TOOL_PAD * 2.0;
        let bar_y = vh - m - bar_h;
        let column_left = vw - m - COLUMN_W;
        let mut bar_x = ((vw - bar_w) / 2.0).round();
        if bar_x + bar_w > column_left - 12.0 {
            bar_x = (column_left - 12.0 - bar_w).max(m);
        }
        let toolbar = SkRect::from_xywh(bar_x, bar_y, bar_w, bar_h);
        let crowded = toolbar.right() > column_left - 12.0;

        // Zoom pill + minimap column, bottom right. In a narrow window the minimap hides and
        // the zoom pill rides above the tool bar.
        let minimap = (!crowded && vw >= 720.0 && vh >= 520.0)
            .then(|| SkRect::from_xywh(column_left, vh - m - MINIMAP_H, COLUMN_W, MINIMAP_H));
        let zoom_y = match (minimap, crowded) {
            (Some(mm), _) => mm.top() - 8.0 - ZOOM_H,
            (None, false) => vh - m - ZOOM_H,
            (None, true) => toolbar.top() - 8.0 - ZOOM_H,
        };
        let zoom_pill = SkRect::from_xywh(column_left, zoom_y, COLUMN_W, ZOOM_H);
        let inner_h = ZOOM_H - 4.0;
        let zoom_out = SkRect::from_xywh(zoom_pill.left() + 2.0, zoom_y + 2.0, 32.0, inner_h);
        let zoom_fit =
            SkRect::from_xywh(zoom_pill.right() - 2.0 - 46.0, zoom_y + 2.0, 46.0, inner_h);
        let zoom_in = SkRect::from_xywh(zoom_fit.left() - 2.0 - 32.0, zoom_y + 2.0, 32.0, inner_h);
        let zoom_label = SkRect::from_ltrb(
            zoom_out.right() + 2.0,
            zoom_y + 2.0,
            zoom_in.left() - 2.0,
            zoom_y + 2.0 + inner_h,
        );

        let tools = ActiveTool::ALL
            .iter()
            .enumerate()
            .map(|(i, tool)| {
                let x = toolbar.left() + TOOL_PAD + i as f32 * (TOOL_BTN + TOOL_GAP);
                (
                    *tool,
                    SkRect::from_xywh(x, toolbar.top() + TOOL_PAD, TOOL_BTN, TOOL_BTN),
                )
            })
            .collect();

        let inspector_top = m + BAR_H + 12.0;
        let inspector_bottom = zoom_pill.top() - 12.0;
        let inspector = SkRect::from_ltrb(
            vw - m - INSPECTOR_W,
            inspector_top,
            vw - m,
            inspector_bottom.max(inspector_top),
        );

        Self {
            viewport: (vw, vh),
            toolbar,
            tools,
            fps,
            theme_toggle,
            export_pdf,
            zoom_pill,
            zoom_out,
            zoom_label,
            zoom_in,
            zoom_fit,
            minimap,
            inspector,
        }
    }
}

/// Draws a small icon centred on `(x, y)` in a color.
type IconFn<'f> = &'f dyn Fn(&Canvas, f32, f32, Color4f);

fn finite_or(v: f32, or: f32) -> f32 {
    if v.is_finite() { v } else { or }
}

// ---------------------------------------------------------------------------
// Painter
// ---------------------------------------------------------------------------

/// Elevated HUD panel: soft shadow, background, hairline border.
pub(crate) fn draw_panel(canvas: &Canvas, theme: &Theme, r: SkRect, radius: f32) {
    let rr = RRect::new_rect_xy(r, radius, radius);
    let alpha = if is_dark(theme) { 0.35 } else { 0.10 };
    let mut shadow = fill(Color4f::new(0.0, 0.0, 0.0, alpha));
    shadow.set_mask_filter(MaskFilter::blur(BlurStyle::Normal, 8.0, true));
    let mut lifted = rr;
    lifted.offset((0.0, 2.0));
    canvas.draw_rrect(lifted, &shadow);
    canvas.draw_rrect(rr, &fill(c4(theme.hud_bg)));
    canvas.draw_rrect(rr, &stroke(c4(theme.hud_border), 1.0));
}

/// The logo mark, `size` px square, with its top left corner at `(x, y)`: a paper napkin with
/// one corner folded up and a single stroke of red marker on it. The app icon
/// (`packaging/macos/icon.svg`) is the same drawing.
pub(crate) fn draw_logo(canvas: &Canvas, theme: &Theme, x: f32, y: f32, size: f32) {
    let k = size / 18.0;
    let paper = Color4f::new(0.957, 0.941, 0.906, 1.0);
    let underside = Color4f::new(1.0, 0.992, 0.969, 1.0);
    let marker = Color4f::new(0.933, 0.263, 0.149, 1.0);
    let at = |px: f32, py: f32| (x + px * k, y + py * k);
    // The napkin, with its bottom right corner gone: that corner is the fold.
    let mut napkin = PathBuilder::new();
    napkin
        .move_to(at(4.06, 0.0))
        .line_to(at(13.94, 0.0))
        .quad_to(at(18.0, 0.0), at(18.0, 4.06))
        .line_to(at(18.0, 11.53))
        .line_to(at(11.53, 18.0))
        .line_to(at(4.06, 18.0))
        .quad_to(at(0.0, 18.0), at(0.0, 13.94))
        .line_to(at(0.0, 4.06))
        .quad_to(at(0.0, 0.0), at(4.06, 0.0))
        .close();
    let napkin = napkin.detach();
    canvas.draw_path(&napkin, &fill(paper));
    let edge = Color4f::new(0.0, 0.0, 0.0, 0.14);
    if !is_dark(theme) {
        // Paper on a pale toolbar needs an edge.
        canvas.draw_path(&napkin, &stroke(edge, 1.0));
    }
    let mut fold = PathBuilder::new();
    fold.move_to(at(18.0, 11.53))
        .line_to(at(11.53, 18.0))
        .line_to(at(11.66, 14.2))
        .quad_to(at(11.8, 11.8), at(14.24, 11.66))
        .close();
    let fold = fold.detach();
    canvas.draw_path(&fold, &fill(underside));
    canvas.draw_path(&fold, &stroke(edge, 0.5 * k.min(2.0)));
    let mut mark = PathBuilder::new();
    mark.move_to(at(2.57, 9.25))
        .cubic_to(at(3.48, 4.21), at(5.55, 4.21), at(6.24, 7.88))
        .cubic_to(at(6.70, 10.17), at(8.07, 10.17), at(8.53, 7.42))
        .cubic_to(at(8.99, 4.66), at(10.59, 4.66), at(11.05, 7.65))
        .cubic_to(at(11.40, 9.71), at(12.66, 9.94), at(14.04, 6.27));
    let mut pen = stroke(marker, 1.7 * k);
    pen.set_stroke_cap(Cap::Round);
    pen.set_stroke_join(Join::Round);
    canvas.draw_path(&mark.detach(), &pen);
}

/// A keyboard shortcut as macOS writes it (`⌘O`), or spelled out when the UI font has no
/// glyph for the key.
pub(crate) fn command_key(key: &str) -> String {
    let covered = crate::theme::ui_typeface(false)
        .is_some_and(|face| crate::theme::typeface_covers(&face, "⌘"));
    if covered {
        format!("⌘{key}")
    } else {
        format!("Cmd+{key}")
    }
}

struct Hud<'s, 'a> {
    canvas: &'s Canvas,
    state: &'s SceneState<'a>,
    theme: &'a Theme,
    layout: Layout,
}

impl Hud<'_, '_> {
    fn white(&self) -> Color4f {
        Color4f::new(1.0, 1.0, 1.0, 1.0)
    }

    fn panel(&self, r: SkRect, radius: f32) {
        draw_panel(self.canvas, self.theme, r, radius);
    }

    /// Text button with an optional leading icon.
    fn button(&self, r: SkRect, label: &str, icon: Option<IconFn<'_>>) {
        self.panel(r, 8.0);
        let font = ui_font(12.0, Weight::Medium);
        let color = c4(self.theme.text);
        let tw = text_width(&font, label);
        let icon_w = if icon.is_some() { 18.0 } else { 0.0 };
        let x = r.center_x() - (tw + icon_w) / 2.0;
        if let Some(icon) = icon {
            icon(self.canvas, x + 7.0, r.center_y(), color);
        }
        self.canvas.draw_str(
            label,
            (x + icon_w, centered_baseline(&font, r.center_y())),
            &font,
            &fill(color),
        );
    }

    // -- top left --------------------------------------------------------------------

    fn draw_project_pill(&self, targets: &mut Vec<HudHitTarget>) {
        let (vw, _) = self.layout.viewport;
        let theme = self.theme;
        let m = HUD_MARGIN;
        let bold = ui_font(12.5, Weight::Bold);
        let small = ui_font(12.0, Weight::Regular);
        let mode_font = ui_font(11.5, Weight::Medium);
        let editing = self.state.active_artboard().is_some();
        let count = self.state.artboard_count();
        let count_text = format!("{count} artboard{}", if count == 1 { "" } else { "s" });
        let mode_text = if editing {
            "Edit Artboard · Esc to exit"
        } else {
            "Board"
        };
        let mode_w = text_width(&mode_font, mode_text) + 20.0;
        let max_w = (self.layout.export_pdf.left() - m - 24.0 - 200.0)
            .max(160.0)
            .min(vw - m * 2.0);
        let chevron_w = 14.0;
        let fixed = 10.0
            + 18.0
            + 8.0
            + chevron_w
            + 10.0
            + text_width(&small, &count_text)
            + 10.0
            + mode_w
            + 4.0;
        let name = if self.state.project_name.trim().is_empty() {
            "Untitled board"
        } else {
            self.state.project_name
        };
        let name = fallback_text::cut_end(&bold, name, (max_w - fixed).max(40.0));
        let name_w = fallback_text::width(&bold, &name);
        let width = fixed + name_w;
        let r = SkRect::from_xywh(m, m, width, BAR_H);
        self.panel(r, BAR_H / 2.0);
        targets.push(HudHitTarget::new(HUD_BOARDS, r));
        let cy = r.center_y();

        // Logo mark.
        draw_logo(self.canvas, theme, r.left() + 10.0, cy - 9.0, 18.0);
        let mut x = r.left() + 10.0 + 18.0 + 8.0;
        fallback_text::draw(self.canvas, &bold, &name, x, cy, c4(theme.text));
        x += name_w;
        // A chevron: the name opens the board menu, and points up while it is open.
        let (tip, open) = (x + 8.0, self.state.boards_menu.is_some());
        let rise = if open { -2.0 } else { 2.0 };
        let mut chevron = PathBuilder::new();
        chevron
            .move_to((tip - 3.5, cy - rise + 0.5))
            .line_to((tip, cy + rise + 0.5))
            .line_to((tip + 3.5, cy - rise + 0.5));
        let mut line = stroke(c4(theme.text_muted), 1.5);
        line.set_stroke_cap(Cap::Round);
        line.set_stroke_join(Join::Round);
        self.canvas.draw_path(&chevron.detach(), &line);
        x += chevron_w + 10.0;
        self.canvas.draw_str(
            &count_text,
            (x, centered_baseline(&small, cy)),
            &small,
            &fill(c4(theme.text_muted)),
        );
        x += text_width(&small, &count_text) + 10.0;
        let pill = SkRect::from_xywh(x, cy - 11.0, mode_w, 22.0);
        if editing {
            draw_pill(self.canvas, pill, c4(theme.accent), None);
            self.canvas.draw_str(
                mode_text,
                (pill.left() + 10.0, centered_baseline(&mode_font, cy)),
                &mode_font,
                &fill(self.white()),
            );
            targets.push(HudHitTarget::new(HUD_EXIT_EDIT, pill));
        } else {
            draw_pill(
                self.canvas,
                pill,
                with_alpha(c4(theme.text_muted), 0.12),
                None,
            );
            self.canvas.draw_str(
                mode_text,
                (pill.left() + 10.0, centered_baseline(&mode_font, cy)),
                &mode_font,
                &fill(c4(theme.text_muted)),
            );
        }
    }

    // -- top right ---------------------------------------------------------------------

    fn draw_top_right(&self, targets: &mut Vec<HudHitTarget>) {
        let theme = self.theme;
        let l = &self.layout;
        let cy = l.export_pdf.center_y();

        // FPS badge.
        let fps = self.state.fps;
        let fps_color = if !fps.is_finite() || fps <= 0.0 {
            with_alpha(c4(theme.text_muted), 0.55)
        } else if fps >= 100.0 {
            css_color("#10b981").unwrap_or_else(|| c4(theme.text_muted))
        } else if fps >= 55.0 {
            css_color("#f59e0b").unwrap_or_else(|| c4(theme.text_muted))
        } else {
            c4(theme.danger)
        };
        let badge = l.fps.with_inset((0.0, 5.0));
        draw_pill(
            self.canvas,
            badge,
            with_alpha(c4(theme.hud_bg), 0.85),
            Some(c4(theme.hud_border)),
        );
        let mono = mono_font(10.5);
        let label = if fps.is_finite() && fps > 0.0 {
            format!("{} fps", fps.round() as i64)
        } else {
            "— fps".to_string()
        };
        self.canvas
            .draw_circle((badge.left() + 9.0, cy), 2.5, &fill(fps_color));
        let tw = text_width(&mono, &label);
        self.canvas.draw_str(
            &label,
            (
                badge.left() + 15.0 + (badge.width() - 19.0 - tw) / 2.0,
                centered_baseline(&mono, cy),
            ),
            &mono,
            &fill(c4(theme.text_muted)),
        );

        // Theme toggle and PDF export.
        let dark = is_dark(theme);
        let theme_icon = move |c: &Canvas, x: f32, y: f32, col: Color4f| {
            if dark {
                draw_moon(c, x, y, col)
            } else {
                draw_sun(c, x, y, col)
            }
        };
        self.button(
            l.theme_toggle,
            if dark { "Dark" } else { "Light" },
            Some(&theme_icon),
        );
        targets.push(HudHitTarget::new(HUD_THEME_TOGGLE, l.theme_toggle));
        self.button(l.export_pdf, "PDF", Some(&draw_doc_icon));
        targets.push(HudHitTarget::new(HUD_EXPORT_PDF, l.export_pdf));

        // Live count pill.
        let agents = self.state.agents;
        let busy = agents.iter().any(|a| a.status != AgentStatus::Idle);
        let font = ui_font(11.5, Weight::Medium);
        let count_text = format!("{} live", agents.len());
        let w = text_width(&font, &count_text) + 26.0;
        let pill = SkRect::from_xywh(l.export_pdf.left() - 10.0 - w, cy - 12.0, w, 24.0);
        let project_right = HUD_MARGIN + 220.0;
        if pill.left() < project_right {
            return;
        }
        draw_pill(
            self.canvas,
            pill,
            c4(theme.hud_bg),
            Some(c4(theme.hud_border)),
        );
        let dot = if busy {
            css_color("#10b981").unwrap_or_else(|| c4(theme.accent))
        } else {
            with_alpha(c4(theme.text_muted), 0.6)
        };
        self.canvas
            .draw_circle((pill.left() + 11.0, cy), 3.5, &fill(dot));
        self.canvas.draw_str(
            &count_text,
            (pill.left() + 19.0, centered_baseline(&font, cy)),
            &font,
            &fill(c4(theme.text)),
        );

        // Avatars, Paper-style overlapping circles, right to left.
        let radius = 13.0;
        let step = 21.0;
        let max_shown = 5;
        let mut x = pill.left() - 8.0 - radius;
        let extra = agents.len().saturating_sub(max_shown);
        if extra > 0 && x - radius > project_right {
            self.canvas
                .draw_circle((x, cy), radius + 1.5, &fill(c4(theme.hud_bg)));
            self.canvas.draw_circle(
                (x, cy),
                radius,
                &fill(with_alpha(c4(theme.text_muted), 0.25)),
            );
            let f = ui_font(10.5, Weight::Bold);
            let t = format!("+{extra}");
            let tw = text_width(&f, &t);
            self.canvas.draw_str(
                &t,
                (x - tw / 2.0, centered_baseline(&f, cy)),
                &f,
                &fill(c4(theme.text)),
            );
            x -= step;
        }
        for agent in agents.iter().take(max_shown).rev() {
            if x - radius < project_right {
                break;
            }
            let color = self.state.agent_color_of(&agent.name);
            if agent.status != AgentStatus::Idle {
                self.canvas.draw_circle(
                    (x, cy),
                    radius + 3.0,
                    &stroke(with_alpha(color, 0.6), 1.5),
                );
            }
            draw_avatar(
                self.canvas,
                (x, cy),
                radius,
                color,
                &initials(&agent.name),
                theme,
            );
            targets.push(HudHitTarget::new(
                format!("{HUD_AGENT_PREFIX}{}", agent.name),
                SkRect::from_xywh(x - radius, cy - radius, radius * 2.0, radius * 2.0),
            ));
            x -= step;
        }
    }

    // -- bottom left -------------------------------------------------------------------

    fn draw_toast(&self, targets: &mut Vec<HudHitTarget>) {
        let theme = self.theme;
        let latest = self.state.broadcasts.iter().max_by_key(|m| m.timestamp_ms);
        let (who, text) = match (self.state.status_toast, latest) {
            (Some(t), _) if !t.trim().is_empty() => (None, t.to_string()),
            (_, Some(msg)) => (Some(msg.agent.as_str()), msg.text.clone()),
            _ => return,
        };
        let l = &self.layout;
        let (vw, _) = l.viewport;
        let m = HUD_MARGIN;
        let h = 34.0;
        let beside = l.toolbar.left() - m - 12.0;
        let (y, max_w) = if beside >= 180.0 {
            (l.toolbar.center_y() - h / 2.0, beside)
        } else {
            (l.toolbar.top() - 10.0 - h, (vw - m * 2.0).min(520.0))
        };
        let font = ui_font(12.0, Weight::Regular);
        let bold = ui_font(12.0, Weight::Bold);
        let mut lead = 12.0;
        if let Some(agent) = who {
            lead += 24.0 + text_width(&bold, agent) + 6.0;
        } else {
            lead += 14.0;
        }
        let body = fallback_text::cut_end(
            &font,
            &text.replace('\n', " "),
            (max_w - lead - 14.0).max(24.0),
        );
        let w = (lead + fallback_text::width(&font, &body) + 14.0).min(max_w);
        let r = SkRect::from_xywh(m, y, w, h);
        self.panel(r, h / 2.0);
        let cy = r.center_y();
        let mut x = r.left() + 12.0;
        match who {
            Some(agent) => {
                let color = self.state.agent_color_of(agent);
                draw_avatar(
                    self.canvas,
                    (x + 9.0, cy),
                    9.0,
                    color,
                    &initials(agent),
                    theme,
                );
                x += 24.0;
                self.canvas.draw_str(
                    agent,
                    (x, centered_baseline(&bold, cy)),
                    &bold,
                    &fill(color),
                );
                x += text_width(&bold, agent) + 6.0;
            }
            None => {
                self.canvas
                    .draw_circle((x + 4.0, cy), 4.0, &fill(c4(theme.accent)));
                x += 14.0;
            }
        }
        fallback_text::draw(self.canvas, &font, &body, x, cy, c4(theme.text));
        targets.push(HudHitTarget::new(HUD_TOAST, r));
    }

    // -- tool bar ----------------------------------------------------------------------

    fn draw_toolbar(&self, targets: &mut Vec<HudHitTarget>) {
        let theme = self.theme;
        let l = &self.layout;
        self.panel(l.toolbar, 14.0);
        let key_font = ui_font(8.5, Weight::Bold);
        for (tool, r) in &l.tools {
            let active = *tool == self.state.tool;
            let (icon_color, key_color) = if active {
                self.canvas
                    .draw_rrect(RRect::new_rect_xy(*r, 9.0, 9.0), &fill(c4(theme.accent)));
                (self.white(), with_alpha(self.white(), 0.8))
            } else {
                (c4(theme.text), with_alpha(c4(theme.text_muted), 0.9))
            };
            draw_tool_icon(
                self.canvas,
                *tool,
                r.center_x(),
                r.center_y() - 1.0,
                icon_color,
            );
            let key = tool.shortcut().to_string();
            let kw = text_width(&key_font, &key);
            self.canvas.draw_str(
                &key,
                (r.right() - kw - 4.0, r.bottom() - 4.0),
                &key_font,
                &fill(key_color),
            );
            targets.push(HudHitTarget::new(tool.hit_id(), *r));
        }
    }

    /// The active drawing tool's choices, in a strip above the tool bar: the figure for the
    /// Shape tool, and the colour for Shape, Pen, Marker and Text. With the Select tool the
    /// strip shows the colour of the selected drawings and text, to change it.
    fn draw_tool_options(&self, targets: &mut Vec<HudHitTarget>) {
        const BTN: f32 = 30.0;
        const GAP: f32 = 4.0;
        const PAD: f32 = 5.0;
        const SEP: f32 = 9.0;
        let tool = self.state.tool;
        let picked = match tool {
            ActiveTool::Pen | ActiveTool::Marker | ActiveTool::Shape | ActiveTool::Text => {
                Some(self.state.ink_color)
            }
            ActiveTool::Select if self.state.active_artboard_id.is_none() => {
                // The colour the selected drawings share, if they share one.
                let mut colors = self
                    .state
                    .selected_cards
                    .iter()
                    .filter_map(|id| self.state.board.card(id))
                    .filter(|card| card.kind.has_ink_color())
                    .map(|card| card.color.unwrap_or_default());
                let Some(first) = colors.next() else {
                    return;
                };
                colors.all(|color| color == first).then_some(first)
            }
            _ => return,
        };
        let figures: &[(Figure, &str)] = if tool == ActiveTool::Shape {
            &FIGURES
        } else {
            &[]
        };
        let theme = self.theme;
        let canvas = self.canvas;
        let l = &self.layout;
        let count = (figures.len() + INK_COLORS.len()) as f32;
        let sep = if figures.is_empty() { 0.0 } else { SEP };
        let w = PAD * 2.0 + count * BTN + (count - 1.0) * GAP + sep;
        let h = BTN + PAD * 2.0;
        let x0 = (l.toolbar.center_x() - w / 2.0).round().max(HUD_MARGIN);
        let y0 = l.toolbar.top() - 8.0 - h;
        let panel = SkRect::from_xywh(x0, y0, w, h);
        self.panel(panel, 12.0);
        targets.push(HudHitTarget::new(HUD_TOOL_OPTIONS, panel));

        let mut x = x0 + PAD;
        for (figure, name) in figures {
            let r = SkRect::from_xywh(x, y0 + PAD, BTN, BTN);
            let color = if *figure == self.state.shape_figure {
                canvas.draw_rrect(RRect::new_rect_xy(r, 8.0, 8.0), &fill(c4(theme.accent)));
                self.white()
            } else {
                c4(theme.text)
            };
            draw_figure_icon(canvas, *figure, r.with_inset((8.0, 8.0)), color);
            targets.push(HudHitTarget::new(format!("{HUD_FIGURE_PREFIX}{name}"), r));
            x += BTN + GAP;
        }
        if !figures.is_empty() {
            let at = x - GAP / 2.0 + SEP / 2.0;
            canvas.draw_line(
                (at, y0 + 9.0),
                (at, y0 + h - 9.0),
                &stroke(c4(theme.hud_border), 1.0),
            );
            x += SEP;
        }
        for (color, name) in INK_COLORS {
            let r = SkRect::from_xywh(x, y0 + PAD, BTN, BTN);
            let centre = (r.center_x(), r.center_y());
            canvas.draw_circle(centre, 8.0, &fill(ink_color(Some(color), theme)));
            canvas.draw_circle(centre, 8.0, &stroke(c4(theme.hud_border), 1.0));
            if picked == Some(color) {
                canvas.draw_circle(centre, 12.0, &stroke(c4(theme.accent), 2.0));
            }
            targets.push(HudHitTarget::new(format!("{HUD_COLOR_PREFIX}{name}"), r));
            x += BTN + GAP;
        }
    }

    // -- bottom right ------------------------------------------------------------------

    fn draw_zoom_and_minimap(&self, targets: &mut Vec<HudHitTarget>) {
        let theme = self.theme;
        let l = &self.layout;
        let text = c4(theme.text);
        self.panel(l.zoom_pill, 10.0);
        let sep = stroke(with_alpha(c4(theme.hud_border), 1.0), 1.0);
        for x in [
            l.zoom_out.right() + 1.0,
            l.zoom_in.left() - 1.0,
            l.zoom_fit.left() - 1.0,
        ] {
            self.canvas.draw_line(
                (x, l.zoom_pill.top() + 8.0),
                (x, l.zoom_pill.bottom() - 8.0),
                &sep,
            );
        }
        let mut glyph = stroke(text, 1.6);
        glyph.set_stroke_cap(Cap::Round);
        let (ox, oy) = (l.zoom_out.center_x(), l.zoom_out.center_y());
        self.canvas
            .draw_line((ox - 5.0, oy), (ox + 5.0, oy), &glyph);
        let (ix, iy) = (l.zoom_in.center_x(), l.zoom_in.center_y());
        self.canvas
            .draw_line((ix - 5.0, iy), (ix + 5.0, iy), &glyph);
        self.canvas
            .draw_line((ix, iy - 5.0), (ix, iy + 5.0), &glyph);

        let font = ui_font(12.0, Weight::Medium);
        let zoom = self.state.effective_camera().z;
        let label = format!("{}%", (zoom * 100.0).round() as i64);
        let tw = text_width(&font, &label);
        self.canvas.draw_str(
            &label,
            (
                l.zoom_label.center_x() - tw / 2.0,
                centered_baseline(&font, l.zoom_label.center_y()),
            ),
            &font,
            &fill(text),
        );
        let fw = text_width(&font, "Fit");
        self.canvas.draw_str(
            "Fit",
            (
                l.zoom_fit.center_x() - fw / 2.0,
                centered_baseline(&font, l.zoom_fit.center_y()),
            ),
            &font,
            &fill(text),
        );
        targets.push(HudHitTarget::new(HUD_ZOOM_OUT, l.zoom_out));
        targets.push(HudHitTarget::new(HUD_ZOOM_RESET, l.zoom_label));
        targets.push(HudHitTarget::new(HUD_ZOOM_IN, l.zoom_in));
        targets.push(HudHitTarget::new(HUD_ZOOM_FIT, l.zoom_fit));

        let Some(panel) = l.minimap else {
            return;
        };
        self.panel(panel, 12.0);
        targets.push(HudHitTarget::new(HUD_MINIMAP, panel));
        let Some(proj) = minimap_projection(self.state.board, self.state.camera, l.viewport) else {
            return;
        };
        let canvas = self.canvas;
        canvas.save();
        canvas.clip_rrect(
            RRect::new_rect_xy(panel.with_inset((4.0, 4.0)), 9.0, 9.0),
            ClipOp::Intersect,
            true,
        );
        let to_sk = |r: Rect| {
            let a = proj.to_screen(Point::new(r.x, r.y));
            SkRect::from_xywh(
                a.x as f32,
                a.y as f32,
                ((r.w * proj.scale) as f32).max(1.0),
                ((r.h * proj.scale) as f32).max(1.0),
            )
        };
        let muted = c4(theme.text_muted);
        for pass in [
            CardKind::Area,
            CardKind::Artboard,
            CardKind::Image,
            CardKind::Note,
        ] {
            for card in self.state.board.cards.iter().filter(|c| {
                c.x.is_finite()
                    && c.y.is_finite()
                    && (c.kind == pass || (pass == CardKind::Note && c.kind == CardKind::Idea))
            }) {
                let r = to_sk(card.rect());
                let selected = self.state.is_selected(&card.id)
                    || self.state.active_artboard_id == Some(card.id.as_str());
                match card.kind {
                    CardKind::Area => {
                        canvas.draw_rrect(
                            RRect::new_rect_xy(r, 2.0, 2.0),
                            &fill(with_alpha(c4(theme.area_border), 0.18)),
                        );
                    }
                    CardKind::Artboard => {
                        canvas.draw_rect(
                            r,
                            &fill(if selected {
                                c4(theme.selection)
                            } else {
                                with_alpha(muted, 0.55)
                            }),
                        );
                    }
                    CardKind::Image => {
                        canvas.draw_rect(r, &fill(with_alpha(muted, 0.35)));
                    }
                    CardKind::Idea => {
                        canvas.draw_rect(r, &fill(c4(theme.idea_border)));
                    }
                    _ => {
                        canvas.draw_rect(r, &fill(with_alpha(muted, 0.4)));
                    }
                }
            }
        }
        let seen = to_sk(visible_world_rect(self.state.camera, l.viewport));
        let accent = c4(theme.accent);
        canvas.draw_rect(seen, &fill(with_alpha(accent, 0.08)));
        canvas.draw_rect(seen, &stroke(accent, 1.5));
        canvas.restore();
    }

    // -- inspector -----------------------------------------------------------------------

    fn draw_pdf_menu(&self, targets: &mut Vec<HudHitTarget>) {
        use crate::export::PdfCompression;

        let theme = self.theme;
        let canvas = self.canvas;
        let l = &self.layout;
        let pad = 12.0_f32;
        let w = 312.0_f32;
        let total_artboards = self
            .state
            .board
            .cards
            .iter()
            .filter(|c| c.kind == CardKind::Artboard)
            .count();
        let selected_artboards = if let Some(active) = self.state.active_artboard_id {
            usize::from(
                self.state
                    .board
                    .card(active)
                    .is_some_and(|c| c.kind == CardKind::Artboard),
            )
        } else {
            self.state
                .selected_cards
                .iter()
                .filter(|id| {
                    self.state
                        .board
                        .card(id)
                        .is_some_and(|c| c.kind == CardKind::Artboard)
                })
                .count()
        };
        let show_scope =
            total_artboards > 1 && selected_artboards >= 1 && selected_artboards < total_artboards;
        let scope_h = if show_scope { 32.0 } else { 0.0 };
        let header_h = 22.0_f32;
        let row_h = 54.0_f32;
        let row_gap = 6.0_f32;
        let h = pad * 2.0 + header_h + scope_h + row_h * 3.0 + row_gap * 2.0;

        let x0 = (l.export_pdf.right() - w)
            .max(HUD_MARGIN)
            .min((l.viewport.0 - HUD_MARGIN - w).max(HUD_MARGIN));
        let y0 = l.export_pdf.bottom() + 8.0;
        let panel = SkRect::from_xywh(x0, y0, w, h);
        self.panel(panel, 12.0);
        targets.push(HudHitTarget::new(HUD_PDF_MENU, panel));

        let text = c4(theme.text);
        let muted = c4(theme.text_muted);
        let accent = c4(theme.accent);
        let border = c4(theme.hud_border);
        let inner_w = w - pad * 2.0;
        let x = x0 + pad;
        let mut y = y0 + pad;

        let hdr_font = ui_font(12.0, Weight::Medium);
        canvas.draw_str(
            "Export PDF",
            (x, centered_baseline(&hdr_font, y + 8.0)),
            &hdr_font,
            &fill(text),
        );
        y += header_h;

        if show_scope {
            let half = (inner_w - 6.0) * 0.5;
            let all_rect = SkRect::from_xywh(x, y, half, 24.0);
            let sel_rect = SkRect::from_xywh(x + half + 6.0, y, half, 24.0);
            let scope_font = ui_font(11.0, Weight::Medium);
            let sel_label = if selected_artboards == 1 {
                "Selected (1)".to_owned()
            } else {
                format!("Selected ({selected_artboards})")
            };
            let all_label = format!("All ({total_artboards})");
            for (rect, label, active, id) in [
                (
                    all_rect,
                    all_label,
                    !self.state.pdf_selected_only,
                    HUD_PDF_SCOPE_ALL,
                ),
                (
                    sel_rect,
                    sel_label,
                    self.state.pdf_selected_only,
                    HUD_PDF_SCOPE_SELECTED,
                ),
            ] {
                let bg = if active {
                    with_alpha(accent, 0.16)
                } else {
                    with_alpha(border, 0.25)
                };
                canvas.draw_rrect(RRect::new_rect_xy(rect, 6.0, 6.0), &fill(bg));
                canvas.draw_rrect(
                    RRect::new_rect_xy(rect, 6.0, 6.0),
                    &stroke(if active { accent } else { border }, 1.0),
                );
                let tw = text_width(&scope_font, &label);
                canvas.draw_str(
                    &label,
                    (
                        rect.center_x() - tw * 0.5,
                        centered_baseline(&scope_font, rect.center_y()),
                    ),
                    &scope_font,
                    &fill(if active { accent } else { text }),
                );
                targets.push(HudHitTarget::new(id, rect));
            }
            y += scope_h;
        }

        let title_font = ui_font(12.0, Weight::Medium);
        let desc_font = ui_font(10.5, Weight::Regular);
        let rows = [
            (
                PdfCompression::Original,
                HUD_PDF_MODE_ORIGINAL,
                "Original (default)",
                "Full-quality export; no extra lossy pass.",
                "Keeps vectors, text, links & soft shadows.",
            ),
            (
                PdfCompression::Lossless,
                HUD_PDF_MODE_LOSSLESS,
                "Lossless optimize",
                "Keeps image bytes & exact resolution.",
                "Dedups resources; pixel-identical in Quartz.",
            ),
            (
                PdfCompression::Share,
                HUD_PDF_MODE_SHARE,
                "Share (smaller file)",
                "Photos → 2880×1620, baseline JPEG q86 4:2:0.",
                "Keeps QR, line art, masks & smaller files.",
            ),
        ];
        for (idx, (_mode, id, title, line1, line2)) in rows.into_iter().enumerate() {
            let rect = SkRect::from_xywh(x, y, inner_w, row_h);
            canvas.draw_rrect(
                RRect::new_rect_xy(rect, 8.0, 8.0),
                &fill(with_alpha(border, if idx == 0 { 0.30 } else { 0.18 })),
            );
            canvas.draw_rrect(RRect::new_rect_xy(rect, 8.0, 8.0), &stroke(border, 1.0));
            let tx = rect.left() + 10.0;
            canvas.draw_str(title, (tx, rect.top() + 17.0), &title_font, &fill(text));
            canvas.draw_str(
                &ellipsize(&desc_font, line1, inner_w - 20.0),
                (tx, rect.top() + 32.5),
                &desc_font,
                &fill(muted),
            );
            canvas.draw_str(
                &ellipsize(&desc_font, line2, inner_w - 20.0),
                (tx, rect.top() + 45.5),
                &desc_font,
                &fill(muted),
            );
            targets.push(HudHitTarget::new(id, rect));
            y += row_h + row_gap;
        }
    }

    // -- board menu ----------------------------------------------------------------------

    fn draw_boards_menu(&self, menu: &BoardsMenu, targets: &mut Vec<HudHitTarget>) {
        let theme = self.theme;
        let canvas = self.canvas;
        let (vw, vh) = self.layout.viewport;
        let pad = 12.0_f32;
        let w = 380.0_f32.min(vw - HUD_MARGIN * 2.0).max(220.0);
        let inner_w = w - pad * 2.0;
        let (row_h, row_gap) = (46.0_f32, 4.0_f32);
        let x0 = HUD_MARGIN;
        let y0 = HUD_MARGIN + BAR_H + 8.0;
        // Everything but the rows, then as many rows as the window has room for.
        let home_h = 32.0 + 12.0;
        let here_h = 20.0 + 18.0 + 18.0 + 8.0 + 26.0;
        let fixed_h = pad + home_h + here_h + 12.0 + 10.0 + 22.0 + 18.0 + pad - 4.0;
        let room = vh - HUD_MARGIN - y0;
        let fit = ((room - fixed_h) / (row_h + row_gap)).floor().max(0.0) as usize;
        let rows = menu.others.len().min(HUD_BOARDS_ROWS).min(fit);
        let h = (fixed_h + (row_h + row_gap) * rows as f32).min(room.max(0.0));

        let panel = SkRect::from_xywh(x0, y0, w, h);
        self.panel(panel, 12.0);
        targets.push(HudHitTarget::new(HUD_BOARDS_MENU, panel));
        canvas.save();
        canvas.clip_rrect(
            RRect::new_rect_xy(panel, 12.0, 12.0),
            ClipOp::Intersect,
            true,
        );

        let text = c4(theme.text);
        let muted = c4(theme.text_muted);
        let border = c4(theme.hud_border);
        let label_font = ui_font(11.0, Weight::Medium);
        let path_font = ui_font(12.0, Weight::Regular);
        let small = ui_font(10.5, Weight::Regular);
        let title_font = ui_font(12.0, Weight::Medium);
        let x = x0 + pad;
        let mut y = y0 + pad;

        // Back to every board.
        let home = SkRect::from_xywh(x, y, inner_w, 32.0);
        canvas.draw_rrect(
            RRect::new_rect_xy(home, 8.0, 8.0),
            &fill(with_alpha(border, 0.25)),
        );
        canvas.draw_rrect(RRect::new_rect_xy(home, 8.0, 8.0), &stroke(border, 1.0));
        let mut chevron = PathBuilder::new();
        chevron
            .move_to((home.left() + 14.5, home.center_y() - 4.0))
            .line_to((home.left() + 10.5, home.center_y()))
            .line_to((home.left() + 14.5, home.center_y() + 4.0));
        canvas.draw_path(&chevron.detach(), &icon_stroke(text, 1.5));
        canvas.draw_str(
            "All boards",
            (
                home.left() + 24.0,
                centered_baseline(&title_font, home.center_y()),
            ),
            &title_font,
            &fill(text),
        );
        let key = command_key("O");
        canvas.draw_str(
            &key,
            (
                home.right() - 10.0 - text_width(&label_font, &key),
                centered_baseline(&label_font, home.center_y()),
            ),
            &label_font,
            &fill(muted),
        );
        targets.push(HudHitTarget::new(HUD_BOARDS_HOME, home));
        y += home_h;

        // Where this board is saved.
        canvas.draw_str(
            "THIS BOARD IS SAVED IN",
            (x, centered_baseline(&label_font, y + 8.0)),
            &label_font,
            &fill(muted),
        );
        y += 20.0;
        let folder = fallback_text::cut_start(&path_font, &menu.folder, inner_w);
        fallback_text::draw(canvas, &path_font, &folder, x, y + 8.0, text);
        y += 18.0;
        let agents = format!("Agents connect to {}", menu.server);
        canvas.draw_str(
            ellipsize(&small, &agents, inner_w),
            (x, centered_baseline(&small, y + 8.0)),
            &small,
            &fill(muted),
        );
        y += 18.0 + 8.0;
        let reveal_label = if cfg!(target_os = "macos") {
            "Show in Finder"
        } else {
            "Show folder"
        };
        let mut bx = x;
        for (label, id) in [
            (reveal_label, HUD_BOARDS_REVEAL),
            ("Copy path", HUD_BOARDS_COPY),
        ] {
            let bw = text_width(&label_font, label) + 22.0;
            let rect = SkRect::from_xywh(bx, y, bw, 26.0);
            canvas.draw_rrect(
                RRect::new_rect_xy(rect, 7.0, 7.0),
                &fill(with_alpha(border, 0.25)),
            );
            canvas.draw_rrect(RRect::new_rect_xy(rect, 7.0, 7.0), &stroke(border, 1.0));
            canvas.draw_str(
                label,
                (
                    rect.left() + 11.0,
                    centered_baseline(&label_font, rect.center_y()),
                ),
                &label_font,
                &fill(text),
            );
            targets.push(HudHitTarget::new(id, rect));
            bx += bw + 6.0;
        }
        y += 26.0 + 12.0;
        canvas.draw_line((x, y), (x + inner_w, y), &stroke(border, 1.0));
        y += 10.0;

        // The other boards.
        canvas.draw_str(
            "OTHER BOARDS",
            (x, centered_baseline(&label_font, y + 8.0)),
            &label_font,
            &fill(muted),
        );
        y += 22.0;
        for (idx, row) in menu.others.iter().take(rows).enumerate() {
            let rect = SkRect::from_xywh(x, y, inner_w, row_h);
            canvas.draw_rrect(
                RRect::new_rect_xy(rect, 8.0, 8.0),
                &fill(with_alpha(border, 0.18)),
            );
            canvas.draw_rrect(RRect::new_rect_xy(rect, 8.0, 8.0), &stroke(border, 1.0));
            let tx = rect.left() + 10.0;
            let detail = ellipsize(&small, &row.detail, inner_w * 0.6);
            let detail_w = text_width(&small, &detail);
            canvas.draw_str(
                &detail,
                (rect.right() - 10.0 - detail_w, rect.top() + 18.0),
                &small,
                &fill(muted),
            );
            let name = fallback_text::cut_end(&title_font, &row.name, inner_w - 32.0 - detail_w);
            let at = (tx, rect.top() + 18.0);
            fallback_text::draw_at(canvas, &title_font, &name, at, text);
            let folder = fallback_text::cut_start(&small, &row.folder, inner_w - 20.0);
            let at = (tx, rect.top() + 35.0);
            fallback_text::draw_at(canvas, &small, &folder, at, muted);
            targets.push(HudHitTarget::new(
                format!("{HUD_BOARDS_OPEN_PREFIX}{idx}"),
                rect,
            ));
            y += row_h + row_gap;
        }
        let hidden = menu.more + menu.others.len() - rows;
        let footer = match (rows, hidden) {
            (0, 0) => "Other folders you open will be listed here.".to_owned(),
            (0, more) => format!("{more} other boards, in All boards."),
            (_, 0) => "Click a board to open it in a new window.".to_owned(),
            (_, more) => {
                format!("Click a board to open it in a new window. {more} more in All boards.")
            }
        };
        canvas.draw_str(
            ellipsize(&small, &footer, inner_w),
            (x, centered_baseline(&small, y + 7.0)),
            &small,
            &fill(muted),
        );
        canvas.restore();
    }

    fn draw_inspector(&self, hit: &ElementHit, targets: &mut Vec<HudHitTarget>) {
        let theme = self.theme;
        let canvas = self.canvas;
        let l = &self.layout;
        let pad = 14.0;
        let x0 = l.inspector.left();
        let w = INSPECTOR_W;
        let inner_w = w - pad * 2.0;
        let height = 372.0_f32;
        let panel = SkRect::from_xywh(x0, l.inspector.top(), w, height);
        self.panel(panel, 12.0);
        targets.push(HudHitTarget::new(HUD_INSPECTOR, panel));

        let text = c4(theme.text);
        let muted = c4(theme.text_muted);
        let accent = c4(theme.accent);
        let mono = mono_font(11.0);
        let small = ui_font(11.0, Weight::Regular);
        let x = x0 + pad;
        let mut y = panel.top() + pad;

        // Tag badge + selector.
        let tag_font = mono_font(11.5);
        let tag_w = text_width(&tag_font, &hit.tag) + 12.0;
        let tag = SkRect::from_xywh(x, y, tag_w, 22.0);
        canvas.draw_rrect(RRect::new_rect_xy(tag, 5.0, 5.0), &fill(accent));
        canvas.draw_str(
            &hit.tag,
            (
                tag.left() + 6.0,
                centered_baseline(&tag_font, tag.center_y()),
            ),
            &tag_font,
            &fill(self.white()),
        );
        let label_font = ui_font(12.5, Weight::Bold);
        let label = ellipsize(&label_font, &element_label(hit), inner_w - tag_w - 8.0);
        canvas.draw_str(
            &label,
            (
                tag.right() + 8.0,
                centered_baseline(&label_font, tag.center_y()),
            ),
            &label_font,
            &fill(text),
        );
        y += 28.0;
        let selector = ellipsize(&mono, &hit.selector, inner_w);
        canvas.draw_str(&selector, (x, y + 11.0), &mono, &fill(muted));
        y += 18.0;
        let location = self.location(hit);
        let loc = ellipsize(&mono, &location, inner_w);
        canvas.draw_str(&loc, (x, y + 11.0), &mono, &fill(accent));
        y += 22.0;
        self.divider(x, y, inner_w);
        y += 10.0;

        // Geometry.
        let cell_w = (inner_w - 8.0) / 2.0;
        let cells = [
            ("X", hit.rect.x),
            ("Y", hit.rect.y),
            ("W", hit.rect.w),
            ("H", hit.rect.h),
        ];
        for (i, (k, v)) in cells.iter().enumerate() {
            let cx = x + (i % 2) as f32 * (cell_w + 8.0);
            let cy = y + (i / 2) as f32 * 30.0;
            let cell = SkRect::from_xywh(cx, cy, cell_w, 24.0);
            canvas.draw_rrect(
                RRect::new_rect_xy(cell, 6.0, 6.0),
                &fill(with_alpha(muted, 0.10)),
            );
            canvas.draw_str(
                k,
                (
                    cell.left() + 8.0,
                    centered_baseline(&small, cell.center_y()),
                ),
                &small,
                &fill(muted),
            );
            let value = format_px(*v);
            canvas.draw_str(
                &value,
                (
                    cell.left() + 24.0,
                    centered_baseline(&mono, cell.center_y()),
                ),
                &mono,
                &fill(text),
            );
        }
        y += 60.0;
        self.divider(x, y, inner_w);
        y += 10.0;

        // Key computed styles.
        for key in ["font-size", "color", "background-color", "padding"] {
            let row_cy = y + 10.0;
            canvas.draw_str(
                key,
                (x, centered_baseline(&small, row_cy)),
                &small,
                &fill(muted),
            );
            let value = hit.styles.get(key).map(String::as_str).unwrap_or("—");
            let swatch = matches!(key, "color" | "background-color")
                .then(|| css_color(value))
                .flatten();
            let max_val_w = inner_w - 104.0 - if swatch.is_some() { 16.0 } else { 0.0 };
            let shown = ellipsize(&mono, value, max_val_w);
            let vw = text_width(&mono, &shown);
            let vx = x + inner_w - vw;
            canvas.draw_str(
                &shown,
                (vx, centered_baseline(&mono, row_cy)),
                &mono,
                &fill(text),
            );
            if let Some(c) = swatch {
                let s = SkRect::from_xywh(vx - 16.0, row_cy - 5.5, 11.0, 11.0);
                canvas.draw_rrect(RRect::new_rect_xy(s, 3.0, 3.0), &fill(c));
                canvas.draw_rrect(
                    RRect::new_rect_xy(s, 3.0, 3.0),
                    &stroke(c4(theme.hud_border), 1.0),
                );
            }
            y += 20.0;
        }
        y += 6.0;
        self.divider(x, y, inner_w);
        y += 10.0;

        // Quick actions.
        let gap = 6.0;
        let row_h = 28.0;
        let small_w = 40.0;
        let edit_w = inner_w - (small_w + gap) * 2.0;
        let rows: [Vec<(&str, &str, f32, bool)>; 3] = [
            vec![
                (
                    HUD_INSPECTOR_EDIT_TEXT,
                    "Edit Text",
                    edit_w,
                    hit.editable_text,
                ),
                (HUD_INSPECTOR_FONT_SMALLER, "A-", small_w, true),
                (HUD_INSPECTOR_FONT_LARGER, "A+", small_w, true),
            ],
            vec![
                (HUD_INSPECTOR_HIDE, "Hide", 64.0, true),
                (
                    HUD_INSPECTOR_COPY_LOCATION,
                    "Copy file:line",
                    inner_w - 64.0 - gap,
                    true,
                ),
            ],
            vec![(HUD_INSPECTOR_PIN_AGENT, "Pin @agent", inner_w, true)],
        ];
        let font = ui_font(12.0, Weight::Medium);
        for row in rows {
            let mut bx = x;
            for (id, label, bw, enabled) in row {
                let r = SkRect::from_xywh(bx, y, bw, row_h);
                let primary = id == HUD_INSPECTOR_PIN_AGENT;
                let (bg, fg) = if !enabled {
                    (with_alpha(muted, 0.06), with_alpha(muted, 0.6))
                } else if primary {
                    (accent, self.white())
                } else {
                    (with_alpha(muted, 0.12), text)
                };
                canvas.draw_rrect(RRect::new_rect_xy(r, 7.0, 7.0), &fill(bg));
                let shown = ellipsize(&font, label, bw - 8.0);
                let tw = text_width(&font, &shown);
                canvas.draw_str(
                    &shown,
                    (
                        r.center_x() - tw / 2.0,
                        centered_baseline(&font, r.center_y()),
                    ),
                    &font,
                    &fill(fg),
                );
                if enabled {
                    targets.push(HudHitTarget::new(id, r));
                }
                bx += bw + gap;
            }
            y += row_h + gap;
        }
    }

    /// `file:line` of the selected element (file name of the open artboard).
    fn location(&self, hit: &ElementHit) -> String {
        let file = self
            .state
            .active_artboard()
            .and_then(|c| c.html_path.as_deref())
            .map(|p| {
                std::path::Path::new(p)
                    .file_name()
                    .map_or_else(|| p.to_string(), |n| n.to_string_lossy().into_owned())
            });
        match file {
            Some(f) => format!("{f}:{}", hit.line),
            None => format!("line {}", hit.line),
        }
    }

    fn divider(&self, x: f32, y: f32, w: f32) {
        self.canvas
            .draw_line((x, y), (x + w, y), &stroke(c4(self.theme.hud_border), 1.0));
    }
}

fn format_px(v: f64) -> String {
    if !v.is_finite() {
        return "—".into();
    }
    if (v - v.round()).abs() < 0.05 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.1}")
    }
}

// ---------------------------------------------------------------------------
// Icons (16px, centred)
// ---------------------------------------------------------------------------

pub(crate) fn icon_stroke(color: Color4f, w: f32) -> skia_safe::Paint {
    let mut p = stroke(color, w);
    p.set_stroke_cap(Cap::Round);
    p.set_stroke_join(Join::Round);
    p
}

/// A figure's outline fitted into `r`, for its button in the Shape tool's options.
fn draw_figure_icon(canvas: &Canvas, figure: Figure, r: SkRect, color: Color4f) {
    let mut paint = stroke(color, 1.6);
    paint.set_stroke_cap(Cap::Round);
    paint.set_stroke_join(Join::Round);
    match figure {
        Figure::Line | Figure::Arrow => {
            let (a, b) = ((r.left(), r.bottom()), (r.right(), r.top()));
            canvas.draw_line(a, b, &paint);
            if figure == Figure::Arrow {
                let mut head = PathBuilder::new();
                head.move_to((b.0 - 6.5, b.1 + 0.5))
                    .line_to(b)
                    .line_to((b.0 - 0.5, b.1 + 6.5));
                canvas.draw_path(&head.detach(), &paint);
            }
        }
        _ => {
            canvas.draw_path(&shape_path(figure, r), &paint);
        }
    }
}

/// `text` cut at the start to fit `max_width`: the end of a path is the part that tells
/// folders apart.
pub(crate) fn ellipsize_start(font: &skia_safe::Font, text: &str, max_width: f32) -> String {
    if text_width(font, text) <= max_width {
        return text.to_owned();
    }
    let mut starts: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    starts.push(text.len());
    // The shortest cut that fits; what is left only gets narrower as more is cut.
    let fits = |from: usize| text_width(font, &format!("…{}", &text[from..])) <= max_width;
    let at = starts.partition_point(|&from| !fits(from));
    starts
        .get(at)
        .map_or_else(|| "…".to_owned(), |&from| format!("…{}", &text[from..]))
}

fn draw_tool_icon(canvas: &Canvas, tool: ActiveTool, cx: f32, cy: f32, color: Color4f) {
    let line = icon_stroke(color, 1.6);
    match tool {
        ActiveTool::Select => {
            let mut b = PathBuilder::new();
            let (x, y) = (cx - 4.5, cy - 7.5);
            b.move_to((x, y))
                .line_to((x, y + 13.5))
                .line_to((x + 3.5, y + 10.2))
                .line_to((x + 6.0, y + 15.2))
                .line_to((x + 8.2, y + 14.2))
                .line_to((x + 5.8, y + 9.4))
                .line_to((x + 10.2, y + 9.4))
                .close();
            canvas.draw_path(&b.detach(), &fill(color));
        }
        ActiveTool::Hand => {
            for (i, h) in [5.0, 7.0, 6.5, 5.0].iter().enumerate() {
                let x = cx - 4.5 + i as f32 * 3.0;
                canvas.draw_line((x, cy), (x, cy - h), &line);
            }
            let palm = SkRect::from_xywh(cx - 6.0, cy - 1.0, 11.0, 8.0);
            canvas.draw_rrect(RRect::new_rect_xy(palm, 4.0, 4.0), &line);
            canvas.draw_line((cx - 6.0, cy + 1.0), (cx - 8.0, cy - 2.5), &line);
        }
        ActiveTool::Area => {
            let mut dashed = icon_stroke(color, 1.5);
            dashed.set_path_effect(PathEffect::dash(&[2.5, 2.0], 0.0));
            let r = SkRect::from_xywh(cx - 7.0, cy - 6.0, 14.0, 12.0);
            canvas.draw_rrect(RRect::new_rect_xy(r, 3.0, 3.0), &dashed);
            canvas.draw_rect(
                SkRect::from_xywh(cx - 7.0, cy - 8.5, 6.0, 2.5),
                &fill(color),
            );
        }
        ActiveTool::Note => {
            let r = SkRect::from_xywh(cx - 7.0, cy - 7.0, 14.0, 14.0);
            canvas.draw_rrect(RRect::new_rect_xy(r, 3.0, 3.0), &line);
            canvas.draw_line((cx - 3.5, cy - 2.0), (cx + 3.5, cy - 2.0), &line);
            canvas.draw_line((cx - 3.5, cy + 2.0), (cx + 1.5, cy + 2.0), &line);
        }
        ActiveTool::Text => {
            // A capital T with serifs on its bar.
            canvas.draw_line((cx - 6.0, cy - 6.5), (cx + 6.0, cy - 6.5), &line);
            canvas.draw_line((cx - 6.0, cy - 6.5), (cx - 6.0, cy - 4.0), &line);
            canvas.draw_line((cx + 6.0, cy - 6.5), (cx + 6.0, cy - 4.0), &line);
            canvas.draw_line((cx, cy - 6.5), (cx, cy + 6.5), &line);
            canvas.draw_line((cx - 2.5, cy + 6.5), (cx + 2.5, cy + 6.5), &line);
        }
        ActiveTool::Idea => {
            let mut b = PathBuilder::new();
            b.move_to((cx - 7.0, cy - 7.0))
                .line_to((cx + 7.0, cy - 7.0))
                .line_to((cx + 7.0, cy + 3.0))
                .line_to((cx + 3.0, cy + 7.0))
                .line_to((cx - 7.0, cy + 7.0))
                .close();
            let path = b.detach();
            canvas.draw_path(&path, &fill(with_alpha(color, 0.25)));
            canvas.draw_path(&path, &line);
            canvas.draw_line((cx + 3.0, cy + 7.0), (cx + 3.0, cy + 3.0), &line);
            canvas.draw_line((cx + 3.0, cy + 3.0), (cx + 7.0, cy + 3.0), &line);
        }
        ActiveTool::Connect => {
            canvas.draw_circle((cx - 5.0, cy + 4.0), 2.5, &line);
            canvas.draw_line((cx - 3.0, cy + 2.0), (cx + 6.0, cy - 6.0), &line);
            canvas.draw_line((cx + 6.0, cy - 6.0), (cx + 1.5, cy - 5.5), &line);
            canvas.draw_line((cx + 6.0, cy - 6.0), (cx + 5.5, cy - 1.5), &line);
        }
        ActiveTool::Pen => {
            canvas.draw_line(
                (cx - 5.0, cy + 5.0),
                (cx + 5.0, cy - 5.0),
                &icon_stroke(color, 2.2),
            );
            let mut b = PathBuilder::new();
            b.move_to((cx - 7.0, cy + 7.0))
                .line_to((cx - 6.0, cy + 3.5))
                .line_to((cx - 3.5, cy + 6.0))
                .close();
            canvas.draw_path(&b.detach(), &fill(color));
        }
        ActiveTool::Marker => {
            canvas.draw_line(
                (cx - 5.0, cy + 4.0),
                (cx + 5.0, cy - 4.0),
                &icon_stroke(with_alpha(color, 0.55), 5.5),
            );
            canvas.draw_line((cx - 7.0, cy + 7.0), (cx - 3.0, cy + 7.0), &line);
        }
        ActiveTool::Eraser => {
            // A slanted block with a band across it, on a line it has rubbed clean.
            let mut b = PathBuilder::new();
            b.move_to((cx - 7.0, cy + 1.0))
                .line_to((cx + 0.5, cy - 6.5))
                .line_to((cx + 6.5, cy - 0.5))
                .line_to((cx - 1.0, cy + 7.0))
                .close();
            canvas.draw_path(&b.detach(), &line);
            canvas.draw_line((cx - 3.5, cy - 2.5), (cx + 2.5, cy + 3.5), &line);
            canvas.draw_line((cx + 2.0, cy + 7.0), (cx + 7.0, cy + 7.0), &line);
        }
        ActiveTool::Shape => {
            canvas.draw_circle((cx - 2.0, cy - 2.0), 5.0, &line);
            canvas.draw_rect(SkRect::from_xywh(cx - 0.5, cy - 0.5, 8.0, 8.0), &line);
        }
    }
}

pub(crate) fn draw_moon(canvas: &Canvas, x: f32, y: f32, color: Color4f) {
    let mut b = PathBuilder::new();
    b.add_circle((x, y), 6.0, None);
    let disc = b.detach();
    let mut cut = PathBuilder::new();
    cut.add_circle((x + 3.5, y - 2.5), 5.0, None);
    let cut = cut.detach();
    canvas.save();
    canvas.clip_path(&cut, ClipOp::Difference, true);
    canvas.draw_path(&disc, &fill(color));
    canvas.restore();
}

pub(crate) fn draw_sun(canvas: &Canvas, x: f32, y: f32, color: Color4f) {
    canvas.draw_circle((x, y), 3.2, &fill(color));
    let ray = icon_stroke(color, 1.4);
    for k in 0..8 {
        let a = k as f32 * std::f32::consts::FRAC_PI_4;
        let (s, c) = a.sin_cos();
        canvas.draw_line((x + c * 5.2, y + s * 5.2), (x + c * 7.0, y + s * 7.0), &ray);
    }
}

fn draw_doc_icon(canvas: &Canvas, x: f32, y: f32, color: Color4f) {
    let line = icon_stroke(color, 1.4);
    let mut b = PathBuilder::new();
    b.move_to((x - 4.5, y - 6.5))
        .line_to((x + 1.5, y - 6.5))
        .line_to((x + 4.5, y - 3.5))
        .line_to((x + 4.5, y + 6.5))
        .line_to((x - 4.5, y + 6.5))
        .close();
    canvas.draw_path(&b.detach(), &line);
    canvas.draw_line((x - 2.0, y + 0.5), (x + 2.0, y + 0.5), &line);
    canvas.draw_line((x - 2.0, y + 3.5), (x + 2.0, y + 3.5), &line);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::draw_canvas_scene;
    use crate::scene::tests::{Fixture, empty_state};
    use crate::theme::Theme;
    use std::collections::HashMap;

    fn overlaps(a: &Rect, b: &Rect) -> bool {
        a.x < b.right() && a.right() > b.x && a.y < b.bottom() && a.bottom() > b.y
    }

    #[test]
    fn hud_layout_buttons_are_valid_and_disjoint() {
        for viewport in [
            (1440.0, 900.0),
            (1920.0, 1080.0),
            (2560.0, 1440.0),
            (1280.0, 800.0),
            (1024.0, 700.0),
            (800.0, 600.0),
            (700.0, 500.0),
        ] {
            let targets = hud_layout(viewport);
            let expected =
                ActiveTool::ALL.len() + 6 + usize::from(viewport.0 >= 720.0 && viewport.1 >= 520.0);
            assert!(targets.len() >= ActiveTool::ALL.len() + 6, "{viewport:?}");
            assert!(targets.len() <= expected, "{viewport:?}");
            for t in &targets {
                let r = t.rect;
                assert!(
                    r.w > 0.0 && r.h > 0.0,
                    "{} has an empty rect at {viewport:?}",
                    t.id
                );
                assert!(
                    r.x >= 0.0 && r.y >= 0.0,
                    "{} starts off screen at {viewport:?}",
                    t.id
                );
                assert!(
                    r.right() <= f64::from(viewport.0) && r.bottom() <= f64::from(viewport.1),
                    "{} ends off screen at {viewport:?}: {r:?}",
                    t.id
                );
            }
            for (i, a) in targets.iter().enumerate() {
                for b in &targets[i + 1..] {
                    assert!(
                        !overlaps(&a.rect, &b.rect),
                        "{} overlaps {} at {viewport:?}: {:?} vs {:?}",
                        a.id,
                        b.id,
                        a.rect,
                        b.rect
                    );
                }
            }
            let mut ids: Vec<&str> = targets.iter().map(|t| t.id.as_str()).collect();
            ids.sort_unstable();
            ids.dedup();
            assert_eq!(ids.len(), targets.len(), "ids are unique");
            for tool in ActiveTool::ALL {
                assert!(targets.iter().any(|t| t.id == tool.hit_id()));
            }
        }
    }

    fn boards_menu(others: usize, more: usize) -> BoardsMenu {
        BoardsMenu {
            folder: "~/Documents/clients/Северное сияние/2026 pitch/Canvas".into(),
            server: "http://127.0.0.1:4318".into(),
            others: (0..others)
                .map(|i| crate::scene::BoardsMenuRow {
                    name: format!("deck-{i}"),
                    folder: format!(
                        "~/work/a rather long folder name/client {i}/presentations/deck-{i}"
                    ),
                    detail: format!("{} artboards · opened {} days ago", 3 + i, 2 + i),
                })
                .collect(),
            more,
        }
    }

    #[test]
    fn the_board_menu_opens_under_the_board_s_name() {
        let fx = Fixture::new();
        for theme in [Theme::DARK, Theme::LIGHT] {
            for (viewport, others) in [
                ((1440.0, 900.0), 3),
                ((1440.0, 900.0), 0),
                ((700.0, 500.0), 9),
            ] {
                let menu = boards_menu(others, 2);
                let mut state = fx.state(&theme, Camera::default(), viewport);
                let closed = {
                    let mut surface = skia_safe::surfaces::raster_n32_premul((
                        viewport.0 as i32,
                        viewport.1 as i32,
                    ))
                    .unwrap();
                    draw_canvas_scene(surface.canvas(), &state)
                };
                // The name is the way in, and nothing of the menu is there until it is opened.
                let pill = closed.iter().find(|t| t.id == HUD_BOARDS).unwrap().rect;
                assert_eq!(
                    hud_hit_test(&closed, Point::new(pill.x + 40.0, pill.center().y))
                        .unwrap()
                        .id,
                    HUD_BOARDS
                );
                assert!(!closed.iter().any(|t| t.id.starts_with(HUD_BOARDS_MENU)));

                state.boards_menu = Some(&menu);
                let mut surface =
                    skia_safe::surfaces::raster_n32_premul((viewport.0 as i32, viewport.1 as i32))
                        .unwrap();
                let open = draw_canvas_scene(surface.canvas(), &state);
                let panel = open.iter().find(|t| t.id == HUD_BOARDS_MENU).unwrap().rect;
                assert!(panel.y >= pill.bottom(), "{viewport:?}");
                assert!(
                    panel.right() <= f64::from(viewport.0)
                        && panel.bottom() <= f64::from(viewport.1)
                );

                // A window too short for six rows shows the ones that fit.
                let shown = if viewport.1 < 600.0 {
                    4
                } else {
                    others.min(HUD_BOARDS_ROWS)
                };
                let rows: Vec<&HudHitTarget> = open
                    .iter()
                    .filter(|t| t.id.starts_with(HUD_BOARDS_OPEN_PREFIX))
                    .collect();
                assert_eq!(rows.len(), shown, "{viewport:?}");
                for (i, row) in rows.iter().enumerate() {
                    assert_eq!(row.id, format!("{HUD_BOARDS_OPEN_PREFIX}{i}"));
                }
                for t in open.iter().filter(|t| t.id.starts_with("boards-menu:")) {
                    assert!(
                        t.rect.x >= panel.x && t.rect.right() <= panel.right(),
                        "{}",
                        t.id
                    );
                    assert!(
                        t.rect.y >= panel.y && t.rect.bottom() <= panel.bottom(),
                        "{}",
                        t.id
                    );
                    assert_eq!(hud_hit_test(&open, t.rect.center()).unwrap().id, t.id);
                }
                for id in [HUD_BOARDS_HOME, HUD_BOARDS_REVEAL, HUD_BOARDS_COPY] {
                    assert!(open.iter().any(|t| t.id == id), "{id} at {viewport:?}");
                }
            }
        }
    }

    #[test]
    fn a_path_too_long_to_show_keeps_its_end() {
        let font = ui_font(12.0, Weight::Regular);
        let path = "~/Documents/clients/Северное сияние/2026 pitch/Canvas";
        assert_eq!(ellipsize_start(&font, path, 10_000.0), path);
        let cut = ellipsize_start(&font, path, 180.0);
        assert!(
            cut.starts_with('…') && cut.ends_with("pitch/Canvas"),
            "{cut}"
        );
        assert!(text_width(&font, &cut) <= 180.0);
        // One character more would not have fit.
        let kept = cut.chars().count() - 1;
        let longer: String = path.chars().skip(path.chars().count() - kept - 1).collect();
        assert!(text_width(&font, &format!("…{longer}")) > 180.0);
        assert_eq!(ellipsize_start(&font, path, 1.0), "…");
    }

    #[test]
    fn hit_test_prefers_topmost_and_maps_tools() {
        let targets = hud_layout((1440.0, 900.0));
        let pen = targets.iter().find(|t| t.id == "tool:pen").unwrap();
        let hit = hud_hit_test(&targets, pen.rect.center()).unwrap();
        assert_eq!(ActiveTool::from_hit_id(&hit.id), Some(ActiveTool::Pen));
        assert!(hud_hit_test(&targets, Point::new(720.0, 450.0)).is_none());
    }

    #[test]
    fn drawn_hud_matches_static_layout_and_adds_dynamic_targets() {
        let fx = Fixture::new();
        let theme = Theme::DARK;
        let viewport = (1440.0, 900.0);
        let state = fx.state(
            &theme,
            Camera {
                x: 80.0,
                y: 120.0,
                z: 0.45,
            },
            viewport,
        );
        let mut surface = skia_safe::surfaces::raster_n32_premul((1440, 900)).unwrap();
        let drawn = draw_canvas_scene(surface.canvas(), &state);
        for t in hud_layout(viewport) {
            assert!(drawn.contains(&t), "{} drawn where hud_layout says", t.id);
        }
        for id in [
            HUD_EXIT_EDIT,
            HUD_INSPECTOR,
            HUD_INSPECTOR_EDIT_TEXT,
            HUD_INSPECTOR_FONT_SMALLER,
            HUD_INSPECTOR_FONT_LARGER,
            HUD_INSPECTOR_HIDE,
            HUD_INSPECTOR_COPY_LOCATION,
            HUD_INSPECTOR_PIN_AGENT,
            HUD_TOAST,
            "agent:Opus",
            "agent:Codex",
        ] {
            assert!(drawn.iter().any(|t| t.id == id), "missing {id}");
        }
        // Inspector buttons sit inside the panel, which clears the zoom pill.
        let panel = drawn.iter().find(|t| t.id == HUD_INSPECTOR).unwrap().rect;
        let zoom = drawn.iter().find(|t| t.id == HUD_ZOOM_OUT).unwrap().rect;
        assert!(panel.bottom() < zoom.y);
        for t in drawn.iter().filter(|t| t.id.starts_with("inspector:")) {
            assert!(t.rect.x >= panel.x && t.rect.right() <= panel.right());
            assert!(t.rect.y >= panel.y && t.rect.bottom() <= panel.bottom());
            assert_eq!(hud_hit_test(&drawn, t.rect.center()).unwrap().id, t.id);
        }
    }

    #[test]
    fn minimap_projection_round_trips_and_contains_the_view() {
        let fx = Fixture::new();
        let cam = Camera {
            x: 80.0,
            y: 120.0,
            z: 0.45,
        };
        let proj = minimap_projection(&fx.board, cam, (1440.0, 900.0)).unwrap();
        let p = Point::new(123.0, -45.0);
        let back = proj.to_world(proj.to_screen(p));
        assert!((back.x - p.x).abs() < 1e-6 && (back.y - p.y).abs() < 1e-6);
        let seen = visible_world_rect(cam, (1440.0, 900.0));
        let tl = proj.to_screen(Point::new(seen.x, seen.y));
        assert!(proj.screen.contains(tl));
        let panel = hud_layout((1440.0, 900.0))
            .into_iter()
            .find(|t| t.id == HUD_MINIMAP)
            .unwrap()
            .rect;
        assert!(panel.contains(Point::new(proj.screen.x, proj.screen.y)));
        assert!(minimap_projection(&fx.board, cam, (640.0, 480.0)).is_none());
    }

    #[test]
    fn toast_prefers_status_and_hud_survives_tiny_viewports() {
        let board = Board::default();
        let maps = (HashMap::new(), HashMap::new());
        let theme = Theme::LIGHT;
        let mut state = empty_state(&board, &theme, &maps);
        state.status_toast = Some("Экспорт PDF готов · 12 страниц");
        for viewport in [
            (1280.0, 800.0),
            (320.0, 240.0),
            (0.0, 0.0),
            (f32::NAN, 10.0),
        ] {
            state.viewport = viewport;
            let mut surface = skia_safe::surfaces::raster_n32_premul((320, 240)).unwrap();
            let targets = draw_canvas_scene(surface.canvas(), &state);
            if viewport == (1280.0, 800.0) {
                assert!(targets.iter().any(|t| t.id == HUD_TOAST));
            }
        }
    }
}
